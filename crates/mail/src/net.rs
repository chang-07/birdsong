use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("{0}")]
    Message(String),
    #[error("connection closed by server")]
    Closed,
    #[error("timed out waiting for {0}")]
    Timeout(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub type NetResult<T> = Result<T, NetError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Tls,
    StartTls,
    /// No encryption. Only for loopback test servers: the app never builds one, and
    /// the CLI offers it solely for 127.0.0.1/localhost behind an explicit env flag.
    Plain,
}

pub const MAX_LINE: usize = 16 << 20;
pub const MAX_LITERAL: usize = 256 << 20;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(120);
const KEEPALIVE_IDLE: Duration = Duration::from_secs(60);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);

fn tls_config() -> NetResult<Arc<ClientConfig>> {
    static CONFIG: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .and_then(|b| b.with_platform_verifier())
                .map(|b| Arc::new(b.with_no_client_auth()))
                .map_err(|e| format!("could not set up TLS: {e}"))
        })
        .clone()
        .map_err(NetError::Message)
}

pub enum MailStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for MailStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for MailStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

async fn handshake(tcp: TcpStream, host: &str) -> NetResult<MailStream> {
    let name = ServerName::try_from(host.to_string()).map_err(|_| NetError::Message(format!("invalid host name {host}")))?;
    let connector = TlsConnector::from(tls_config()?);
    let tls = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(name, tcp))
        .await
        .map_err(|_| NetError::Timeout(format!("TLS handshake with {host}")))??;
    Ok(MailStream::Tls(Box::new(tls)))
}

fn enable_keepalive(tcp: &TcpStream) -> std::io::Result<()> {
    let params = socket2::TcpKeepalive::new().with_time(KEEPALIVE_IDLE).with_interval(KEEPALIVE_INTERVAL);
    socket2::SockRef::from(tcp).set_tcp_keepalive(&params)
}

/// Buffered socket serving CRLF lines and exact byte counts, shared by IMAP and SMTP.
pub struct LineConn {
    stream: Option<MailStream>,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    host: String,
}

impl LineConn {
    pub async fn connect(host: &str, port: u16, security: Security) -> NetResult<Self> {
        if host.trim().is_empty() {
            return Err(NetError::Message("no server host is configured".into()));
        }
        if port == 0 {
            return Err(NetError::Message("port 0 is not a valid server port".into()));
        }
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
            .await
            .map_err(|_| NetError::Timeout(format!("a connection to {host}:{port}")))?
            .map_err(|e| NetError::Message(format!("could not reach {host}:{port}: {e}")))?;
        let _ = tcp.set_nodelay(true);
        let _ = enable_keepalive(&tcp);
        let stream = match security {
            Security::Tls => handshake(tcp, host).await?,
            Security::StartTls => MailStream::Plain(tcp),
            Security::Plain => MailStream::Plain(tcp),
        };
        Ok(Self { stream: Some(stream), buf: Vec::with_capacity(64 << 10), pos: 0, eof: false, host: host.to_string() })
    }

    pub async fn start_tls(&mut self) -> NetResult<()> {
        if self.pos < self.buf.len() {
            return Err(NetError::Message("server sent data before the TLS handshake".into()));
        }
        match self.stream.take() {
            Some(MailStream::Plain(tcp)) => {
                self.stream = Some(handshake(tcp, &self.host).await?);
                Ok(())
            }
            Some(other) => {
                self.stream = Some(other);
                Ok(())
            }
            None => Err(NetError::Closed),
        }
    }

    pub fn is_tls(&self) -> bool {
        matches!(self.stream, Some(MailStream::Tls(_)))
    }

    fn stream(&mut self) -> NetResult<&mut MailStream> {
        self.stream.as_mut().ok_or(NetError::Closed)
    }

    pub async fn write(&mut self, data: &[u8]) -> NetResult<()> {
        let s = self.stream()?;
        tokio::time::timeout(IO_TIMEOUT, async {
            s.write_all(data).await?;
            s.flush().await
        })
        .await
        .map_err(|_| NetError::Timeout("the server to accept data".into()))??;
        Ok(())
    }

    pub fn has_line(&self) -> bool {
        self.buf.get(self.pos..).is_some_and(|b| b.contains(&b'\n'))
    }

    /// One read into the buffer. Cancel-safe: data is appended only once the read returns.
    pub async fn fill(&mut self) -> NetResult<()> {
        if self.eof {
            return Err(NetError::Closed);
        }
        if self.pos > 0 && self.pos * 2 >= self.buf.len() {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let mut chunk = [0u8; 16 << 10];
        let s = self.stream()?;
        let n = s.read(&mut chunk).await?;
        if n == 0 {
            self.eof = true;
        } else {
            self.buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
        }
        Ok(())
    }

    async fn fill_timed(&mut self, timeout: Option<Duration>) -> NetResult<()> {
        match timeout {
            Some(t) => tokio::time::timeout(t, self.fill()).await.map_err(|_| NetError::Timeout("the server".into()))?,
            None => self.fill().await,
        }
    }

    pub async fn read_line(&mut self) -> NetResult<String> {
        self.read_line_timeout(Some(IO_TIMEOUT)).await
    }

    pub async fn read_line_timeout(&mut self, timeout: Option<Duration>) -> NetResult<String> {
        let mut scanned = 0;
        loop {
            let pending = self.buf.get(self.pos..).unwrap_or_default();
            if let Some(i) = pending.get(scanned..).and_then(|p| p.iter().position(|b| *b == b'\n')) {
                let nl = scanned + i;
                let mut line = pending.get(..nl).unwrap_or_default();
                if let Some(stripped) = line.strip_suffix(b"\r") {
                    line = stripped;
                }
                let text = String::from_utf8_lossy(line).into_owned();
                self.pos += nl + 1;
                return Ok(text);
            }
            scanned = pending.len();
            if scanned > MAX_LINE {
                return Err(NetError::Message("server sent an overlong line".into()));
            }
            if self.eof {
                if pending.is_empty() {
                    return Err(NetError::Closed);
                }
                let text = String::from_utf8_lossy(pending).into_owned();
                self.pos = self.buf.len();
                return Ok(text);
            }
            match self.fill_timed(timeout).await {
                Err(NetError::Closed) => {}
                r => r?,
            }
        }
    }

    pub async fn read_exact(&mut self, count: usize) -> NetResult<Vec<u8>> {
        if count > MAX_LITERAL {
            return Err(NetError::Message(format!("server announced a {count}-byte literal, which is too large")));
        }
        while self.buf.len() - self.pos < count {
            if self.eof {
                return Err(NetError::Message("connection closed mid-literal".into()));
            }
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            self.buf.reserve(count.saturating_sub(self.buf.len()).min(8 << 20));
            match self.fill_timed(Some(IO_TIMEOUT)).await {
                Err(NetError::Closed) => {}
                r => r?,
            }
        }
        let out = self.buf.get(self.pos..self.pos + count).map(<[u8]>::to_vec).unwrap_or_default();
        self.pos += count;
        Ok(out)
    }

    pub async fn close(&mut self) {
        if let Some(mut s) = self.stream.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), s.shutdown()).await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sockets_use_keepalive() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let conn = LineConn::connect("127.0.0.1", port, Security::Plain).await.unwrap();
        let Some(MailStream::Plain(tcp)) = &conn.stream else { panic!("expected a plain stream") };
        assert!(socket2::SockRef::from(tcp).keepalive().unwrap());
    }
}
