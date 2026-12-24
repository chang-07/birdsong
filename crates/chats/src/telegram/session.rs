//! A grammers session kept in Birdsong's secrets folder.
//!
//! The session holds the account's authorization key, the datacenter list,
//! the update state (so missed messages arrive after a restart) and cached
//! peers (so a reply can reach a chat before the dialog list loads again). It
//! is one JSON file, mode 0600, stored under the account's
//! `Purpose::MatrixToken` secret, the slot Birdsong uses for a chat account's
//! session token, so removing the account deletes it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use grammers_session::types::{DcOption, PeerId, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session, SessionData};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// Shortest gap between two saves caused by update or peer changes. Key and
/// datacenter changes are saved at once.
const SAVE_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub enum Place {
    /// Memory only: a sign-in that hasn't finished.
    Memory,
    /// A secret key (see `birdsong_core::secrets`).
    Secret(String),
    /// A plain file path (tests).
    File(PathBuf),
}

#[derive(Debug)]
pub struct SessionError(String);

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Telegram session: {}", self.0)
    }
}

impl std::error::Error for SessionError {}

#[derive(Serialize, Deserialize)]
struct Stored {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peers: Vec<PeerInfo>,
    updates: UpdatesState,
}

struct State {
    data: SessionData,
    place: Place,
    dirty: bool,
    saved_at: Option<Instant>,
}

pub struct FileSession(Mutex<State>);

pub fn secret_key(account_id: &str) -> String {
    birdsong_core::secrets::key(account_id, birdsong_core::secrets::Purpose::MatrixToken)
}

impl FileSession {
    pub fn in_memory() -> Self {
        Self::with(SessionData::default(), Place::Memory)
    }

    fn with(data: SessionData, place: Place) -> Self {
        Self(Mutex::new(State { data, place, dirty: false, saved_at: None }))
    }

    /// Load a saved session. `Ok(None)` means nothing is saved there.
    pub fn load(place: Place) -> anyhow::Result<Option<Self>> {
        let text = match &place {
            Place::Memory => None,
            Place::Secret(key) => birdsong_core::secrets::get(key),
            Place::File(path) => match std::fs::read_to_string(path) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            },
        };
        let Some(text) = text.filter(|t| !t.trim().is_empty()) else { return Ok(None) };
        let data = decode(&text)?;
        Ok(Some(Self::with(data, place)))
    }

    pub fn for_account(account_id: &str) -> anyhow::Result<Option<Self>> {
        Self::load(Place::Secret(secret_key(account_id)))
    }

    /// Move a finished sign-in to its permanent place and save it.
    pub fn persist_to(&self, place: Place) -> anyhow::Result<()> {
        let mut s = self.0.lock();
        s.place = place;
        save(&mut s)
    }

    /// Save pending changes now.
    pub fn flush(&self) -> anyhow::Result<()> {
        let mut s = self.0.lock();
        if s.dirty { save(&mut s) } else { Ok(()) }
    }

    pub fn has_auth_key(&self) -> bool {
        let s = self.0.lock();
        s.data.dc_options.get(&s.data.home_dc).is_some_and(|dc| dc.auth_key.is_some())
    }

    pub fn cached_peer(&self, id: PeerId) -> Option<PeerInfo> {
        self.0.lock().data.peer_infos.get(&id).cloned()
    }

    fn change(&self, now: bool, f: impl FnOnce(&mut SessionData)) -> Result<(), SessionError> {
        let mut s = self.0.lock();
        f(&mut s.data);
        s.dirty = true;
        let due = now || s.saved_at.is_none_or(|t| t.elapsed() >= SAVE_EVERY);
        if due { save(&mut s).map_err(|e| SessionError(format!("{e:#}"))) } else { Ok(()) }
    }
}

fn encode(data: &SessionData) -> anyhow::Result<String> {
    let mut dc_options: Vec<DcOption> = data.dc_options.values().cloned().collect();
    dc_options.sort_by_key(|d| d.id);
    let stored = Stored {
        home_dc: data.home_dc,
        dc_options,
        peers: data.peer_infos.values().cloned().collect(),
        updates: data.updates_state.clone(),
    };
    Ok(serde_json::to_string(&stored)?)
}

fn decode(text: &str) -> anyhow::Result<SessionData> {
    let stored: Stored = serde_json::from_str(text)?;
    let mut data = SessionData { home_dc: stored.home_dc, updates_state: stored.updates, ..SessionData::default() };
    for dc in stored.dc_options {
        data.dc_options.insert(dc.id, dc);
    }
    for peer in stored.peers {
        data.peer_infos.insert(peer.id(), peer);
    }
    Ok(data)
}

fn save(s: &mut State) -> anyhow::Result<()> {
    s.saved_at = Some(Instant::now());
    let text = match &s.place {
        Place::Memory => {
            return Ok(());
        }
        _ => encode(&s.data)?,
    };
    match &s.place {
        Place::Memory => {}
        Place::Secret(key) => birdsong_core::secrets::set(key, &text)?,
        Place::File(path) => birdsong_core::storage::write_private(path, text.as_bytes())?,
    }
    s.dirty = false;
    Ok(())
}

impl Session for FileSession {
    type Error = SessionError;

    fn home_dc_id(&self) -> Result<i32, SessionError> {
        Ok(self.0.lock().data.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), SessionError>> {
        Box::pin(async move { self.change(true, |d| d.home_dc = dc_id) })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, SessionError> {
        Ok(self.0.lock().data.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), SessionError>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.change(true, |d| {
                d.dc_options.insert(dc_option.id, dc_option);
            })
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, SessionError>> {
        Box::pin(async move { Ok(self.cached_peer(peer)) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), SessionError>> {
        Box::pin(async move {
            self.change(false, |d| {
                d.peer_infos.entry(peer.id()).or_insert_with(|| peer.clone()).extend_info(&peer);
            })
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, SessionError>> {
        Box::pin(async move { Ok(self.0.lock().data.updates_state.clone()) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), SessionError>> {
        Box::pin(async move { self.change(false, |d| apply_update_state(&mut d.updates_state, update)) })
    }
}

fn apply_update_state(state: &mut UpdatesState, update: UpdateState) {
    match update {
        UpdateState::All(all) => *state = all,
        UpdateState::Primary { pts, date, seq } => {
            state.pts = pts;
            state.date = date;
            state.seq = seq;
        }
        UpdateState::Secondary { qts } => state.qts = qts,
        UpdateState::Channel { id, pts } => {
            state.channels.retain(|c| c.id != id);
            state.channels.push(grammers_session::types::ChannelState { id, pts });
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn block<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
    }

    #[test]
    fn saves_and_loads_keys_peers_and_update_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tg.session");
        let s = FileSession::in_memory();
        assert!(!s.has_auth_key());
        let home = s.home_dc_id().unwrap();
        let mut dc = s.dc_option(home).unwrap().expect("known dc");
        dc.auth_key = Some([7u8; 256]);
        block(s.set_dc_option(&dc)).unwrap();
        block(s.cache_peer(PeerInfo::User {
            id: 99,
            auth: Some(grammers_session::types::PeerAuth::from_hash(5)),
            bot: Some(false),
            is_self: Some(false),
        }))
        .unwrap();
        block(s.set_update_state(UpdateState::Primary { pts: 10, date: 20, seq: 30 })).unwrap();
        block(s.set_update_state(UpdateState::Channel { id: 4, pts: 8 })).unwrap();
        assert!(!path.exists(), "a sign-in in memory writes nothing");
        s.persist_to(Place::File(path.clone())).unwrap();

        let back = FileSession::load(Place::File(path.clone())).unwrap().expect("saved");
        assert!(back.has_auth_key());
        assert_eq!(back.dc_option(home).unwrap().unwrap().auth_key, Some([7u8; 256]));
        let peer = back.cached_peer(PeerId::user_unchecked(99)).expect("peer kept");
        assert_eq!(peer.auth().map(|a| a.hash()), Some(5));
        let st = block(back.updates_state()).unwrap();
        assert_eq!((st.pts, st.date, st.seq), (10, 20, 30));
        assert_eq!(st.channels.len(), 1);

        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn missing_file_is_no_session() {
        let dir = tempfile::tempdir().unwrap();
        assert!(FileSession::load(Place::File(dir.path().join("none"))).unwrap().is_none());
        std::fs::write(dir.path().join("bad"), "not json").unwrap();
        assert!(FileSession::load(Place::File(dir.path().join("bad"))).is_err());
    }
}
