use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use birdsong_core::{AccountKind, Configuration, Conversation, Engine, OutboxItem, paths};
use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::model::{Mode, Model};
use crate::moonrise::{self, Sky};
use crate::sources::SourceInfo;
use crate::theme::Theme;
use crate::avatar::avatar;

actions!(assistant, [NewAsk, Summarize, SuggestReply]);

pub const SYSTEM_PROMPT: &str = concat!(
    "You are the assistant inside Birdsong, the user's unified inbox: iMessage/SMS, WhatsApp, Instagram, Messenger, ",
    "Discord, LinkedIn and more via Beeper, plus mail and calendar. The app is Birdsong; never call it Omnibox.\n",
    "Find things with search (words, a person, an address) or list_chats / list_mail (unread_only, query, account). ",
    "Their output carries the ids the next call needs; copy them exactly. Read with read_chat (id or name), ",
    "read_mail (account + uid, or message_id) and list_events. Read a thread before you summarize or answer it.\n",
    "You cannot send anything. draft_message, draft_email and draft_email_reply only queue a draft in Birdsong's ",
    "Drafts window, and the user approves every send; list_outbox shows the queue. ",
    "You cannot mark conversations read; read receipts are visible to other people.\n",
    "If a tool reports no match or several, use the ids or closest matches it lists before asking the user.\n",
    "Be brief. After drafting, say in one line what you queued and to whom. ",
    "Write drafts in the user's casual voice unless told otherwise."
);

/// The user's first name, taken from the mail account's display name when the assistant
/// starts. None until then, and when no account has a display name.
static OWNER: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

pub fn set_owner_name(name: Option<String>) {
    if let Ok(mut o) = OWNER.write() {
        *o = name;
    }
}

pub fn owner_name() -> Option<String> {
    OWNER.read().ok().and_then(|o| o.clone())
}

/// How prompts name the user: their first name when the app knows it, else `fallback`.
pub fn owner_or(fallback: &str) -> String {
    owner_name().unwrap_or_else(|| fallback.to_string())
}

/// SYSTEM_PROMPT plus the user's first name when the app knows it.
pub fn system_prompt_for(owner: Option<&str>) -> String {
    match owner {
        Some(name) => format!("{SYSTEM_PROMPT}\nThe user's first name is {name}."),
        None => SYSTEM_PROMPT.to_string(),
    }
}

fn system_prompt() -> String {
    system_prompt_for(owner_name().as_deref())
}

pub const SUGGESTIONS: [(&str, &str); 5] = [
    ("◷", "Who is waiting on me?"),
    ("❝", "Catch me up on iMessage"),
    ("✉", "Summarize mail from today"),
    ("⌕", "Find a file someone sent"),
    ("▦", "What's on my calendar this week?"),
];

fn new_id() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase()
}

mod iso {
    use chrono::{DateTime, SecondsFormat, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&d.to_rfc3339_opts(SecondsFormat::Secs, true))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        let s = String::deserialize(d)?;
        DateTime::parse_from_rfc3339(&s).map(|d| d.with_timezone(&Utc)).map_err(serde::de::Error::custom)
    }

    pub mod opt {
        use super::*;

        pub fn serialize<S: Serializer>(d: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
            match d {
                Some(d) => super::serialize(d, s),
                None => s.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
            let s = Option::<String>::deserialize(d)?;
            s.map(|s| DateTime::parse_from_rfc3339(&s).map(|d| d.with_timezone(&Utc)).map_err(serde::de::Error::custom))
                .transpose()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    #[serde(default = "new_id")]
    pub id: String,
    pub role: Role,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub failed: bool,
    #[serde(with = "iso", default = "Utc::now")]
    pub started_at: DateTime<Utc>,
    #[serde(with = "iso::opt", default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

impl Turn {
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        Self { id: new_id(), role, text: text.into(), tools: vec![], failed: false, started_at: Utc::now(), finished_at: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    #[serde(default = "new_id")]
    pub id: String,
    pub title: String,
    #[serde(with = "iso")]
    pub updated_at: DateTime<Utc>,
    #[serde(rename = "sessionID", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub turns: Vec<Turn>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum Scope {
    Chats,
    Mail,
    Drafts,
}

impl Scope {
    pub const ALL: [Scope; 3] = [Scope::Chats, Scope::Mail, Scope::Drafts];

    pub fn label(self) -> &'static str {
        match self {
            Scope::Chats => "Chats",
            Scope::Mail => "Mail",
            Scope::Drafts => "Draft replies",
        }
    }
}

pub fn scope_note(scopes: &BTreeSet<Scope>) -> String {
    let (chats, mail) = (scopes.contains(&Scope::Chats), scopes.contains(&Scope::Mail));
    let mut parts = vec![];
    if chats && !mail {
        parts.push("Only look at chats, not mail.");
    }
    if mail && !chats {
        parts.push("Only look at mail, not chats.");
    }
    if scopes.contains(&Scope::Drafts) {
        parts.push("Draft a reply for each thing that needs one.");
    }
    if parts.is_empty() { String::new() } else { format!("({})\n", parts.join(" ")) }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn executable(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The one place Birdsong looks for Claude Code; onboarding and every assistant run share it.
pub fn claude_path() -> Option<PathBuf> {
    #[cfg(feature = "snapshot")]
    if let Some(p) = std::env::var_os("BIRDSONG_CLAUDE") {
        return Some(PathBuf::from(p));
    }
    let h = home();
    let fixed = [h.join(".local/bin/claude"), "/opt/homebrew/bin/claude".into(), "/usr/local/bin/claude".into(), h.join(".claude/local/claude")];
    let on_path: Vec<PathBuf> =
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).map(|d| d.join("claude")).collect()).unwrap_or_default();
    fixed.into_iter().chain(on_path).find(|p| executable(p))
}

/// The command-line tool that serves MCP to Claude Code: the copy inside this bundle first,
/// then an installed one. A Swift-era `omnibox` binary is never used: it lacks `--read-only`
/// and `--origin`, and its instructions name its author.
pub fn cli_path() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let bundled = beside.into_iter().map(|d| d.join("birdsong-cli"));
    let installed = [home().join(".local/bin/birdsong")];
    bundled.chain(installed).find(|p| executable(p))
}

/// What a Claude run may do with Birdsong's MCP server, and the origin its drafts record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpAccess {
    /// May queue drafts. The origin is the `created_by` the Drafts sheet shows.
    Drafts(String),
    /// A background run (check-in, summary): read tools only. The origin names it in logs.
    ReadOnly(&'static str),
}

impl McpAccess {
    fn server_args(&self) -> Vec<String> {
        match self {
            Self::Drafts(origin) => vec!["mcp".into(), "--origin".into(), origin.clone()],
            Self::ReadOnly(origin) => vec!["mcp".into(), "--read-only".into(), "--origin".into(), (*origin).into()],
        }
    }

    fn disallowed(&self) -> String {
        // Read receipts are visible to other people and the agent can be prompt-injected: never allow it.
        let mut tools = vec![DISALLOWED.to_string()];
        if matches!(self, Self::ReadOnly(_)) {
            tools.extend(DRAFT_TOOLS.iter().map(|t| format!("mcp__birdsong__{t}")));
        }
        tools.join(",")
    }
}

/// The origin of drafts from the assistant session with this Birdsong session id.
pub fn session_origin(current_id: &str) -> String {
    format!("{ASSISTANT_ORIGIN}{current_id}")
}

pub const ASSISTANT_ORIGIN: &str = "assistant:";
pub const COMPANION_ORIGIN: &str = "companion";
const DRAFT_TOOLS: [&str; 3] = ["draft_message", "draft_email", "draft_email_reply"];

pub fn mcp_config(cli: &str, access: &McpAccess) -> String {
    let path = serde_json::to_string(cli).unwrap_or_else(|_| format!("\"{cli}\""));
    let args = serde_json::to_string(&access.server_args()).unwrap_or_else(|_| r#"["mcp","--read-only"]"#.into());
    format!(r#"{{"mcpServers":{{"birdsong":{{"command":{path},"args":{args}}}}}}}"#)
}

fn common_args(cli: &str, access: &McpAccess) -> Vec<String> {
    let system = system_prompt();
    [
        "--setting-sources",
        "project",
        "--strict-mcp-config",
        "--mcp-config",
        &mcp_config(cli, access),
        "--tools",
        "",
        "--allowedTools",
        "mcp__birdsong",
        "--append-system-prompt",
        &system,
        "--disallowedTools",
        &access.disallowed(),
    ]
    .map(String::from)
    .to_vec()
}

const DISALLOWED: &str = "mcp__birdsong__mark_read";
pub const NO_PERSIST: &str = "--no-session-persistence";

/// An interactive assistant session. `origin` is [`session_origin`] of the Birdsong session.
pub fn stream_args(prompt: &str, cli: &str, session_id: Option<&str>, origin: &str) -> Vec<String> {
    let mut args: Vec<String> = ["-p", prompt, "--output-format", "stream-json", "--verbose"].map(String::from).to_vec();
    args.extend(common_args(cli, &McpAccess::Drafts(origin.to_string())));
    if let Some(sid) = session_id {
        args.extend(["--resume".to_string(), sid.to_string()]);
    }
    args
}

/// A background summary: read-only, no session file.
pub fn oneshot_args(prompt: &str, cli: &str) -> Vec<String> {
    let mut args: Vec<String> = ["-p", prompt, "--output-format", "text"].map(String::from).to_vec();
    args.extend(common_args(cli, &McpAccess::ReadOnly("summary")));
    args.push(NO_PERSIST.to_string());
    args
}

fn workdir() -> PathBuf {
    let dir = paths::support_dir().join("assistant");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn command(claude: &Path, args: &[String]) -> Command {
    let mut c = Command::new(claude);
    let path = format!("{}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:{}", home().display(), std::env::var("PATH").unwrap_or_default());
    c.args(args).current_dir(workdir()).env_remove("ANTHROPIC_API_KEY").env("PATH", path).stdin(Stdio::null());
    c
}

/// Claude processes Birdsong started that may still run. [`kill_children`] stops them when the app quits.
static CHILDREN: std::sync::Mutex<Vec<Arc<Mutex<Child>>>> = std::sync::Mutex::new(Vec::new());

fn register(child: Child) -> Arc<Mutex<Child>> {
    let child = Arc::new(Mutex::new(child));
    if let Ok(mut list) = CHILDREN.lock() {
        list.push(child.clone());
    }
    child
}

fn unregister(child: &Arc<Mutex<Child>>) {
    if let Ok(mut list) = CHILDREN.lock() {
        list.retain(|c| !Arc::ptr_eq(c, child));
    }
}

/// Stops every Claude process Birdsong started. The app calls it when it quits; each
/// Birdsong MCP server then ends too, as its stdin closes.
pub fn kill_children() {
    let list = CHILDREN.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
    for c in list {
        let mut c = c.lock();
        if matches!(c.try_wait(), Ok(None)) {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// How long an interactive run may go without any output before it is stopped.
const IDLE_LIMIT: Duration = Duration::from_secs(600);

/// The folder where Claude Code keeps the transcripts of runs started in `cwd`:
/// `<config>/projects/<cwd with every character but ASCII letters and digits as ->`.
fn transcript_dir(config: &Path, cwd: &Path) -> PathBuf {
    let name: String = cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    config.join("projects").join(name)
}

/// The transcript file and folder Claude Code keeps for session `sid`. None for an id that
/// is not a plain session id, so a stored value can never point outside that folder.
fn transcript_paths(config: &Path, cwd: &Path, sid: &str) -> Option<[PathBuf; 2]> {
    let plain = !sid.is_empty() && sid.len() <= 64 && sid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let dir = transcript_dir(config, cwd);
    plain.then(|| [dir.join(format!("{sid}.jsonl")), dir.join(sid)])
}

fn claude_config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".claude"))
}

/// Removes what Claude Code saved for an assistant session the user deleted.
fn remove_transcript(sid: &str) {
    let Some([file, dir]) = transcript_paths(&claude_config_dir(), &workdir(), sid) else { return };
    let _ = std::fs::remove_file(file);
    if dir.is_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Why a Claude run failed. Claude prints the reason (a usage limit, an unpaid plan, a
/// missing sign-in) on stdout, as text or as the `result` of its JSON, and often leaves
/// stderr empty.
fn failure(stdout: &str, stderr: &str, code: i32) -> String {
    let out = stdout.trim();
    let result = serde_json::from_str::<serde_json::Value>(out).ok().and_then(|v| v.get("result").and_then(|r| r.as_str()).map(str::to_string));
    let plain = if out.starts_with(['{', '[']) { "" } else { out };
    [result.as_deref().unwrap_or(""), stderr, plain]
        .into_iter()
        .map(str::trim)
        .find(|m| !m.is_empty())
        .map_or_else(|| format!("Claude stopped (exit {code})."), |m| m.chars().take(400).collect())
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().or_else(|| status.signal()).unwrap_or(-1)
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    Text(String),
    Tool(String),
    ToolResult,
    Result { session_id: Option<String>, error: Option<String> },
}

pub fn parse_line(line: &str) -> Vec<StreamEvent> {
    let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else { return vec![] };
    let str_of = |v: &serde_json::Value, k: &str| v.get(k).and_then(|v| v.as_str()).map(str::to_string);
    match event.get("type").and_then(|t| t.as_str()) {
        Some("assistant") => event
            .pointer("/message/content")
            .and_then(|c| c.as_array())
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| match b.get("type").and_then(|t| t.as_str()) {
                        Some("text") => str_of(b, "text").map(StreamEvent::Text),
                        Some("tool_use") => str_of(b, "name").map(|n| StreamEvent::Tool(n.replace("mcp__birdsong__", "").replace("mcp__omnibox__", ""))),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        Some("user") => vec![StreamEvent::ToolResult],
        Some("result") => {
            let failed = event.get("is_error").and_then(|v| v.as_bool()) == Some(true);
            vec![StreamEvent::Result { session_id: str_of(&event, "session_id"), error: str_of(&event, "result").filter(|_| failed) }]
        }
        _ => vec![],
    }
}

pub fn apply(turn: &mut Turn, ev: &StreamEvent) {
    match ev {
        StreamEvent::Text(t) => {
            if !turn.text.is_empty() {
                turn.text.push_str("\n\n");
            }
            turn.text.push_str(t);
        }
        StreamEvent::Tool(name) => turn.tools.push(name.clone()),
        StreamEvent::Result { error: Some(e), .. } if turn.text.is_empty() => {
            turn.text = e.clone();
            turn.failed = true;
        }
        _ => {}
    }
}

pub fn finish(turn: &mut Turn, status: i32, stderr: &str) {
    turn.finished_at = Some(Utc::now());
    if turn.role == Role::Assistant && turn.text.is_empty() {
        let msg = stderr.trim();
        turn.text = if status == 0 {
            "(no reply)".into()
        } else if msg.is_empty() {
            format!("Claude stopped (exit {status}).")
        } else {
            msg.to_string()
        };
        turn.failed = status != 0;
    }
}

pub fn tool_label(t: &str) -> String {
    match t {
        "list_chats" => "Looked through chats".into(),
        "read_chat" => "Read a chat".into(),
        "list_mail" => "Looked through mail".into(),
        "read_mail" => "Read an email".into(),
        "list_accounts" => "Checked accounts".into(),
        "list_outbox" => "Checked drafts".into(),
        "list_events" => "Checked calendar".into(),
        "draft_message" | "draft_email" | "draft_email_reply" => "Drafted a reply".into(),
        "mark_read" => "Marked as read".into(),
        other => other.replace('_', " "),
    }
}

pub fn step_summary(turn: &Turn, running: bool) -> String {
    if running && turn.tools.is_empty() {
        return "Thinking".into();
    }
    let count = |n: &str| turn.tools.iter().filter(|t| *t == n).count();
    let has = |n: &str| turn.tools.iter().any(|t| t == n);
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let (chats, mails) = (count("read_chat"), count("read_mail"));
    let mut parts: Vec<String> = vec![];
    if has("list_chats") || chats > 0 {
        parts.push(if chats > 0 { format!("read {}", plural(chats, "chat", "chats")) } else { "checked chats".into() });
    }
    if has("list_mail") || mails > 0 {
        parts.push(if mails > 0 { format!("read {}", plural(mails, "email", "emails")) } else { "checked mail".into() });
    }
    if has("list_events") {
        parts.push("checked your calendar".into());
    }
    let drafts = turn.tools.iter().filter(|t| t.starts_with("draft")).count();
    if drafts > 0 {
        parts.push(format!("drafted {}", plural(drafts, "reply", "replies")));
    }
    if has("mark_read") {
        parts.push("marked as read".into());
    }
    let joined = if parts.is_empty() { "Looked around".to_string() } else { parts.join(", ") };
    let mut chars = joined.chars();
    let mut summary: String = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
    if let Some(end) = turn.finished_at {
        let secs = (end - turn.started_at).num_milliseconds() as f64 / 1000.;
        summary.push_str(&format!(" · {secs:.1}s"));
    } else if running {
        summary.push('…');
    }
    summary
}

pub fn summary_prompt(c: &Conversation) -> String {
    let kind = if c.kind == AccountKind::Email { "email thread" } else { "chat" };
    format!(
        "Summarize my {kind} \"{}\" (id {}) in two or three plain sentences: what is going on, and whether anything is waiting on me. No lists, no headings, no drafts.",
        c.title, c.external_id
    )
}

pub fn suggest_prompt(c: &Conversation) -> String {
    format!(
        "Read the chat with id {} ({}) and draft one short reply in my voice with draft_message. Don't explain, just queue the draft.",
        c.external_id, c.title
    )
}

pub fn about_prompt(title: &str, external_id: &str, question: &str) -> String {
    format!("About my conversation {title} (chat id {external_id}): {question}")
}

/// What the sidebar calls a session. Prompts the app writes itself hold a chat id, so
/// those show the chat's name instead of the prompt.
pub fn session_title(s: &Session) -> String {
    let prompt = s.turns.iter().find(|t| t.role == Role::User).map_or(s.title.as_str(), |t| t.text.as_str());
    let named = if let Some(rest) = prompt.strip_prefix("Read the chat with id ") {
        rest.split_once(" (")
            .and_then(|(_, r)| r.split_once(") and draft"))
            .map(|(title, _)| format!("Reply to {}", title.rsplit(" · ").next().unwrap_or(title)))
    } else if let Some(rest) = prompt.strip_prefix("About my conversation ") {
        rest.split_once(" (chat id ").and_then(|(title, r)| r.split_once("): ").map(|(_, question)| format!("{title}: {question}")))
    } else {
        None
    };
    named.unwrap_or_else(|| s.title.clone()).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn decode_history(data: &[u8]) -> Vec<Session> {
    serde_json::from_slice(data).unwrap_or_default()
}

struct Finished {
    stdout: String,
    stderr: String,
    status: ExitStatus,
}

fn output_within(mut cmd: Command, limit: std::time::Duration) -> Result<Finished, String> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let out = drain_pipes(&mut child);
    let child = register(child);
    let result = wait_within(&child, limit);
    unregister(&child);
    let (out, err) = out;
    result.map(|status| Finished { stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default(), status })
}

type Drain = std::thread::JoinHandle<String>;

fn drain_pipes(child: &mut Child) -> (Drain, Drain) {
    use std::io::Read;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    (out, err)
}

fn wait_within(child: &Arc<Mutex<Child>>, limit: std::time::Duration) -> Result<ExitStatus, String> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        let mut c = child.lock();
        match c.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = c.kill();
                let _ = c.wait();
                return Err(format!("Claude took longer than {} seconds and was stopped.", limit.as_secs()));
            }
            Ok(None) => {}
            Err(e) => return Err(e.to_string()),
        }
        drop(c);
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

const PLAIN_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);
const TOOLS_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);

pub fn run_plain(prompt: &str) -> Result<String, String> {
    let Some(claude) = claude_path() else { return Err("Claude Code isn't installed.".into()) };
    let args: Vec<String> = [
        "-p",
        prompt,
        "--output-format",
        "text",
        "--setting-sources",
        "project",
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
        "--tools",
        "",
        NO_PERSIST,
    ]
    .map(String::from)
    .to_vec();
    let out = output_within(command(&claude, &args), PLAIN_LIMIT)?;
    let text = out.stdout.trim().to_string();
    if !out.status.success() || text.is_empty() {
        return Err(failure(&out.stdout, &out.stderr, exit_code(out.status)));
    }
    Ok(text)
}

pub fn run_oneshot(prompt: &str) -> Result<String, String> {
    let (Some(claude), Some(cli)) = (claude_path(), cli_path()) else {
        return Err("Claude Code or the Birdsong command-line tool isn't installed.".into());
    };
    let out = output_within(command(&claude, &oneshot_args(prompt, &cli.to_string_lossy())), TOOLS_LIMIT)?;
    let text = out.stdout.trim().to_string();
    let code = exit_code(out.status);
    if code != 0 || text.is_empty() {
        return Err(failure(&out.stdout, &out.stderr, code));
    }
    Ok(text)
}

/// `persist: false` makes the run leave no Claude Code session file (and `resume` is then ignored).
/// Such a run is an automatic check-in, so it also gets read-only tools; a kept turn is one the
/// user started in the Birdsong chat, and its drafts record the companion origin.
pub fn turn_args(prompt: &str, cli: &str, resume: Option<&str>, system: &str, persist: bool) -> Vec<String> {
    let mut args: Vec<String> = ["-p", prompt, "--output-format", "json"].map(String::from).to_vec();
    let access = if persist { McpAccess::Drafts(COMPANION_ORIGIN.into()) } else { McpAccess::ReadOnly("check-in") };
    let mut common = common_args(cli, &access);
    if let Some(i) = common.iter().position(|a| a == "--append-system-prompt")
        && let Some(v) = common.get_mut(i + 1)
    {
        *v = format!("{}\n\n{system}", system_prompt());
    }
    args.extend(common);
    if !persist {
        args.push(NO_PERSIST.to_string());
    } else if let Some(sid) = resume {
        args.extend(["--resume".to_string(), sid.to_string()]);
    }
    args
}

pub fn parse_turn(stdout: &str) -> Option<(String, Option<String>)> {
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).ok()?;
    if v.get("is_error").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }
    let text = v.get("result")?.as_str()?.trim().to_string();
    let sid = v.get("session_id").and_then(serde_json::Value::as_str).map(str::to_string);
    (!text.is_empty()).then_some((text, sid))
}

pub fn run_turn(prompt: &str, resume: Option<&str>, system: &str, persist: bool) -> Result<(String, Option<String>), String> {
    let (Some(claude), Some(cli)) = (claude_path(), cli_path()) else {
        return Err("Claude Code or the Birdsong command-line tool isn't installed.".into());
    };
    let out = output_within(command(&claude, &turn_args(prompt, &cli.to_string_lossy(), resume, system, persist)), TOOLS_LIMIT)?;
    parse_turn(&out.stdout).ok_or_else(|| failure(&out.stdout, &out.stderr, exit_code(out.status)))
}

enum RunMsg {
    Line(String),
    Exit { status: i32, stderr: String },
}

fn spawn_stream(claude: &Path, args: &[String]) -> std::io::Result<(Arc<Mutex<Child>>, UnboundedReceiver<RunMsg>)> {
    let mut child = command(claude, args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child = register(child);
    let (tx, rx) = unbounded_channel();
    let waiter = child.clone();
    std::thread::spawn(move || pump_process(stdout, stderr, waiter, tx));
    Ok((child, rx))
}

fn pump_process(
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
    child: Arc<Mutex<Child>>,
    tx: UnboundedSender<RunMsg>,
) {
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(e) = stderr {
            let _ = e.take(1 << 20).read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let last_output = Arc::new(Mutex::new(Instant::now()));
    let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = {
        let (child, last_output, timed_out) = (child.clone(), last_output.clone(), timed_out.clone());
        std::thread::spawn(move || watch_idle(&child, &last_output, &timed_out, IDLE_LIMIT))
    };
    if let Some(out) = stdout {
        let mut reader = BufReader::new(out);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            *last_output.lock() = Instant::now();
            let _ = tx.send(RunMsg::Line(String::from_utf8_lossy(&line).trim_end().to_string()));
            line.clear();
        }
    }
    let status = loop {
        match child.lock().try_wait() {
            Ok(Some(s)) => break exit_code(s),
            Ok(None) => {}
            Err(_) => break -1,
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    unregister(&child);
    let _ = watchdog.join();
    let mut stderr = err_reader.join().unwrap_or_default();
    if timed_out.load(std::sync::atomic::Ordering::Relaxed) {
        stderr = format!("Claude sent nothing for {} minutes and was stopped.", IDLE_LIMIT.as_secs() / 60);
    }
    let _ = tx.send(RunMsg::Exit { status, stderr });
}

/// Kills `child` once it has gone `limit` without output. Returns when the child has exited.
fn watch_idle(child: &Mutex<Child>, last_output: &Mutex<Instant>, timed_out: &std::sync::atomic::AtomicBool, limit: Duration) {
    loop {
        {
            let mut c = child.lock();
            if !matches!(c.try_wait(), Ok(None)) {
                return;
            }
            if last_output.lock().elapsed() >= limit {
                timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = c.kill();
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(250).min(limit));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum InlineSummary {
    Loading,
    Done(String),
    Failed(String),
}

pub struct Assistant {
    pub turns: Vec<Turn>,
    pub running: bool,
    pub history: Vec<Session>,
    pub current_id: String,
    pub scopes: BTreeSet<Scope>,
    pub summaries: HashMap<String, InlineSummary>,
    pub suggesting_for: Option<String>,
    pub owner_name: Option<String>,
    session_id: Option<String>,
    child: Option<Arc<Mutex<Child>>>,
    generation: u64,
    engine: Arc<Engine>,
    model: WeakEntity<Model>,
    history_path: Option<PathBuf>,
}

const SKY_FRAME: Duration = Duration::from_millis(66);
/// How long the sky moves after you arrive on the home screen, bring the window back
/// to the front, or start or stop typing; it also moves throughout an assistant run.
/// Otherwise it holds its last frame: each sky frame redraws the whole window, 15
/// times a second for as long as the home screen was in front.
const SKY_MOVES_FOR: Duration = Duration::from_secs(5);
const SKY_START: f64 = 14.;

fn snapshotting() -> bool {
    std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some()
}

impl Assistant {
    pub fn new(engine: Arc<Engine>, model: WeakEntity<Model>) -> Self {
        let history_path = (!snapshotting()).then(|| paths::support_dir().join("assistant/history.json"));
        let history = history_path.as_ref().and_then(|p| std::fs::read(p).ok()).map(|d| decode_history(&d)).unwrap_or_default();
        let owner_name = Configuration::load(&paths::config())
            .ok()
            // The given name, as in "Good morning, Ana". Only a plausible name: never an
            // address's local part, a chat id, an emoji or an empty string.
            .and_then(|c| c.accounts.iter().find_map(birdsong_core::AccountConfig::first_name));
        set_owner_name(owner_name.clone());
        Self {
            turns: vec![],
            running: false,
            history,
            current_id: new_id(),
            scopes: [Scope::Chats, Scope::Mail].into_iter().collect(),
            summaries: HashMap::new(),
            suggesting_for: None,
            owner_name,
            session_id: None,
            child: None,
            generation: 0,
            engine,
            model,
            history_path,
        }
    }

    fn write_history(&self) {
        let Some(path) = &self.history_path else { return };
        let Ok(data) = serde_json::to_vec(&self.history) else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, data).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    fn save_current(&mut self) {
        let Some(first) = self.turns.iter().find(|t| t.role == Role::User) else { return };
        let session = Session {
            id: self.current_id.clone(),
            title: first.text.chars().take(80).collect(),
            updated_at: Utc::now(),
            session_id: self.session_id.clone(),
            turns: self.turns.clone(),
        };
        self.history.retain(|s| s.id != self.current_id);
        self.history.insert(0, session);
        self.history.truncate(100);
        self.write_history();
    }

    pub fn open(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let Some(s) = self.history.iter().find(|s| s.id == id).cloned() else { return };
        self.turns = s.turns;
        self.session_id = s.session_id;
        self.current_id = s.id;
        cx.notify();
    }

    pub fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        let sid = self.history.iter().find(|s| s.id == id).and_then(|s| s.session_id.clone());
        let sid = sid.or_else(|| (id == self.current_id).then(|| self.session_id.clone()).flatten());
        if let Some(sid) = sid.filter(|_| self.history_path.is_some()) {
            remove_transcript(&sid);
        }
        self.history.retain(|s| s.id != id);
        if id == self.current_id {
            self.reset(cx);
        }
        self.write_history();
        cx.notify();
    }

    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.stop();
        self.generation += 1;
        self.child = None;
        self.turns.clear();
        self.session_id = None;
        self.current_id = new_id();
        self.running = false;
        cx.notify();
    }

    pub fn stop(&mut self) {
        if let Some(c) = &self.child {
            let _ = c.lock().kill();
        }
    }

    pub fn toggle_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if !self.scopes.remove(&scope) {
            self.scopes.insert(scope);
        }
        cx.notify();
    }

    #[cfg(all(test, feature = "snapshot"))]
    pub fn seed_history(&mut self) {
        let prompts = [
            "wtf is jacobs address again, the one he sent last week".to_string(),
            "Read the chat with id !wfNabc:example.org (Instagram · Hannah) and draft one short reply in my voice with draft_message.".into(),
            about_prompt("Weekend plan", "!Zabc:example.org", "who is in?"),
        ];
        self.history = (0..24)
            .map(|i| {
                let prompt = prompts.get(i % 3).cloned().unwrap_or_default();
                Session {
                    id: format!("seed-{i}"),
                    title: prompt.chars().take(80).collect(),
                    updated_at: Utc::now() - chrono::Duration::days(i as i64 * 2),
                    session_id: None,
                    turns: vec![Turn::new(Role::User, &prompt)],
                }
            })
            .collect();
    }

    #[cfg(feature = "snapshot")]
    pub fn seed_preview(&mut self, cx: &mut Context<Self>) {
        let mut reply = Turn::new(
            Role::Assistant,
            "Three things want a reply, the rest can wait.\n\n1. **Dana Whitfield** asked for the Monday sync notes.\n2. **Omar** wants to know if Thursday still works.\n3. The design review thread has an open question for you.\n\nI drafted a reply to Omar.",
        );
        reply.tools = ["list_chats", "list_mail", "read_chat", "draft_message"].map(String::from).to_vec();
        reply.finished_at = Some(reply.started_at + chrono::Duration::milliseconds(8400));
        self.turns = vec![Turn::new(Role::User, "What's unread that actually needs a reply?"), reply];
        cx.notify();
    }

    fn fail(&mut self, message: &str) {
        if let Some(last) = self.turns.last_mut() {
            last.text = message.into();
            last.failed = true;
        }
    }

    pub fn send(&mut self, prompt: &str, cx: &mut Context<Self>) {
        let text = prompt.trim();
        if text.is_empty() || self.running {
            return;
        }
        self.turns.push(Turn::new(Role::User, text));
        self.turns.push(Turn::new(Role::Assistant, ""));
        self.save_current();
        cx.notify();
        let scoped = format!("{}{text}", scope_note(&self.scopes));
        let Some(claude) = claude_path() else {
            return self.fail("Claude Code isn't installed. Install it, sign in with `claude`, then try again.");
        };
        let Some(cli) = cli_path() else {
            return self.fail("The Birdsong command-line tool isn't installed. Build with BIRDSONG_INSTALL=1 or reinstall the app.");
        };
        let args = stream_args(&scoped, &cli.to_string_lossy(), self.session_id.as_deref(), &session_origin(&self.current_id));
        let (child, mut rx) = match spawn_stream(&claude, &args) {
            Ok(v) => v,
            Err(e) => return self.fail(&format!("Couldn't start Claude: {e}")),
        };
        self.generation += 1;
        let generation = self.generation;
        self.running = true;
        self.child = Some(child);
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.recv().await {
                if this.update(cx, |a, cx| a.handle(generation, msg, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle(&mut self, generation: u64, msg: RunMsg, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        match msg {
            RunMsg::Line(line) => {
                for ev in parse_line(&line) {
                    match &ev {
                        StreamEvent::Tool(name) if name.contains("draft") => self.turn_finished(cx),
                        StreamEvent::ToolResult => self.apply_read_requests(),
                        StreamEvent::Result { session_id: Some(sid), .. } => self.session_id = Some(sid.clone()),
                        _ => {}
                    }
                    if let Some(last) = self.turns.last_mut() {
                        apply(last, &ev);
                    }
                }
            }
            RunMsg::Exit { status, stderr } => {
                self.running = false;
                self.child = None;
                if let Some(last) = self.turns.last_mut() {
                    finish(last, status, &stderr);
                }
                self.save_current();
                self.turn_finished(cx);
            }
        }
        cx.notify();
    }

    fn turn_finished(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = self.model.upgrade() {
            m.update(cx, |m, cx| m.load_outbox(cx));
        }
        self.apply_read_requests();
    }

    fn apply_read_requests(&self) {
        for id in birdsong_local::read_requests::drain(&paths::support_dir()) {
            self.engine.mark_read(&id, true);
        }
    }

    pub fn summarize(&mut self, c: &Conversation, cx: &mut Context<Self>) {
        if self.summaries.get(&c.id) == Some(&InlineSummary::Loading) {
            return;
        }
        self.summaries.insert(c.id.clone(), InlineSummary::Loading);
        cx.notify();
        let prompt = summary_prompt(c);
        let id = c.id.clone();
        let task = cx.background_executor().spawn(async move { run_oneshot(&prompt) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |a, cx| {
                a.summaries.insert(id, match result {
                    Ok(t) => InlineSummary::Done(t),
                    Err(e) => InlineSummary::Failed(e),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn is_suggesting(&self, conversation_id: &str) -> bool {
        self.running && self.suggesting_for.as_deref() == Some(conversation_id)
    }
}

fn selected(model: &Entity<Model>, cx: &App) -> Option<Conversation> {
    let m = model.read(cx);
    (m.mode == Mode::Inbox).then(|| m.selected_conversation().cloned()).flatten()
}

fn set_mode(model: &Entity<Model>, mode: Mode, cx: &mut App) {
    model.update(cx, |m, cx| {
        m.mode = mode;
        cx.notify();
    });
}

pub fn new_ask(model: &Entity<Model>, cx: &mut App) {
    let a = model.read(cx).assistant.clone();
    a.update(cx, |a, cx| a.reset(cx));
    set_mode(model, Mode::Assistant, cx);
}

pub fn open_session(model: &Entity<Model>, id: &str, cx: &mut App) {
    let a = model.read(cx).assistant.clone();
    a.update(cx, |a, cx| a.open(id, cx));
    set_mode(model, Mode::Assistant, cx);
}

pub fn ask(model: &Entity<Model>, prompt: &str, cx: &mut App) {
    set_mode(model, Mode::Assistant, cx);
    let a = model.read(cx).assistant.clone();
    a.update(cx, |a, cx| {
        a.reset(cx);
        a.send(prompt, cx);
    });
}

pub fn ask_from_composer(model: &Entity<Model>, body: &str, cx: &mut App) -> bool {
    let Some(question) = body.strip_prefix('/') else { return false };
    let target = {
        let m = model.read(cx);
        m.selected_conversation().map(|c| (m.source_info(c).title, c.external_id.clone()))
    };
    let Some((title, external_id)) = target else { return false };
    ask(model, &about_prompt(&title, &external_id, question.trim()), cx);
    true
}

pub fn summarize(model: &Entity<Model>, cx: &mut App) {
    let Some(c) = selected(model, cx) else { return };
    let a = model.read(cx).assistant.clone();
    a.update(cx, |a, cx| a.summarize(&c, cx));
}

pub fn toggle_summary(model: &Entity<Model>, cx: &mut App) {
    let Some(c) = selected(model, cx).filter(|c| !crate::companion::is_companion(&c.account_id)) else { return };
    let a = model.read(cx).assistant.clone();
    a.update(cx, |a, cx| {
        if a.summaries.remove(&c.id).is_some() {
            cx.notify();
        } else {
            a.summarize(&c, cx);
        }
    });
}

pub fn suggest_reply(model: &Entity<Model>, cx: &mut App) {
    let Some(c) = selected(model, cx).filter(|c| c.kind != AccountKind::Email && !crate::companion::is_companion(&c.account_id)) else { return };
    let a = model.read(cx).assistant.clone();
    a.update(cx, |a, cx| {
        if a.running {
            return;
        }
        a.suggesting_for = Some(c.id.clone());
        a.reset(cx);
        a.send(&suggest_prompt(&c), cx);
    });
}

#[cfg(feature = "snapshot")]
pub fn seed_preview(model: &Entity<Model>, cx: &mut App) {
    let a = model.read(cx).assistant.clone();
    a.update(cx, |a, cx| a.seed_preview(cx));
    set_mode(model, Mode::Assistant, cx);
}

#[cfg(feature = "snapshot")]
pub fn seed_summary(model: &Entity<Model>, cx: &mut App) {
    let Some(id) = model.read(cx).selected.clone() else { return };
    let a = model.read(cx).assistant.clone();
    a.update(cx, |a, cx| {
        a.summaries.insert(
            id,
            InlineSummary::Done(
                "Priya is checking whether Saturday's trail run still works and asked if you can bring the spare headlamp. She is waiting on a yes or no from you."
                    .into(),
            ),
        );
        cx.notify();
    });
}

fn copy(text: &str, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
}

/// `label` is what VoiceOver reads, since the glyph alone says nothing.
fn icon_button(t: &Theme, id: SharedString, glyph: &'static str, label: &'static str, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    let el = div()
        .id(id)
        .size(px(30.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .text_size(px(13.))
        .text_color(t.text3)
        .hover(|s| s.bg(t.hover))
        .cursor_pointer()
        .child(glyph);
    crate::components::with_a11y(el, t, label).on_click(on_click)
}

/// Rows the approval UI shows for a draft, built from the stored envelope (never the agent-written title).
pub(crate) fn draft_details(item: &OutboxItem) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    match &item.envelope {
        Some(e) => {
            rows.push(("To", e.to.join(", ")));
            if !e.cc.is_empty() {
                rows.push(("Cc", e.cc.join(", ")));
            }
            rows.push(("Subject", e.subject.clone()));
        }
        None => rows.push(("To", item.conversation_title.clone())),
    }
    rows.push(("Via", format!("{} · account {}", item.network.as_deref().unwrap_or("Message"), item.account_id)));
    rows
}

pub(crate) fn draft_warning(item: &OutboxItem) -> Option<&'static str> {
    item.network
        .as_deref()
        .is_some_and(|n| n.to_lowercase().contains("discord"))
        .then_some("Discord may ban accounts that send automated messages.")
}

/// The pending drafts that the assistant session with `origin` queued, in order.
pub(crate) fn session_drafts<'a>(pending: impl Iterator<Item = &'a OutboxItem>, origin: &str) -> Vec<OutboxItem> {
    pending.filter(|p| p.created_by == origin).cloned().collect()
}

/// The start of a draft body on one line, for the "Send all" confirmation.
pub(crate) fn body_preview(body: &str) -> String {
    const MAX: usize = 240;
    let flat = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= MAX { flat } else { format!("{}…", flat.chars().take(MAX).collect::<String>()) }
}

/// One-line recipient summary for the "Send all" confirmation.
fn recipient_summary(item: &OutboxItem) -> String {
    match &item.envelope {
        Some(e) if e.cc.is_empty() => format!("To {}", e.to.join(", ")),
        Some(e) => format!("To {} · Cc {}", e.to.join(", "), e.cc.join(", ")),
        None => format!("{} · {}", item.network.as_deref().unwrap_or("Message"), item.conversation_title),
    }
}

pub(crate) fn draft_details_view(t: &Theme, item: &OutboxItem) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .text_size(px(12.5))
        .children(draft_details(item).into_iter().map(|(label, value)| {
            div()
                .flex()
                .gap(px(8.))
                .child(div().w(px(52.)).flex_none().text_color(t.text3).child(label))
                .child(div().flex_1().min_w_0().text_color(t.text).child(value))
        }))
        .children(draft_warning(item).map(|w| div().mt(px(4.)).text_color(t.text2).font_weight(FontWeight::SEMIBOLD).child(format!("Warning: {w}"))))
}

/// Approve drafts one at a time and stop at the first failure. Returns how many sent and the failing id and error.
pub(crate) async fn approve_in_order<F, Fut, E>(ids: &[String], mut approve: F) -> (usize, Option<(String, E)>)
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), E>>,
{
    let mut sent = 0;
    for id in ids {
        match approve(id.clone()).await {
            Ok(()) => sent += 1,
            Err(e) => return (sent, Some((id.clone(), e))),
        }
    }
    (sent, None)
}

fn pill(t: &Theme, id: SharedString, label: impl Into<SharedString>, filled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .border_1()
        .border_color(t.border)
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if filled { t.text } else { t.text2 })
        .hover(|s| s.bg(t.hover))
        .when(filled, |d| d.bg(t.selected))
        .cursor_pointer()
        .child(label.into())
}

/// A link Claude wrote may open only when it is http, https or mailto: never file:,
/// a custom app scheme or javascript:.
pub(crate) fn safe_link(url: &str) -> Option<&str> {
    let url = url.trim();
    let (scheme, rest) = url.split_once(':')?;
    let ok = ["http", "https", "mailto"].iter().any(|s| scheme.eq_ignore_ascii_case(s)) && !rest.is_empty();
    ok.then_some(url)
}

/// `on_link_click` handler for text Claude wrote: opens safe links and ignores the rest.
pub(crate) fn open_safe_link(url: &SharedString, _: &ClickEvent, _: &mut Window, cx: &mut App) {
    match safe_link(url) {
        Some(u) => cx.open_url(u),
        None => tracing::info!("ignored a link with an unsafe scheme"),
    }
}

pub fn summary_card(model: &Entity<Model>, t: &Theme, cx: &App) -> AnyElement {
    let m = model.read(cx);
    let Some((conv, msgs)) = m.thread.as_ref() else { return div().into_any_element() };
    let Some(state) = m.assistant.read(cx).summaries.get(&conv.id).cloned() else { return div().into_any_element() };
    let count = m.thread_total.max(msgs.len());
    let (close_m, retry_m) = (model.clone(), model.clone());
    let done = match &state {
        InlineSummary::Done(text) => Some(text.clone()),
        _ => None,
    };
    let body = match state {
        InlineSummary::Loading => div().text_size(px(13.)).text_color(t.text3).child("Reading the conversation…").into_any_element(),
        InlineSummary::Done(text) => TextView::markdown(SharedString::from(format!("summary-{}", conv.id)), text).on_link_click(open_safe_link)
            .text_size(px(13.))
            .text_color(t.text)
            .selectable(true)
            .into_any_element(),
        InlineSummary::Failed(message) => div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().text_size(px(12.5)).text_color(t.destructive).line_clamp(2).child(message))
            .child(
                div()
                    .id("summary-retry")
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .cursor_pointer()
                    .child("Try again")
                    .on_click(move |_, _, cx| summarize(&retry_m, cx)),
            )
            .into_any_element(),
    };
    div()
        .w_full()
        .max_w(px(720. + 48.))
        .mx_auto()
        .px(px(24.))
        .pt(px(12.))
        .child(
            div()
                .px(px(14.))
                .py(px(12.))
                .rounded(px(10.))
                .border_1()
                .border_color(t.border)
                .bg(t.raised)
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(svg().path("icons/feather.svg").size(px(13.)).text_color(t.text3))
                        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text2).child("Summary"))
                        .child(div().text_size(px(11.5)).text_color(t.text4).child(format!("· {count} {}", if count == 1 { "message" } else { "messages" })))
                        .child(div().flex_1())
                        .children(done.map(|text| icon_button(t, "summary-copy".into(), "⧉", "Copy summary", move |_, _, cx| copy(&text, cx))))
                        .child(icon_button(t, "summary-close".into(), "✕", "Close summary", move |_, _, cx| {
                            let a = close_m.read(cx).assistant.clone();
                            let id = close_m.read(cx).selected.clone();
                            a.update(cx, |a, cx| {
                                if let Some(id) = id {
                                    a.summaries.remove(&id);
                                }
                                cx.notify();
                            });
                        })),
                )
                .child(body),
        )
        .into_any_element()
}

/// A draft the assistant wrote for this conversation, shown where your next bubble would
/// go: a dashed grey bubble, labelled as not sent, with Discard, Edit and Approve & send.
/// While the assistant writes one, the label says so.
pub fn suggestion_bar(model: &Entity<Model>, composer: &Entity<TextareaState>, t: &Theme, cx: &App) -> AnyElement {
    let m = model.read(cx);
    let Some(c) = m.selected_conversation() else { return div().into_any_element() };
    let drafting = m.assistant.read(cx).is_suggesting(&c.id);
    let ghost = m.pending_outbox().filter(|o| o.conversation_external_id == c.external_id).last().cloned();
    let empty = composer.read(cx).value().trim().is_empty();
    let ghost = ghost.filter(|_| empty);
    if ghost.is_none() && !(drafting && empty) {
        return div().into_any_element();
    }
    let label = |text: &'static str| {
        div()
            .pr(px(12.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.text3)
            .child(svg().path("icons/feather.svg").size(px(12.)).text_color(t.text3))
            .child(text)
    };
    let col = div().w_full().mb(px(12.)).flex().flex_col().items_end().gap(px(6.));
    let Some(item) = ghost else {
        return col.child(label("Birdsong is drafting a reply…")).into_any_element();
    };
    let (edit_m, discard_m, send_m, composer) = (model.clone(), model.clone(), model.clone(), composer.clone());
    let (edit_item, discard_id, send_id) = (item.clone(), item.id.clone(), item.id.clone());
    let button = |id: &'static str, text: &'static str, bordered: bool| {
        let el = div()
            .id(id)
            .h(px(28.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if bordered { t.text2 } else { t.text3 })
            .when(bordered, |d| d.border_1().border_color(t.border))
            .hover(|s| s.bg(t.hover).text_color(t.text))
            .cursor_pointer()
            .child(text);
        crate::components::with_a11y(el, t, text)
    };
    col.child(label("Draft by Birdsong · not sent"))
        .child(
            div()
                .max_w(relative(0.72))
                .px(px(12.))
                .py(px(7.))
                .rounded(px(16.))
                .border_1()
                .border_dashed()
                .border_color(t.text4)
                .bg(t.muted)
                .text_size(px(13.5))
                .line_height(px(19.5))
                .text_color(t.text)
                .child(item.body.clone()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(button("ghost-discard", "Discard", false).on_click(move |_, _, cx| {
                    let id = discard_id.clone();
                    discard_m.update(cx, |m, cx| m.reject(&id, cx));
                }))
                .child(button("ghost-edit", "Edit", true).on_click(move |_, window, cx| {
                    let body = edit_item.body.clone();
                    composer.update(cx, |s, cx| {
                        s.set_value(body, window, cx);
                        s.focus(window, cx);
                    });
                    let id = edit_item.id.clone();
                    edit_m.update(cx, |m, cx| m.reject(&id, cx));
                }))
                .child(
                    div()
                        .id("ghost-send")
                        .h(px(28.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(px(6.))
                        .bg(t.primary)
                        .hover(|s| s.opacity(0.9))
                        .text_color(t.primary_fg)
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .child("Approve & send")
                        .on_click(move |_, _, cx| {
                            let id = send_id.clone();
                            send_m.update(cx, |m, cx| m.approve(id, cx));
                        }),
                ),
        )
        .into_any_element()
}

pub fn short_time(d: DateTime<Utc>) -> String {
    let local = d.with_timezone(&Local);
    let now = Local::now();
    if local.date_naive() == now.date_naive() {
        let (pm, h) = local.hour12();
        return format!("{h}:{:02} {}", local.minute(), if pm { "PM" } else { "AM" });
    }
    if (now - local).num_days() < 7 {
        return local.format("%a").to_string();
    }
    format!("{} {}", local.format("%b"), local.day())
}

pub fn group_label(d: DateTime<Utc>, now: DateTime<Local>) -> &'static str {
    let day = d.with_timezone(&Local).date_naive();
    let today = now.date_naive();
    if day == today {
        "Today"
    } else if today.pred_opt() == Some(day) {
        "Yesterday"
    } else {
        "Earlier"
    }
}

fn agent_backdrop(t: &Theme, cx: &App) -> impl IntoElement {
    moonrise::ambient(*t, crate::appearance::Appearance::get(cx).backdrop)
}

pub fn sidebar_history(model: &Entity<Model>, t: &Theme, cx: &App) -> AnyElement {
    let m = model.read(cx);
    let a = m.assistant.read(cx);
    let active = (m.mode == Mode::Assistant && !a.turns.is_empty()).then(|| a.current_id.clone());
    let now = Local::now();
    let mut groups: Vec<(&'static str, Vec<&Session>)> = vec![("Today", vec![]), ("Yesterday", vec![]), ("Earlier", vec![])];
    for s in a.history.iter().take(30) {
        let label = group_label(s.updated_at, now);
        if let Some(g) = groups.iter_mut().find(|g| g.0 == label) {
            g.1.push(s);
        }
    }
    let mut col = div().id("assistant-history").flex().flex_col().flex_1().min_h_0().overflow_y_scroll();
    for (label, sessions) in groups.into_iter().filter(|g| !g.1.is_empty()) {
        col = col.child(
            div().h(px(26.)).mt(px(14.)).flex_none().px(px(8.)).flex().items_center().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text4).child(label),
        );
        for s in sessions {
            let on = active.as_deref() == Some(s.id.as_str());
            let group = SharedString::from(format!("hist-{}", s.id));
            let (open_m, del_m, open_id, del_id) = (model.clone(), model.clone(), s.id.clone(), s.id.clone());
            col = col.child(
                div()
                    .id(group.clone())
                    .group(group.clone())
                    .relative()
                    .h(px(28.))
                    .flex_none()
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .when(on, |d| d.bg(t.nav_active))
                    .when(!on, |d| d.hover(|s| s.bg(t.nav_hover)))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| open_session(&open_m, &open_id, cx))
                    .child(div().flex_1().min_w_0().truncate().text_color(if on { t.text } else { t.text2 }).child(session_title(s)))
                    // Delete takes the time's place while the row is hovered.
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(t.text4)
                            .group_hover(group.clone(), |s| s.invisible())
                            .child(short_time(s.updated_at)),
                    )
                    .child(
                        crate::components::with_a11y(div().id(SharedString::from(format!("del-{}", s.id))), t, "Delete conversation")
                            .absolute()
                            .right(px(8.))
                            .text_size(px(10.))
                            .text_color(t.text2)
                            .opacity(0.)
                            .group_hover(group, |s| s.opacity(1.))
                            .child("✕")
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                let a = del_m.read(cx).assistant.clone();
                                a.update(cx, |a, cx| a.delete(&del_id, cx));
                            }),
                    ),
            );
        }
    }
    col.into_any_element()
}

pub struct AssistantView {
    model: Entity<Model>,
    home_input: Entity<TextareaState>,
    followup: Entity<TextareaState>,
    scroll: ScrollHandle,
    sky: Rc<RefCell<Sky>>,
    /// The sky's clock, which only runs while it moves, so it resumes where it held.
    sky_time: f64,
    /// When the sky last advanced, while it is moving.
    sky_last: Option<Instant>,
    /// The sky moves until then (and while the assistant runs).
    sky_until: Option<Instant>,
    sky_energy: f64,
    ticking: bool,
    home_rendered: Option<Instant>,
    expanded: HashSet<String>,
    copied: HashSet<String>,
    confirm_send_all: bool,
    last_len: usize,
    mode: Mode,
    _subs: Vec<Subscription>,
}

impl AssistantView {
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let home_input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 8).placeholder("Ask anything about your chats, mail or calendar…"));
        let followup = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder("Ask a follow-up"));
        let assistant = model.read(cx).assistant.clone();
        let mut subs = vec![];
        for input in [home_input.clone(), followup.clone()] {
            subs.push(cx.subscribe_in(&input, window, |this, s, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { secondary: false, shift: false } => this.submit(s.clone(), window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }));
        }
        subs.push(cx.observe(&assistant, |this, a, cx| {
            let a = a.read(cx);
            let len = a.turns.len() + a.turns.last().map_or(0, |t| t.text.len() + t.tools.len());
            if len != this.last_len {
                this.last_len = len;
                this.scroll.scroll_to_bottom();
            }
            cx.notify();
        }));
        subs.push(cx.observe_in(&model, window, |this, m, window, cx| {
            let mode = m.read(cx).mode;
            if mode != this.mode {
                this.mode = mode;
                if mode == Mode::Assistant {
                    this.wake_sky();
                    this.focus_input(window, cx);
                }
            }
        }));
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.wake_sky();
            }
            if this.home_rendered.is_some() {
                cx.notify();
            }
        }));
        let mode = model.read(cx).mode;
        Self {
            model,
            home_input,
            followup,
            scroll: ScrollHandle::new(),
            sky: Rc::new(RefCell::new(Sky::new())),
            sky_time: SKY_START,
            sky_last: None,
            sky_until: None,
            sky_energy: 0.,
            ticking: false,
            home_rendered: None,
            expanded: HashSet::new(),
            copied: HashSet::new(),
            confirm_send_all: false,
            last_len: 0,
            mode,
            _subs: subs,
        }
    }

    fn assistant(&self, cx: &App) -> Entity<Assistant> {
        self.model.read(cx).assistant.clone()
    }

    fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        let empty = self.assistant(cx).read(cx).turns.is_empty();
        let input = if empty { &self.home_input } else { &self.followup };
        input.update(cx, |s, cx| s.focus(window, cx));
    }

    fn submit(&mut self, input: Entity<TextareaState>, window: &mut Window, cx: &mut Context<Self>) {
        let text = input.read(cx).value().trim().to_string();
        let a = self.assistant(cx);
        if text.is_empty() || a.read(cx).running {
            return;
        }
        input.update(cx, |s, cx| s.set_value("", window, cx));
        a.update(cx, |a, cx| a.send(&text, cx));
        self.followup.update(cx, |s, cx| s.focus(window, cx));
    }

    fn send_suggestion(&mut self, text: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.assistant(cx).update(cx, |a, cx| a.send(text, cx));
        self.followup.update(cx, |s, cx| s.focus(window, cx));
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        let a = self.assistant(cx);
        let last = a.read(cx).turns.iter().rev().find(|t| t.role == Role::User).map(|t| t.text.clone());
        if let Some(text) = last.filter(|_| !a.read(cx).running) {
            a.update(cx, |a, cx| a.send(&text, cx));
        }
    }

    fn greeting(&self, cx: &App) -> String {
        let hour = Local::now().hour();
        let part = if hour < 12 { "morning" } else if hour < 18 { "afternoon" } else { "evening" };
        match &self.assistant(cx).read(cx).owner_name {
            Some(n) => format!("Good {part}, {n}"),
            None => format!("Good {part}"),
        }
    }

    fn subtitle(&self, cx: &App) -> String {
        let m = self.model.read(cx);
        let mut parts = vec![];
        let pending = m.pending_outbox().count();
        if pending > 0 {
            parts.push(format!("{pending} {} waiting", if pending == 1 { "draft" } else { "drafts" }));
        }
        let unread: Vec<_> = m.items.iter().filter(|i| i.conversation.unread_count > 0).collect();
        if unread.is_empty() {
            parts.push("All caught up".into());
        } else {
            let apps = unread.iter().map(|i| SourceInfo::network(i)).collect::<HashSet<_>>().len();
            parts.push(format!("{} unread across {apps} {}", m.unread_total, if apps == 1 { "app" } else { "apps" }));
        }
        parts.join(" · ")
    }

    fn send_button(&self, t: &Theme, id: &'static str, size: f32, input: Entity<TextareaState>, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.assistant(cx).read(cx).running;
        let has_text = !input.read(cx).value().trim().is_empty();
        let active = has_text && !running;
        let label = if running { "Stop" } else { "Send" };
        let el = div()
            .id(id)
            .size(px(size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .text_size(px(if running { 12. } else { 15. }))
            .font_weight(FontWeight::BOLD)
            .bg(if active { t.primary } else if running { t.selected } else { t.text.opacity(0.08) })
            .text_color(if active { t.primary_fg } else if running { t.text } else { t.text3 })
            .cursor_pointer()
            .child(if running { "■" } else { "↑" });
        crate::components::with_a11y(el, t, label)
            .on_click(cx.listener(move |this, _, window, cx| {
                if running {
                    this.assistant(cx).update(cx, |a, _| a.stop());
                } else {
                    this.submit(input.clone(), window, cx);
                }
            }))
    }

    fn scope_toggles(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let scopes = self.assistant(cx).read(cx).scopes.clone();
        Scope::ALL
            .into_iter()
            .map(|scope| {
                let on = scopes.contains(&scope);
                div()
                    .id(scope.label())
                    .h(px(26.))
                    .pl(px(6.))
                    .pr(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded_full()
                    .border_1()
                    .border_color(t.text.opacity(if on { 0.14 } else { 0.1 }))
                    .when(on, |d| d.bg(t.text.opacity(0.08)))
                    .text_size(px(12.5))
                    .text_color(if on { t.text } else { t.text2 })
                    .hover(|s| s.text_color(t.text))
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(14.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(8.))
                            .font_weight(FontWeight::BOLD)
                            .when(on, |d| d.bg(t.primary).text_color(t.primary_fg).child("✓"))
                            .when(!on, |d| d.border_1().border_color(t.text.opacity(0.28))),
                    )
                    .child(scope.label())
                    .on_click(cx.listener(move |this, _, _, cx| this.assistant(cx).update(cx, |a, cx| a.toggle_scope(scope, cx))))
                    .into_any_element()
            })
            .collect()
    }

    fn wake_sky(&mut self) {
        self.sky_until = Some(Instant::now() + SKY_MOVES_FOR);
    }

    fn sky_moving(&self, cx: &App) -> bool {
        self.sky_until.is_some_and(|until| Instant::now() < until) || self.assistant(cx).read(cx).running
    }

    fn animate_sky(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ticking {
            return;
        }
        self.ticking = true;
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(SKY_FRAME).await;
                let go = this.update_in(cx, |v, window, cx| {
                    let go = v.home_rendered.is_some_and(|t| t.elapsed() < SKY_FRAME * 3)
                        && window.is_window_active()
                        && !moonrise::reduce_motion()
                        && v.sky_moving(cx);
                    if go {
                        cx.notify();
                    } else {
                        v.ticking = false;
                    }
                    go
                });
                if !matches!(go, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn render_home(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let now = Instant::now();
        if self.home_rendered.is_none() {
            self.wake_sky();
        }
        self.home_rendered = Some(now);
        let running = self.assistant(cx).read(cx).running;
        let has_text = !self.home_input.read(cx).value().trim().is_empty();
        let calm = moonrise::reduce_motion();
        let still = calm || snapshotting();
        let energy = if calm { 0. } else if running { 1. } else if has_text { 0.5 } else { 0. };
        if energy != self.sky_energy {
            self.sky_energy = energy;
            self.wake_sky();
        }
        if !still && window.is_window_active() && self.sky_moving(cx) {
            // Advance by real time, but by no more than two frames, so a held sky
            // picks up where it stopped instead of jumping.
            if let Some(last) = self.sky_last {
                self.sky_time += now.duration_since(last).as_secs_f64().min(SKY_FRAME.as_secs_f64() * 2.);
            }
            self.sky_last = Some(now);
            self.animate_sky(window, cx);
        } else {
            self.sky_last = None;
        }
        let time = self.sky_time;
        let shape = px(18.);
        let ask_box = div()
            .w_full()
            .max_w(px(720.))
            .rounded(shape)
            .bg(t.page.opacity(if t.dark { 0.72 } else { 0.62 }))
            .border_1()
            .border_color(if t.dark { gpui_kit::white().opacity(0.10) } else { gpui_kit::white().opacity(0.5) })
            .when(running || has_text, |d| d.border_color(t.accent.opacity(0.45)))
            .shadow_2xl()
            .flex()
            .flex_col()
            .child(div().px(px(18.)).pt(px(16.)).pb(px(6.)).text_size(px(16.)).child(Textarea::new(&self.home_input).appearance(false).aria_label("Ask Birdsong")))
            .child(
                div()
                    .pl(px(12.))
                    .pr(px(10.))
                    .pb(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .children(self.scope_toggles(t, cx))
                    .child(div().flex_1())
                    .child(self.send_button(t, "home-send", 34., self.home_input.clone(), cx)),
            );
        let chips = div().w_full().max_w(px(720.)).pt(px(16.)).flex().flex_wrap().justify_center().gap(px(8.)).children(
            SUGGESTIONS.into_iter().enumerate().map(|(i, (glyph, text))| {
                div()
                    .id(("chip", i))
                    .h(px(30.))
                    .pl(px(11.))
                    .pr(px(13.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded_full()
                    .bg(t.page.opacity(0.6))
                    .border_1()
                    .border_color(t.text.opacity(0.09))
                    .text_size(px(13.))
                    .text_color(t.text2)
                    .hover(|s| s.text_color(t.text).border_color(t.text.opacity(0.16)))
                    .cursor_pointer()
                    .child(div().text_size(px(12.)).opacity(0.8).child(glyph))
                    .child(text)
                    .on_click(cx.listener(move |this, _, window, cx| this.send_suggestion(text, window, cx)))
            }),
        );
        div()
            .size_full()
            .relative()
            .bg(t.page)
            .child(moonrise::background(self.sky.clone(), time, energy, *t, crate::appearance::Appearance::get(cx).backdrop))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .px(px(48.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().flex_1())
                    .child(
                        div()
                            .pb(px(24.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.))
                            .child(div().mb(px(6.)).child(crate::quill::mark(30., t.text)))
                            .child(div().text_size(px(30.)).font_weight(FontWeight::SEMIBOLD).child(self.greeting(cx)))
                            .child(div().text_size(px(13.5)).text_color(t.text2.opacity(0.85)).child(self.subtitle(cx))),
                    )
                    .child(ask_box)
                    .child(chips)
                    .child(div().flex_1())
                    .child(div().flex_1()),
            )
            .into_any_element()
    }

    fn render_turn(&self, t: &Theme, turn: &Turn, running: bool, cx: &mut Context<Self>) -> AnyElement {
        if turn.role == Role::User {
            return div()
                .w_full()
                .flex()
                .justify_end()
                .pl(px(120.))
                .child(crate::components::chat::bubble(t, true, true).child(turn.text.clone()))
                .into_any_element();
        }
        let expanded = self.expanded.contains(&turn.id);
        let copied = self.copied.contains(&turn.id);
        let (tid, cid) = (turn.id.clone(), turn.id.clone());
        let text = turn.text.clone();
        let steps = (!turn.tools.is_empty() || running).then(|| {
            div()
                .id(SharedString::from(format!("steps-{}", turn.id)))
                .flex()
                .items_center()
                .gap(px(7.))
                .text_size(px(13.5))
                .text_color(t.text3)
                .cursor_pointer()
                .child(if running && turn.text.is_empty() { "◌" } else { "⌕" })
                .child(step_summary(turn, running))
                .when(!turn.tools.is_empty(), |d| d.child(div().text_size(px(10.)).child(if expanded { "˄" } else { "˅" })))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.expanded.remove(&tid) {
                        this.expanded.insert(tid.clone());
                    }
                    cx.notify();
                }))
        });
        let color = if turn.failed { t.destructive } else if running { t.text3 } else { t.text };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .children(steps)
            .when(expanded, |d| {
                d.child(
                    div()
                        .pl(px(20.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .children(turn.tools.iter().map(|x| div().text_size(px(13.)).text_color(t.text3).child(format!("· {}", tool_label(x))))),
                )
            })
            .when(!turn.text.is_empty(), |d| {
                // The reply sits in an incoming bubble, as a message from a person does.
                d.child(
                    div().w_full().pr(px(48.)).flex().child(
                        crate::components::chat::bubble(t, false, true).px(px(14.)).py(px(10.)).min_w_0().child(
                            TextView::markdown(SharedString::from(format!("turn-{}", turn.id)), turn.text.clone()).on_link_click(open_safe_link)
                                .text_size(px(crate::components::chat::TEXT))
                                .text_color(color)
                                .selectable(true),
                        ),
                    ),
                )
            })
            .when(!running && !turn.text.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .child(icon_button(t, SharedString::from(format!("copy-{}", turn.id)), if copied { "✓" } else { "⧉" }, if copied { "Copied" } else { "Copy reply" }, cx.listener(move |this, _, _, cx| {
                            copy(&text, cx);
                            this.copied.insert(cid.clone());
                            cx.notify();
                        })))
                        .child(icon_button(t, SharedString::from(format!("retry-{}", turn.id)), "↻", "Try again", cx.listener(|this, _, _, cx| this.retry(cx)))),
                )
            })
            .into_any_element()
    }

    /// Approve the confirmed drafts one at a time, stopping at the first failure.
    fn send_all(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let model = self.model.clone();
        // Mark them as sending, so the drafts sheet does not offer Send for them.
        let ids: Vec<String> = model.update(cx, |m, cx| {
            let fresh: Vec<String> = ids.into_iter().filter(|id| m.sending.insert(id.clone())).collect();
            cx.notify();
            fresh
        });
        let sent_ids = ids.clone();
        let engine = model.read(cx).engine.clone();
        let rt = engine.runtime().clone();
        let task = cx.background_executor().spawn(async move {
            rt.spawn(async move {
                approve_in_order(&ids, |id| {
                    let engine = engine.clone();
                    async move { engine.approve(&id, "user").await.map(|_| ()).map_err(|e| e.to_string()) }
                })
                .await
            })
            .await
        });
        cx.spawn(async move |_, cx| {
            let result = task.await;
            model.update(cx, |m, cx| {
                for id in &sent_ids {
                    m.sending.remove(id);
                }
                match result {
                    Ok((sent, None)) => cx.emit(crate::model::ModelEvent::Toast(format!("Sent {sent}"))),
                    Ok((sent, Some((_, e)))) => m.error = Some(format!("Sent {sent}, then stopped: {e}")),
                    Err(e) => m.error = Some(e.to_string()),
                }
                m.load_outbox(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_draft(&self, t: &Theme, item: &OutboxItem) -> AnyElement {
        let email = item.envelope.is_some();
        let network = item.network.clone().unwrap_or_default();
        // Without a network the title has no prefix to strip; a bare " · " would show as a stray dot.
        let source_title = if network.is_empty() { item.conversation_title.clone() } else { format!("{network} · {}", item.conversation_title) };
        let info = SourceInfo::of(
            &source_title,
            if email { AccountKind::Email } else { AccountKind::Matrix },
            if email { &item.account_id } else { &network },
            "#8A8A8A",
        );
        // For email the stored title is written by the agent; the header comes from the stored envelope instead.
        let title = match &item.envelope {
            Some(e) => e.to.join(", "),
            None if info.title.is_empty() => item.conversation_title.clone(),
            None => info.title.clone(),
        };
        let subtitle = if email { format!("{} · account {}", info.name, item.account_id) } else { info.name.clone() };
        let (open_m, rej_m, ok_m) = (self.model.clone(), self.model.clone(), self.model.clone());
        let (external, rej_id, ok_id) = (item.conversation_external_id.clone(), item.id.clone(), item.id.clone());
        div()
            .w_full()
            .rounded(px(18.))
            .bg(t.raised)
            .border_1()
            .border_color(t.border)
            .overflow_hidden()
            .child(
                div()
                    .px(px(16.))
                    .py(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(avatar(t, &title, &item.conversation_external_id, 30., None))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().truncate().text_size(px(11.5)).text_color(t.text3).child(subtitle)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("open-{}", item.id)))
                            .text_size(px(13.))
                            .text_color(t.text2)
                            .cursor_pointer()
                            .child("Open chat")
                            .on_click(move |_, _, cx| {
                                let id = open_m.read(cx).items.iter().find(|i| i.conversation.external_id == external).map(|i| i.conversation.id.clone());
                                if let Some(id) = id {
                                    open_m.update(cx, |m, cx| {
                                        m.mode = Mode::Inbox;
                                        m.select(&id, cx);
                                        cx.notify();
                                    });
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .pl(px(58.))
                    .pr(px(14.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(t.divider)
                    .flex()
                    .items_end()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(draft_details_view(t, item))
                            .child(
                                div().flex().child(
                                    div()
                                        .px(px(12.))
                                        .py(px(7.))
                                        .rounded(px(16.))
                                        .border_1()
                                        .border_dashed()
                                        .border_color(t.text4)
                                        .bg(t.muted)
                                        .text_size(px(13.5))
                                        .line_height(px(19.5))
                                        .child(item.body.clone()),
                                ),
                            ),
                    )
                    .child(pill(t, SharedString::from(format!("discard-{}", item.id)), "Discard", false).on_click(move |_, _, cx| {
                        let id = rej_id.clone();
                        rej_m.update(cx, |m, cx| m.reject(&id, cx));
                    }))
                    .child(
                        div()
                            .id(SharedString::from(format!("send-{}", item.id)))
                            .h(px(28.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .bg(t.primary)
                            .text_color(t.primary_fg)
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .child("Approve & send")
                            .on_click(move |_, _, cx| {
                                let id = ok_id.clone();
                                ok_m.update(cx, |m, cx| m.approve(id, cx));
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_conversation(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        self.home_rendered = None;
        let a = self.assistant(cx);
        let (turns, running) = {
            let a = a.read(cx);
            (a.turns.clone(), a.running)
        };
        let last_id = turns.last().map(|t| t.id.clone());
        // Only this session's drafts: Send all must never pick up auto-drafts, check-ins or another client's drafts.
        let origin = session_origin(&a.read(cx).current_id);
        let pending: Vec<OutboxItem> = session_drafts(self.model.read(cx).pending_outbox(), &origin);
        let rendered: Vec<AnyElement> =
            turns.iter().map(|turn| self.render_turn(t, turn, running && last_id.as_deref() == Some(turn.id.as_str()), cx)).collect();
        let drafts: Vec<AnyElement> = pending.iter().map(|p| self.render_draft(t, p)).collect();
        if pending.len() < 2 {
            self.confirm_send_all = false;
        }
        let send_all = (pending.len() > 1).then(|| {
            let n = pending.len();
            pill(t, "send-all".into(), format!("Send all {n}"), true).on_click(cx.listener(|this, _, _, cx| {
                this.confirm_send_all = true;
                cx.notify();
            }))
        });
        let confirm = self.confirm_send_all.then(|| {
            let ids: Vec<String> = pending.iter().map(|p| p.id.clone()).collect();
            let n = ids.len();
            div()
                .w_full()
                .p(px(14.))
                .rounded(px(14.))
                .bg(t.raised)
                .border_1()
                .border_color(t.border)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(format!("Send {n} drafts from this conversation? They go out one at a time and stop at the first failure.")))
                .children(pending.iter().map(|p| {
                    div()
                        .flex()
                        .flex_col()
                        .text_size(px(12.5))
                        .child(div().text_color(t.text2).child(recipient_summary(p)))
                        .child(div().text_color(t.text).child(body_preview(&p.body)))
                }))
                .children(pending.iter().find_map(draft_warning).map(|w| div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).child(format!("Warning: {w}"))))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(pill(t, "send-all-cancel".into(), "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_send_all = false;
                            cx.notify();
                        })))
                        .child(pill(t, "send-all-confirm".into(), format!("Send {n}"), true).on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm_send_all = false;
                            this.send_all(ids.clone(), cx);
                            cx.notify();
                        }))),
                )
        });
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(t.page)
            .child(agent_backdrop(t, cx))
            .child(
                div().id("assistant-scroll").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll).child(
                    div().w_full().flex().justify_center().child(
                        div()
                            .w_full()
                            .max_w(px(780.))
                            .px(px(24.))
                            .pt(px(30.))
                            .pb(px(20.))
                            .flex()
                            .flex_col()
                            .gap(px(18.))
                            .children(rendered)
                            .when(!drafts.is_empty(), |d| d.child(div().flex().flex_col().gap(px(10.)).children(drafts)))
                            .children(confirm),
                    ),
                ),
            )
            .child(
                div().w_full().flex().justify_center().px(px(24.)).pt(px(8.)).pb(px(22.)).child(
                    crate::components::chat::composer(t)
                        .w_full()
                        .max_w(px(720.))
                        .pl(px(14.))
                        .pr(px(8.))
                        .py(px(8.))
                        .rounded(px(12.))
                        .bg(t.raised)
                        .border_1()
                        .border_color(t.border)
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().min_w_0().text_size(px(13.5)).child(Textarea::new(&self.followup).appearance(false).aria_label("Ask a follow-up")))
                        .children(send_all)
                        .child(self.send_button(t, "followup-send", 28., self.followup.clone(), cx)),
                ),
            )
            .into_any_element()
    }
}

impl Render for AssistantView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        if self.assistant(cx).read(cx).turns.is_empty() { self.render_home(&t, window, cx) } else { self.render_conversation(&t, cx) }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn conv(kind: AccountKind) -> Conversation {
        Conversation {
            id: "c1".into(),
            account_id: "a1".into(),
            kind,
            external_id: "!room:example.org".into(),
            title: "WhatsApp · Priya Raman".into(),
            participants: vec![],
            last_activity: 0,
            unread_count: 0,
            archived: false,
            muted: false,
        }
    }

    #[test]
    fn stream_args_match_swift() {
        let args = stream_args("hi", "/u/.local/bin/birdsong", None, "assistant:S1");
        assert_eq!(&args[..5], ["-p", "hi", "--output-format", "stream-json", "--verbose"]);
        assert_eq!(
            &args[5..15],
            [
                "--setting-sources",
                "project",
                "--strict-mcp-config",
                "--mcp-config",
                r#"{"mcpServers":{"birdsong":{"command":"/u/.local/bin/birdsong","args":["mcp","--origin","assistant:S1"]}}}"#,
                "--tools",
                "",
                "--allowedTools",
                "mcp__birdsong",
                "--append-system-prompt",
            ]
        );
        assert_eq!(args[15], SYSTEM_PROMPT);
        assert_eq!(&args[16..], ["--disallowedTools", "mcp__birdsong__mark_read"]);
        assert_eq!(args.len(), 18);
        let resumed = stream_args("hi", "/x", Some("sess-1"), "assistant:S1");
        assert_eq!(&resumed[18..], ["--resume", "sess-1"]);
        let one = oneshot_args("sum", "/x");
        assert_eq!(&one[..4], ["-p", "sum", "--output-format", "text"]);
        assert_eq!(one.len(), 18);
        assert!(!one.contains(&"--verbose".to_string()));
    }

    fn disallowed(args: &[String]) -> Vec<String> {
        args.windows(2).filter(|w| w[0] == "--disallowedTools").flat_map(|w| w[1].split(',').map(str::to_string).collect::<Vec<_>>()).collect()
    }

    fn disallows_mark_read(args: &[String]) -> bool {
        disallowed(args).iter().any(|t| t == "mcp__birdsong__mark_read")
    }

    fn mcp_server_args(args: &[String]) -> Vec<String> {
        let config = args.windows(2).find(|w| w[0] == "--mcp-config").map(|w| w[1].clone()).unwrap();
        let v: serde_json::Value = serde_json::from_str(&config).unwrap();
        v["mcpServers"]["birdsong"]["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn background_runs_cannot_draft() {
        for args in [oneshot_args("sum", "/x"), turn_args("check", "/x", None, "sys", false)] {
            assert!(mcp_server_args(&args).contains(&"--read-only".to_string()), "{args:?}");
            let denied = disallowed(&args);
            for t in ["draft_message", "draft_email", "draft_email_reply"] {
                assert!(denied.contains(&format!("mcp__birdsong__{t}")), "{t} must be denied: {denied:?}");
            }
        }
        let session = stream_args("hi", "/x", None, &session_origin("S1"));
        assert_eq!(mcp_server_args(&session), ["mcp", "--origin", "assistant:S1"]);
        assert_eq!(disallowed(&session), ["mcp__birdsong__mark_read"]);
        let companion = turn_args("hi", "/x", None, "sys", true);
        assert_eq!(mcp_server_args(&companion), ["mcp", "--origin", "companion"]);
    }

    #[test]
    fn mark_read_is_disallowed_in_every_arg_builder() {
        assert!(disallows_mark_read(&stream_args("hi", "/x", None, "assistant:S")));
        assert!(disallows_mark_read(&stream_args("hi", "/x", Some("s"), "assistant:S")));
        assert!(disallows_mark_read(&oneshot_args("hi", "/x")));
        assert!(disallows_mark_read(&turn_args("hi", "/x", None, "sys", true)));
        assert!(disallows_mark_read(&turn_args("hi", "/x", None, "sys", false)));
    }

    #[test]
    fn one_off_runs_leave_no_session_file() {
        assert!(oneshot_args("hi", "/x").iter().any(|a| a == NO_PERSIST));
        let ephemeral = turn_args("hi", "/x", Some("old"), "sys", false);
        assert!(ephemeral.iter().any(|a| a == NO_PERSIST));
        assert!(!ephemeral.iter().any(|a| a == "--resume"), "an ephemeral run must not resume");
        let kept = turn_args("hi", "/x", Some("old"), "sys", true);
        assert!(!kept.iter().any(|a| a == NO_PERSIST));
        assert!(kept.windows(2).any(|w| w == ["--resume", "old"]));
    }

    #[test]
    fn only_web_and_mail_links_open() {
        assert_eq!(safe_link("https://example.com/a"), Some("https://example.com/a"));
        assert_eq!(safe_link(" HTTP://example.com "), Some("HTTP://example.com"));
        assert_eq!(safe_link("mailto:a@example.com"), Some("mailto:a@example.com"));
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "x-apple-systempreferences:foo", "tel:123", "ssh://h", "example.com", "https:", ""] {
            assert_eq!(safe_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn transcripts_are_found_where_claude_code_keeps_them() {
        let cwd = Path::new("/Users/a/Library/Application Support/Birdsong/assistant");
        let [file, dir] = transcript_paths(Path::new("/h/.claude"), cwd, "0b1c-22").unwrap();
        assert_eq!(file, Path::new("/h/.claude/projects/-Users-a-Library-Application-Support-Birdsong-assistant/0b1c-22.jsonl"));
        assert_eq!(dir, Path::new("/h/.claude/projects/-Users-a-Library-Application-Support-Birdsong-assistant/0b1c-22"));
        for bad in ["", "../x", "a/b", "a.b", &"a".repeat(65)] {
            assert!(transcript_paths(Path::new("/h"), cwd, bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn an_idle_child_is_stopped_and_a_busy_one_is_left_alone() {
        let child = Mutex::new(Command::new("/bin/sleep").arg("30").spawn().unwrap());
        let last = Mutex::new(Instant::now());
        let timed_out = std::sync::atomic::AtomicBool::new(false);
        watch_idle(&child, &last, &timed_out, Duration::from_millis(100));
        assert!(timed_out.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(child.lock().wait().unwrap().signal(), Some(9), "the idle child must be killed");

        let quick = Mutex::new(Command::new("/usr/bin/true").spawn().unwrap());
        let timed_out = std::sync::atomic::AtomicBool::new(false);
        watch_idle(&quick, &Mutex::new(Instant::now()), &timed_out, Duration::from_secs(60));
        assert!(!timed_out.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn kill_children_stops_registered_processes() {
        let child = register(Command::new("/bin/sleep").arg("30").spawn().unwrap());
        kill_children();
        assert_eq!(child.lock().wait().unwrap().signal(), Some(9));
        assert!(CHILDREN.lock().unwrap().iter().all(|c| !Arc::ptr_eq(c, &child)));
    }

    #[test]
    fn send_all_takes_only_this_sessions_drafts() {
        let mut mine = email_item(&["a@example.com"], &[]);
        mine.created_by = session_origin("S1");
        let mut other_session = mine.clone();
        other_session.id = "o2".into();
        other_session.created_by = session_origin("S2");
        let mut auto = mine.clone();
        auto.id = "o3".into();
        auto.created_by = "auto-draft".into();
        let mut external = mine.clone();
        external.id = "o4".into();
        external.created_by = "mcp-client".into();
        let all = [mine, other_session, auto, external];
        let picked: Vec<String> = session_drafts(all.iter(), &session_origin("S1")).into_iter().map(|d| d.id).collect();
        assert_eq!(picked, ["o1"]);
    }

    #[test]
    fn body_previews_are_one_line_and_short() {
        assert_eq!(body_preview("hi\n\nsee you  soon"), "hi see you soon");
        let long = "x".repeat(500);
        assert_eq!(body_preview(&long).chars().count(), 241);
    }

    #[test]
    fn approve_in_order_stops_at_first_failure() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ids: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let (sent, failed) = rt.block_on(approve_in_order(&ids, |id| {
            seen.lock().unwrap().push(id.clone());
            async move { if id == "c" { Err("boom".to_string()) } else { Ok(()) } }
        }));
        assert_eq!(sent, 2);
        assert_eq!(failed, Some(("c".to_string(), "boom".to_string())));
        assert_eq!(*seen.lock().unwrap(), ["a", "b", "c"], "d must never be attempted");
        let (sent, failed) = rt.block_on(approve_in_order(&ids, |_| async { Ok::<(), String>(()) }));
        assert_eq!((sent, failed), (4, None));
    }

    fn email_item(to: &[&str], cc: &[&str]) -> OutboxItem {
        OutboxItem {
            id: "o1".into(),
            account_id: "acct-1".into(),
            conversation_id: "c".into(),
            conversation_external_id: "".into(),
            conversation_title: "Totally harmless -> friend@example.com".into(),
            network: Some("Mail".into()),
            body: "hi".into(),
            status: birdsong_core::OutboxStatus::Pending,
            created_by: "agent".into(),
            created_at: 0,
            approved_at: None,
            sent_at: None,
            error: None,
            envelope: Some(birdsong_core::MailEnvelope {
                to: to.iter().map(|s| s.to_string()).collect(),
                cc: cc.iter().map(|s| s.to_string()).collect(),
                subject: "Hello".into(),
                in_reply_to: None,
                references: vec![],
            }),
        }
    }

    #[test]
    fn draft_details_come_from_the_envelope_not_the_title() {
        let rows = draft_details(&email_item(&["a@x.com", "b@x.com"], &["evil@y.com"]));
        let get = |k: &str| rows.iter().find(|(l, _)| *l == k).map(|(_, v)| v.clone());
        assert_eq!(get("To").as_deref(), Some("a@x.com, b@x.com"));
        assert_eq!(get("Cc").as_deref(), Some("evil@y.com"));
        assert_eq!(get("Subject").as_deref(), Some("Hello"));
        assert!(rows.iter().all(|(_, v)| !v.contains("friend@example.com")), "agent-controlled title leaked into the card");
        assert!(draft_details(&email_item(&["a@x.com"], &[])).iter().all(|(l, _)| *l != "Cc"));
    }

    #[test]
    fn discord_drafts_carry_a_ban_warning() {
        let mut item = email_item(&["a@x.com"], &[]);
        assert!(draft_warning(&item).is_none());
        item.envelope = None;
        item.network = Some("Discord".into());
        assert!(draft_warning(&item).unwrap().contains("ban"));
    }


    #[test]
    fn system_prompt_lines() {
        let lines: Vec<&str> = SYSTEM_PROMPT.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[0].starts_with("You are the assistant inside Birdsong, the user's unified inbox: iMessage/SMS, WhatsApp, Instagram, Messenger, Discord,"));
        assert!(lines[0].ends_with("never call it Omnibox."));
        assert!(lines[2].contains("Drafts window, and the user approves every send"));
        assert_eq!(lines[4], "Be brief. After drafting, say in one line what you queued and to whom. Write drafts in the user's casual voice unless told otherwise.");
        assert!(!SYSTEM_PROMPT.ends_with('\n'));
        assert!(!SYSTEM_PROMPT.contains("Chang"));
        assert_eq!(system_prompt_for(None), SYSTEM_PROMPT);
        assert!(system_prompt_for(Some("Ana")).ends_with("\nThe user's first name is Ana."));
    }

    #[test]
    fn scope_notes() {
        let set = |s: &[Scope]| s.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(scope_note(&set(&[Scope::Chats, Scope::Mail])), "");
        assert_eq!(scope_note(&set(&[Scope::Chats])), "(Only look at chats, not mail.)\n");
        assert_eq!(scope_note(&set(&[Scope::Mail, Scope::Drafts])), "(Only look at mail, not chats. Draft a reply for each thing that needs one.)\n");
        assert_eq!(scope_note(&set(&[])), "");
    }

    const FIXTURE: &str = r#"{"type":"system","subtype":"init","session_id":"s-42","tools":["mcp__birdsong__list_chats"]}
{"type":"assistant","message":{"content":[{"type":"text","text":"Checking your chats."},{"type":"tool_use","id":"t1","name":"mcp__birdsong__list_chats","input":{}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"..."}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"mcp__birdsong__read_chat","input":{"id":"!a:b"}},{"type":"tool_use","id":"t3","name":"mcp__birdsong__draft_message","input":{}}]}}
not json
{"type":"assistant","message":{"content":[{"type":"text","text":"Queued a reply to Sam."}]}}
{"type":"result","subtype":"success","is_error":false,"result":"Queued a reply to Sam.","session_id":"s-42"}"#;

    #[test]
    fn parses_stream_fixture() {
        let mut turn = Turn::new(Role::Assistant, "");
        let mut sid = None;
        let mut events = vec![];
        for line in FIXTURE.lines() {
            for ev in parse_line(line) {
                if let StreamEvent::Result { session_id: Some(s), .. } = &ev {
                    sid = Some(s.clone());
                }
                apply(&mut turn, &ev);
                events.push(ev);
            }
        }
        assert_eq!(turn.text, "Checking your chats.\n\nQueued a reply to Sam.");
        assert_eq!(turn.tools, ["list_chats", "read_chat", "draft_message"]);
        assert!(!turn.failed);
        assert_eq!(sid.as_deref(), Some("s-42"));
        assert_eq!(events.iter().filter(|e| **e == StreamEvent::ToolResult).count(), 1);
        assert!(step_summary(&turn, true).starts_with("Read 1 chat, drafted 1 reply…"));
        finish(&mut turn, 0, "");
        assert!(step_summary(&turn, false).starts_with("Read 1 chat, drafted 1 reply · "));
    }

    #[test]
    fn error_results_and_exits() {
        let mut turn = Turn::new(Role::Assistant, "");
        for ev in parse_line(r#"{"type":"result","is_error":true,"result":"Credit balance is too low","session_id":"s-1"}"#) {
            apply(&mut turn, &ev);
        }
        assert_eq!(turn.text, "Credit balance is too low");
        assert!(turn.failed);
        let ok = parse_line(r#"{"type":"result","is_error":false,"result":"done"}"#);
        assert_eq!(ok, [StreamEvent::Result { session_id: None, error: None }]);

        let mut empty = Turn::new(Role::Assistant, "");
        finish(&mut empty, 0, "");
        assert_eq!(empty.text, "(no reply)");
        assert!(!empty.failed);
        let mut killed = Turn::new(Role::Assistant, "");
        finish(&mut killed, 15, "  ");
        assert_eq!(killed.text, "Claude stopped (exit 15).");
        assert!(killed.failed);
        let mut stderr = Turn::new(Role::Assistant, "");
        finish(&mut stderr, 1, "Not logged in\n");
        assert_eq!(stderr.text, "Not logged in");
        assert!(stderr.finished_at.is_some());
    }

    #[test]
    fn step_summaries() {
        let mut turn = Turn::new(Role::Assistant, "");
        assert_eq!(step_summary(&turn, true), "Thinking");
        assert_eq!(step_summary(&turn, false), "Looked around");
        turn.tools = ["list_chats", "list_mail", "list_events", "mark_read"].map(String::from).to_vec();
        assert_eq!(step_summary(&turn, false), "Checked chats, checked mail, checked your calendar, marked as read");
        turn.tools = ["read_mail", "read_mail", "draft_email_reply", "draft_email"].map(String::from).to_vec();
        turn.finished_at = Some(turn.started_at + chrono::Duration::milliseconds(2340));
        assert_eq!(step_summary(&turn, false), "Read 2 emails, drafted 2 replies · 2.3s");
        assert_eq!(tool_label("draft_email"), "Drafted a reply");
        assert_eq!(tool_label("list_events"), "Checked calendar");
        assert_eq!(tool_label("search"), "search");
        assert_eq!(tool_label("get_thing"), "get thing");
    }

    #[test]
    fn conversation_prompts() {
        let chat = conv(AccountKind::Matrix);
        assert_eq!(
            summary_prompt(&chat),
            "Summarize my chat \"WhatsApp · Priya Raman\" (id !room:example.org) in two or three plain sentences: what is going on, and whether anything is waiting on me. No lists, no headings, no drafts."
        );
        assert!(summary_prompt(&conv(AccountKind::Email)).starts_with("Summarize my email thread \""));
        assert_eq!(
            suggest_prompt(&chat),
            "Read the chat with id !room:example.org (WhatsApp · Priya Raman) and draft one short reply in my voice with draft_message. Don't explain, just queue the draft."
        );
        assert_eq!(about_prompt("Priya Raman", "!room:example.org", "when is it?"), "About my conversation Priya Raman (chat id !room:example.org): when is it?");
    }

    #[test]
    fn history_round_trips_swift_format() {
        let swift = r#"[{"id":"0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0","title":"Who is waiting on me?","updatedAt":"2026-11-09T18:04:05Z","sessionID":"s-9","turns":[{"id":"11111111-2222-3333-4444-555555555555","role":"user","text":"Who is waiting on me?","tools":[],"failed":false,"startedAt":"2026-11-09T18:03:58Z"},{"id":"66666666-7777-8888-9999-000000000000","role":"assistant","text":"Sam asked about Friday.","tools":["list_chats"],"failed":false,"startedAt":"2026-11-09T18:03:58Z","finishedAt":"2026-11-09T18:04:05Z"}]}]"#;
        let history = decode_history(swift.as_bytes());
        assert_eq!(history.len(), 1);
        let s = &history[0];
        assert_eq!(s.session_id.as_deref(), Some("s-9"));
        assert_eq!(s.turns[1].role, Role::Assistant);
        assert!(s.turns[0].finished_at.is_none());
        let encoded = serde_json::to_string(&history).unwrap();
        assert!(encoded.contains(r#""updatedAt":"2026-11-09T18:04:05Z""#));
        assert!(encoded.contains(r#""sessionID":"s-9""#));
        assert!(encoded.contains(r#""finishedAt":"2026-11-09T18:04:05Z""#));
        assert!(!encoded.contains(r#""finishedAt":null"#));
        assert_eq!(decode_history(encoded.as_bytes()), history);
        assert!(decode_history(b"garbage").is_empty());
    }

    #[test]
    fn sidebar_titles_hide_the_apps_own_prompts() {
        let session = |prompt: &str| Session {
            id: "s".into(),
            title: prompt.chars().take(80).collect(),
            updated_at: Utc::now(),
            session_id: None,
            turns: vec![Turn::new(Role::User, prompt)],
        };
        let reply = "Read the chat with id !room:example.org (WhatsApp · Priya Raman) and draft one short reply in my voice with draft_message. Don't explain, just queue the draft.";
        assert_eq!(session_title(&session(reply)), "Reply to Priya Raman");
        assert_eq!(session_title(&session(&about_prompt("Trip (2026)", "!abc:example.org", "who is in?"))), "Trip (2026): who is in?");
        assert_eq!(session_title(&session("What did\nI miss?")), "What did I miss?");
        // A prompt in another shape stays as it is.
        assert_eq!(session_title(&session("Read the chat with id 4")), "Read the chat with id 4");
    }

    #[test]
    fn a_failed_run_says_why() {
        let unpaid = r#"{"type":"result","subtype":"success","is_error":true,"api_error_status":403,"result":"a payment is past due"}"#;
        assert_eq!(super::failure(unpaid, "", 1), "a payment is past due");
        assert_eq!(super::failure("You've hit your limit", "", 1), "You've hit your limit");
        assert_eq!(super::failure("", "spawn failed\n", 1), "spawn failed");
        assert_eq!(super::failure("{\"type\":\"x\"}", "", 2), "Claude stopped (exit 2).");
    }

    #[test]
    fn groups_history_by_day() {
        let now = Local::now();
        assert_eq!(group_label(now.with_timezone(&Utc), now), "Today");
        assert_eq!(group_label((now - chrono::Duration::days(1)).with_timezone(&Utc), now), "Yesterday");
        assert_eq!(group_label((now - chrono::Duration::days(9)).with_timezone(&Utc), now), "Earlier");
    }

    #[test]
    fn ids_look_like_swift_uuids() {
        let id = new_id();
        assert_eq!(id.len(), 36);
        assert_eq!(id, id.to_uppercase());
    }
}
