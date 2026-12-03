//! Blocking facade over the mail crate's IMAP client. The protocol code lives in
//! `birdsong_mail::imap`; this only adapts it to the CLI's sync, i64-uid shape.

use birdsong_mail::imap::ImapClient as Inner;
use birdsong_mail::net::Security;

use crate::error::Res;
use crate::rt::block_on;

#[derive(Debug, Clone)]
pub struct FetchedMessage {
    pub uid: i64,
    pub flags: Vec<String>,
    pub source: Vec<u8>,
}

pub struct ImapClient {
    inner: Inner,
    pub exists: i64,
}

impl ImapClient {
    /// `tls: false` is plain text, for loopback test servers only (the caller gates it).
    pub fn connect(host: &str, port: u16, tls: bool) -> Res<Self> {
        let security = if tls { Security::Tls } else { Security::Plain };
        let inner = block_on(Inner::connect(host, port, security))??;
        Ok(Self { inner, exists: 0 })
    }

    pub fn login(&mut self, user: &str, password: &str) -> Res<()> {
        Ok(block_on(self.inner.login(user, password))??)
    }

    pub fn authenticate_oauth(&mut self, user: &str, token: &str) -> Res<()> {
        Ok(block_on(self.inner.authenticate_oauth(user, token))??)
    }

    pub fn select(&mut self, mailbox: &str) -> Res<()> {
        block_on(self.inner.select(mailbox))??;
        self.exists = i64::from(self.inner.exists);
        Ok(())
    }

    pub fn fetch(&mut self, range: &str, by_uid: bool) -> Res<Vec<FetchedMessage>> {
        let fetched = block_on(self.inner.fetch(range, by_uid))??;
        Ok(fetched.into_iter().map(|m| FetchedMessage { uid: i64::from(m.uid), flags: m.flags, source: m.source }).collect())
    }

    pub fn search_message_id(&mut self, mid: &str) -> Res<Vec<i64>> {
        let uids = block_on(self.inner.search_message_id(mid))??;
        Ok(uids.into_iter().map(i64::from).collect())
    }

    pub fn logout(mut self) {
        let _ = block_on(self.inner.logout());
    }
}
