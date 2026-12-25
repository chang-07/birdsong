# The bridge helper

`birdsong-bridge` connects Birdsong straight to a chat network, with no Beeper app or
account. It is a Go program built from the open-source mautrix bridges (`bridgev2`
network connectors) with the Matrix side replaced by the protocol below.

    birdsong (Rust) ── JSON lines on stdin/stdout ── birdsong-bridge <network> ── network

One process serves one account. The helper links AGPL-3.0 code, so everything in `bridge/`
is AGPL-3.0 and stays a separate program: no FFI, no shared code with the app. The protocol
is plain and network-neutral.

## Running

    birdsong-bridge run --network whatsapp --data <dir>
    birdsong-bridge networks            # JSON list of compiled-in networks, then exit

- `<dir>` is `<support dir>/bridges/<account id>/` (mode 0700). The helper keeps its SQLite
  database, downloaded media (`media/`) and nothing else there. Files are 0600.
- stdout carries only protocol lines. Logs go to stderr and never contain message text,
  cookies, tokens, phone numbers or login codes.
- The helper exits when stdin closes, so it never outlives the app.
- `BIRDSONG_BRIDGE_BIN` overrides the binary; by default the app looks beside its own
  executable (`Contents/MacOS/birdsong-bridge`).

Networks: `whatsapp`, `instagram`, `messenger`, `signal`, `discord`, `telegram`, `slack`,
`linkedin`, `twitter`, `gmessages`, `gvoice`, `bluesky`.

## Framing

One JSON object per line, UTF-8, at most 16 MiB. Unknown fields and events are ignored.

    → {"id": 7, "method": "send", "params": {...}}
    ← {"id": 7, "result": {...}}
    ← {"id": 7, "error": {"code": "not_logged_in", "message": "text for a person"}}
    ← {"event": "message", "seq": 41, ...}

Requests may be answered out of order. Error codes: `bad_request`, `not_logged_in`,
`not_found`, `unsupported`, `network`, `rejected`, `internal`, plus `login_expired`.
Times are Unix milliseconds. Ids are opaque strings, stable across restarts.

## Methods

| Method | Params | Result |
|---|---|---|
| `hello` | `version: 1` | `version, network, logins: [{id, name}], capabilities: {replies, reactions, files, read_receipts}` |
| `start` | | `{}`; connects stored logins and starts events. Not needed for login. |
| `ack` | `seq` | `{}`; every event up to `seq` is stored by the app |
| `login_flows` | | `flows: [{id, name, description}]` |
| `login_start` | `flow` | a step |
| `login_input` | `fields: {id: value}` | the next step |
| `login_cookies` | `fields: {id: value}` | the next step |
| `login_wait` | | the next step, when the shown code is used or replaced |
| `login_cancel` | | `{}` |
| `logout` | | `{}`; signs out on the network and deletes the stored login |
| `send` | `chat, text, reply_to?` | `message, sent_at` |
| `send_file` | `chat, path, caption?` | `message, sent_at` |
| `react` | `chat, message, emoji` | `{}`; an empty emoji removes the reaction |
| `mark_read` | `chat, message` | `{}`; everything up to `message` |
| `fetch_media` | `media` | `path`; a file inside `<dir>/media` |
| `backfill` | `chat, before?, limit` | `count`; messages arrive as events |

`send` returns only after the network accepted the message. A sent message also arrives as a
`message` event with the same id and `outbound: true`.

## Login steps

    {"step": "qr",      "instructions": "...", "data": "<text to encode as a QR code>", "image_url": null}
    {"step": "code",    "instructions": "...", "data": "ABCD-1234"}        // or an emoji
    {"step": "pending", "instructions": "..."}                             // nothing to show; call login_wait
    {"step": "input",   "instructions": "...", "fields": [{"id", "name", "description", "kind", "pattern", "options"}]}
    {"step": "browser", "instructions": "...", "cookies": {…}}
    {"step": "done",    "login": {"id": "...", "name": "+1 555…"}}

After `qr`, `code` and `pending` the app calls `login_wait` and shows whatever step comes back
(a new QR code replaces the old one). `kind` is one of `text`, `phone_number`, `email`,
`username`, `password`, `2fa_code`, `token`, `url`, `domain`, `select`, `captcha_code`.
`cookies` is bridgev2's `LoginCookiesParams` unchanged (url, fields with sources, user_agent,
user_agent_hints, initial_cookies, init_js, extract_js, js_required, wait_for_url_pattern, hidden).
Steps the app cannot do (`webauthn`, `client_http`) fail with `unsupported`.

## Events

Events with a `seq` are durable: the helper writes them to its database in the same step that
marks them handled, and sends them again after a restart until they are acked. The app handles
repeats (message ids are unique). `seq` only grows.

    {"event": "message", "seq", "chat": Chat, "message": Message}
    {"event": "edit",    "seq", "chat": "<id>", "message": "<id>", "text"}
    {"event": "delete",  "seq", "chat": "<id>", "message": "<id>"}
    {"event": "reactions", "seq", "chat": "<id>", "message": "<id>", "emoji": ["👍", "👍"]}   // full list
    {"event": "receipt", "seq", "chat": "<id>", "message": "<id>", "delivered_at", "read_at"}  // others read mine; 0 = unknown
    {"event": "read",    "seq", "chat": "<id>", "message": "<id>"}    // I read it on another device
    {"event": "chat",    "seq", "chat": Chat}                        // title, people or avatar changed

    {"event": "state", "state": "connecting" | "live" | "offline" | "logged_out", "detail"}   // no seq

    Chat    = {"id", "title", "kind": "dm" | "group" | "channel", "people": [Person], "avatar": media?, "muted", "archived"}
    Person  = {"id", "name", "me": bool, "avatar": media?}
    Message = {"id", "sender": Person, "sent_at", "text", "outbound", "read",
               "reply_to": {"message", "sender_name", "text"}?, "files": [File], "backfill": bool}
    File    = {"media", "name", "mime", "size"}

`text` is plain text. `media` ids are fetched with `fetch_media` when shown, not eagerly.
`people` may be capped at 50 for large groups. A DM's `title` is the other person's name.

# The app side

Crate `crates/bridge` (`birdsong-bridge-client`):

    pub struct Network { pub id: &'static str, pub name: &'static str, pub color: &'static str }
    pub const NETWORKS: &[Network];
    pub fn network(id: &str) -> Option<&'static Network>;
    pub fn available() -> bool;                         // the helper binary is present

    pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>>;

    /// One login attempt. Runs its own helper process; dropping it stops the process.
    pub struct Login;
    impl Login {
        pub async fn open(network: &str, account_id: &str) -> anyhow::Result<Login>;
        pub async fn flows(&self) -> anyhow::Result<Vec<Flow>>;          // Flow { id, name, description }
        pub async fn start(&self, flow: &str) -> anyhow::Result<Step>;
        pub async fn input(&self, fields: HashMap<String, String>) -> anyhow::Result<Step>;
        pub async fn cookies(&self, fields: HashMap<String, String>) -> anyhow::Result<Step>;
        pub async fn wait(&self) -> anyhow::Result<Step>;
        pub async fn cancel(self);                                       // also deletes the account's data dir
        pub async fn finish(self) -> anyhow::Result<()>;                 // after Done: stop, keep the data
    }
    pub enum Step { Qr{..}, Code{..}, Pending{..}, Input{..}, Browser{ instructions, cookies: CookieRequest }, Done { id, name } }

    /// Signs out on the network and deletes the account's data dir.
    pub async fn remove(account: &AccountConfig) -> anyhow::Result<()>;

Config: `ConfigKind::Bridge` with `network: Option<String>`; `address` is the login's name.
Attachment addresses are `bridge://<account id>/<media id, percent-encoded>`, resolved by
`birdsong_matrix::media` through a hook the bridge crate registers.

`crates/app/src/web_login.rs`:

    /// Opens a WKWebView window with a private, throwaway data store, waits until every required
    /// field is found (and the URL pattern matches), closes it and returns the fields.
    pub fn collect(request: CookieRequest, title: &str, cx: &mut App) -> Task<anyhow::Result<HashMap<String, String>>>;
