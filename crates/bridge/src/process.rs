//! One running helper: JSON lines on its stdin and stdout, requests matched to replies.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::Network;
use crate::protocol::{BridgeError, Event, Hello, Numbered, VERSION};

/// The longest line either side may send.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// How much of a longer line is kept, to find out which event or reply it was.
const LINE_HEAD: usize = 4096;
/// Events read ahead of the store. When it is full the helper waits.
const READ_AHEAD: usize = 512;
/// How long a helper gets to save its state after its stdin closes.
const GOODBYE: Duration = Duration::from_secs(5);
const HELLO: Duration = Duration::from_secs(30);

type Reply = Result<Value, BridgeError>;

/// Sends requests to a running helper. Cheap to clone; every request fails once the
/// helper is gone.
#[derive(Clone)]
pub(crate) struct Client(Arc<Shared>);

struct Shared {
    next: AtomicU64,
    /// `None` once no more requests may be sent.
    lines: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    /// `None` once the helper stopped talking.
    waiting: Mutex<Option<HashMap<u64, oneshot::Sender<Reply>>>>,
}

/// Forgets a request whose caller stopped waiting.
struct Waiting<'a>(&'a Shared, u64);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Some(w) = self.0.waiting.lock().as_mut() {
            w.remove(&self.1);
        }
    }
}

impl Client {
    fn write(&self, id: u64, method: &str, params: &Value) -> Result<(), BridgeError> {
        let mut line = serde_json::to_vec(&json!({ "id": id, "method": method, "params": params }))
            .map_err(|e| BridgeError::new("bad_request", e.to_string()))?;
        if line.len() >= MAX_LINE {
            return Err(BridgeError::new("bad_request", "That message is too long to send."));
        }
        line.push(b'\n');
        let sent = self.0.lines.lock().as_ref().is_some_and(|tx| tx.send(line).is_ok());
        if sent { Ok(()) } else { Err(BridgeError::stopped()) }
    }

    /// Sends a request without waiting for its reply.
    pub fn notify(&self, method: &str, params: &Value) {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        if self.write(id, method, params).is_err() {
            tracing::debug!("helper is gone, {method} was not sent");
        }
    }

    pub async fn request<T: DeserializeOwned>(&self, method: &str, params: Value, limit: Option<Duration>) -> Result<T, BridgeError> {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        match self.0.waiting.lock().as_mut() {
            Some(w) => w.insert(id, tx),
            None => return Err(BridgeError::stopped()),
        };
        let _waiting = Waiting(&self.0, id);
        self.write(id, method, &params)?;
        let reply = match limit {
            Some(limit) => tokio::time::timeout(limit, rx)
                .await
                .map_err(|_| BridgeError::new("timeout", "The chat network took too long to answer."))?,
            None => rx.await,
        };
        let value = reply.map_err(|_| BridgeError::stopped())??;
        serde_json::from_value(value).map_err(|_| BridgeError::new("internal", format!("The chat network helper gave an answer to \"{method}\" that Birdsong can't read.")))
    }

    pub async fn hello(&self) -> anyhow::Result<Hello> {
        let hello: Hello = self.request("hello", json!({ "version": VERSION }), Some(HELLO)).await?;
        if hello.version != VERSION {
            anyhow::bail!("The chat network helper is from another version of Birdsong. Install Birdsong again.");
        }
        Ok(hello)
    }

    fn answer(&self, id: u64, reply: Reply) {
        let waiter = self.0.waiting.lock().as_mut().and_then(|w| w.remove(&id));
        if let Some(tx) = waiter {
            let _ = tx.send(reply);
        }
    }

    fn close(&self) {
        self.0.lines.lock().take();
        self.0.waiting.lock().take();
    }
}

/// Owns the helper process. Dropping it kills the process; `stop` lets it finish first.
pub(crate) struct Process {
    client: Client,
    child: Child,
    reader: JoinHandle<()>,
    log: JoinHandle<()>,
}

impl Drop for Process {
    fn drop(&mut self) {
        // The child itself is killed by `kill_on_drop`.
        self.client.close();
        self.reader.abort();
        self.log.abort();
    }
}

impl Process {
    /// Starts a helper on `dir`, creating it if needed. Without `events`, what the helper
    /// reports on its own is dropped unacknowledged.
    pub fn spawn(binary: &Path, network: &'static Network, dir: &Path) -> anyhow::Result<(Self, mpsc::Receiver<Numbered>)> {
        if let Some(parent) = dir.parent() {
            birdsong_core::storage::ensure_private_dir(parent)?;
        }
        birdsong_core::storage::ensure_private_dir(dir)?;
        let mut child = Command::new(binary)
            .args(["run", "--network", network.id, "--data"])
            .arg(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| anyhow::anyhow!("Birdsong couldn't start its helper for {}: {e}", network.name))?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            anyhow::bail!("Birdsong couldn't talk to its helper for {}", network.name);
        };
        let (lines, mut outgoing) = mpsc::unbounded_channel::<Vec<u8>>();
        // Ends when the client closes or the helper goes away; stdin closes with it.
        tokio::spawn(async move {
            while let Some(line) = outgoing.recv().await {
                if stdin.write_all(&line).await.is_err() {
                    break;
                }
            }
        });
        let client = Client(Arc::new(Shared {
            next: AtomicU64::new(1),
            lines: Mutex::new(Some(lines)),
            waiting: Mutex::new(Some(HashMap::new())),
        }));
        let (tx, events) = mpsc::channel(READ_AHEAD);
        let reader = tokio::spawn({
            let client = client.clone();
            async move {
                read(BufReader::with_capacity(64 * 1024, stdout), &client, tx, network.id).await;
                client.close();
            }
        });
        let log = tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr);
            let mut line = Vec::new();
            while let Ok(Line::Whole | Line::TooLong) = read_line(&mut stderr, &mut line, LINE_HEAD).await {
                tracing::debug!(network = network.id, "helper: {}", String::from_utf8_lossy(&line));
            }
        });
        Ok((Self { client, child, reader, log }, events))
    }

    pub fn client(&self) -> Client {
        self.client.clone()
    }

    /// Closes the helper's stdin, which tells it to exit, and waits a little before
    /// killing it. Returns how it ended if it ended by itself.
    pub async fn stop(mut self) -> Option<ExitStatus> {
        self.client.0.lines.lock().take();
        let ended = tokio::time::timeout(GOODBYE, self.child.wait()).await.ok().and_then(Result::ok);
        if ended.is_none() {
            let _ = self.child.kill().await;
        }
        ended
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Line {
    Whole,
    /// The line was longer than the limit; only its first `LINE_HEAD` bytes are kept.
    TooLong,
    End,
}

/// Reads one line into `buf`, without its line break.
async fn read_line<R: AsyncBufRead + Unpin>(r: &mut R, buf: &mut Vec<u8>, max: usize) -> io::Result<Line> {
    // One huge line shouldn't keep its memory for good.
    if buf.capacity() > 1024 * 1024 {
        *buf = Vec::new();
    }
    buf.clear();
    let mut long = false;
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(match (long, buf.is_empty()) {
                (true, _) => Line::TooLong,
                (false, true) => Line::End,
                (false, false) => Line::Whole,
            });
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let part = chunk.get(..end.unwrap_or(chunk.len())).unwrap_or_default();
        if !long && buf.len() + part.len() > max {
            long = true;
            let room = LINE_HEAD.saturating_sub(buf.len());
            buf.extend(part.iter().take(room));
            buf.truncate(LINE_HEAD);
        } else if !long {
            buf.extend_from_slice(part);
        }
        let used = end.map_or(chunk.len(), |e| e + 1);
        r.consume(used);
        if end.is_some() {
            return Ok(if long { Line::TooLong } else { Line::Whole });
        }
    }
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    seq: Option<u64>,
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error: Option<BridgeError>,
}

enum Parsed {
    Reply(u64, Reply),
    Event(Numbered),
    Garbage,
}

fn parse(line: &[u8]) -> Parsed {
    // Serde would read an array as a struct's fields in order.
    if line.trim_ascii_start().first() != Some(&b'{') {
        return Parsed::Garbage;
    }
    let Ok(head) = serde_json::from_slice::<Envelope>(line) else { return Parsed::Garbage };
    if head.event.is_some() {
        // An event this version doesn't know, or can't read, still has to be acknowledged.
        let event = serde_json::from_slice(line).unwrap_or(Event::Unreadable);
        return Parsed::Event(Numbered { seq: head.seq, event });
    }
    let Some(id) = head.id else { return Parsed::Garbage };
    match serde_json::from_slice::<Answer>(line) {
        Ok(Answer { error: Some(e), .. }) => Parsed::Reply(id, Err(e)),
        Ok(a) => Parsed::Reply(id, Ok(a.result)),
        Err(_) => Parsed::Reply(id, Err(BridgeError::new("internal", "The chat network helper gave an answer Birdsong can't read."))),
    }
}

/// What can be told from the start of a line that was too long to keep. A quote inside a
/// JSON string is escaped, so `"seq":` there is never part of somebody's message.
fn parse_head(head: &[u8]) -> Parsed {
    let head = String::from_utf8_lossy(head);
    let number = |key: &str| -> Option<u64> {
        let rest = head.split_once(key)?.1.trim_start();
        rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    };
    if head.contains("\"event\":") {
        return Parsed::Event(Numbered { seq: number("\"seq\":"), event: Event::Unreadable });
    }
    match number("\"id\":") {
        Some(id) => Parsed::Reply(id, Err(BridgeError::new("internal", "The chat network helper's answer was too long."))),
        None => Parsed::Garbage,
    }
}

async fn read<R: AsyncBufRead + Unpin>(mut r: R, client: &Client, events: mpsc::Sender<Numbered>, network: &str) {
    let mut line = Vec::new();
    loop {
        let parsed = match read_line(&mut r, &mut line, MAX_LINE).await {
            Ok(Line::Whole) if line.is_empty() => continue,
            Ok(Line::Whole) => parse(&line),
            Ok(Line::TooLong) => {
                tracing::warn!(network, "the helper sent a line over {MAX_LINE} bytes; skipped");
                parse_head(&line)
            }
            Ok(Line::End) => return,
            Err(e) => {
                tracing::warn!(network, "could not read from the helper: {e}");
                return;
            }
        };
        match parsed {
            Parsed::Reply(id, reply) => client.answer(id, reply),
            // Nobody listening is fine: what isn't acknowledged comes again.
            Parsed::Event(e) => drop(events.send(e).await),
            Parsed::Garbage => tracing::warn!(network, bytes = line.len(), "the helper sent a line that isn't part of the protocol; skipped"),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[tokio::test]
    async fn long_lines_are_skipped_and_the_next_line_still_reads() {
        let long = format!("{{\"event\":\"message\",\"seq\":41,\"x\":\"{}\"}}", "a".repeat(20_000));
        let input = format!("short\n{long}\n\nlast");
        let mut r = BufReader::with_capacity(100, input.as_bytes());
        let mut buf = Vec::new();
        assert_eq!(read_line(&mut r, &mut buf, 10_000).await.unwrap(), Line::Whole);
        assert_eq!(buf, b"short");
        assert_eq!(read_line(&mut r, &mut buf, 10_000).await.unwrap(), Line::TooLong);
        assert_eq!(buf.len(), LINE_HEAD);
        let Parsed::Event(Numbered { seq: Some(41), event: Event::Unreadable }) = parse_head(&buf) else { panic!("event lost") };
        assert_eq!(read_line(&mut r, &mut buf, 10_000).await.unwrap(), Line::Whole);
        assert!(buf.is_empty());
        assert_eq!(read_line(&mut r, &mut buf, 10_000).await.unwrap(), Line::Whole);
        assert_eq!(buf, b"last");
        assert_eq!(read_line(&mut r, &mut buf, 10_000).await.unwrap(), Line::End);
    }

    #[test]
    fn lines_are_told_apart() {
        assert!(matches!(parse(b"not json"), Parsed::Garbage));
        assert!(matches!(parse(b"{}"), Parsed::Garbage));
        assert!(matches!(parse(b"[1]"), Parsed::Garbage));
        assert!(matches!(parse(br#"{"id":7,"result":{}}"#), Parsed::Reply(7, Ok(_))));
        assert!(matches!(parse(br#"{"id":7,"error":{"code":"network","message":"m"}}"#), Parsed::Reply(7, Err(e)) if e.code == "network"));
        assert!(matches!(parse(br#"{"event":"party","seq":3}"#), Parsed::Event(Numbered { seq: Some(3), event: Event::Unreadable })));
        assert!(matches!(parse(br#"{"event":"message","seq":4,"chat":5}"#), Parsed::Event(Numbered { seq: Some(4), event: Event::Unreadable })));
        assert!(matches!(parse_head(br#"{"id":9,"result":{"text":"\"event\": no"#), Parsed::Reply(9, Err(_))));
    }
}
