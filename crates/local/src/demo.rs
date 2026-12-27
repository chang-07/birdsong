use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{
    Account, AccountKind, Attachment, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope,
    Millis, now_millis,
};
use parking_lot::Mutex;

const MINUTE: Millis = 60_000;
pub const DEFAULT_LIVE_INTERVAL: f64 = 45.0;

const INVOICE: &str = "<thread-invoice-2941@demo>";
/// Built the way billing mail usually is: hidden preview text, nested layout tables, a
/// logo, a button and a tracking pixel.
const INVOICE_HTML: &str = r#"<html><head><title>Invoice 2941 is ready</title></head><body>
<div style="display:none;max-height:0;overflow:hidden">Your invoice for July is attached. &zwnj;&nbsp;&zwnj;&nbsp;</div>
<table role="presentation" width="100%"><tr><td align="center"><table role="presentation" width="600">
<tr><td><img src="https://northwind.example/logo.png" alt="Northwind" width="120"></td></tr>
<tr><td><h1 style="font-size:32px">Your July invoice</h1>
<p>Hi there,</p><p>Your invoice for July is attached. No action is needed if you are on <b>autopay</b>.</p></td></tr>
<tr><td><table role="presentation"><tr><td>Amount due</td><td><b>$48.00</b></td></tr><tr><td>Due date</td><td>August 14</td></tr></table></td></tr>
<tr><td><table><thead><tr><th>Item</th><th>Qty</th><th>Amount</th></tr></thead><tbody>
<tr><td>Team plan</td><td>4 seats</td><td>$40.00</td></tr><tr><td>Extra storage</td><td>100 GB</td><td>$8.00</td></tr></tbody></table></td></tr>
<tr><td><a href="https://northwind.example/invoices/2941"><table role="presentation"><tr><td style="font-weight:bold">View invoice</td></tr></table></a></td></tr>
<tr><td><p>Questions? Reply to this mail:</p><ul><li>Billing answers within one day.</li><li>Receipts are kept for seven years.</li></ul></td></tr>
<tr><td><a href="https://northwind.example/help">Help</a></td><td>|</td><td><a href="https://northwind.example/unsubscribe">Unsubscribe</a></td></tr>
</table></td></tr></table><img src="https://northwind.example/open.gif" width="1" height="1"></body></html>"#;

pub struct DemoConnector {
    account: Account,
    live_interval: f64,
    context: Mutex<Option<Context>>,
    sequence: AtomicU64,
}

struct Spec<'a> {
    thread: &'a str,
    title: &'a str,
    participants: &'a [&'a str],
    sender: &'a str,
    name: &'a str,
    ago: Millis,
    body: &'a str,
    outbound: bool,
    attachments: Vec<Attachment>,
}

impl DemoConnector {
    pub fn new(account: Account, live_interval: Option<f64>) -> Self {
        Self {
            account,
            live_interval: live_interval.unwrap_or(DEFAULT_LIVE_INTERVAL),
            context: Mutex::new(None),
            sequence: AtomicU64::new(0),
        }
    }

    fn make(&self, s: Spec<'_>, now: Millis) -> IncomingMessage {
        let sent_at = now - s.ago;
        let mut participants: Vec<String> = s.participants.iter().map(|p| (*p).to_string()).collect();
        for p in &mut participants {
            if p == "$me" {
                *p = self.account.self_handle.clone();
            }
        }
        let sender = if s.sender == "$me" { self.account.self_handle.clone() } else { s.sender.to_string() };
        IncomingMessage {
            external_id: format!("{}:{}:{}:{}", self.account.id, s.thread, sent_at, sender),
            thread_key: s.thread.to_string(),
            thread_title: s.title.to_string(),
            participants,
            sender_name: s.name.to_string(),
            sender_handle: sender,
            sent_at,
            subject: (self.account.kind == AccountKind::Email).then(|| s.title.to_string()),
            body: s.body.to_string(),
            outbound: s.outbound,
            read: s.outbound,
            attachments: s.attachments,
            html: (s.thread == INVOICE).then(|| INVOICE_HTML.to_string()),
        }
    }

    pub fn script(&self, now: Millis) -> Vec<IncomingMessage> {
        let mut messages = self.seeded_history(now);
        for (i, m) in messages.iter_mut().enumerate() {
            m.external_id = format!("{}:seed:{i}", self.account.id);
        }
        messages
    }

    fn seeded_history(&self, now: Millis) -> Vec<IncomingMessage> {
        let spec = |thread, title, participants, sender, name, ago_min: Millis, body, outbound| Spec {
            thread,
            title,
            participants,
            sender,
            name,
            ago: ago_min * MINUTE,
            body,
            outbound,
            attachments: Vec::new(),
        };
        if self.account.kind == AccountKind::Matrix {
            let room = "!engineering:demo.omnibox";
            let design = "!design-crit:demo.omnibox";
            let three: &[&str] = &["@ana:demo.omnibox", "@ravi:demo.omnibox", "$me"];
            return [
                spec(room, "Engineering", three, "@ana:demo.omnibox", "Ana Reyes", 47,
                     "Deploy of the sync worker is out on staging. Watching error rates for an hour before prod.", false),
                spec(room, "Engineering", three, "@ravi:demo.omnibox", "Ravi Patel", 41,
                     "p99 looks flat so far. The IDLE reconnect path is the one I would watch.", false),
                spec(room, "Engineering", &["@ana:demo.omnibox", "$me"], "$me", "You", 38,
                     "Agreed — I added backoff there last week, it should hold.", true),
                spec(design, "Design crit", &["@mei:demo.omnibox", "$me"], "@mei:demo.omnibox", "Mei Lin", 12,
                     "Put the unified feed mock in Figma. The per-source colour chip reads better than icons.", false),
            ]
            .into_iter()
            .map(|s| self.make(s, now))
            .collect();
        }
        let standup: &[&str] = &["dana@demo.example", "omar@demo.example", "$me"];
        let mut invoice = spec(
            INVOICE, "Invoice 2941 is ready", &["billing@northwind.example", "$me"],
            "billing@northwind.example", "Northwind Billing", 180,
            "Your invoice for July is attached. No action is needed if you are on autopay.", false,
        );
        invoice.attachments =
            vec![Attachment { filename: "invoice-2941.pdf".into(), mime_type: "application/pdf".into(), size: 88_400, ..Default::default() }];
        [
            invoice,
            spec("<thread-standup@demo>", "Notes from Monday sync", standup, "dana@demo.example", "Dana Whitfield", 95,
                 "Recap: search indexing lands this week, mobile layout slips to next sprint.", false),
            spec("<thread-standup@demo>", "Notes from Monday sync", standup, "omar@demo.example", "Omar Haddad", 63,
                 "One correction — the mobile layout is only blocked on the icon set, not on the API.", false),
            spec("<thread-intro@demo>", "Intro: you two should talk", &["jules@demo.example", "$me"], "jules@demo.example",
                 "Jules Okafor", 9, "Connecting you with Priya, who is building something adjacent. Taking myself off the thread.", false),
        ]
        .into_iter()
        .map(|s| self.make(s, now))
        .collect()
    }

    pub fn live_message(&self, sequence: u64, now: Millis) -> IncomingMessage {
        let s = if self.account.kind == AccountKind::Matrix {
            Spec {
                thread: "!engineering:demo.omnibox",
                title: "Engineering",
                participants: &["@ana:demo.omnibox", "$me"],
                sender: "@ana:demo.omnibox",
                name: "Ana Reyes",
                ago: 0,
                body: "",
                outbound: false,
                attachments: Vec::new(),
            }
        } else {
            Spec {
                thread: "<thread-reports@demo>",
                title: "Automated reports",
                participants: &["reports@demo.example", "$me"],
                sender: "reports@demo.example",
                name: "Reports",
                ago: 0,
                body: "",
                outbound: false,
                attachments: Vec::new(),
            }
        };
        let mut m = self.make(s, now);
        m.body = if self.account.kind == AccountKind::Matrix {
            format!("Live event #{sequence} — error rate still flat.")
        } else {
            format!("Automated digest #{sequence}. Nothing needs your attention.")
        };
        m
    }

    pub fn outbound(&self, conversation: &Conversation, body: &str, now: Millis) -> IncomingMessage {
        IncomingMessage {
            external_id: format!("{}:{}:{now}:self", self.account.id, conversation.external_id),
            thread_key: conversation.external_id.clone(),
            thread_title: conversation.title.clone(),
            participants: conversation.participants.clone(),
            sender_name: "You".into(),
            sender_handle: self.account.self_handle.clone(),
            sent_at: now,
            subject: (self.account.kind == AccountKind::Email).then(|| conversation.title.clone()),
            body: body.to_string(),
            outbound: true,
            read: true,
            attachments: Vec::new(),
            html: None,
        }
    }
}

#[async_trait]
impl Connector for DemoConnector {
    fn account(&self) -> &Account {
        &self.account
    }

    fn finite(&self) -> bool {
        !(self.live_interval.is_finite() && self.live_interval > 0.0)
    }

    /// Demo mail offers Reply and Reply All, like a real mail account, so the
    /// snapshots and the demo show the switch.
    fn supports_reply_all(&self) -> bool {
        self.account.kind == AccountKind::Email
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        *self.context.lock() = Some(ctx.clone());
        ctx.status(ConnectorState::Connecting, None);
        ctx.deliver_batch(&self.script(now_millis()));
        ctx.status(ConnectorState::Live, None);
        if !(self.live_interval.is_finite() && self.live_interval > 0.0) {
            return Ok(());
        }
        let every = Duration::from_secs_f64(self.live_interval.min(86_400.0));
        loop {
            tokio::time::sleep(every).await;
            let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
            ctx.deliver(self.live_message(seq, now_millis()));
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        let ctx = self.context.lock().clone();
        if let Some(ctx) = ctx {
            ctx.deliver(self.outbound(conversation, body, now_millis()));
        }
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use birdsong_core::{FeedQuery, Store};
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    fn account(kind: AccountKind) -> Account {
        Account { id: "demo-1".into(), kind, label: "Demo".into(), self_handle: "me@demo.example".into(), color_hex: "#2383E2".into() }
    }

    #[test]
    fn seeded_ids_are_positional() {
        let d = DemoConnector::new(account(AccountKind::Email), Some(0.0));
        let a = d.script(1_000_000_000);
        let b = d.script(2_000_000_000);
        let ids: Vec<_> = a.iter().map(|m| m.external_id.clone()).collect();
        assert_eq!(ids, ["demo-1:seed:0", "demo-1:seed:1", "demo-1:seed:2", "demo-1:seed:3"]);
        assert_eq!(ids, b.iter().map(|m| m.external_id.clone()).collect::<Vec<_>>());
        assert_eq!(a[0].subject.as_deref(), Some("Invoice 2941 is ready"));
        assert_eq!(a[0].sent_at, 1_000_000_000 - 180 * MINUTE);
        assert_eq!(a[0].attachments[0].size, 88_400);
        assert_eq!(a[1].participants, ["dana@demo.example", "omar@demo.example", "me@demo.example"]);
    }

    #[test]
    fn matrix_script_and_live_ids() {
        let d = DemoConnector::new(account(AccountKind::Matrix), None);
        let s = d.script(10_000_000);
        assert_eq!(s.len(), 4);
        assert!(s[2].outbound && s[2].read);
        assert_eq!(s[2].sender_handle, "me@demo.example");
        assert!(s[0].subject.is_none());
        let live = d.live_message(3, 5_000);
        assert_eq!(live.external_id, "demo-1:!engineering:demo.omnibox:5000:@ana:demo.omnibox");
        assert_eq!(live.body, "Live event #3 — error rate still flat.");
        let mail = DemoConnector::new(account(AccountKind::Email), None).live_message(1, 7);
        assert_eq!(mail.external_id, "demo-1:<thread-reports@demo>:7:reports@demo.example");
    }

    #[tokio::test]
    async fn run_seeds_store_once_and_send_echoes() {
        let store = Arc::new(Store::in_memory().unwrap());
        let acct = account(AccountKind::Email);
        store.upsert_account(&acct).unwrap();
        let (tx, _rx) = unbounded_channel();
        let d = DemoConnector::new(acct.clone(), Some(0.0));
        d.run(Context::new(store.clone(), &acct, tx.clone())).await.unwrap();
        d.run(Context::new(store.clone(), &acct, tx)).await.unwrap();
        let feed = store.feed(&FeedQuery::default()).unwrap();
        assert_eq!(feed.len(), 3);
        let conv = store.conversation_by_external("demo-1", "<thread-intro@demo>").unwrap().unwrap();
        d.send(&conv, "thanks!", None).await.unwrap();
        let (_, msgs) = store.conversation(&conv.id).unwrap().unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(msgs.iter().any(|m| m.outbound && m.body == "thanks!" && m.external_id.ends_with(":self")));
    }
}
