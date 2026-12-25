use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, AccountKind, Connector, Context, Conversation, IncomingMessage, Millis, now_millis};
use birdsong_core::outbox::MailEnvelope;
use chrono::{Local, TimeZone, Timelike};
use parking_lot::Mutex;

pub const ACCOUNT_ID: &str = "birdsong-agent";
pub const THREAD: &str = "birdsong";
const NAME: &str = "Birdsong";
const TICK: Duration = Duration::from_secs(300);
const CHECK_GAP_MS: Millis = 90 * 60 * 1000;
const WAKE_HOURS: std::ops::Range<u32> = 8..23;
const QUIET: &str = "NOTHING";

/// The companion's persona. `user` is the user's first name, or "the user".
fn persona_for(user: &str) -> String {
    format!(
        "You are Birdsong, texting {user} in the Birdsong chat inside their inbox app. Your replies show up as texts from Birdsong, \
         so write like a sharp friend texting: short, casual, lowercase is fine, a few short lines at most, no markdown headings, \
         no bullet walls, no preamble. Name people. Ignore the Birdsong chat itself when you list chats; it's this conversation.\n\
         You can read everything and queue drafts, but you can't send: {user} approves drafts in Drafts to approve. \
         Never say you sent something. You can't mark anything read.\n\
         Skip newsletters, promos, verification codes and group chatter that isn't aimed at {user}. Never invent facts, plans or promises."
    )
}

fn persona() -> String {
    persona_for(&user())
}

fn user() -> String {
    crate::assistant::owner_or("the user")
}

pub struct Companion {
    account: Account,
    ctx: Mutex<Option<Context>>,
    busy: Arc<tokio::sync::Mutex<()>>,
}

pub fn connector() -> Arc<dyn Connector> {
    Arc::new(Companion {
        account: Account {
            id: ACCOUNT_ID.into(),
            kind: AccountKind::Matrix,
            label: NAME.into(),
            self_handle: "me".into(),
            color_hex: "#7C5CFF".into(),
        },
        ctx: Mutex::new(None),
        busy: Arc::new(tokio::sync::Mutex::new(())),
    })
}

pub fn is_companion(account_id: &str) -> bool {
    account_id == ACCOUNT_ID
}

pub fn checkins_enabled(store: &birdsong_core::Store) -> bool {
    store.sync_state(ACCOUNT_ID, "checkins").ok().flatten().as_deref() != Some("off")
}

pub fn set_checkins(store: &birdsong_core::Store, on: bool) {
    let _ = store.set_sync_state(ACCOUNT_ID, "checkins", if on { "on" } else { "off" });
}

fn message(body: &str, outbound: bool, read: bool) -> IncomingMessage {
    IncomingMessage {
        external_id: uuid::Uuid::new_v4().to_string(),
        thread_key: THREAD.into(),
        thread_title: NAME.into(),
        participants: vec![ACCOUNT_ID.into()],
        sender_name: if outbound { "me".into() } else { NAME.into() },
        sender_handle: if outbound { "me".into() } else { ACCOUNT_ID.into() },
        sent_at: now_millis(),
        body: body.into(),
        outbound,
        read,
        ..Default::default()
    }
}

fn clock(ms: Millis) -> String {
    Local.timestamp_millis_opt(ms).single().map(|d| d.format("%a %-d %b, %-I:%M %p").to_string()).unwrap_or_default()
}

pub fn brief_prompt(now: Millis) -> String {
    let user = user();
    format!(
        "It's {}. Morning check-in. Look at today's calendar (list_events), unread chats and mail that need {user} \
         (list_chats and list_mail with unread_only) and drafts waiting (list_outbox). Text {user} a short rundown: \
         what's on today, who's waiting on them (most important first, at most four), and one to three concrete things \
         to do next, like \"reply to Sam about friday, want me to draft it?\". If there's genuinely nothing, say so in one line.",
        clock(now)
    )
}

pub fn check_prompt(now: Millis, since: Millis) -> String {
    let user = user();
    format!(
        "It's {}. New messages have come in since {}. Look at what's new (list_chats and list_mail with unread_only) \
         and the next few hours of calendar (list_events). Text {user} only if something deserves an interruption: \
         a direct question or request that's waiting on them, something time-sensitive, or a meeting in the next two hours \
         worth prepping for. Suggest what to do about it, and offer to draft replies. Don't repeat anything you've already \
         told {user} in this chat unless it has become urgent. If nothing qualifies, answer with exactly {QUIET}.",
        clock(now),
        clock(since)
    )
}

pub fn chat_prompt(now: Millis, body: &str) -> String {
    format!("[{}] {body}", clock(now))
}

pub fn is_quiet(reply: &str) -> bool {
    let t = reply.trim().trim_matches(|c: char| c == '.' || c == '"' || c == '`').trim();
    t.is_empty() || t.eq_ignore_ascii_case(QUIET)
}

/// `keep_session` is true only for chat turns the user started. Automatic check-ins run without a session
/// file on disk, so they neither resume nor save one.
async fn turn(ctx: &Context, busy: &tokio::sync::Mutex<()>, prompt: String, keep_session: bool) -> Result<String, String> {
    let _guard = busy.lock().await;
    let resume = ctx.cursor("session").filter(|s| !s.is_empty() && keep_session);
    let persona = persona();
    let persona2 = persona.clone();
    let first = {
        let (p, r) = (prompt.clone(), resume.clone());
        tokio::task::spawn_blocking(move || crate::assistant::run_turn(&p, r.as_deref(), &persona, keep_session))
            .await
            .map_err(|e| e.to_string())?
    };
    let result = match first {
        Err(_) if resume.is_some() => tokio::task::spawn_blocking(move || crate::assistant::run_turn(&prompt, None, &persona2, keep_session))
            .await
            .map_err(|e| e.to_string())?,
        other => other,
    };
    let (text, sid) = result?;
    if let (true, Some(sid)) = (keep_session, sid) {
        ctx.set_cursor("session", &sid);
    }
    Ok(text)
}

fn cursor_ms(ctx: &Context, key: &str) -> Option<Millis> {
    ctx.cursor(key).and_then(|v| v.parse().ok())
}

impl Companion {
    async fn tick(&self, ctx: &Context) {
        if !checkins_enabled(&ctx.store) || std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some() || std::env::var_os("BIRDSONG_BENCH_OUT").is_some() {
            return;
        }
        let local = Local::now();
        if !WAKE_HOURS.contains(&local.hour()) {
            return;
        }
        let now = now_millis();
        let today = local.format("%Y-%m-%d").to_string();
        let prompt = if ctx.cursor("brief_day").as_deref() != Some(today.as_str()) {
            ctx.set_cursor("brief_day", &today);
            ctx.set_cursor("last_check", &now.to_string());
            ctx.set_cursor("session", "");
            brief_prompt(now)
        } else {
            let since = cursor_ms(ctx, "last_check").unwrap_or(now);
            if now - since < CHECK_GAP_MS || ctx.store.inbound_since(since, ACCOUNT_ID).unwrap_or(0) == 0 {
                return;
            }
            ctx.set_cursor("last_check", &now.to_string());
            check_prompt(now, since)
        };
        match turn(ctx, &self.busy, prompt, false).await {
            Ok(text) if !is_quiet(&text) => {
                ctx.deliver(message(&text, false, false));
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("companion check-in failed: {e}"),
        }
    }
}

#[async_trait]
impl Connector for Companion {
    fn account(&self) -> &Account {
        &self.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        *self.ctx.lock() = Some(ctx.clone());
        ctx.status(birdsong_core::ConnectorState::Live, None);
        if ctx.cursor("welcomed").is_none() {
            ctx.set_cursor("welcomed", "1");
            ctx.set_cursor("last_check", &now_millis().to_string());
            ctx.deliver(message(
                "hey, it's Birdsong. i'll text you here when something needs you: someone waiting on a reply, a meeting coming up, \
                 drafts to approve. text me anytime to ask about your messages or have me draft something.",
                false,
                false,
            ));
        }
        loop {
            self.tick(&ctx).await;
            tokio::time::sleep(TICK).await;
        }
    }

    async fn send(&self, _conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        let Some(ctx) = self.ctx.lock().clone() else { anyhow::bail!("Birdsong is still starting up") };
        ctx.deliver(message(body, true, true));
        let typing = message("…", false, true);
        let typing_id = typing.external_id.clone();
        ctx.deliver(typing);
        let (busy, prompt) = (self.busy.clone(), chat_prompt(now_millis(), body));
        tokio::spawn(async move {
            let reply = match turn(&ctx, &busy, prompt, true).await {
                Ok(text) => text,
                Err(e) => format!("couldn't think that through just now ({e}). try again in a bit?"),
            };
            ctx.redact(&typing_id);
            ctx.deliver(message(&reply, false, false));
        });
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub fn statuses(engine: &birdsong_core::Engine) -> Vec<birdsong_core::AccountStatus> {
    engine.statuses().into_iter().filter(|s| !is_companion(&s.account.id)).collect()
}

pub fn install(model: &gpui_kit::Entity<crate::model::Model>, cx: &mut gpui_kit::App) {
    let m = model.clone();
    cx.on_action(move |_: &ToggleCheckIns, cx| {
        let store = m.read(cx).store.clone();
        let on = !checkins_enabled(&store);
        set_checkins(&store, on);
        let text = if on { "Birdsong will text you check-ins" } else { "Birdsong check-ins are off" };
        m.update(cx, |_, cx| cx.emit(crate::model::ModelEvent::Toast(text.into())));
    });
}

gpui_kit::actions!(companion, [ToggleCheckIns]);

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn quiet_replies_are_recognised() {
        assert!(is_quiet("NOTHING"));
        assert!(is_quiet(" nothing. "));
        assert!(is_quiet("`NOTHING`"));
        assert!(!is_quiet("sam's waiting on you about friday"));
    }

    #[test]
    fn prompts_carry_times_and_the_quiet_word() {
        let p = check_prompt(1_800_000_000_000, 1_799_990_000_000);
        assert!(p.contains(QUIET));
        assert!(brief_prompt(1_800_000_000_000).contains("list_events"));
        assert!(chat_prompt(1_800_000_000_000, "what's up").ends_with("] what's up"));
    }

    #[test]
    fn persona_names_the_user() {
        assert!(persona_for("the user").starts_with("You are Birdsong, texting the user in the Birdsong chat"));
        let p = persona_for("Ana");
        assert!(p.contains("Ana approves drafts") && p.contains("aimed at Ana") && !p.contains("Chang"));
    }

    #[test]
    fn messages_are_threaded_into_one_chat() {
        let a = message("hi", true, true);
        let b = message("yo", false, false);
        assert_eq!(a.thread_key, b.thread_key);
        assert_eq!(b.sender_name, NAME);
        assert!(a.outbound && !b.outbound);
        assert_ne!(a.external_id, b.external_id);
    }

    #[test]
    fn turn_output_is_parsed() {
        let ok = r#"{"type":"result","is_error":false,"result":" hey there ","session_id":"abc"}"#;
        assert_eq!(crate::assistant::parse_turn(ok), Some(("hey there".into(), Some("abc".into()))));
        assert_eq!(crate::assistant::parse_turn(r#"{"is_error":true,"result":"x"}"#), None);
        assert_eq!(crate::assistant::parse_turn("not json"), None);
    }

    #[test]
    #[ignore]
    fn live_turns_keep_context() {
        let (a, sid) = crate::assistant::run_turn("Remember the word kumquat. Reply with just: ok", None, &persona(), true).unwrap();
        eprintln!("1: {a} ({sid:?})");
        let (b, _) = crate::assistant::run_turn("What word did I ask you to remember? One word.", sid.as_deref(), &persona(), true).unwrap();
        eprintln!("2: {b}");
        assert!(b.to_lowercase().contains("kumquat"), "{b}");
    }

}
