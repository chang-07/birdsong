//! The sealed frame: the only thing a transport (relay or P2P) ever carries.
//!
//! ```text
//! offset size  field
//! 0      1     version          FRAME_VERSION (1)
//! 1      1     kind             1 = pair request, 2 = pair accept, 3 = data
//! 2      16    sender           DeviceId
//! 18     16    recipient        DeviceId
//! 34     8     counter          u64 big-endian, strictly increasing per sender→recipient
//! 42     24    nonce            random XChaCha20 nonce
//! 66     ..    ciphertext||tag  XChaCha20-Poly1305 over the padded plaintext, AAD = bytes 0..66
//! ```
//!
//! The plaintext is `u32 BE length || payload || zero padding`, padded up to a size
//! bucket so the relay learns only a coarse size.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::crypto::{self, DeviceId, NONCE_LEN, SecretKey, TAG_LEN};
use crate::error::SyncError;

pub const FRAME_VERSION: u8 = 1;
pub const HEADER_LEN: usize = 66;
/// Largest frame any transport must carry (header and tag included).
pub const MAX_FRAME_LEN: usize = 1024 * 1024;
/// Largest payload that fits in one frame after padding.
pub const MAX_PAYLOAD_LEN: usize = MAX_FRAME_LEN - HEADER_LEN - TAG_LEN - 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameKind {
    PairRequest = 1,
    PairAccept = 2,
    Data = 3,
}

impl FrameKind {
    fn from_u8(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::PairRequest),
            2 => Some(Self::PairAccept),
            3 => Some(Self::Data),
            _ => None,
        }
    }
}

/// The clear-text header of a frame. Relays read it to route; it is authenticated
/// (as AEAD associated data) but not secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub version: u8,
    pub kind: FrameKind,
    pub sender: DeviceId,
    pub recipient: DeviceId,
    pub counter: u64,
    pub nonce: [u8; NONCE_LEN],
}

impl FrameHeader {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        let mut w = Writer { buf: &mut out, at: 0 };
        w.put(&[self.version, self.kind as u8]);
        w.put(&self.sender.0);
        w.put(&self.recipient.0);
        w.put(&self.counter.to_be_bytes());
        w.put(&self.nonce);
        out
    }

    /// Parses the header of a frame without opening it. This is all a relay needs.
    pub fn parse(frame: &[u8]) -> Result<Self, SyncError> {
        if frame.len() < HEADER_LEN + TAG_LEN {
            return Err(SyncError::BadFrame("too short"));
        }
        if frame.len() > MAX_FRAME_LEN {
            return Err(SyncError::BadFrame("too long"));
        }
        let take = |from: usize, to: usize| frame.get(from..to).ok_or(SyncError::BadFrame("truncated"));
        let version = *frame.first().ok_or(SyncError::BadFrame("empty"))?;
        if version != FRAME_VERSION {
            return Err(SyncError::BadFrame("unknown frame version"));
        }
        let kind = frame.get(1).copied().and_then(FrameKind::from_u8).ok_or(SyncError::BadFrame("unknown kind"))?;
        let arr16 = |s: &[u8]| -> Result<[u8; 16], SyncError> { s.try_into().map_err(|_| SyncError::BadFrame("id")) };
        let sender = DeviceId(arr16(take(2, 18)?)?);
        let recipient = DeviceId(arr16(take(18, 34)?)?);
        let counter = u64::from_be_bytes(take(34, 42)?.try_into().map_err(|_| SyncError::BadFrame("counter"))?);
        let nonce: [u8; NONCE_LEN] = take(42, HEADER_LEN)?.try_into().map_err(|_| SyncError::BadFrame("nonce"))?;
        Ok(Self { version, kind, sender, recipient, counter, nonce })
    }
}

struct Writer<'a> {
    buf: &'a mut [u8],
    at: usize,
}

impl Writer<'_> {
    fn put(&mut self, bytes: &[u8]) {
        let end = self.at.saturating_add(bytes.len());
        if let Some(dst) = self.buf.get_mut(self.at..end) {
            dst.copy_from_slice(bytes);
        }
        self.at = end;
    }
}

/// The padded length of a plaintext of `n` bytes (4-byte length prefix included):
/// powers of two from 256 bytes to 64 KiB, then whole multiples of 64 KiB.
pub fn padded_len(n: usize) -> usize {
    let need = n.saturating_add(4);
    if need <= 256 {
        return 256;
    }
    if need <= 64 * 1024 {
        return need.next_power_of_two();
    }
    need.div_ceil(64 * 1024).saturating_mul(64 * 1024)
}

fn pad(payload: &[u8]) -> Result<Vec<u8>, SyncError> {
    if payload.len() > MAX_PAYLOAD_LEN {
        return Err(SyncError::Protocol(format!("payload of {} bytes is over the frame limit", payload.len())));
    }
    let len = u32::try_from(payload.len()).map_err(|_| SyncError::Protocol("payload too large".into()))?;
    let total = padded_len(payload.len()).min(MAX_FRAME_LEN - HEADER_LEN - TAG_LEN);
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out.resize(total, 0);
    Ok(out)
}

fn unpad(mut plain: Vec<u8>) -> Result<Vec<u8>, SyncError> {
    let len_bytes: [u8; 4] = plain.get(..4).and_then(|b| b.try_into().ok()).ok_or(SyncError::BadFrame("no length"))?;
    let len = usize::try_from(u32::from_be_bytes(len_bytes)).map_err(|_| SyncError::BadFrame("length"))?;
    let end = len.checked_add(4).ok_or(SyncError::BadFrame("length"))?;
    if end > plain.len() {
        return Err(SyncError::BadFrame("length past end"));
    }
    plain.truncate(end);
    plain.drain(..4);
    Ok(plain)
}

/// Seals `payload` under `key` into a complete frame.
pub fn seal_frame(
    key: &SecretKey,
    kind: FrameKind,
    sender: DeviceId,
    recipient: DeviceId,
    counter: u64,
    payload: &[u8],
) -> Result<Vec<u8>, SyncError> {
    let header =
        FrameHeader { version: FRAME_VERSION, kind, sender, recipient, counter, nonce: crypto::random_bytes()? };
    let aad = header.encode();
    let ct = crypto::seal(key, &header.nonce, &aad, &pad(payload)?)?;
    let mut out = Vec::with_capacity(HEADER_LEN + ct.len());
    out.extend_from_slice(&aad);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Opens a frame whose header was already parsed. Checks only the AEAD; replay and
/// peer checks are the caller's job (see [`SecureChannel`]).
pub fn open_frame(key: &SecretKey, header: &FrameHeader, frame: &[u8]) -> Result<Vec<u8>, SyncError> {
    let aad = frame.get(..HEADER_LEN).ok_or(SyncError::BadFrame("too short"))?;
    let ct = frame.get(HEADER_LEN..).ok_or(SyncError::BadFrame("too short"))?;
    unpad(crypto::open(key, &header.nonce, aad, ct)?)
}

fn now_micros() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// How many accepted counters below the highest are remembered. Frames older than
/// that window are dropped as possible replays; the sync protocol recovers.
const REPLAY_WINDOW: usize = 512;

/// The two directional keys and the counters of one paired link.
///
/// Counters are `max(last + 1, unix time in µs)`, so a device that loses its saved
/// counter after a crash still moves forward. The receiver accepts each counter at
/// most once. It remembers the last 512 accepted counters; anything at or below the
/// oldest of them (or below the highest counter saved before a restart) is refused.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecureChannel {
    pub local: DeviceId,
    pub peer: DeviceId,
    send_key: SecretKey,
    recv_key: SecretKey,
    send_counter: u64,
    recv_high: u64,
    #[serde(skip)]
    recv_floor: u64,
    #[serde(skip)]
    recv_seen: BTreeSet<u64>,
}

impl SecureChannel {
    pub fn new(local: DeviceId, peer: DeviceId, send_key: SecretKey, recv_key: SecretKey) -> Self {
        Self { local, peer, send_key, recv_key, send_counter: 0, recv_high: 0, recv_floor: 0, recv_seen: BTreeSet::new() }
    }

    pub fn seal(&mut self, payload: &[u8]) -> Result<Vec<u8>, SyncError> {
        self.send_counter = self.send_counter.saturating_add(1).max(now_micros());
        seal_frame(&self.send_key, FrameKind::Data, self.local, self.peer, self.send_counter, payload)
    }

    /// Opens a data frame from the peer. Rejects frames for another recipient, from
    /// another sender, that fail authentication, or that replay a counter.
    pub fn open(&mut self, frame: &[u8]) -> Result<Vec<u8>, SyncError> {
        let header = FrameHeader::parse(frame)?;
        if header.kind != FrameKind::Data {
            return Err(SyncError::BadFrame("not a data frame"));
        }
        if header.sender != self.peer || header.recipient != self.local {
            return Err(SyncError::BadFrame("wrong link"));
        }
        if !self.counter_fresh(header.counter) {
            return Err(SyncError::BadFrame("replayed counter"));
        }
        let payload = open_frame(&self.recv_key, &header, frame)?;
        self.accept_counter(header.counter);
        Ok(payload)
    }

    fn counter_fresh(&mut self, c: u64) -> bool {
        if self.recv_seen.is_empty() {
            // Fresh or restored from disk: nothing at or below the saved high is known.
            self.recv_floor = self.recv_floor.max(self.recv_high);
        }
        if c <= self.recv_floor || self.recv_seen.contains(&c) {
            return false;
        }
        true
    }

    fn accept_counter(&mut self, c: u64) {
        self.recv_high = self.recv_high.max(c);
        self.recv_seen.insert(c);
        while self.recv_seen.len() > REPLAY_WINDOW {
            if let Some(low) = self.recv_seen.pop_first() {
                self.recv_floor = self.recv_floor.max(low);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    use crate::crypto::{Identity, random_bytes};
    use ::core::prelude::v1::test;

    fn pair() -> (SecureChannel, SecureChannel) {
        let a = Identity::generate().unwrap().device_id();
        let b = Identity::generate().unwrap().device_id();
        let k1 = SecretKey(random_bytes().unwrap());
        let k2 = SecretKey(random_bytes().unwrap());
        (SecureChannel::new(a, b, k1.clone(), k2.clone()), SecureChannel::new(b, a, k2, k1))
    }

    #[test]
    fn padding_buckets() {
        assert_eq!(padded_len(0), 256);
        assert_eq!(padded_len(252), 256);
        assert_eq!(padded_len(253), 512);
        assert_eq!(padded_len(70_000), 128 * 1024);
        assert_eq!(unpad(pad(b"abc").unwrap()).unwrap(), b"abc");
    }

    #[test]
    fn header_round_trip() {
        let (mut a, _) = pair();
        let f = a.seal(b"x").unwrap();
        let h = FrameHeader::parse(&f).unwrap();
        assert_eq!(h.sender, a.local);
        assert_eq!(h.recipient, a.peer);
        assert_eq!(h.encode(), f[..HEADER_LEN]);
        assert_eq!(f.len(), HEADER_LEN + 256 + TAG_LEN);
    }

    #[test]
    fn channel_round_trip_replay_and_tamper() {
        let (mut a, mut b) = pair();
        let f1 = a.seal(b"one").unwrap();
        let f2 = a.seal(b"two").unwrap();
        // Out of order is fine once.
        assert_eq!(b.open(&f2).unwrap(), b"two");
        assert_eq!(b.open(&f1).unwrap(), b"one");
        assert!(matches!(b.open(&f1), Err(SyncError::BadFrame(_))));
        assert!(matches!(b.open(&f2), Err(SyncError::BadFrame(_))));
        let mut f3 = a.seal(b"three").unwrap();
        let last = f3.len() - 1;
        f3[last] ^= 0x80;
        assert!(b.open(&f3).is_err());
        // Flipping a header bit breaks the AAD.
        let mut f4 = a.seal(b"four").unwrap();
        f4[40] ^= 1;
        assert!(b.open(&f4).is_err());
        // The reverse direction uses the other key.
        let back = b.seal(b"back").unwrap();
        assert!(b.clone().open(&back).is_err());
        assert_eq!(a.open(&back).unwrap(), b"back");
    }

    #[test]
    fn restored_channel_refuses_old_counters() {
        let (mut a, mut b) = pair();
        let old = a.seal(b"old").unwrap();
        let newer = a.seal(b"new").unwrap();
        b.open(&newer).unwrap();
        let mut restored: SecureChannel = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert!(restored.open(&old).is_err());
        assert!(restored.open(&newer).is_err());
        assert_eq!(restored.open(&a.seal(b"later").unwrap()).unwrap(), b"later");
    }
}
