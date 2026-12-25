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

/// The tools an MCP client sees. `mark_read` sends read receipts other people see, so a
/// prompt-injected email must not reach it: it is listed only with `--allow-mark-read`.
pub fn tools(allow_mark_read: bool) -> Vec<Value> {
    let mut list = default_tools();
    if allow_mark_read {
        list.push(mark_read_tool());
    }
    list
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
            "Recent chats, newest first: iMessage/SMS, Telegram, Slack, Teams and Google Chat accounts set up in Birdsong, plus WhatsApp, Instagram, Messenger, Discord, LinkedIn, Signal… via Beeper. Each row: unread count, network, title, last activity, id, and the last message. Use query to find a chat by name.",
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
                "reply_all": prop("boolean", "Also cc everyone else on the original.", json!({"default": false})),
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
    tools(allow_mark_read).iter().filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string)).collect()
}

pub struct Server {
    pub cmd: Commands,
    /// Set by `birdsong mcp --allow-mark-read`. Off by default.
    pub allow_mark_read: bool,
}

impl Default for Server {
    fn default() -> Self {
        Self { cmd: Commands::new(), allow_mark_read: false }
    }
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
            "draft_message" => cmd.draft(
                &need(a, &["chat", "chat_id", "id"], "a chat id from list_chats/search, or an exact chat name")?,
                &need(a, &["body", "text", "message"], "the message text")?,
                "agent-mcp",
            ),
            "draft_email" => cmd.draft_email(
                a.string(&["account", "from"]).as_deref(),
                &a.list(&["to"], true),
                &a.list(&["cc"], true),
                &need(a, &["subject"], "a subject line")?,
                &need(a, &["body", "text"], "the email text")?,
                "agent-mcp",
            ),
            "draft_email_reply" => cmd.draft_reply(
                a.string(&["account"]).as_deref(),
                a.int(&["uid"]),
                a.string(&["message_id", "messageID"]).as_deref(),
                &need(a, &["body", "text"], "the reply text")?,
                a.bool(&["reply_all", "all"]),
                "agent-mcp",
            ),
            "mark_read" if !self.allow_mark_read => fail(MARK_READ_OFF),
            "mark_read" if a.bool(&["all"]) => fail(MARK_READ_ALL_REFUSED),
            "mark_read" => cmd.mark_read(&a.list(&["chats", "chat_ids", "chat", "chat_id"], false), false, a.string(&["source"]).as_deref()),
            "list_events" => cmd.events(a.int_in("days", 7, 1, 60)),
            "list_outbox" => cmd.outbox(a.bool(&["pending_only", "pending"]), a.int_in("limit", 20, 1, 100)),
            _ => fail(format!("unknown tool {name}; available: {}", tool_names(self.allow_mark_read).join(", "))),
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
        let id = msg.get("id")?.clone();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let empty = Map::new();
        let params = msg.get("params").and_then(Value::as_object).unwrap_or(&empty);
        let result = match method {
            "initialize" => json!({
                "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "birdsong", "version": "0.1"},
                "instructions": INSTRUCTIONS,
            }),
            "ping" => json!({}),
            "tools/list" => json!({"tools": tools(self.allow_mark_read)}),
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
