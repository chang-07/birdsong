//! Signing in to a chat network directly: shows whatever step the bridge helper asks for.
//! The helper runs for as long as this view does; dropping the view cancels the attempt.

use std::collections::HashMap;

use birdsong_bridge_client::{self as bridge, CookieRequest, Field, Flow, Login, Network, Step};
use birdsong_core::{AccountConfig, ConfigKind};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use regex::Regex;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

#[allow(unused_imports)]
use crate::zoom::px;

use crate::accounts::{Kind, button, field, status_banner, wide};
use crate::setup::{Status, host_of, local_config};
use crate::theme::Theme;
use crate::web_login;

pub enum BridgeEvent {
    Connected(Box<AccountConfig>),
}

impl EventEmitter<BridgeEvent> for BridgeLogin {}

/// One line before connecting, for networks that only allow their own apps.
pub fn warning(network: &Network) -> Option<String> {
    let allows_others = matches!(network.id, "telegram" | "bluesky");
    (!allows_others).then(|| format!("{} does not support third-party apps and may limit or ban accounts that use them.", network.name))
}

pub fn bridge_config(network: &Network, id: &str, name: &str) -> AccountConfig {
    let mut c = local_config(id, ConfigKind::Bridge, network.name, name);
    c.network = Some(network.id.into());
    c.color = Some(network.color.into());
    c
}

fn new_id(network: &Network) -> String {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    format!("{}-{}", network.id, unique.get(..8).unwrap_or(&unique))
}

enum Command {
    Start(String),
    Input(HashMap<String, String>),
    Cookies(HashMap<String, String>),
}

enum Update {
    Flows(Vec<Flow>),
    Step(Box<Step>),
    Failed(String),
    Connected(Box<AccountConfig>),
}

enum End {
    Done(String),
    Failed(String),
    /// The view is gone.
    Left,
}

/// Runs one attempt from start to finish on the tokio runtime. `again` is the account to
/// sign in to again; its connector steps aside for as long as the attempt lasts.
async fn attempt(
    network: &'static Network,
    again: Option<AccountConfig>,
    mut commands: UnboundedReceiver<Command>,
    updates: UnboundedSender<Update>,
) {
    let id = again.as_ref().map_or_else(|| new_id(network), |a| a.id.clone());
    let login = match Login::open(network.id, &id).await {
        Ok(l) => l,
        Err(e) => {
            let _ = updates.send(Update::Failed(format!("{e:#}")));
            return;
        }
    };
    let end = tokio::select! {
        end = steps(&login, &mut commands, &updates) => end,
        () = updates.closed() => End::Left,
    };
    let update = match end {
        End::Done(name) => match login.finish().await {
            Ok(()) => {
                let config = match again.clone() {
                    Some(a) => AccountConfig { address: name, ..a },
                    None => bridge_config(network, &id, &name),
                };
                Update::Connected(Box::new(config))
            }
            Err(e) => Update::Failed(format!("{e:#}")),
        },
        other => {
            login.cancel().await;
            match other {
                End::Failed(e) => Update::Failed(e),
                _ => return,
            }
        }
    };
    // Signed in just as the window closed: nothing will keep the new account.
    if let Err(unsent) = updates.send(update)
        && let Update::Connected(config) = unsent.0
        && again.is_none()
        && bridge::remove(&config).await.is_err()
    {
        tracing::warn!("could not undo a cancelled sign-in to {}", network.name);
    }
}

async fn steps(login: &Login, commands: &mut UnboundedReceiver<Command>, updates: &UnboundedSender<Update>) -> End {
    match login.flows().await {
        Ok(flows) if flows.is_empty() => return End::Failed("There is no way to sign in to this network yet.".into()),
        Ok(flows) => {
            let _ = updates.send(Update::Flows(flows));
        }
        Err(e) => return End::Failed(format!("{e:#}")),
    }
    let mut waiting = false;
    loop {
        let next = if waiting {
            login.wait().await
        } else {
            match commands.recv().await {
                Some(Command::Start(flow)) => login.start(&flow).await,
                Some(Command::Input(fields)) => login.input(fields).await,
                Some(Command::Cookies(fields)) => login.cookies(fields).await,
                None => return End::Left,
            }
        };
        match next {
            Ok(Step::Done { name, .. }) => return End::Done(name),
            Ok(step) => {
                waiting = matches!(step, Step::Qr { .. } | Step::Code { .. } | Step::Pending { .. });
                let _ = updates.send(Update::Step(Box::new(step)));
            }
            Err(e) => return End::Failed(format!("{e:#}")),
        }
    }
}

struct Session {
    commands: UnboundedSender<Command>,
    _updates: Task<()>,
}

struct Entry {
    field: Field,
    /// None for a `select` field, which keeps its choice in `chosen`.
    input: Option<Entity<InputState>>,
    chosen: Option<String>,
    _enter: Option<Subscription>,
}

impl Entry {
    fn value(&self, cx: &App) -> String {
        let Some(input) = &self.input else { return self.chosen.clone().unwrap_or_default() };
        let v = input.read(cx).value().to_string();
        if self.field.kind == "password" { v } else { v.trim().to_string() }
    }
}

enum View {
    Busy(&'static str),
    Methods(Vec<Flow>),
    Step(Step),
    Failed(String),
    Connected,
}

pub struct BridgeLogin {
    rt: Handle,
    network: &'static Network,
    again: Option<AccountConfig>,
    view: View,
    /// The method last chosen, so Try again repeats it.
    method: Option<String>,
    entries: Vec<Entry>,
    problem: Option<String>,
    session: Option<Session>,
    web: Option<Task<()>>,
}

impl BridgeLogin {
    pub fn new(rt: Handle, network: &'static Network, again: Option<AccountConfig>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut s = Self::idle(rt, network, again);
        s.begin(window, cx);
        s
    }

    fn idle(rt: Handle, network: &'static Network, again: Option<AccountConfig>) -> Self {
        Self {
            rt,
            network,
            again,
            view: View::Busy("Getting ready…"),
            method: None,
            entries: Vec::new(),
            problem: None,
            session: None,
            web: None,
        }
    }

    /// A step without a helper behind it.
    #[cfg(feature = "snapshot")]
    pub fn fake(rt: Handle, network: &'static Network, fake: Fake, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut s = Self::idle(rt, network, None);
        match fake {
            Fake::Methods(flows) => s.view = View::Methods(flows),
            Fake::Step(step) => s.show(step, window, cx),
            Fake::Failed(e) => s.view = View::Failed(e),
        }
        s
    }

    fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.web = None;
        self.session = None;
        self.entries.clear();
        self.problem = None;
        self.view = View::Busy("Getting ready…");
        let (commands, command_rx) = unbounded_channel();
        let (update_tx, mut updates) = unbounded_channel();
        self.rt.spawn(attempt(self.network, self.again.clone(), command_rx, update_tx));
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(u) = updates.recv().await {
                if this.update_in(cx, |this, window, cx| this.update(u, window, cx)).is_err() {
                    break;
                }
            }
        });
        self.session = Some(Session { commands, _updates: task });
        cx.notify();
    }

    fn update(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::Flows(flows) => match self.method.clone().filter(|m| flows.iter().any(|f| f.id == *m)) {
                Some(m) => self.start(m, cx),
                None => self.view = View::Methods(flows),
            },
            Update::Step(step) => self.show(*step, window, cx),
            Update::Failed(e) => {
                self.web = None;
                self.view = View::Failed(e);
            }
            Update::Connected(config) => {
                self.view = View::Connected;
                cx.emit(BridgeEvent::Connected(config));
            }
        }
        cx.notify();
    }

    fn send(&mut self, command: Command, busy: &'static str, cx: &mut Context<Self>) {
        let sent = self.session.as_ref().is_some_and(|s| s.commands.send(command).is_ok());
        self.view = if sent { View::Busy(busy) } else { View::Failed("The sign-in stopped. Try again.".into()) };
        self.problem = None;
        cx.notify();
    }

    fn start(&mut self, method: String, cx: &mut Context<Self>) {
        self.method = Some(method.clone());
        self.send(Command::Start(method), "Connecting…", cx);
    }

    fn show(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        self.entries = match &step {
            Step::Input { fields, .. } => fields.iter().map(|f| Self::entry(f, window, cx)).collect(),
            _ => Vec::new(),
        };
        if let Some(first) = self.entries.iter().find_map(|e| e.input.clone()) {
            first.update(cx, |s, cx| s.focus(window, cx));
        }
        let hidden = matches!(&step, Step::Browser { cookies, .. } if cookies.hidden);
        self.view = View::Step(step);
        if hidden {
            self.open_page(window, cx);
        }
        cx.notify();
    }

    fn entry(f: &Field, window: &mut Window, cx: &mut Context<Self>) -> Entry {
        let default = f.default_value.clone().unwrap_or_default();
        if f.kind == "select" {
            let chosen = f.options.iter().find(|o| o.value == default).or(f.options.first()).map(|o| o.value.clone());
            return Entry { field: f.clone(), input: None, chosen, _enter: None };
        }
        let hint = f.placeholder.clone().filter(|p| !p.is_empty()).unwrap_or_else(|| placeholder(&f.kind).into());
        let masked = secret(&f.kind);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint).masked(masked).default_value(default));
        let enter = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { .. } => this.submit(cx),
            InputEvent::Change => {
                this.problem = None;
                cx.notify();
            }
            _ => {}
        });
        Entry { field: f.clone(), input: Some(input), chosen: None, _enter: Some(enter) }
    }

    fn filled(&self, cx: &App) -> bool {
        self.entries.iter().all(|e| e.field.optional || !e.value(cx).is_empty())
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.view, View::Step(Step::Input { .. })) || !self.filled(cx) {
            return;
        }
        let mut fields = HashMap::new();
        for e in &self.entries {
            let value = e.value(cx);
            if value.is_empty() {
                continue;
            }
            if let Some(p) = check(&e.field, &value) {
                self.problem = Some(p);
                cx.notify();
                return;
            }
            fields.insert(e.field.id.clone(), value);
        }
        self.send(Command::Input(fields), "Checking…", cx);
    }

    fn open_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let View::Step(Step::Browser { cookies, .. }) = &self.view else { return };
        self.problem = None;
        let page = web_login::collect(cookies.clone(), &format!("Sign in to {}", self.network.name), cx);
        self.web = Some(cx.spawn_in(window, async move |this, cx| {
            let result = page.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(fields) => this.send(Command::Cookies(fields), "Signing in…", cx),
                    Err(e) if e.is::<web_login::Closed>() => {}
                    Err(e) => this.problem = Some(format!("{e:#}")),
                }
                // Last: this drops the task that is running.
                this.web = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(feature = "snapshot")]
pub enum Fake {
    Methods(Vec<Flow>),
    Step(Step),
    Failed(String),
}

fn secret(kind: &str) -> bool {
    matches!(kind, "password" | "token")
}

fn placeholder(kind: &str) -> &'static str {
    match kind {
        "phone_number" => "+1 555 010 0100",
        "email" => "you@example.com",
        "2fa_code" => "123456",
        "url" => "https://",
        "domain" => "example.com",
        _ => "",
    }
}

/// What to say when a value can't be right, before bothering the network with it.
fn check(f: &Field, value: &str) -> Option<String> {
    let name = if f.name.is_empty() { "value".into() } else { f.name.to_lowercase() };
    match f.kind.as_str() {
        "phone_number" if !value.starts_with('+') => return Some("Start the phone number with + and the country code.".into()),
        "email" if !value.contains('@') => return Some("That does not look like an email address.".into()),
        _ => {}
    }
    let pattern = f.pattern.as_deref().filter(|p| !p.is_empty()).and_then(|p| Regex::new(p).ok());
    pattern.is_some_and(|p| !p.is_match(value)).then(|| format!("Check the {name}: it does not have the right format."))
}

/// The modules of a QR code, row by row.
fn qr_modules(data: &str) -> Option<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::with_error_correction_level(data, qrcode::EcLevel::L).ok()?;
    let width = code.width();
    Some((width, code.into_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect()))
}

/// How many whole device pixels one module gets, with the four-module margin scanners need.
fn module_size(tile: f32, width: usize) -> f32 {
    (tile / (width + 8) as f32).floor().max(1.)
}

/// Black on white in both themes, and every module the same whole number of device pixels.
fn qr_tile(data: &str) -> AnyElement {
    let Some((width, modules)) = qr_modules(data) else {
        return div().text_size(px(12.5)).child("This code can't be shown.").into_any_element();
    };
    let side = px(248.);
    let code = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let scale = window.scale_factor();
            let device = |p: Pixels| f32::from(p) * scale;
            let module = module_size(device(bounds.size.width), width);
            let inset = ((device(bounds.size.width) - module * width as f32) / 2.).floor();
            let (left, top) = (device(bounds.origin.x).round() + inset, device(bounds.origin.y).round() + inset);
            let at = |v: f32| gpui_kit::px(v / scale);
            for (y, row) in modules.chunks(width).enumerate() {
                let mut x = 0;
                for run in row.chunk_by(|a, b| a == b) {
                    if run.first() == Some(&true) {
                        let origin = point(at(left + x as f32 * module), at(top + y as f32 * module));
                        window.paint_quad(fill(Bounds::new(origin, size(at(run.len() as f32 * module), at(module))), gpui_kit::black()));
                    }
                    x += run.len();
                }
            }
        },
    )
    .size_full();
    div().size(side).flex_none().rounded(px(8.)).bg(gpui_kit::white()).child(code).into_any_element()
}

impl Render for BridgeLogin {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let before = matches!(self.view, View::Methods(_));
        let body = match &self.view {
            View::Busy(what) => status_banner(&t, &Status::Working((*what).into())).into_any_element(),
            View::Methods(flows) => self.render_methods(&t, flows, cx),
            View::Step(step) => self.render_step(&t, step, cx),
            View::Failed(e) => column()
                .child(status_banner(&t, &Status::Failure(e.clone())))
                .child(wide(button(&t, "bridge-again", "Try again", Kind::Primary, false, cx.listener(|this, _, w, cx| this.begin(w, cx)))))
                .into_any_element(),
            View::Connected => div().into_any_element(),
        };
        column()
            .when(before, |d| d.children(warning(self.network).map(|w| paragraph(&t, w))))
            .child(body)
            .children(self.problem.clone().map(|p| status_banner(&t, &Status::Failure(p))))
    }
}

fn column() -> Div {
    div().flex().flex_col().gap(px(14.))
}

fn paragraph(t: &Theme, text: impl Into<SharedString>) -> Div {
    div().text_size(px(13.)).text_color(t.text2).child(text.into())
}

fn caption(t: &Theme, text: impl Into<SharedString>) -> Div {
    div().text_size(px(12.)).text_color(t.text3).child(text.into())
}

impl BridgeLogin {
    fn render_methods(&self, t: &Theme, flows: &[Flow], cx: &mut Context<Self>) -> AnyElement {
        if let [only] = flows {
            let id = only.id.clone();
            return wide(button(t, "bridge-start", "Continue", Kind::Primary, false, cx.listener(move |this, _, _, cx| this.start(id.clone(), cx))))
                .into_any_element();
        }
        let rows = flows.iter().enumerate().map(|(i, f)| {
            let id = f.id.clone();
            div()
                .id(("bridge-method", i))
                .px(px(12.))
                .py(px(9.))
                .when(i > 0, |d| d.border_t_1().border_color(t.divider))
                .hover(|s| s.bg(t.hover))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(10.))
                .on_click(cx.listener(move |this, _, _, cx| this.start(id.clone(), cx)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(f.name.clone()))
                        .when(!f.description.is_empty(), |d| d.child(caption(t, f.description.clone()))),
                )
                .child(div().text_size(px(12.)).text_color(t.text3).child("›"))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text2).child("How do you want to sign in?"))
            .child(div().rounded(px(8.)).border_1().border_color(t.border).overflow_hidden().flex().flex_col().children(rows))
            .into_any_element()
    }

    fn render_step(&self, t: &Theme, step: &Step, cx: &mut Context<Self>) -> AnyElement {
        let say = |text: &str| (!text.is_empty()).then(|| paragraph(t, text.to_string()));
        match step {
            Step::Qr { instructions, data, .. } => column()
                .children(say(instructions))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.))
                        .child(div().rounded(px(9.)).border_1().border_color(t.border).child(qr_tile(data)))
                        .child(caption(t, "Waiting for you to scan the code…")),
                )
                .into_any_element(),
            Step::Code { instructions, data, .. } => {
                let emoji = !data.chars().any(|c| c.is_ascii_alphanumeric());
                column()
                    .children(say(instructions))
                    .child(
                        div()
                            .py(px(22.))
                            .rounded(px(8.))
                            .bg(t.field)
                            .flex()
                            .justify_center()
                            .when(emoji, |d| d.text_size(px(44.)))
                            .when(!emoji, |d| d.font_family("Menlo").text_size(px(26.)).font_weight(FontWeight::MEDIUM))
                            .child(data.clone()),
                    )
                    .child(caption(t, if emoji { "Waiting for you to confirm it…" } else { "Waiting for you to enter the code…" }))
                    .into_any_element()
            }
            Step::Pending { instructions } => {
                let text = if instructions.is_empty() { "Waiting for the network…".into() } else { instructions.clone() };
                status_banner(t, &Status::Working(text)).into_any_element()
            }
            Step::Input { instructions, .. } => self.render_input(t, say(instructions), cx),
            Step::Browser { cookies, .. } => self.render_browser(t, cookies, cx),
            Step::Done { .. } => div().into_any_element(),
        }
    }

    fn render_input(&self, t: &Theme, instructions: Option<Div>, cx: &mut Context<Self>) -> AnyElement {
        let fields = self.entries.iter().enumerate().map(|(i, e)| {
            let f = &e.field;
            let label = if f.optional { format!("{} (optional)", f.name) } else { f.name.clone() };
            let control = match &e.input {
                Some(input) => field(t, &label, input, secret(&f.kind)),
                None => self.render_select(t, i, e, &label, cx),
            };
            control.when(!f.description.is_empty(), |d| d.child(caption(t, f.description.clone())))
        });
        let fields: Vec<Div> = fields.collect();
        column()
            .children(instructions)
            .children(fields)
            .child(wide(button(t, "bridge-submit", "Continue", Kind::Primary, !self.filled(cx), cx.listener(|this, _, _, cx| this.submit(cx)))))
            .into_any_element()
    }

    fn render_select(&self, t: &Theme, index: usize, e: &Entry, label: &str, cx: &mut Context<Self>) -> Div {
        let rows: Vec<AnyElement> = e
            .field
            .options
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let on = e.chosen.as_ref() == Some(&o.value);
                let value = o.value.clone();
                div()
                    .id(SharedString::from(format!("bridge-option-{index}-{i}")))
                    .px(px(10.))
                    .py(px(7.))
                    .when(i > 0, |d| d.border_t_1().border_color(t.divider))
                    .hover(|s| s.bg(t.hover))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .text_size(px(13.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(e) = this.entries.get_mut(index) {
                            e.chosen = Some(value.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(14.))
                            .flex_none()
                            .rounded_full()
                            .border_1()
                            .border_color(if on { t.text } else { t.text4 })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(on, |d| d.child(div().size(px(6.)).rounded_full().bg(t.text))),
                    )
                    .child(o.label.clone())
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .when(!label.is_empty(), |d| {
                d.child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text2).child(label.to_string()))
            })
            .child(div().rounded(px(8.)).border_1().border_color(t.border).overflow_hidden().flex().flex_col().children(rows))
    }

    /// The bridge's own words here are about copying cookies by hand, so they aren't shown.
    fn render_browser(&self, t: &Theme, cookies: &CookieRequest, cx: &mut Context<Self>) -> AnyElement {
        let open = self.web.is_some();
        if cookies.hidden {
            if open {
                return status_banner(t, &Status::Working(format!("Checking with {}…", self.network.name))).into_any_element();
            }
            return wide(button(t, "bridge-page", "Try again", Kind::Primary, false, cx.listener(|this, _, w, cx| this.open_page(w, cx))))
                .into_any_element();
        }
        column()
            .child(paragraph(t, format!(
                "Sign in on {}, in a separate window. The window closes when you are signed in. Its title shows the site you are on.",
                host_of(&cookies.url)
            )))
            .child(wide(button(
                t,
                "bridge-page",
                if open { "Waiting for the sign-in window…" } else { "Open sign-in window" },
                Kind::Primary,
                open,
                cx.listener(|this, _, w, cx| this.open_page(w, cx)),
            )))
            .into_any_element()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{ConfigKind, Field, bridge, bridge_config, check, module_size, new_id, qr_modules, secret, warning};

    fn field(kind: &str, pattern: Option<&str>) -> Field {
        Field { id: "f".into(), name: "Code".into(), kind: kind.into(), pattern: pattern.map(Into::into), ..Default::default() }
    }

    #[test]
    fn only_unofficial_networks_get_the_warning() {
        let w = |id| warning(bridge::network(id).unwrap());
        assert!(w("whatsapp").unwrap().starts_with("WhatsApp does not support third-party apps"));
        assert_eq!(w("bluesky"), None);
        assert_eq!(w("telegram"), None);
    }

    #[test]
    fn configs_name_the_network_and_ids_never_repeat() {
        let n = bridge::network("signal").unwrap();
        let c = bridge_config(n, &new_id(n), "+1 555 010 0100");
        assert_eq!((c.kind, c.network.as_deref(), c.label.as_str()), (ConfigKind::Bridge, Some("signal"), "Signal"));
        assert_eq!(c.address, "+1 555 010 0100");
        assert!(c.id.starts_with("signal-"));
        assert_ne!(new_id(n), new_id(n));
    }

    #[test]
    fn values_are_checked_before_they_are_sent() {
        assert!(check(&field("phone_number", None), "555").unwrap().contains('+'));
        assert_eq!(check(&field("phone_number", None), "+1555"), None);
        assert!(check(&field("email", None), "nope").is_some());
        assert!(check(&field("2fa_code", Some("^[0-9]{6}$")), "12").unwrap().contains("code"));
        assert_eq!(check(&field("2fa_code", Some("^[0-9]{6}$")), "123456"), None);
        assert_eq!(check(&field("text", Some("(?!unsupported)")), "x"), None);
        assert!(secret("password") && secret("token") && !secret("2fa_code"));
    }

    #[test]
    fn qr_codes_fit_the_tile_in_whole_pixels() {
        let (width, modules) = qr_modules(&"2@abc".repeat(48)).unwrap();
        assert_eq!(modules.len(), width * width);
        assert!(modules.iter().take(7).all(|m| *m), "a finder pattern starts the first row");
        for tile in [248., 496.] {
            let m = module_size(tile, width);
            assert!(m >= 2. && m.fract() == 0. && m * (width + 8) as f32 <= tile);
        }
    }
}
