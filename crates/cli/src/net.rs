use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use std::sync::{Arc, LazyLock};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::error::{CliError, Res};

pub enum Stream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

pub fn io_message(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::ConnectionRefused => "Could not connect to the server.".into(),
        ErrorKind::TimedOut | ErrorKind::WouldBlock => "The request timed out.".into(),
        ErrorKind::NotFound => "A server with the specified hostname could not be found.".into(),
        _ => e.to_string(),
    }
}

pub fn connect(host: &str, port: u16, tls: bool, timeout: Duration) -> Res<Stream> {
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|_| CliError::new("A server with the specified hostname could not be found."))?
        .collect();
    let mut last = CliError::new("A server with the specified hostname could not be found.");
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(15))) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(timeout));
                let _ = s.set_write_timeout(Some(timeout));
                let _ = s.set_nodelay(true);
                if !tls {
                    return Ok(Stream::Plain(s));
                }
                return tls_wrap(host, s);
            }
            Err(e) => last = CliError(io_message(&e)),
        }
    }
    Err(last)
}

static TLS_CONFIG: LazyLock<Option<Arc<ClientConfig>>> = LazyLock::new(|| {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .ok()
        .map(|b| Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
});

fn tls_wrap(host: &str, mut sock: TcpStream) -> Res<Stream> {
    let fail = |why: String| CliError(format!("TLS handshake with {host} failed: {why}"));
    let config = TLS_CONFIG.clone().ok_or_else(|| fail("no TLS configuration".into()))?;
    let name = ServerName::try_from(host.to_string()).map_err(|e| fail(e.to_string()))?;
    let mut conn = ClientConnection::new(config, name).map_err(|e| fail(e.to_string()))?;
    while conn.is_handshaking() {
        conn.complete_io(&mut sock).map_err(|e| fail(e.to_string()))?;
    }
    Ok(Stream::Tls(Box::new(StreamOwned::new(conn, sock))))
}

pub struct LineConnection {
    stream: Stream,
    buffer: Vec<u8>,
    at_end: bool,
}

pub const MAX_LITERAL: usize = 256 << 20;
const MAX_LINE: usize = 16 << 20;

impl LineConnection {
    pub fn new(stream: Stream) -> Self {
        Self { stream, buffer: Vec::new(), at_end: false }
    }

    pub fn open(host: &str, port: u16, tls: bool) -> Res<Self> {
        Ok(Self::new(connect(host, port, tls, Duration::from_secs(60))?))
    }

    pub fn write(&mut self, text: &str) -> Res<()> {
        self.write_bytes(text.as_bytes())
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> Res<()> {
        self.stream.write_all(bytes).map_err(|e| CliError(io_message(&e)))?;
        self.stream.flush().map_err(|e| CliError(io_message(&e)))
    }

    fn fill(&mut self) -> Res<()> {
        let mut chunk = [0u8; 1 << 16];
        match self.stream.read(&mut chunk) {
            Ok(0) => self.at_end = true,
            Ok(n) => self.buffer.extend_from_slice(chunk.get(..n).unwrap_or_default()),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(CliError(io_message(&e))),
        }
        Ok(())
    }

    pub fn read_line(&mut self) -> Res<String> {
        loop {
            if let Some(index) = self.buffer.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.buffer.drain(..=index).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(String::from_utf8_lossy(&line).into_owned());
            }
            if self.at_end {
                if self.buffer.is_empty() {
                    return Err(CliError::new("connection closed by server"));
                }
                let line = std::mem::take(&mut self.buffer);
                return Ok(String::from_utf8_lossy(&line).into_owned());
            }
            if self.buffer.len() > MAX_LINE {
                return Err(CliError::new("server sent an overlong line"));
            }
            self.fill()?;
        }
    }

    pub fn read_count(&mut self, count: usize) -> Res<Vec<u8>> {
        if count == 0 {
            return Ok(vec![]);
        }
        if count > MAX_LITERAL {
            return Err(CliError::new("server sent an oversized literal"));
        }
        while self.buffer.len() < count {
            if self.at_end {
                return Err(CliError::new("connection closed mid-literal"));
            }
            self.fill()?;
        }
        Ok(self.buffer.drain(..count).collect())
    }

    pub fn read_to_end(&mut self, cap: usize) -> Res<Vec<u8>> {
        while !self.at_end {
            if self.buffer.len() > cap {
                return Err(CliError::new("response too large"));
            }
            match self.fill() {
                Ok(()) => {}
                Err(e) if !self.buffer.is_empty() => {
                    let _ = e;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(std::mem::take(&mut self.buffer))
    }
}
