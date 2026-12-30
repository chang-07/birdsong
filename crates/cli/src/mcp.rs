use std::io::{BufRead, Write};

use serde_json::{Map, Value, json};

use crate::args::ToolArgs;
use crate::commands::Commands;
use crate::error::{CliError, Res, fail};

pub const INSTRUCTIONS: &str = "Birdsong: read the user's chats, mail and calendar. Start with search or list_chats/list_mail; their output carries the ids the next call needs. draft_message, draft_email and draft_email_reply only queue drafts; the user approves every send in Birdsong's Drafts. mark_read is off unless the server was started with --allow-mark-read.";

const MAX_LINE: usize = 32 << 20;

fn prop(kind: &str, description: &str, extra: Value) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), json!(kind));
    m.insert("description".into(), json!(description));
    if let Value::Object(e) = extra {
        m.extend(e);
    }
    Value::Object(m)
}

fn limit(d: i64, max: i64) -> Value {
    prop("integer", &format!("Max results (default {d}, max {max})."), json!({"default": d, "minimum": 1, "maximum": max}))
}

fn chat_ref() -> Value {
    prop(
        "string",
        "Chat id from list_chats/search (iMessage ids look like iMessage;-;+15550100, Beeper ids like !abc:beeper.com, Telegram/Slack/Teams/Google Chat ids like telegram:3f2a…), or a chat/person name.",
        json!({}),
    )
}

fn account_ref() -> Value {
    prop("string", "Mail account: the account=… value from list_mail/list_accounts (an address or label substring also works).", json!({}))
}

fn emails() -> Value {
    prop("array", "Email addresses.", json!({"items": {"type": "string"}}))
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": properties, "required": required},
    })
}

/// The tools that queue drafts. A `--read-only` server (background runs) leaves them out.
pub const DRAFT_TOOLS: [&str; 3] = ["draft_message", "draft_email", "draft_email_reply"];

/// The tools an MCP client sees. `mark_read` sends read receipts other people see, so a
/// prompt-injected email must not reach it: it is listed only with `--allow-mark-read`.
pub fn tools(allow_mark_read: bool) -> Vec<Value> {
    let mut list = default_tools();
    if allow_mark_read {
        list.push(mark_read_tool());
    }
    list
}

fn tool_name(t: &Value) -> &str {
    t.get("name").and_then(Value::as_str).unwrap_or("")
}

fn mark_read_tool() -> Value {
    tool(
        "mark_read",
        "Mark conversations read in Birdsong. This can send read receipts that other people see on networks like Beeper and iMessage. Never sends a message. Pass chats (ids or exact names). all: true is refused over MCP.",
        json!({
            "chats": prop("array", "Chat ids or names from list_chats.", json!({"items": {"type": "string"}})),
            "source": prop("string", "Limit matches to chats or mail.", json!({"enum": ["all", "chats", "mail"], "default": "all"})),
        }),
        &[],
    )
}

fn default_tools() -> Vec<Value> {
    vec![
        tool(
            "search",
            "Find messages by words, a sender name or an email address across mail and chats Birdsong has synced plus iMessage. Use it first when the user mentions a person or topic. Newest first; each hit ends with the exact read_chat/read_mail call that opens it.",
            json!({
                "query": prop("string", "Words to find (all must match), a sender name, or an address.", json!({})),
                "source": prop("string", "Limit to chats or mail, or to one built-in chat platform.", json!({"enum": ["all", "chats", "mail", "telegram", "slack", "teams", "googlechat"], "default": "all"})),
                "limit": limit(20, 50),
            }),
            &["query"],
        ),
        tool(
            "list_chats",
            "Recent chats, newest first: iMessage/SMS, Telegram, Slack, Teams, Google Chat and Matrix accounts set up in Birdsong, plus WhatsApp, Instagram, Messenger, Discord, LinkedIn, Signal… via Beeper. Each row: unread count, network, title, last activity, id, and the last message. Use query to find a chat by name.",
            json!({
                "query": prop("string", "Chat or person name, fuzzy and case-insensitive.", json!({})),
                "unread_only": prop("boolean", "Only chats with unread messages.", json!({"default": false})),
                "network": prop("string", "Only this network, e.g. whatsapp, instagram, imessage, sms, discord, linkedin, telegram, slack, teams, googlechat.", json!({})),
                "source": prop("string", "Only Beeper-bridged chats, only the Messages app, or only one platform (built-in and Beeper-bridged chats of it).", json!({"enum": ["all", "beeper", "imessage", "telegram", "slack", "teams", "googlechat"], "default": "all"})),
                "limit": limit(25, 100),
            }),
            &[],
        ),
        tool(
            "read_chat",
            "Read a chat's latest messages, oldest first, with a header giving its title, network and id. A name picks the best match and lists other matches.",
            json!({"chat": chat_ref(), "limit": limit(30, 200)}),
            &["chat"],
        ),
        tool(
            "list_mail",
            "Newest inbox mail per account. Each account starts with an account=… line; each message shows ● if unread, uid, date, sender, subject and a preview. Pass account + uid to read_mail or draft_email_reply.",
            json!({
                "account": prop("string", "Only this account (account=… value, address or label substring). Omit for all.", json!({})),
                "unread_only": prop("boolean", "Only unread messages.", json!({"default": false})),
                "limit": limit(15, 50),
            }),
            &[],
        ),
        tool(
            "read_mail",
            "Read one email: headers, attachments and plain text. Pass account + uid from list_mail, or message_id from search (account optional then).",
            json!({
                "account": account_ref(),
                "uid": prop("integer", "uid from list_mail.", json!({})),
                "message_id": prop("string", "message_id from a search hit.", json!({})),
            }),
            &[],
        ),
        tool(
            "draft_message",
            "Queue a chat reply for the user's approval. It is never sent until the user approves it in Birdsong's Drafts. chat must match exactly one chat (id, or a name that matches only one); otherwise you get the candidates to pick from.",
            json!({"chat": chat_ref(), "body": prop("string", "Message text, in the user's voice.", json!({}))}),
            &["chat", "body"],
        ),
        tool(
            "draft_email",
            "Queue a new email for the user's approval; nothing is sent until the user approves it in Birdsong's Drafts. To answer an existing email use draft_email_reply instead so it threads.",
            json!({
                "account": prop("string", "Account to send from (account=… value from list_accounts). Required if more than one account can send.", json!({})),
                "to": emails(),
                "cc": emails(),
                "subject": prop("string", "Subject line.", json!({})),
                "body": prop("string", "Plain-text body.", json!({})),
            }),
            &["to", "subject", "body"],
        ),
        tool(
            "draft_email_reply",
            "Queue a threaded reply to an email for the user's approval; nothing is sent until the user approves it in Birdsong's Drafts. Recipients and Re: subject are filled in from the original.",
            json!({
                "account": account_ref(),
                "uid": prop("integer", "uid from list_mail.", json!({})),
                "message_id": prop("string", "message_id from a search hit, instead of account + uid.", json!({})),
                "body": prop("string", "Plain-text reply body, without the quoted original.", json!({})),
                "reply_all": prop("boolean", "Reply All: also send to everyone on the original's To and Cc (never the user's own addresses). Default false: only the sender (or Reply-To).", json!({"default": false})),
            }),
            &["body"],
        ),
        tool(
            "list_events",
            "Calendar events from today through the next N days, from every connected calendar. Read-only.",
            json!({"days": prop("integer", "Days ahead (default 7, max 60).", json!({"default": 7, "minimum": 1, "maximum": 60}))}),
            &[],
        ),
        tool(
            "list_outbox",
            "Drafts you or the user queued, newest first, with status (pending/sent/rejected/failed) and body.",
            json!({
                "pending_only": prop("boolean", "Only drafts still waiting for approval.", json!({"default": false})),
                "limit": limit(20, 100),
            }),
            &[],
        ),
        tool("list_accounts", "Connected chat networks and mail accounts (with the account=… ids other tools take).", json!({}), &[]),
    ]
}

pub fn tool_names(allow_mark_read: bool) -> Vec<String> {
    tools(allow_mark_read).iter().map(|t| tool_name(t).to_string()).collect()
}

/// `created_by` for drafts from a server started without `--origin`: an MCP client the user set up.
pub const DEFAULT_ORIGIN: &str = "mcp-client";
/// Most drafts one server process (one agent run) may queue.
pub const MAX_DRAFTS_PER_RUN: usize = 10;
/// Largest draft body, in bytes.
pub const MAX_BODY_BYTES: usize = 20 * 1024;
/// The MCP protocol versions this server speaks, newest first.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// A valid `--origin`: 1 to 64 ASCII letters, digits, `-`, `_` or `:`.
pub fn valid_origin(origin: &str) -> bool {
    (1..=64).contains(&origin.len()) && origin.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
}

pub struct Server {
    pub cmd: Commands,
    /// Set by `birdsong mcp --allow-mark-read`. Off by default.
    pub allow_mark_read: bool,
    /// Set by `birdsong mcp --read-only`: no draft tools. The app starts background runs this way.
    pub read_only: bool,
    /// Who queued the drafts (`created_by`), from `--origin`. The Drafts sheet shows it.
    pub origin: String,
    drafts: std::cell::Cell<usize>,
}

impl Default for Server {
    fn default() -> Self {
        Self::new(Commands::new(), false)
    }
}

impl Server {
    pub fn new(cmd: Commands, allow_mark_read: bool) -> Self {
        Self { cmd, allow_mark_read, read_only: false, origin: DEFAULT_ORIGIN.into(), drafts: std::cell::Cell::new(0) }
    }

    pub fn read_only(mut self, on: bool) -> Self {
        self.read_only = on;
        self
    }

    pub fn origin(mut self, origin: Option<&str>) -> Self {
        self.origin = origin.filter(|o| valid_origin(o)).unwrap_or(DEFAULT_ORIGIN).to_string();
        self
    }

    /// The tools this server lists.
    pub fn listed_tools(&self) -> Vec<Value> {
        tools(self.allow_mark_read).into_iter().filter(|t| !(self.read_only && DRAFT_TOOLS.contains(&tool_name(t)))).collect()
    }

    fn listed_names(&self) -> String {
        self.listed_tools().iter().map(|t| tool_name(t).to_string()).collect::<Vec<_>>().join(", ")
    }

    /// Checks shared by the draft tools, before anything is queued.
    fn check_draft(&self, a: &ToolArgs) -> Res<()> {
        if self.read_only {
            return fail(READ_ONLY);
        }
        if self.drafts.get() >= MAX_DRAFTS_PER_RUN {
            return fail(format!("draft limit reached: one run may queue at most {MAX_DRAFTS_PER_RUN} drafts"));
        }
        for key in ["body", "text", "message"] {
            if let Some(Value::String(b)) = a.raw(key)
                && b.len() > MAX_BODY_BYTES
            {
                return fail(format!("body is too long: at most {} KB", MAX_BODY_BYTES / 1024));
            }
        }
        for key in ["body", "text", "message", "subject", "chat", "chat_id", "id"] {
            if let Some(s) = a.string(&[key]) {
                check_text(key, &s)?;
            }
        }
        for key in ["to", "cc"] {
            for r in a.list(&[key], true) {
                check_text(key, &r)?;
            }
        }
        Ok(())
    }

    fn drafted(&self, out: Res<String>) -> Res<String> {
        if out.is_ok() {
            self.drafts.set(self.drafts.get() + 1);
        }
        out
    }
}

pub const READ_ONLY: &str = "drafting is off in this run: this server was started with --read-only";

/// True for characters that can hide or reorder text: bidi controls (U+202A–202E,
/// U+2066–2069, LRM, RLM, ALM), zero-width and other invisible format characters,
/// and control characters other than newline, carriage return and tab.
fn hidden_char(c: char) -> bool {
    if c.is_control() {
        return !matches!(c, '\n' | '\r' | '\t');
    }
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Emoji and the marks inside emoji sequences (variation selector, skin tones, tags).
fn emoji_part(c: char) -> bool {
    matches!(c, '\u{2190}'..='\u{2BFF}' | '\u{FE0F}' | '\u{1F000}'..='\u{1FAFF}' | '\u{E0020}'..='\u{E007F}')
}

/// Refuses text with characters that can hide or reorder what the user sees before approving.
/// A zero-width joiner is allowed only between emoji (👩‍💻), and tag characters only after 🏴.
pub fn check_text(field: &str, s: &str) -> Res<()> {
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !hidden_char(c) {
            continue;
        }
        let prev = i.checked_sub(1).and_then(|p| chars.get(p)).copied();
        let next = chars.get(i + 1).copied();
        let allowed = match c {
            '\u{200D}' => prev.is_some_and(emoji_part) && next.is_some_and(emoji_part),
            '\u{E0020}'..='\u{E007F}' => prev.is_some_and(|p| p == '\u{1F3F4}' || ('\u{E0020}'..='\u{E007F}').contains(&p)),
            _ => false,
        };
        if !allowed {
            return fail(format!("{field} contains an invisible or text-direction character (U+{:04X}); remove it", u32::from(c)));
        }
    }
    Ok(())
}

pub const MARK_READ_OFF: &str = "mark_read is off: it sends read receipts other people see. Start the server with `birdsong mcp --allow-mark-read` to turn it on.";
pub const MARK_READ_ALL_REFUSED: &str = "all: true is not allowed over MCP; pass chats (ids or names from list_chats)";

fn need(a: &ToolArgs, keys: &[&str], hint: &str) -> Res<String> {
    a.string(keys).ok_or_else(|| CliError(format!("missing {}: {hint}", keys.first().copied().unwrap_or(""))))
}

impl Server {
    pub fn call(&self, name: &str, a: &ToolArgs) -> Res<String> {
        let cmd = &self.cmd;
        match name {
            "list_accounts" => cmd.accounts(),
            "search" => cmd.search(
                &need(a, &["query", "q", "text"], "words, a sender name or an address")?,
                a.string(&["source"]).as_deref(),
                a.int_in("limit", 20, 1, 50),
            ),
            "list_chats" => cmd.chats(
                a.int_in("limit", 25, 1, 100),
                a.bool(&["unread_only", "unread"]),
                a.string(&["source"]).as_deref(),
                a.string(&["network"]).as_deref(),
                a.string(&["query", "name"]).as_deref(),
            ),
            "read_chat" => cmd.read(
                &need(a, &["chat", "chat_id", "id", "name"], "a chat id from list_chats/search, or a chat name")?,
                a.int_in("limit", 30, 1, 200),
            ),
            "list_mail" => cmd.mail(a.string(&["account"]).as_deref(), a.int_in("limit", 15, 1, 50), a.bool(&["unread_only", "unread"])),
            "read_mail" => cmd.read_mail(a.string(&["account"]).as_deref(), a.int(&["uid"]), a.string(&["message_id", "messageID"]).as_deref()),
            n if DRAFT_TOOLS.contains(&n) => {
                self.check_draft(a)?;
                self.drafted(self.draft(n, a))
            }
            "mark_read" if !self.allow_mark_read => fail(MARK_READ_OFF),
            "mark_read" if a.bool(&["all"]) => fail(MARK_READ_ALL_REFUSED),
            "mark_read" => cmd.mark_read(&a.list(&["chats", "chat_ids", "chat", "chat_id"], false), false, a.string(&["source"]).as_deref()),
            "list_events" => cmd.events(a.int_in("days", 7, 1, 60)),
            "list_outbox" => cmd.outbox(a.bool(&["pending_only", "pending"]), a.int_in("limit", 20, 1, 100)),
            _ => fail(format!("unknown tool {name}; available: {}", self.listed_names())),
        }
    }

    fn draft(&self, name: &str, a: &ToolArgs) -> Res<String> {
        let cmd = &self.cmd;
        let by = self.origin.as_str();
        match name {
            "draft_message" => cmd.draft(
                &need(a, &["chat", "chat_id", "id"], "a chat id from list_chats/search, or an exact chat name")?,
                &need(a, &["body", "text", "message"], "the message text")?,
                by,
            ),
            "draft_email" => cmd.draft_email(
                a.string(&["account", "from"]).as_deref(),
                &a.list(&["to"], true),
                &a.list(&["cc"], true),
                &need(a, &["subject"], "a subject line")?,
                &need(a, &["body", "text"], "the email text")?,
                by,
            ),
            _ => cmd.draft_reply(
                a.string(&["account"]).as_deref(),
                a.int(&["uid"]),
                a.string(&["message_id", "messageID"]).as_deref(),
                &need(a, &["body", "text"], "the reply text")?,
                a.bool(&["reply_all", "all"]),
                by,
            ),
        }
    }

    pub fn handle(&self, line: &str) -> Option<Value> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(error_reply(Value::Null, -32700, "parse error")),
        };
        let Value::Object(msg) = msg else {
            return Some(error_reply(Value::Null, -32600, "invalid request: expected a JSON object"));
        };
        // A notification has no id; a response from the client has no method. Neither gets a reply.
        let method = msg.get("method")?;
        let id = msg.get("id")?.clone();
        let method = method.as_str().unwrap_or("");
        let empty = Map::new();
        let params = msg.get("params").and_then(Value::as_object).unwrap_or(&empty);
        let result = match method {
            "initialize" => json!({
                "protocolVersion": negotiate(params.get("protocolVersion").and_then(Value::as_str)),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "birdsong", "version": "0.1"},
                "instructions": INSTRUCTIONS,
            }),
            "ping" => json!({}),
            "tools/list" => json!({"tools": self.listed_tools()}),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = ToolArgs::from_value(params.get("arguments"));
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.call(name, &args)));
                match outcome {
                    Ok(Ok(text)) => json!({"content": [{"type": "text", "text": text}]}),
                    Ok(Err(e)) => json!({"content": [{"type": "text", "text": e.0}], "isError": true}),
                    Err(_) => return Some(error_reply(id, -32603, "internal error")),
                }
            }
            _ => return Some(error_reply(id, -32601, &format!("method not found: {method}"))),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    pub fn run(&self, input: impl BufRead, mut output: impl Write) {
        let mut input = input;
        loop {
            let (line, overflow) = match read_bounded_line(&mut input) {
                Ok(Some(l)) => l,
                _ => return,
            };
            let reply = if overflow {
                Some(error_reply(Value::Null, -32700, "parse error: message too large"))
            } else {
                let text = String::from_utf8_lossy(&line);
                let text = text.strip_suffix('\r').unwrap_or(&text);
                if text.trim().is_empty() { None } else { self.handle(text) }
            };
            if let Some(r) = reply {
                let mut bytes = serde_json::to_vec(&r).unwrap_or_default();
                bytes.push(b'\n');
                if output.write_all(&bytes).and_then(|()| output.flush()).is_err() {
                    return;
                }
            }
        }
    }
}

/// The client's protocol version when this server speaks it, else the newest one it does.
fn negotiate(asked: Option<&str>) -> &'static str {
    PROTOCOL_VERSIONS.iter().find(|v| Some(**v) == asked).copied().unwrap_or("2025-06-18")
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn read_bounded_line(input: &mut impl BufRead) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let mut line = Vec::new();
    let mut overflow = false;
    let mut any = false;
    loop {
        let buf = input.fill_buf()?;
        if buf.is_empty() {
            return Ok(if any { Some((line, overflow)) } else { None });
        }
        any = true;
        let (chunk, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (buf.get(..i).unwrap_or_default(), Some(i + 1)),
            None => (buf, None),
        };
        if !overflow {
            if line.len() + chunk.len() > MAX_LINE {
                overflow = true;
                line.clear();
            } else {
                line.extend_from_slice(chunk);
            }
        }
        let used = done.unwrap_or(buf.len());
        input.consume(used);
        if done.is_some() {
            return Ok(Some((line, overflow)));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use ::core::prelude::v1::test;

    use serde_json::{Value, json};

    use super::{MAX_DRAFTS_PER_RUN, Server, check_text};
    use crate::args::ToolArgs;
    use crate::commands::Commands;

    fn args(v: Value) -> ToolArgs {
        ToolArgs::from_value(Some(&v))
    }

    #[test]
    fn hidden_characters_are_refused() {
        for bad in ["a\u{202A}b", "a\u{202E}b", "a\u{2066}b", "a\u{2069}b", "a\u{200B}b", "a\u{200E}b", "a\u{FEFF}b", "a\u{00AD}b", "a\u{0007}b", "x\u{200D}y", "\u{E0041}"] {
            assert!(check_text("body", bad).is_err(), "{bad:?}");
        }
        for good in ["plain", "two\nlines\r\n\ttabbed", "👩\u{200D}💻", "❤\u{FE0F}\u{200D}🔥", "👍🏽", "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}", "Zoë 王小明 مرحبا"] {
            assert!(check_text("body", good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn read_only_servers_list_and_run_no_draft_tools() {
        let s = Server::new(Commands::new(), false).read_only(true);
        assert!(s.listed_tools().iter().all(|t| !t["name"].as_str().unwrap_or("").starts_with("draft_")));
        let e = s.call("draft_message", &args(json!({"chat": "x", "body": "hi"}))).unwrap_err();
        assert!(e.0.starts_with("drafting is off"), "{}", e.0);
        assert!(Server::default().listed_tools().iter().any(|t| t["name"] == "draft_message"));
    }

    #[test]
    fn drafts_per_run_and_body_size_are_capped() {
        let s = Server::default();
        let e = s.call("draft_message", &args(json!({"chat": "x", "body": "y".repeat(super::MAX_BODY_BYTES + 1)}))).unwrap_err();
        assert!(e.0.starts_with("body is too long"), "{}", e.0);
        s.drafts.set(MAX_DRAFTS_PER_RUN);
        let e = s.call("draft_email", &args(json!({"to": ["a@b.c"], "subject": "s", "body": "hi"}))).unwrap_err();
        assert!(e.0.starts_with("draft limit reached"), "{}", e.0);
    }

    #[test]
    fn origins_are_checked() {
        assert_eq!(Server::default().origin, "mcp-client");
        assert_eq!(Server::default().origin(Some("assistant:AB-12")).origin, "assistant:AB-12");
        assert_eq!(Server::default().origin(Some("bad origin")).origin, "mcp-client");
        assert_eq!(Server::default().origin(Some("")).origin, "mcp-client");
    }

    #[test]
    fn initialize_answers_with_a_supported_version() {
        let s = Server::default();
        let reply = |v: &str| {
            let r = s.handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": v}}).to_string()).unwrap();
            r["result"]["protocolVersion"].as_str().unwrap().to_string()
        };
        assert_eq!(reply("2025-03-26"), "2025-03-26");
        assert_eq!(reply("2099-01-01"), "2025-06-18");
        assert_eq!(reply("anything"), "2025-06-18");
    }

    #[test]
    fn responses_and_notifications_get_no_reply() {
        let s = Server::default();
        assert!(s.handle(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#).is_none());
        assert!(s.handle(r#"{"jsonrpc":"2.0","id":7,"error":{"code":1,"message":"x"}}"#).is_none());
        assert!(s.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(s.handle(r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#).is_some());
    }
}
