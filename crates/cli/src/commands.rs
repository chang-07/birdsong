use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use birdsong_core::config::ConfigKind;
use birdsong_core::{AccountConfig, AccountKind, Configuration, Draft, FeedQuery, MailEnvelope, OutboxStatus, Store, paths};
use chrono::Days;
use unicode_segmentation::UnicodeSegmentation;

use crate::beeper::BeeperClient;
use crate::builtin::{self, ChatAccount, is_builtin_chat};
use crate::calendar::{self, Access};
use crate::error::{CliError, Res, fail};
use crate::format::{self, MAX_BODY_CHARS, MAX_OUTPUT_CHARS, body_lines, cap_body, cap_entries, describe, parse_iso, snippet, speaker, when};
use crate::imap::{FetchedMessage, ImapClient, Peeked};
use crate::imessage::{IMessageReader, is_imessage_chat};
use crate::matcher::{self, ChatCandidate, ChatMatch, DISTANT_PAST};
use birdsong_mail::CredentialResolver;
use birdsong_mail::imap::uid_set;
use birdsong_mail::mime;
use crate::oauth::{self, Secret};
use crate::read_requests;


#[derive(Debug, Clone)]
pub struct ChatRow {
    pub candidate: ChatCandidate,
    pub snippet: Option<String>,
}

#[derive(Default)]
pub struct Commands {
    store: OnceCell<Store>,
    beeper: OnceCell<Res<BeeperClient>>,
    pub imessage: IMessageReader,
    creds: oauth::Resolvers,
    calendar_tokens: oauth::TokenCache,
}

const FULL_FETCH_CAP: usize = 2 << 20;

fn unclosed_html(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    ["style", "script"].iter().any(|t| lower.rfind(&format!("<{t}")) > lower.rfind(&format!("</{t}")))
}

fn usize_of(n: i64) -> usize {
    usize::try_from(n.max(0)).unwrap_or(usize::MAX)
}

fn join(v: &[String], sep: &str) -> String {
    v.join(sep)
}

impl Commands {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_imessage(imessage: IMessageReader) -> Self {
        Self { imessage, ..Self::default() }
    }

    fn client(&self) -> Res<&BeeperClient> {
        self.beeper.get_or_init(BeeperClient::from_env).as_ref().map_err(Clone::clone)
    }

    pub fn store(&self) -> Res<&Store> {
        if let Some(s) = self.store.get() {
            return Ok(s);
        }
        std::fs::create_dir_all(paths::support_dir())?;
        let s = Store::open_single(paths::database())?;
        let _ = self.store.set(s);
        self.store.get().ok_or_else(|| CliError::new("store unavailable"))
    }

    fn config() -> Res<Configuration> {
        Ok(Configuration::load(&paths::config())?)
    }

    pub fn accounts(&self) -> Res<String> {
        let mut lines = vec![];
        match self.client().and_then(BeeperClient::accounts) {
            Ok(accounts) => {
                for a in accounts {
                    let user = a.user.as_ref();
                    let name = user.and_then(|u| u.full_name.clone()).or_else(|| user.and_then(|u| u.username.clone())).unwrap_or_default();
                    lines.push(format!(
                        "chat  {}  {}  [{}]",
                        a.network.as_deref().unwrap_or("?"),
                        name,
                        a.status.as_deref().unwrap_or("")
                    ));
                }
            }
            Err(e) => lines.push(format!("chat  Beeper unavailable: {e}")),
        }
        if IMessageReader::has_access() {
            lines.push("chat  iMessage/SMS  (Messages app)".into());
        }
        if let Ok(cfg) = Self::config() {
            for a in cfg.accounts.iter().filter(|a| builtin::is_builtin(a.kind)) {
                lines.push(format!("chat  {}  {}  (Birdsong)", builtin::name(a.kind).unwrap_or("Chat"), a.label));
            }
            for a in cfg.accounts.iter().filter(|a| a.kind == ConfigKind::Imap) {
                let ro = if a.smtp.is_none() { "  (read-only, cannot send)" } else { "" };
                lines.push(format!("mail  account={}  {}{ro}", a.id, a.address));
            }
        }
        Ok(if lines.is_empty() { "(no accounts connected)".into() } else { lines.join("\n") })
    }

    fn beeper_chats(&self, limit: i64) -> Res<Vec<crate::beeper::BeeperChat>> {
        let c = self.client()?;
        match c.chats(limit) {
            Ok(l) => Ok(l.items),
            Err(_) if limit > 50 => Ok(c.chats(50)?.items),
            Err(e) => Err(e),
        }
    }

    pub fn chat_rows(&self, source: Option<&str>, network: Option<&str>, limit: i64) -> (Vec<ChatRow>, Vec<String>) {
        let imsg = ["imessage", "sms", "rcs", "messages"];
        let mut src = source.unwrap_or("all").to_lowercase();
        let mut net = network.map(str::to_lowercase);
        if imsg.contains(&src.as_str()) {
            src = "imessage".into();
        } else if !["all", "beeper", ""].contains(&src.as_str()) {
            net = net.or_else(|| Some(src.clone()));
            src = "all".into();
        }
        if let Some(n) = net.clone()
            && imsg.contains(&n.as_str()) {
                src = "imessage".into();
                net = if n == "sms" || n == "rcs" { Some(n) } else { None };
            }
        if let Some(n) = net.as_mut()
            && let Some(name) = builtin::platform_of(n).and_then(builtin::name) {
                *n = name.to_lowercase();
            }
        let mut rows = vec![];
        let mut errors = vec![];
        if src == "all" || src.is_empty() {
            let accounts = builtin::accounts();
            if !accounts.is_empty() {
                match self.builtin_rows(&accounts, limit) {
                    Ok(found) => rows.extend(found),
                    Err(e) => errors.push(format!("(Birdsong store unavailable: {e})")),
                }
            }
        }
        if src != "imessage" {
            match self.beeper_chats(limit) {
                Ok(chats) => {
                    for c in chats {
                        let aliases = c
                            .participants
                            .as_ref()
                            .map(|p| p.items.iter().filter(|u| u.is_self != Some(true)).filter_map(|u| u.full_name.clone().or_else(|| u.username.clone())).collect())
                            .unwrap_or_default();
                        rows.push(ChatRow {
                            candidate: ChatCandidate {
                                title: c.title.clone().unwrap_or_else(|| "(untitled)".into()),
                                network: c.network.clone().unwrap_or_else(|| "Beeper".into()),
                                last_activity: parse_iso(c.last_activity.as_deref()).unwrap_or(DISTANT_PAST),
                                unread: c.unread_count.unwrap_or(0),
                                aliases,
                                id: c.id,
                            },
                            snippet: None,
                        });
                    }
                }
                Err(e) => errors.push(format!("(Beeper chats unavailable: {e})")),
            }
        }
        if src != "beeper" {
            match self.imessage.chats(limit) {
                Ok(chats) => {
                    for c in chats {
                        rows.push(ChatRow {
                            candidate: ChatCandidate {
                                network: if c.service.is_empty() { "iMessage".into() } else { c.service.clone() },
                                id: c.guid,
                                title: c.title,
                                last_activity: c.last_activity,
                                unread: c.unread,
                                aliases: c.participants,
                            },
                            snippet: None,
                        });
                    }
                }
                Err(e) => errors.push(format!("(iMessage unavailable: {e})")),
            }
        }
        if let Some(n) = net.filter(|n| !n.is_empty()) {
            let squash = |s: &str| s.to_lowercase().replace(' ', "");
            let n = squash(&n);
            rows.retain(|r| squash(&r.candidate.network).contains(&n));
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.candidate.last_activity));
        (rows, errors)
    }

    /// Conversations of the built-in chat accounts, from the store.
    fn builtin_rows(&self, accounts: &HashMap<String, ChatAccount>, limit: i64) -> Res<Vec<ChatRow>> {
        let ids: Vec<String> = accounts.keys().cloned().collect();
        let feed = self.store()?.feed(&FeedQuery { account_ids: Some(ids), limit: limit.max(1), ..FeedQuery::default() })?;
        Ok(feed
            .into_iter()
            .filter(|f| f.conversation.kind != AccountKind::Email)
            .filter_map(|f| {
                let a = accounts.get(&f.conversation.account_id)?;
                let conv = &f.conversation;
                let who = if f.last_outbound { "me".to_string() } else { f.preview_sender.clone() };
                let snippet = match (f.preview.is_empty(), who.is_empty()) {
                    (true, _) => None,
                    (false, true) => Some(f.preview.clone()),
                    (false, false) => Some(format!("{who}: {}", f.preview)),
                };
                let mut aliases: Vec<String> = f.faces.iter().map(|(_, name)| name.clone()).filter(|n| !n.is_empty() && *n != conv.title).collect();
                aliases.dedup();
                Some(ChatRow {
                    candidate: ChatCandidate {
                        id: builtin::chat_id(a.kind, &conv.id),
                        title: if conv.title.is_empty() { "(untitled)".into() } else { conv.title.clone() },
                        network: a.network.clone(),
                        last_activity: conv.last_activity,
                        unread: conv.unread_count,
                        aliases,
                    },
                    snippet,
                })
            })
            .collect())
    }

    /// The `<platform>:<conversation id>` of the built-in chat that its network calls `external_id`.
    fn builtin_id_of(&self, external_id: &str) -> Option<String> {
        let store = self.store().ok()?;
        builtin::accounts().values().find_map(|a| {
            let id = Store::identifier(&[&a.id, external_id]);
            store.conversation_meta(&id).ok().flatten().map(|_| builtin::chat_id(a.kind, &id))
        })
    }

    /// One built-in chat by its `<platform>:<conversation id>` id. Only chats of a
    /// configured account of that platform count.
    fn builtin_chat(&self, id: &str) -> Res<(ChatCandidate, birdsong_core::Conversation)> {
        let Some((kind, conv_id)) = builtin::parse_chat_id(id) else { return fail(format!("not a Birdsong chat id: {id}")) };
        let platform = builtin::name(kind).unwrap_or("chat");
        let accounts = builtin::accounts();
        let Some(conv) = self.store()?.conversation_meta(conv_id)? else {
            return fail(format!("no {platform} chat {id}; use list_chats to find it"));
        };
        let Some(a) = accounts.get(&conv.account_id).filter(|a| a.kind == kind) else {
            return fail(format!("chat {id} is not from a {platform} account set up in Birdsong"));
        };
        let mut cand = ChatCandidate::new(builtin::chat_id(kind, &conv.id), conv.title.clone(), a.network.clone(), conv.last_activity);
        cand.unread = conv.unread_count;
        Ok((cand, conv))
    }

    /// The newest `limit` messages of a built-in chat, oldest first, as `read` lines.
    fn builtin_messages(&self, id: &str, limit: i64) -> Res<Vec<String>> {
        let conv_id = builtin::parse_chat_id(id).map(|(_, c)| c).unwrap_or(id);
        let Some((_, msgs)) = self.store()?.conversation_tail(conv_id, limit.max(1))? else {
            return fail(format!("no chat {id}"));
        };
        let mut lines: Vec<String> = msgs
            .iter()
            .map(|m| {
                let who = if m.outbound {
                    "me"
                } else if m.sender_name.is_empty() {
                    m.sender_handle.as_str()
                } else {
                    m.sender_name.as_str()
                };
                let files: String = m
                    .attachments
                    .iter()
                    .map(|a| format!(" [{}: {}]", if a.mime_type.is_empty() { "file" } else { &a.mime_type }, a.filename))
                    .collect();
                format!("{}  {}: {}{files}", when(m.sent_at), speaker(who), body_lines(&cap_body(&m.body, MAX_BODY_CHARS)))
            })
            .collect();
        if lines.is_empty() {
            lines.push("(no messages)".into());
        }
        Ok(lines)
    }

    fn add_snippets(&self, rows: Vec<ChatRow>) -> Vec<ChatRow> {
        let mut previews: HashMap<String, String> = HashMap::new();
        if let Ok(feed) = self.store().and_then(|s| Ok(s.feed(&FeedQuery { limit: 500, ..FeedQuery::default() })?)) {
            for f in feed.into_iter().filter(|f| !f.preview.is_empty()) {
                let who = if f.last_outbound { "me".to_string() } else { f.preview_sender.clone() };
                let text = if who.is_empty() { f.preview.clone() } else { format!("{who}: {}", f.preview) };
                previews.insert(f.conversation.external_id.clone(), text);
            }
        }
        let guids: Vec<String> = rows.iter().filter(|r| is_imessage_chat(&r.candidate.id)).map(|r| r.candidate.id.clone()).collect();
        let latest = self.imessage.latest_snippets(&guids).unwrap_or_default();
        rows.into_iter()
            .map(|mut r| {
                if is_imessage_chat(&r.candidate.id) {
                    r.snippet = latest.get(&r.candidate.id).cloned();
                } else if !is_builtin_chat(&r.candidate.id) {
                    r.snippet = previews.get(&r.candidate.id).cloned();
                }
                r
            })
            .collect()
    }

    fn chat_line(r: &ChatRow) -> String {
        let c = &r.candidate;
        let unread = if c.unread > 0 { format!("● {} unread · ", c.unread) } else { String::new() };
        let mut line = format!("{unread}[{}] {} · {} · id={}", c.network, c.title, when(c.last_activity), c.id);
        if let Some(s) = r.snippet.as_ref().filter(|s| !s.is_empty()) {
            line.push_str("\n    ");
            line.push_str(&snippet(s, &[], 110));
        }
        line
    }

    pub fn chats(&self, limit: i64, unread_only: bool, source: Option<&str>, network: Option<&str>, query: Option<&str>) -> Res<String> {
        let filtered = unread_only || network.is_some() || query.is_some();
        let (mut rows, errors) = self.chat_rows(source, network, if filtered { limit.max(100) } else { limit });
        if unread_only {
            rows.retain(|r| r.candidate.unread > 0);
        }
        if let Some(q) = query.filter(|q| !q.is_empty()) {
            let cands: Vec<ChatCandidate> = rows.iter().map(|r| r.candidate.clone()).collect();
            let ranked: Vec<_> = matcher::rank(q, &cands).into_iter().filter(|r| r.1 >= 40).collect();
            let mut by_id: HashMap<String, ChatRow> = HashMap::new();
            for r in &rows {
                by_id.entry(r.candidate.id.clone()).or_insert_with(|| r.clone());
            }
            let hits: Vec<ChatRow> = ranked.iter().filter_map(|(c, _)| by_id.get(&c.id).cloned()).collect();
            if hits.is_empty() {
                let near: Vec<String> = matcher::closest(q, &cands, 5).iter().map(describe).collect();
                let first = format!(
                    "No chat title matched \"{q}\".{}",
                    if near.is_empty() { String::new() } else { format!(" Closest: {}", near.join("; ")) }
                );
                let mut out = vec![first, "To find messages by content or sender, use search.".into()];
                out.extend(errors);
                return Ok(out.join("\n"));
            }
            rows = hits;
        }
        let total = rows.len();
        rows.truncate(usize_of(limit));
        let shown = self.add_snippets(rows);
        let mut out: Vec<String> = shown.iter().map(Self::chat_line).collect();
        if shown.is_empty() {
            out = vec![if unread_only { "No unread chats.".into() } else { "(no chats)".into() }];
        }
        if total > shown.len() {
            out.push(format!("({} more; raise limit or pass query)", total - shown.len()));
        }
        out.extend(errors);
        Ok(out.join("\n"))
    }

    pub fn resolve_chat(&self, query: &str, strict: bool) -> Res<(ChatCandidate, Vec<ChatCandidate>)> {
        let q = query.trim();
        if q.is_empty() {
            return fail("chat is empty: pass a chat id from list_chats/search, or a chat name");
        }
        if is_imessage_chat(q)
            && let Ok(Some(c)) = self.imessage.chat(q) {
                let net = if c.service.is_empty() { "iMessage".to_string() } else { c.service.clone() };
                let mut cand = ChatCandidate::new(c.guid, c.title, net, c.last_activity);
                cand.unread = c.unread;
                return Ok((cand, vec![]));
            }
        if is_builtin_chat(q) {
            return self.builtin_chat(q).map(|(cand, _)| (cand, vec![]));
        }
        // The app's own prompts name a chat by its network id, which has no platform prefix.
        if !q.contains(' ')
            && let Some(id) = self.builtin_id_of(q) {
                return self.builtin_chat(&id).map(|(cand, _)| (cand, vec![]));
            }
        if q.contains(':') && !q.contains(' ')
            && let Ok(c) = self.client().and_then(|cl| cl.chat(q)) {
                let mut cand = ChatCandidate::new(
                    c.id.clone(),
                    c.title.clone().unwrap_or_else(|| c.id.clone()),
                    c.network.clone().unwrap_or_else(|| "Beeper".into()),
                    parse_iso(c.last_activity.as_deref()).unwrap_or(DISTANT_PAST),
                );
                cand.unread = c.unread_count.unwrap_or(0);
                return Ok((cand, vec![]));
            }
        let (rows, errors) = self.chat_rows(None, None, 200);
        let note = if errors.is_empty() { String::new() } else { format!(" {}", errors.join(" ")) };
        let cands: Vec<ChatCandidate> = rows.into_iter().map(|r| r.candidate).collect();
        match matcher::resolve(q, &cands, strict) {
            ChatMatch::Found(c, others) => Ok((c, others)),
            ChatMatch::Ambiguous(list) => fail(format!(
                "\"{q}\" matches several chats; retry with one id: {}{note}",
                list.iter().map(describe).collect::<Vec<_>>().join("; ")
            )),
            ChatMatch::None(closest) => {
                let near = if closest.is_empty() {
                    String::new()
                } else {
                    format!(" Closest: {}.", closest.iter().map(describe).collect::<Vec<_>>().join("; "))
                };
                fail(format!("No chat matched \"{q}\".{near} Use list_chats query=… or search to find it.{note}"))
            }
        }
    }

    pub fn read(&self, chat: &str, limit: i64) -> Res<String> {
        let (header, messages) = self.read_lines(chat, limit)?;
        let (kept, dropped) = cap_entries(messages, MAX_OUTPUT_CHARS, true);
        let mut lines = header;
        if dropped > 0 {
            lines.push(format!("(truncated: {dropped} older messages not shown; the output limit is {MAX_OUTPUT_CHARS} characters)"));
        }
        lines.extend(kept);
        Ok(lines.join("\n"))
    }

    /// The header lines and the message lines of a chat, oldest message first.
    fn read_lines(&self, chat: &str, limit: i64) -> Res<(Vec<String>, Vec<String>)> {
        let (c, others) = self.resolve_chat(chat, false)?;
        let unread = if c.unread > 0 { format!(" · {} unread", c.unread) } else { String::new() };
        let mut lines = vec![format!("{} [{}] id={}{unread}", c.title, c.network, c.id)];
        if !others.is_empty() {
            lines.push(format!("(also matched: {})", others.iter().map(describe).collect::<Vec<_>>().join("; ")));
        }
        let head = lines.len();
        let split = move |mut lines: Vec<String>| {
            let messages = lines.split_off(head);
            Ok((lines, messages))
        };
        if is_imessage_chat(&c.id) {
            let msgs = self.imessage.messages(&c.id, limit, 0)?;
            for m in &msgs {
                let files: String = m
                    .attachments
                    .iter()
                    .map(|a| format!(" [{}: {}]", if a.mime_type.is_empty() { "file" } else { &a.mime_type }, a.filename))
                    .collect();
                lines.push(format!("{}  {}: {}{files}", when(m.date), speaker(&m.sender_name), body_lines(&cap_body(&m.text, MAX_BODY_CHARS))));
            }
            if msgs.is_empty() {
                lines.push("(no messages)".into());
            }
            return split(lines);
        }
        if is_builtin_chat(&c.id) {
            lines.extend(self.builtin_messages(&c.id, limit)?);
            return split(lines);
        }
        let mut items = self.client()?.messages(&c.id)?.items;
        items.sort_by_key(|m| parse_iso(m.timestamp.as_deref()).unwrap_or(DISTANT_PAST));
        let empty = items.is_empty();
        let skip = items.len().saturating_sub(usize_of(limit));
        for m in items.iter().skip(skip) {
            let who = if m.is_sender.unwrap_or(false) { "me" } else { m.sender_name.as_deref().unwrap_or("?") };
            let files: String = m
                .attachments
                .iter()
                .flatten()
                .map(|a| format!(" [{}: {}]", a.kind.as_deref().unwrap_or("file"), a.file_name.as_deref().unwrap_or("attachment")))
                .collect();
            let at = parse_iso(m.timestamp.as_deref()).map(when).unwrap_or_else(|| "?".into());
            lines.push(format!("{at}  {}: {}{files}", speaker(who), body_lines(&cap_body(m.text.as_deref().unwrap_or(""), MAX_BODY_CHARS))));
        }
        if empty {
            lines.push("(no messages)".into());
        }
        split(lines)
    }

    pub fn draft(&self, chat: &str, body: &str, created_by: &str) -> Res<String> {
        if body.trim().is_empty() {
            return fail("body is empty");
        }
        let chat_id = self.resolve_chat(chat, true)?.0.id;
        if is_imessage_chat(&chat_id) {
            let Some(c) = self.imessage.chat(&chat_id)? else { return fail(format!("no iMessage chat {chat_id}")) };
            let item = self.store()?.enqueue_draft(&Draft {
                account_id: "imessage".into(),
                conversation_id: chat_id.clone(),
                conversation_external_id: chat_id.clone(),
                conversation_title: c.title.clone(),
                network: Some("iMessage".into()),
                body: body.into(),
                created_by: created_by.into(),
                envelope: None,
            })?;
            return Ok(format!("Queued draft {} [pending] to iMessage · {}. Not sent: the user approves it in Birdsong's Drafts.", item.id, c.title));
        }
        if is_builtin_chat(&chat_id) {
            let (cand, conv) = self.builtin_chat(&chat_id)?;
            let platform = builtin::parse_chat_id(&chat_id).and_then(|(k, _)| builtin::name(k)).unwrap_or("chat");
            // The same ids the app's own drafts use, so its approve path finds the
            // conversation and hands it to this account's connector.
            let item = self.store()?.enqueue_draft(&Draft {
                account_id: conv.account_id.clone(),
                conversation_id: conv.id.clone(),
                conversation_external_id: conv.external_id.clone(),
                conversation_title: conv.title.clone(),
                network: Some(platform.into()),
                body: body.into(),
                created_by: created_by.into(),
                envelope: None,
            })?;
            return Ok(format!("Queued draft {} [pending] to {} · {}. Not sent: the user approves it in Birdsong's Drafts.", item.id, cand.network, cand.title));
        }
        let c = self.client()?.chat(&chat_id)?;
        let net = c.network.clone().unwrap_or_else(|| "?".into());
        let title = c.title.clone().unwrap_or_else(|| chat_id.clone());
        let item = self.store()?.enqueue_draft(&Draft {
            account_id: "beeper".into(),
            conversation_id: chat_id.clone(),
            conversation_external_id: chat_id.clone(),
            conversation_title: title.clone(),
            network: Some(net.clone()),
            body: body.into(),
            created_by: created_by.into(),
            envelope: None,
        })?;
        Ok(format!("Queued draft {} [pending] to {net} · {title}. Not sent: the user approves it in Birdsong's Drafts.", item.id))
    }

    pub fn draft_email(&self, account: Option<&str>, to: &[String], cc: &[String], subject: &str, body: &str, created_by: &str) -> Res<String> {
        let acct = self.sending_account(account)?;
        if to.is_empty() {
            return fail("to is empty: pass at least one recipient address");
        }
        if subject.chars().any(char::is_control) {
            return fail("subject must be one line, with no control characters");
        }
        let bad: Vec<String> = to.iter().chain(cc).filter(|a| !valid_address(a)).cloned().collect();
        if !bad.is_empty() {
            return fail(format!("not email addresses: {}. Look the address up with search first.", bad.join(", ")));
        }
        let env = MailEnvelope { to: to.to_vec(), cc: cc.to_vec(), subject: subject.into(), in_reply_to: None, references: vec![] };
        self.queue_email(&acct, env, body, created_by)
    }

    fn sending_account(&self, account: Option<&str>) -> Res<AccountConfig> {
        let all = self.mail_accounts(account)?;
        if account.is_none_or(str::is_empty) && all.len() > 1 {
            return fail(format!("pass account: one of {}", all.iter().map(|a| format!("{} ({})", a.id, a.address)).collect::<Vec<_>>().join(", ")));
        }
        let Some(acct) = all.into_iter().next() else { return fail("no mail account is set up") };
        if acct.smtp.is_none() {
            return fail(format!("{} cannot send (no SMTP settings); pick another account", acct.address));
        }
        Ok(acct)
    }

    pub fn draft_reply(&self, account: Option<&str>, uid: Option<i64>, message_id: Option<&str>, body: &str, reply_all: bool, created_by: &str) -> Res<String> {
        let (acct, uid, m) = self.fetch_one(account, uid, message_id)?;
        if acct.smtp.is_none() {
            return fail(format!("{} cannot send (no SMTP settings)", acct.address));
        }
        let e = mime::parse(&m.source);
        let mine = birdsong_mail::connector::account_addresses(&acct);
        let (to, cc) = match birdsong_mail::connector::reply_targets(&e, &mine, reply_all) {
            Some(found) => found,
            // A mail the user sent only to themselves: reply to the same place.
            None => (e.addresses("to").into_iter().map(|a| a.address).collect(), vec![]),
        };
        if to.is_empty() {
            return fail(format!("could not work out who to reply to for uid {uid}; use draft_email with explicit to"));
        }
        let subj = e.subject().unwrap_or_default();
        let subject = if subj.to_lowercase().starts_with("re:") { subj } else { format!("Re: {subj}") };
        let mid = e.message_id();
        let mut refs = e.references();
        refs.extend(mid.clone());
        let refs: Vec<String> = refs.iter().skip(refs.len().saturating_sub(10)).cloned().collect();
        let env = MailEnvelope { to, cc, subject, in_reply_to: mid, references: refs };
        self.queue_email(&acct, env, body, created_by)
    }

    fn queue_email(&self, acct: &AccountConfig, env: MailEnvelope, body: &str, created_by: &str) -> Res<String> {
        if body.trim().is_empty() {
            return fail("body is empty");
        }
        let to = join(&env.to, ", ");
        let title = format!("{} → {to}", env.subject);
        let cc = if env.cc.is_empty() { String::new() } else { format!(" cc {}", join(&env.cc, ", ")) };
        let subject = env.subject.clone();
        let conversation_id = env.in_reply_to.clone().unwrap_or_else(|| format!("new-{}", uuid::Uuid::new_v4().to_string().to_uppercase()));
        let item = self.store()?.enqueue_draft(&Draft {
            account_id: acct.id.clone(),
            conversation_id,
            conversation_external_id: env.in_reply_to.clone().unwrap_or_default(),
            conversation_title: title,
            network: Some("Mail".into()),
            body: body.into(),
            created_by: created_by.into(),
            envelope: Some(env),
        })?;
        Ok(format!(
            "Queued draft {} [pending] email from {} to {to}{cc}, subject \"{subject}\". Not sent: the user approves it in Birdsong's Drafts.",
            item.id, acct.address
        ))
    }

    pub fn mark_read(&self, targets: &[String], all: bool, source: Option<&str>) -> Res<String> {
        if !all && targets.is_empty() {
            return fail("pass chats (ids or names from list_chats)");
        }
        let source = source.map(str::to_lowercase);
        let platform = source.as_deref().and_then(builtin::platform_of);
        let kind = match source.as_deref() {
            None | Some("" | "all") => None,
            Some("mail" | "email") => Some(AccountKind::Email),
            Some("chats" | "chat") => Some(AccountKind::Matrix),
            Some(_) if platform.is_some() => Some(AccountKind::Matrix),
            Some(other) => return fail(format!("source must be all, chats, mail or a platform name, not {other}")),
        };
        let s = self.store()?;
        // Marking read sends receipts to other people: never widen a narrow request.
        let accounts = builtin::accounts();
        let on_platform = |id: &str, want: ConfigKind| {
            s.conversation_meta(id).ok().flatten().is_some_and(|c| accounts.get(&c.account_id).is_some_and(|a| a.kind == want))
        };
        let mut unread = s.unread_conversations(kind, None)?;
        if let Some(p) = platform {
            unread.retain(|u| on_platform(&u.id, p));
        }
        let mut found: Vec<birdsong_core::UnreadConversation> = vec![];
        let mut missed: Vec<String> = vec![];
        if all {
            found = unread;
        } else {
            let cands: Vec<ChatCandidate> = unread
                .iter()
                .map(|u| {
                    let mut c = ChatCandidate::new(u.id.clone(), u.title.clone(), if u.kind == AccountKind::Email { "Mail" } else { "chat" }, DISTANT_PAST);
                    c.unread = u.unread;
                    c
                })
                .collect();
            for t in targets {
                let parsed = builtin::parse_chat_id(t);
                let lookup = parsed.map_or_else(|| t.clone(), |(_, id)| id.to_string());
                let mut matched = s.unread_conversations(kind, Some(std::slice::from_ref(&lookup)))?;
                if let Some(p) = platform.or(parsed.map(|(k, _)| k)) {
                    matched.retain(|u| on_platform(&u.id, p));
                }
                if matched.is_empty()
                    && let ChatMatch::Found(c, _) = matcher::resolve(t, &cands, true)
                        && let Some(u) = unread.iter().find(|u| u.id == c.id) {
                            matched = vec![u.clone()];
                        }
                if matched.is_empty() {
                    missed.push(t.clone());
                }
                for u in matched {
                    if !found.iter().any(|f| f.id == u.id) {
                        found.push(u);
                    }
                }
            }
        }
        let mut out = if found.is_empty() {
            "Nothing marked: no unread conversation matched.".to_string()
        } else {
            let ids: Vec<String> = found.iter().map(|f| f.id.clone()).collect();
            read_requests::enqueue(&ids, &paths::support_dir())?;
            let names = found.iter().take(12).map(|f| format!("{} ({})", f.title, f.unread)).collect::<Vec<_>>().join(", ");
            let more = if found.len() > 12 { format!(" and {} more", found.len() - 12) } else { String::new() };
            format!("Marked {} conversation{} as read in Birdsong: {names}{more}.", found.len(), if found.len() == 1 { "" } else { "s" })
        };
        if !missed.is_empty() {
            out.push_str(&format!(" Not marked (already read, not synced into Birdsong, or no single match): {}.", missed.join(", ")));
        }
        Ok(out)
    }

    pub fn outbox(&self, pending_only: bool, limit: i64) -> Res<String> {
        let items = self.store()?.outbox(if pending_only { Some(OutboxStatus::Pending) } else { None })?;
        if items.is_empty() {
            return Ok(if pending_only { "No pending drafts.".into() } else { "(outbox empty)".into() });
        }
        let limit = usize_of(limit);
        let lines: Vec<String> = items
            .iter()
            .take(limit)
            .map(|i| {
                let mut line = format!("{}  [{}]  {} · {}", i.id, i.status.as_str(), i.network.as_deref().unwrap_or("?"), i.conversation_title);
                if let Some(env) = i.envelope.as_ref().filter(|e| !e.cc.is_empty()) {
                    line.push_str(&format!("  cc {}", env.cc.join(", ")));
                }
                line.push_str("\n    ");
                line.push_str(&body_lines(&cap_body(&i.body, MAX_BODY_CHARS)));
                if let Some(e) = &i.error {
                    line.push_str(&format!("\n    error: {e}"));
                }
                line
            })
            .collect();
        let (mut lines, dropped) = cap_entries(lines, MAX_OUTPUT_CHARS, false);
        let older = items.len().saturating_sub(limit);
        if dropped > 0 {
            lines.push(format!("(truncated: {} older drafts not shown; the output limit is {MAX_OUTPUT_CHARS} characters)", dropped + older));
        } else if older > 0 {
            lines.push(format!("({older} older; raise limit)"));
        }
        Ok(lines.join("\n"))
    }

    pub fn approve(&self, _id: &str) -> Res<String> {
        fail("approve is not available from the CLI: drafts are approved only in Birdsong's Drafts, so nothing is ever sent from here")
    }

    pub fn reject(&self, id: &str) -> Res<String> {
        self.store()?.reject_draft(id, "user")?;
        Ok(format!("rejected {id}"))
    }

    pub fn events(&self, days: i64) -> Res<String> {
        let links = calendar::links(&paths::support_dir());
        let access = calendar::access();
        if access != Access::Granted && links.is_empty() {
            return fail("no calendar is connected; open Birdsong › Calendar and link Google, Outlook or the Calendar app");
        }
        let now_ms = format::now_ms();
        let start_day = format::local(now_ms).map(|d| d.date_naive());
        let start = start_day.and_then(crate::tz::midnight).unwrap_or(now_ms);
        let end = u64::try_from(days.max(1))
            .ok()
            .and_then(|d| start_day?.checked_add_days(Days::new(d)))
            .and_then(crate::tz::midnight)
            .unwrap_or(start);
        let tokens = &self.calendar_tokens;
        let (mut events, (remote, errors)) = std::thread::scope(|s| {
            let remote = s.spawn(|| calendar::remote_events(&links, start, end, tokens));
            let local = calendar::local_events(access, start, end);
            (local, remote.join().unwrap_or_else(|_| (vec![], vec!["calendars: read failed".into()])))
        });
        let key = |e: &calendar::CalendarEvent| format!("{}|{}", e.title.to_lowercase(), e.start / 60_000);
        let mut seen: HashSet<String> = events.iter().map(key).collect();
        events.extend(remote.into_iter().filter(|e| seen.insert(key(e))));
        events.sort_by_key(|e| e.start);
        let fmt = |ms: i64, f: &str| format::local(ms).map(|d| d.format(f).to_string()).unwrap_or_default();
        let mut lines: Vec<String> = events
            .iter()
            .map(|e| {
                let day = fmt(e.start, "%a %b %-d");
                let at = if e.all_day {
                    format!("{day} all day")
                } else {
                    format!("{day} {}–{}", fmt(e.start, "%-I:%M %p"), fmt(e.end, "%-I:%M %p"))
                };
                let mut line = format!("{at}  {}  [{}]", e.title, e.calendar);
                if let Some(loc) = e.location.as_ref().filter(|l| !l.is_empty()) {
                    line.push_str(&format!("  @ {loc}"));
                }
                line
            })
            .collect();
        if lines.is_empty() {
            lines = vec![format!("No events in the next {days} days.")];
        }
        lines.extend(errors.iter().map(|e| format!("(could not read {e})")));
        Ok(lines.join("\n"))
    }

    pub fn mail_accounts(&self, filter: Option<&str>) -> Res<Vec<AccountConfig>> {
        let cfg = Self::config()?;
        let all: Vec<AccountConfig> = cfg.accounts.into_iter().filter(|a| a.kind == ConfigKind::Imap).collect();
        let f = filter.map(|f| f.to_lowercase().trim().to_string()).unwrap_or_default();
        if f.is_empty() || f == "all" {
            return Ok(all);
        }
        let exact: Vec<AccountConfig> = all
            .iter()
            .filter(|a| a.id.to_lowercase() == f || a.address.to_lowercase() == f || a.label.to_lowercase() == f)
            .cloned()
            .collect();
        if !exact.is_empty() {
            return Ok(exact);
        }
        let hit: Vec<AccountConfig> = all
            .iter()
            .filter(|a| a.id.to_lowercase().contains(&f) || a.address.to_lowercase().contains(&f) || a.label.to_lowercase().contains(&f))
            .cloned()
            .collect();
        if hit.is_empty() {
            return fail(format!(
                "no mail account matches \"{f}\"; accounts: {}",
                all.iter().map(|a| format!("{} ({})", a.id, a.address)).collect::<Vec<_>>().join(", ")
            ));
        }
        Ok(hit)
    }

    fn open(&self, acct: &AccountConfig) -> Res<ImapClient> {
        Self::open_with(acct, &self.creds.resolver(acct))
    }

    fn open_with(acct: &AccountConfig, creds: &CredentialResolver) -> Res<ImapClient> {
        let Some(imap) = acct.imap.as_ref() else { return fail(format!("{} has no IMAP settings", acct.address)) };
        let auth = oauth::imap_auth(creds)?;
        let local = matches!(imap.host.as_str(), "127.0.0.1" | "localhost" | "::1");
        let tls = !(local && std::env::var("BIRDSONG_IMAP_INSECURE_LOCAL").is_ok_and(|v| v == "1"));
        let mut c = ImapClient::connect(&imap.host, imap.port_or(993), tls)?;
        match &auth.secret {
            Secret::AccessToken(t) => c.authenticate_oauth(&auth.username, t)?,
            Secret::Password(p) => c.login(&auth.username, p)?,
        }
        c.select(acct.mailbox.as_deref().unwrap_or("INBOX"))?;
        Ok(c)
    }

    pub fn clean_mail_text(text: &str) -> String {
        let mut raw = text.to_string();
        for (k, v) in [
            ("&zwnj;", ""),
            ("&nbsp;", " "),
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&#39;", "'"),
            ("\u{200C}", ""),
            ("\u{00A0}", " "),
            ("\u{034F}", ""),
            ("&amp;", "&"),
        ] {
            raw = raw.replace(k, v);
        }
        let lines: Vec<&str> = raw
            .split(['\n', '\r', '\u{0B}', '\u{0C}', '\u{85}', '\u{2028}', '\u{2029}'])
            .map(|l| l.trim_matches(|c: char| c.is_whitespace()))
            .collect();
        lines.split(|l| l.is_empty()).filter(|g| !g.is_empty()).map(|g| g.join("\n")).collect::<Vec<_>>().join("\n\n")
    }

    fn wants_apple_mail(account: Option<&str>) -> Option<bool> {
        let has = Self::config().ok()?.accounts.iter().any(|a| a.kind == ConfigKind::Applemail);
        if !has {
            return None;
        }
        let f = account.map(|f| f.trim().to_lowercase()).unwrap_or_default();
        Some(f.is_empty() || f == "all" || f == "applemail" || f == "apple mail" || f == "mail")
    }

    fn apple_mail_block(limit: i64, unread_only: bool) -> Vec<String> {
        let header = "## account=applemail  Apple Mail (read with read_mail message_id=…)".to_string();
        let reader = birdsong_mail::applemail::Reader::new(birdsong_mail::applemail::default_root());
        match reader.inbox_recent(limit, unread_only) {
            Ok(rows) if rows.is_empty() => vec![format!("{header}\n{}", if unread_only { "(no unread)" } else { "(empty)" })],
            Ok(rows) => {
                let mut block = vec![header];
                for r in rows {
                    let date = chrono::DateTime::from_timestamp(r.received, 0)
                        .map(|d| d.with_timezone(&chrono::Local).format("%a %b %-d %H:%M").to_string())
                        .unwrap_or_default();
                    let from = if r.sender_name.trim().is_empty() { r.sender.clone() } else { format!("{} <{}>", r.sender_name, r.sender) };
                    let subject = if r.subject.is_empty() { "(no subject)".to_string() } else { r.subject.clone() };
                    let mid = r.message_id.clone().unwrap_or_default();
                    let mut line = format!("{}{date} · {from} — {subject} · message_id={mid}", if r.read { "" } else { "● " });
                    let preview = snippet(&r.summary, &[], 110);
                    if !preview.is_empty() {
                        line.push_str("\n    ");
                        line.push_str(&preview);
                    }
                    block.push(line);
                }
                block
            }
            Err(e) => vec![format!("{header}\nerror: {e}")],
        }
    }

    pub fn mail(&self, account: Option<&str>, limit: i64, unread_only: bool) -> Res<String> {
        let mut out = vec![];
        let apple = Self::wants_apple_mail(account);
        let only_apple = apple == Some(true) && account.is_some_and(|f| matches!(f.trim().to_lowercase().as_str(), "applemail" | "apple mail" | "mail"));
        if apple == Some(true) {
            out.extend(Self::apple_mail_block(limit, unread_only));
        }
        let imap = if only_apple { vec![] } else if apple == Some(true) { self.mail_accounts(account).unwrap_or_default() } else { self.mail_accounts(account)? };
        let jobs: Vec<(std::sync::Arc<CredentialResolver>, AccountConfig)> = imap.into_iter().map(|a| (self.creds.resolver(&a), a)).collect();
        let blocks: Vec<Vec<String>> = std::thread::scope(|s| {
            let running: Vec<_> = jobs.iter().map(|(creds, acct)| s.spawn(move || Self::mail_block(acct, creds, limit, unread_only))).collect();
            running.into_iter().map(|h| h.join().unwrap_or_else(|_| vec!["error: mail read failed".into()])).collect()
        });
        out.extend(blocks.into_iter().flatten());
        Ok(if out.is_empty() { "(no mail accounts set up)".into() } else { out.join("\n") })
    }

    fn mail_block(acct: &AccountConfig, creds: &CredentialResolver, limit: i64, unread_only: bool) -> Vec<String> {
        let header = format!("## account={}  {}", acct.id, acct.address);
        let r = (|| -> Res<Vec<String>> {
            let mut c = Self::open_with(acct, creds)?;
            let total = c.exists;
            if total <= 0 {
                c.logout();
                return Ok(vec![format!("{header}\n(empty)")]);
            }
            let mut msgs = if unread_only {
                let mut uids = c.uid_search("UNSEEN")?;
                uids.sort_unstable();
                let newest: Vec<u32> = uids.iter().rev().take(usize_of(limit)).filter_map(|u| u32::try_from(*u).ok()).rev().collect();
                if newest.is_empty() { vec![] } else { c.peek(&uid_set(&newest), true)? }
            } else {
                let first = total.saturating_sub(limit).saturating_add(1).max(1);
                c.peek(&format!("{first}:{total}"), false)?
            };
            msgs.sort_by_key(|m| std::cmp::Reverse(m.uid));
            msgs.truncate(usize_of(limit));
            let mut parsed: Vec<(Peeked, mime::ParsedEmail)> = msgs
                .into_iter()
                .map(|m| {
                    let e = mime::parse(&m.source());
                    (m, e)
                })
                .collect();
            let refetch: Vec<u32> = parsed
                .iter()
                .filter(|(m, _)| m.truncated() && m.size.is_none_or(|s| s <= FULL_FETCH_CAP))
                .filter(|(_, e)| Self::clean_mail_text(&e.text).is_empty() || e.html.as_deref().is_some_and(unclosed_html))
                .filter_map(|(m, _)| u32::try_from(m.uid).ok())
                .collect();
            if !refetch.is_empty() {
                let mut sorted = refetch;
                sorted.sort_unstable();
                for full in c.fetch(&uid_set(&sorted), true)? {
                    if let Some(slot) = parsed.iter_mut().find(|(m, _)| m.uid == full.uid) {
                        slot.1 = mime::parse(&full.source);
                    }
                }
            }
            c.logout();
            let mut block = vec![header.clone()];
            for (m, e) in &parsed {
                let seen = m.flags.iter().any(|f| f == "\\Seen");
                if unread_only && seen {
                    continue;
                }
                let from = e
                    .from()
                    .map(|a| match &a.name {
                        Some(n) => format!("{n} <{}>", a.address),
                        None => a.address.clone(),
                    })
                    .unwrap_or_else(|| "?".into());
                let date = e.date_millis.map(when).unwrap_or_default();
                let subject = e.subject().unwrap_or_else(|| "(no subject)".into());
                let mut line = format!("{}uid {} · {date} · {from} — {subject}", if seen { "" } else { "● " }, m.uid);
                let preview = snippet(&Self::clean_mail_text(&e.text), &[], 110);
                if !preview.is_empty() {
                    line.push_str("\n    ");
                    line.push_str(&preview);
                }
                block.push(line);
            }
            if block.len() == 1 {
                block.push(if unread_only { "(no unread)".into() } else { "(empty)".into() });
            }
            Ok(block)
        })();
        r.unwrap_or_else(|e| vec![format!("{header}\nerror: {e}")])
    }

    pub fn fetch_one(&self, account: Option<&str>, uid: Option<i64>, message_id: Option<&str>) -> Res<(AccountConfig, i64, FetchedMessage)> {
        let accounts = self.mail_accounts(account)?;
        if accounts.is_empty() {
            return fail("no mail account is set up");
        }
        let mid = message_id.map(str::trim).unwrap_or("");
        let uid = uid.filter(|u| *u > 0);
        if let Some(uid) = uid {
            if accounts.len() > 1 && mid.is_empty() {
                return fail(format!(
                    "uid is per account; pass account too (the account=… line above it in list_mail): {}",
                    accounts.iter().map(|a| a.id.clone()).collect::<Vec<_>>().join(", ")
                ));
            }
            if let [acct] = accounts.as_slice() {
                let mut c = self.open(acct)?;
                let msgs = c.fetch(&uid.to_string(), true)?;
                c.logout();
                let Some(m) = msgs.into_iter().next() else {
                    return fail(format!(
                        "uid {uid} not found in {} ({}); run list_mail account={} for current uids",
                        acct.id, acct.address, acct.id
                    ));
                };
                return Ok((acct.clone(), uid, m));
            }
        }
        if mid.is_empty() {
            return fail("pass account + uid (from list_mail) or message_id (from search)");
        }
        let mut order: Vec<&AccountConfig> = accounts.iter().collect();
        if let Ok(store) = self.store() {
            order.sort_by_key(|a| !matches!(store.message(&Store::identifier(&[&a.id, mid])), Ok(Some(_))));
        }
        for acct in order {
            let Ok(mut c) = self.open(acct) else { continue };
            let found = c.search_message_id(mid).ok().and_then(|v| v.into_iter().max());
            if let Some(found) = found
                && let Some(m) = c.fetch(&found.to_string(), true).ok().and_then(|v| v.into_iter().next()) {
                    c.logout();
                    return Ok((acct.clone(), found, m));
                }
            c.logout();
        }
        fail(format!("message_id {mid} is not in any inbox (it may be archived or in another folder)"))
    }

    pub fn read_mail(&self, account: Option<&str>, uid: Option<i64>, message_id: Option<&str>) -> Res<String> {
        const MAX_CHARS: usize = 8000;
        let mid = message_id.map(str::trim).filter(|m| !m.is_empty());
        let apple_first = account.is_some_and(|f| matches!(f.trim().to_lowercase().as_str(), "applemail" | "apple mail"));
        let fetched = if apple_first { None } else { Some(self.fetch_one(account, uid, message_id)) };
        let (acct, uid, m) = match fetched {
            Some(Ok(v)) => v,
            other => {
                if let (Some(mid), Some(true)) = (mid, Self::wants_apple_mail(None)) {
                    let reader = birdsong_mail::applemail::Reader::new(birdsong_mail::applemail::default_root());
                    if let Ok(Some((row, _, Some(src)))) = reader.find(mid) {
                        let e = mime::parse(&src);
                        let mut lines = vec![
                            format!("account=applemail message_id={}{}", row.message_id.unwrap_or_default(), if row.read { "" } else { " · unread" }),
                            format!("From: {}", e.from().map(|a| format!("{} <{}>", a.display_name(), a.address)).unwrap_or_else(|| row.sender.clone())),
                            format!("To: {}", e.addresses("to").into_iter().map(|a| a.address).collect::<Vec<_>>().join(", ")),
                            format!("Subject: {}", e.subject().unwrap_or(row.subject)),
                            String::new(),
                        ];
                        let text = Self::clean_mail_text(&e.text);
                        let g: Vec<&str> = text.graphemes(true).collect();
                        lines.push(g.iter().take(MAX_CHARS).copied().collect());
                        return Ok(lines.join("\n"));
                    }
                }
                match other {
                    Some(Err(e)) => return Err(e),
                    _ => return fail(format!("message_id {} is not in Apple Mail's inbox or sent folders", mid.unwrap_or("?"))),
                }
            }
        };
        let e = mime::parse(&m.source);
        let unread = if m.flags.iter().any(|f| f == "\\Seen") { "" } else { " · unread" };
        let mut lines = vec![
            format!("account={} uid={uid}{unread}", acct.id),
            format!("From: {}", e.from().map(|a| format!("{} <{}>", a.display_name(), a.address)).unwrap_or_else(|| "?".into())),
            format!("To: {}", e.addresses("to").into_iter().map(|a| a.address).collect::<Vec<_>>().join(", ")),
        ];
        let cc: Vec<String> = e.addresses("cc").into_iter().map(|a| a.address).collect();
        if !cc.is_empty() {
            lines.push(format!("Cc: {}", cc.join(", ")));
        }
        lines.push(format!("Subject: {}", e.subject().unwrap_or_default()));
        lines.push(format!("Date: {}", e.date_millis.map(when).or_else(|| e.header("date").map(str::to_string)).unwrap_or_default()));
        if !e.attachments.is_empty() {
            lines.push(format!(
                "Attachments: {}",
                e.attachments.iter().map(|a| format!("{} ({}, {} B)", a.filename, a.mime_type, a.size)).collect::<Vec<_>>().join("; ")
            ));
        }
        lines.push(String::new());
        let text = Self::clean_mail_text(&e.text);
        let g: Vec<&str> = text.graphemes(true).collect();
        lines.push(g.iter().take(MAX_CHARS).copied().collect());
        if g.len() > MAX_CHARS {
            lines.push(format!("… ({} more characters cut)", g.len() - MAX_CHARS));
        }
        Ok(lines.join("\n"))
    }

    pub fn search(&self, query: &str, source: Option<&str>, limit: i64) -> Res<String> {
        let q = query.trim();
        if q.is_empty() {
            return fail("query is empty: pass words, a sender name, or an email address");
        }
        let want = source.unwrap_or("all").to_lowercase();
        let want_platform = builtin::platform_of(&want);
        let want_mail = want != "chats" && want != "chat" && want_platform.is_none();
        let want_chats = want != "mail" && want != "email";
        let accounts = builtin::accounts();
        let terms = format::search_terms(q);
        let mut hits: Vec<(i64, String)> = vec![];
        let mut errors = vec![];
        // A filter runs after the ranked search, so a narrow one reads more hits.
        let narrow = want_platform.is_some() || !want_mail || !want_chats;
        let fetch = if narrow { limit.saturating_mul(3).max(300) } else { limit.saturating_mul(3) };
        match self.store().and_then(|s| Ok(s.search(q, fetch)?)) {
            Ok(found) => {
                for h in found {
                    let m = &h.message;
                    let is_mail = h.conversation_kind == AccountKind::Email;
                    if if is_mail { !want_mail } else { !want_chats } {
                        continue;
                    }
                    let own = accounts.get(&m.account_id).filter(|_| !is_mail);
                    if want_platform.is_some_and(|k| own.is_none_or(|a| a.kind != k)) {
                        continue;
                    }
                    let who = if m.outbound {
                        "me".to_string()
                    } else if m.sender_name.is_empty() {
                        m.sender_handle.clone()
                    } else {
                        m.sender_name.clone()
                    };
                    let text = match &m.subject {
                        Some(s) if is_mail => format!("{s} — {}", m.body),
                        _ => m.body.clone(),
                    };
                    let body = snippet(&text, &terms, 120);
                    if is_mail {
                        let from = if m.outbound {
                            "me".to_string()
                        } else if m.sender_handle.contains('@') && !m.sender_name.is_empty() && m.sender_name != m.sender_handle {
                            format!("{} <{}>", m.sender_name, m.sender_handle)
                        } else {
                            who
                        };
                        hits.push((
                            m.sent_at,
                            format!(
                                "mail · {} · {} · {from}\n    {body}\n    → read_mail account={} message_id={}",
                                h.account_label,
                                when(m.sent_at),
                                m.account_id,
                                m.external_id
                            ),
                        ));
                    } else if let Some(a) = own {
                        hits.push((
                            m.sent_at,
                            format!(
                                "chat · [{}] {} · {} · {who}\n    {body}\n    → read_chat chat={}",
                                a.network,
                                h.conversation_title,
                                when(m.sent_at),
                                builtin::chat_id(a.kind, &m.conversation_id)
                            ),
                        ));
                    } else {
                        hits.push((
                            m.sent_at,
                            format!(
                                "chat · {} · {} · {who}\n    {body}\n    → read_chat chat={}",
                                h.conversation_title,
                                when(m.sent_at),
                                h.conversation_external_id
                            ),
                        ));
                    }
                }
            }
            Err(e) => errors.push(format!("(Birdsong store unavailable: {e})")),
        }
        if want_chats && want_platform.is_none() {
            match self.imessage.search(q, limit) {
                Ok(found) => {
                    if !found.is_empty() {
                        let mut guids: Vec<String> = found.iter().map(|m| m.chat_guid.clone()).collect();
                        guids.sort_unstable();
                        guids.dedup();
                        let titles = self.imessage.titles(&guids).unwrap_or_default();
                        for m in found {
                            let title = titles.get(&m.chat_guid).cloned().unwrap_or_else(|| m.chat_guid.clone());
                            hits.push((
                                m.date,
                                format!(
                                    "chat · [iMessage] {title} · {} · {}\n    {}\n    → read_chat chat={}",
                                    when(m.date),
                                    m.sender_name,
                                    snippet(&m.text, &terms, 120),
                                    m.chat_guid
                                ),
                            ));
                        }
                    }
                }
                Err(e) => errors.push(format!("(iMessage unavailable: {e})")),
            }
        }
        hits.sort_by_key(|h| std::cmp::Reverse(h.0));
        let total = hits.len();
        let shown: Vec<String> = hits.into_iter().take(usize_of(limit)).map(|h| h.1).collect();
        if shown.is_empty() {
            let mut out = vec![format!(
                "No messages matched \"{q}\". Search covers mail and chats Birdsong has synced plus iMessage. Try fewer or different words, a first name, or list_chats query=… to match a chat title."
            )];
            out.extend(errors);
            return Ok(out.join("\n"));
        }
        let mut out = shown;
        if total > out.len() {
            out.push(format!("({} more; raise limit or add words)", total - out.len()));
        }
        out.extend(errors);
        Ok(out.join("\n"))
    }
}

/// Strict check for one bare `local@domain` address. Rejects whitespace, control characters (CR/LF),
/// display names, and list separators so one entry can never smuggle in a second recipient.
pub fn valid_address(a: &str) -> bool {
    if a.is_empty() || a.len() > 254 || a.chars().any(|c| c.is_control() || c.is_whitespace() || !c.is_ascii()) {
        return false;
    }
    let Some((local, domain)) = a.split_once('@') else { return false };
    if local.is_empty() || local.len() > 64 || local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return false;
    }
    if !local.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+/=?^_`{|}~.-".contains(c)) {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

#[cfg(test)]
mod address_tests {
    use super::valid_address;

    #[test]
    fn accepts_plain_addresses() {
        for a in ["a@b.co", "first.last+tag@mail.example.com", "o'brien@example.org"] {
            assert!(valid_address(a), "{a}");
        }
    }

    #[test]
    fn rejects_abuse() {
        for a in [
            "",
            "nope",
            "a@b",
            "@b.com",
            "a@",
            "a@@b.com",
            "a@b.com,evil@x.com",
            "a@b.com;evil@x.com",
            "a@b.com\nBcc: evil@x.com",
            "a@b.com\r",
            "a b@c.com",
            "Name <a@b.com>",
            "a@b.com>",
            "a@-b.com",
            "a@b..com",
            "..a@b.com",
            "\"a\"@b.com",
        ] {
            assert!(!valid_address(a), "{a:?}");
        }
    }
}
