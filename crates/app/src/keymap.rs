use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::model::{Mode, Model};
use crate::workspace as ws;

actions!(
    shortcuts,
    [
        ShowShortcuts,
        NextSection,
        PrevSection,
        GoAssistant,
        ZoomIn,
        ZoomOut,
        ActualSize,
        GoSpace1,
        GoSpace2,
        GoSpace3,
        GoSpace4,
        GoSpace5,
        GoSpace6,
        GoSpace7,
        GoSpace8,
        GoSpace9,
        NextSpace,
        PrevSpace,
        EditSpaces,
    ]
);

pub const SHIFT: u32 = 1 << 17;
pub const CONTROL: u32 = 1 << 18;
pub const OPTION: u32 = 1 << 19;
pub const COMMAND: u32 = 1 << 20;
const MODIFIER_MASK: u32 = SHIFT | CONTROL | OPTION | COMMAND;

pub const UP: &str = "↑";
pub const DOWN: &str = "↓";
pub const LEFT: &str = "←";
pub const RIGHT: &str = "→";
pub const RETURN: &str = "↵";
pub const TAB: &str = "⇥";
pub const SPACE: &str = "space";
pub const DELETE: &str = "⌫";
pub const ESCAPE: &str = "esc";

const DEFAULTS_KEY: &str = "birdsong.keyBindings";
const RESERVED: [&str; 7] = ["q", "w", "c", "v", "x", "a", "z"];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum ShortcutAction {
    NewAsk,
    Palette,
    ChatSwitcher,
    AgentSwitcher,
    Search,
    Shortcuts,
    Settings,
    Accounts,
    Approvals,
    NextChat,
    PreviousChat,
    NextSection,
    PreviousSection,
    ToggleSidebar,
    Assistant,
    Inbox,
    Unread,
    Archived,
    Calendar,
    Reply,
    Summarize,
    SuggestReply,
    ToggleRead,
    Archive,
    Mute,
    ZoomIn,
    ZoomOut,
    ActualSize,
    Workspace(u8),
    NextWorkspace,
    PreviousWorkspace,
}

use ShortcutAction as S;

pub const ALL: [ShortcutAction; 39] = [
    S::NewAsk,
    S::Palette,
    S::ChatSwitcher,
    S::AgentSwitcher,
    S::Search,
    S::Shortcuts,
    S::Settings,
    S::Accounts,
    S::Approvals,
    S::NextChat,
    S::PreviousChat,
    S::NextSection,
    S::PreviousSection,
    S::ToggleSidebar,
    S::Assistant,
    S::Inbox,
    S::Unread,
    S::Archived,
    S::Calendar,
    S::Reply,
    S::Summarize,
    S::SuggestReply,
    S::ToggleRead,
    S::Archive,
    S::Mute,
    S::ZoomIn,
    S::ZoomOut,
    S::ActualSize,
    S::NextWorkspace,
    S::PreviousWorkspace,
    S::Workspace(1),
    S::Workspace(2),
    S::Workspace(3),
    S::Workspace(4),
    S::Workspace(5),
    S::Workspace(6),
    S::Workspace(7),
    S::Workspace(8),
    S::Workspace(9),
];

pub const GROUPS: [&str; 5] = ["General", "Navigate", "View", "Workspaces", "Conversation"];

const WORKSPACE_RAW: [&str; 9] = ["workspace1", "workspace2", "workspace3", "workspace4", "workspace5", "workspace6", "workspace7", "workspace8", "workspace9"];
const WORKSPACE_TITLE: [&str; 9] = ["Workspace 1", "Workspace 2", "Workspace 3", "Workspace 4", "Workspace 5", "Workspace 6", "Workspace 7", "Workspace 8", "Workspace 9"];
const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

impl ShortcutAction {
    pub fn raw(self) -> &'static str {
        match self {
            S::NewAsk => "newAsk",
            S::Palette => "palette",
            S::ChatSwitcher => "chatSwitcher",
            S::AgentSwitcher => "agentSwitcher",
            S::Search => "search",
            S::Shortcuts => "shortcuts",
            S::Settings => "settings",
            S::Accounts => "accounts",
            S::Approvals => "approvals",
            S::NextChat => "nextChat",
            S::PreviousChat => "previousChat",
            S::NextSection => "nextSection",
            S::PreviousSection => "previousSection",
            S::ToggleSidebar => "toggleSidebar",
            S::Assistant => "assistant",
            S::Inbox => "inbox",
            S::Unread => "unread",
            S::Archived => "archived",
            S::Calendar => "calendar",
            S::Reply => "reply",
            S::Summarize => "summarize",
            S::SuggestReply => "suggestReply",
            S::ToggleRead => "toggleRead",
            S::Archive => "archive",
            S::Mute => "mute",
            S::ZoomIn => "zoomIn",
            S::ZoomOut => "zoomOut",
            S::ActualSize => "actualSize",
            S::Workspace(n) => slot(&WORKSPACE_RAW, n).unwrap_or("workspace"),
            S::NextWorkspace => "nextWorkspace",
            S::PreviousWorkspace => "previousWorkspace",
        }
    }

    pub fn workspace(index: usize) -> Option<Self> {
        (index < crate::spaces::HOTKEY_SLOTS).then(|| S::Workspace(index as u8 + 1))
    }

    pub fn title(self) -> &'static str {
        match self {
            S::NewAsk => "New ask",
            S::Palette => "Command palette",
            S::ChatSwitcher => "Jump to a chat",
            S::AgentSwitcher => "Jump to an assistant chat",
            S::Search => "Search",
            S::Shortcuts => "Keyboard shortcuts",
            S::Settings => "Settings",
            S::Accounts => "Accounts",
            S::Approvals => "Drafts to approve",
            S::NextChat => "Next chat",
            S::PreviousChat => "Previous chat",
            S::NextSection => "Next sidebar item",
            S::PreviousSection => "Previous sidebar item",
            S::ToggleSidebar => "Show / hide sidebar",
            S::Assistant => "Assistant",
            S::Inbox => "Inbox",
            S::Unread => "Unread",
            S::Archived => "Archived",
            S::Calendar => "Calendar",
            S::Reply => "Jump to the message box",
            S::Summarize => "Summarize",
            S::SuggestReply => "Suggest a reply",
            S::ToggleRead => "Mark read / unread",
            S::Archive => "Archive",
            S::Mute => "Mute",
            S::ZoomIn => "Zoom in",
            S::ZoomOut => "Zoom out",
            S::ActualSize => "Actual size",
            S::Workspace(n) => slot(&WORKSPACE_TITLE, n).unwrap_or("Workspace"),
            S::NextWorkspace => "Next workspace",
            S::PreviousWorkspace => "Previous workspace",
        }
    }

    pub fn group(self) -> &'static str {
        match self {
            S::NewAsk | S::Palette | S::ChatSwitcher | S::AgentSwitcher | S::Search | S::Shortcuts | S::Settings | S::Accounts | S::Approvals => "General",
            S::NextChat
            | S::PreviousChat
            | S::NextSection
            | S::PreviousSection
            | S::ToggleSidebar
            | S::Assistant
            | S::Inbox
            | S::Unread
            | S::Archived
            | S::Calendar => "Navigate",
            S::Reply | S::Summarize | S::SuggestReply | S::ToggleRead | S::Archive | S::Mute => "Conversation",
            S::ZoomIn | S::ZoomOut | S::ActualSize => "View",
            S::Workspace(_) | S::NextWorkspace | S::PreviousWorkspace => "Workspaces",
        }
    }

    pub fn default_binding(self) -> Option<Binding> {
        let b = |key: &str, modifiers: u32| Some(Binding { key: key.into(), modifiers });
        match self {
            S::NewAsk => b("n", COMMAND),
            S::Palette => b("k", COMMAND),
            S::ChatSwitcher => b("l", COMMAND),
            S::AgentSwitcher => b("p", COMMAND),
            S::Search => b("f", COMMAND),
            S::Shortcuts => b("/", COMMAND),
            S::Settings => b(",", COMMAND),
            S::Accounts => None,
            S::Approvals => b("e", COMMAND | SHIFT),
            S::NextChat => b("]", COMMAND | SHIFT),
            S::PreviousChat => b("[", COMMAND | SHIFT),
            S::NextSection => b(DOWN, OPTION),
            S::PreviousSection => b(UP, OPTION),
            S::ToggleSidebar => b("s", COMMAND | CONTROL),
            S::Assistant => b("1", COMMAND),
            S::Inbox => b("2", COMMAND),
            S::Unread => b("3", COMMAND),
            S::Archived => b("4", COMMAND),
            S::Calendar => b("5", COMMAND),
            S::Reply => b("j", COMMAND),
            S::Summarize => b("s", COMMAND | SHIFT),
            S::SuggestReply => b("r", COMMAND | SHIFT),
            S::ToggleRead => b("u", COMMAND | SHIFT),
            S::Archive => b("e", COMMAND),
            S::Mute => b("m", COMMAND | SHIFT),
            S::ZoomIn => b("=", COMMAND),
            S::ZoomOut => b("-", COMMAND),
            S::ActualSize => b("0", COMMAND),
            S::Workspace(n) => slot(&DIGITS, n).and_then(|d| b(d, CONTROL)),
            S::NextWorkspace => b(RIGHT, CONTROL),
            S::PreviousWorkspace => b(LEFT, CONTROL),
        }
    }

    fn action(self) -> Box<dyn Action> {
        match self {
            S::NewAsk => Box::new(crate::assistant::NewAsk),
            S::Palette => Box::new(ws::OpenPalette),
            S::ChatSwitcher => Box::new(ws::ChatSwitcher),
            S::AgentSwitcher => Box::new(ws::AgentSwitcher),
            S::Search => Box::new(ws::FocusSearch),
            S::Shortcuts => Box::new(ShowShortcuts),
            S::Settings => Box::new(crate::settings::OpenSettings),
            S::Accounts => Box::new(crate::accounts::OpenAccounts),
            S::Approvals => Box::new(ws::OpenApprovals),
            S::NextChat => Box::new(ws::OpenNextChat),
            S::PreviousChat => Box::new(ws::OpenPrevChat),
            S::NextSection => Box::new(NextSection),
            S::PreviousSection => Box::new(PrevSection),
            S::ToggleSidebar => Box::new(ws::ToggleSidebar),
            S::Assistant => Box::new(GoAssistant),
            S::Inbox => Box::new(ws::GoInbox),
            S::Unread => Box::new(ws::ShowUnread),
            S::Archived => Box::new(ws::ShowArchived),
            S::Calendar => Box::new(ws::GoCalendar),
            S::Reply => Box::new(ws::Reply),
            S::Summarize => Box::new(crate::assistant::Summarize),
            S::SuggestReply => Box::new(crate::assistant::SuggestReply),
            S::ToggleRead => Box::new(ws::ToggleRead),
            S::Archive => Box::new(ws::Archive),
            S::Mute => Box::new(ws::Mute),
            S::ZoomIn => Box::new(ZoomIn),
            S::ZoomOut => Box::new(ZoomOut),
            S::ActualSize => Box::new(ActualSize),
            S::Workspace(n) => match n {
                1 => Box::new(GoSpace1),
                2 => Box::new(GoSpace2),
                3 => Box::new(GoSpace3),
                4 => Box::new(GoSpace4),
                5 => Box::new(GoSpace5),
                6 => Box::new(GoSpace6),
                7 => Box::new(GoSpace7),
                8 => Box::new(GoSpace8),
                _ => Box::new(GoSpace9),
            },
            S::NextWorkspace => Box::new(NextSpace),
            S::PreviousWorkspace => Box::new(PrevSpace),
        }
    }
}

fn slot(names: &'static [&'static str; 9], n: u8) -> Option<&'static str> {
    names.get(usize::from(n).checked_sub(1)?).copied()
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize, PartialOrd, Ord)]
pub struct Binding {
    pub key: String,
    pub modifiers: u32,
}

const SHIFTED: &[(&str, &str)] = &[
    ("[", "{"),
    ("]", "}"),
    ("\\", "|"),
    (";", ":"),
    ("'", "\""),
    (",", "<"),
    (".", ">"),
    ("/", "?"),
    ("-", "_"),
    ("=", "+"),
    ("`", "~"),
    ("1", "!"),
    ("2", "@"),
    ("3", "#"),
    ("4", "$"),
    ("5", "%"),
    ("6", "^"),
    ("7", "&"),
    ("8", "*"),
    ("9", "("),
    ("0", ")"),
];

impl Binding {
    pub fn has(&self, flag: u32) -> bool {
        self.modifiers & flag != 0
    }

    pub fn is_reserved(&self) -> bool {
        self.modifiers & MODIFIER_MASK == COMMAND && RESERVED.contains(&self.key.as_str())
    }

    pub fn display(&self) -> String {
        let mut s = String::new();
        for (flag, glyph) in [(CONTROL, "⌃"), (OPTION, "⌥"), (SHIFT, "⇧"), (COMMAND, "⌘")] {
            if self.has(flag) {
                s.push_str(glyph);
            }
        }
        if self.key.chars().count() == 1 {
            s.push_str(&self.key.to_uppercase());
        } else {
            s.push_str(&self.key);
        }
        s
    }

    pub fn keystroke(&self) -> Option<String> {
        let key = match self.key.as_str() {
            UP => "up".to_string(),
            DOWN => "down".into(),
            LEFT => "left".into(),
            RIGHT => "right".into(),
            RETURN => "enter".into(),
            TAB => "tab".into(),
            SPACE => "space".into(),
            DELETE => "backspace".into(),
            ESCAPE => "escape".into(),
            k if k.chars().count() == 1 => k.to_lowercase(),
            _ => return None,
        };
        let shifted = self.has(SHIFT).then(|| SHIFTED.iter().find(|(base, _)| *base == key)).flatten();
        let key = shifted.map_or(key, |(_, s)| (*s).to_string());
        let mut out = String::new();
        for (flag, name) in [(CONTROL, "ctrl-"), (OPTION, "alt-"), (SHIFT, "shift-"), (COMMAND, "cmd-")] {
            if self.has(flag) && !(flag == SHIFT && shifted.is_some()) {
                out.push_str(name);
            }
        }
        out.push_str(&key);
        Some(out)
    }

    pub fn from_keystroke(k: &Keystroke) -> Option<Self> {
        let m = k.modifiers;
        let mut modifiers = 0;
        if m.platform {
            modifiers |= COMMAND;
        }
        if m.shift {
            modifiers |= SHIFT;
        }
        if m.alt {
            modifiers |= OPTION;
        }
        if m.control {
            modifiers |= CONTROL;
        }
        let name = match k.key.as_str() {
            "up" => UP.to_string(),
            "down" => DOWN.into(),
            "left" => LEFT.into(),
            "right" => RIGHT.into(),
            "enter" => RETURN.into(),
            "tab" => TAB.into(),
            "space" => SPACE.into(),
            "backspace" => DELETE.into(),
            key => {
                let lower = key.to_lowercase();
                if lower.chars().count() != 1 || lower.chars().any(char::is_whitespace) {
                    return None;
                }
                match SHIFTED.iter().find(|(_, shifted)| *shifted == lower) {
                    Some((base, _)) => {
                        modifiers |= SHIFT;
                        (*base).to_string()
                    }
                    None => lower,
                }
            }
        };
        let arrow = [UP, DOWN, LEFT, RIGHT].contains(&name.as_str());
        let meaningful = modifiers & !SHIFT != 0 || (arrow && modifiers != 0);
        meaningful.then_some(Self { key: name, modifiers: modifiers & MODIFIER_MASK })
    }
}

pub type Overrides = BTreeMap<String, Option<Binding>>;

pub fn decode(data: &[u8]) -> Overrides {
    serde_json::from_slice(data).unwrap_or_default()
}

pub fn encode(overrides: &Overrides) -> Vec<u8> {
    serde_json::to_vec(overrides).unwrap_or_default()
}

#[derive(Default, Clone)]
pub struct KeyBindings {
    pub overrides: Overrides,
    bound: BTreeSet<(String, &'static str)>,
    persist: bool,
}

impl Global for KeyBindings {}

impl KeyBindings {
    pub fn binding(&self, action: ShortcutAction) -> Option<Binding> {
        match self.overrides.get(action.raw()) {
            Some(o) => o.clone(),
            None => action.default_binding(),
        }
    }

    pub fn hint(&self, action: ShortcutAction) -> Option<String> {
        self.binding(action).map(|b| b.display())
    }

    pub fn is_custom(&self, action: ShortcutAction) -> bool {
        self.overrides.contains_key(action.raw())
    }

    pub fn conflict(&self, binding: &Binding, excluding: ShortcutAction) -> Option<ShortcutAction> {
        ALL.into_iter().find(|a| *a != excluding && self.binding(*a).as_ref() == Some(binding))
    }

    pub fn set(&mut self, binding: Option<Binding>, action: ShortcutAction) {
        if let Some(b) = &binding
            && let Some(other) = self.conflict(b, action)
        {
            self.overrides.insert(other.raw().into(), None);
        }
        if binding == action.default_binding() {
            self.overrides.remove(action.raw());
        } else {
            self.overrides.insert(action.raw().into(), binding);
        }
    }

    pub fn reset(&mut self, action: ShortcutAction) {
        self.overrides.remove(action.raw());
    }

    pub fn reset_all(&mut self) {
        self.overrides.clear();
    }
}

pub fn install(model: Entity<Model>, cx: &mut App) {
    let persist = std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_none();
    let overrides = load().unwrap_or_default();
    let mut keys = KeyBindings { overrides, bound: BTreeSet::new(), persist };
    // ⌘, opens Settings now. A binding saved before that keeps ⌘, for its own
    // action, and Settings gives way instead of firing both.
    if let Some(d) = S::Settings.default_binding()
        && !keys.is_custom(S::Settings)
        && keys.conflict(&d, S::Settings).is_some()
    {
        keys.overrides.insert(S::Settings.raw().into(), None);
    }
    cx.set_global(keys);
    apply(cx);
    let set_mode = |model: &Entity<Model>, mode: Mode, cx: &mut App| {
        model.update(cx, |m, cx| {
            m.mode = mode;
            cx.notify();
        })
    };
    let m = model.clone();
    cx.on_action(move |_: &GoAssistant, cx| set_mode(&m, Mode::Assistant, cx));
    let go = |index: usize| {
        let m = model.clone();
        move |cx: &mut App| m.update(cx, |m, cx| m.show_space_at(index, cx))
    };
    macro_rules! go_space {
        ($($action:ident => $index:expr),*) => {$(
            let f = go($index);
            cx.on_action(move |_: &$action, cx| f(cx));
        )*};
    }
    go_space!(GoSpace1 => 0, GoSpace2 => 1, GoSpace3 => 2, GoSpace4 => 3, GoSpace5 => 4, GoSpace6 => 5, GoSpace7 => 6, GoSpace8 => 7, GoSpace9 => 8);
    let m = model.clone();
    cx.on_action(move |_: &NextSpace, cx| m.update(cx, |m, cx| m.step_space(1, cx)));
    let m = model.clone();
    cx.on_action(move |_: &PrevSpace, cx| m.update(cx, |m, cx| m.step_space(-1, cx)));
    let m = model;
    cx.on_action(move |_: &EditSpaces, cx| crate::spaces_ui::open(&m, None, cx));
    cx.on_action(|_: &ShowShortcuts, cx| crate::shortcuts::toggle(cx));
}

pub fn update(cx: &mut App, f: impl FnOnce(&mut KeyBindings)) {
    if !cx.has_global::<KeyBindings>() {
        return;
    }
    cx.update_global::<KeyBindings, _>(|k, _| f(k));
    let (persist, data) = {
        let k = cx.global::<KeyBindings>();
        (k.persist, encode(&k.overrides))
    };
    if persist {
        save(&data);
    }
    apply(cx);
    cx.refresh_windows();
}

fn apply(cx: &mut App) {
    let Some(k) = cx.try_global::<KeyBindings>() else { return };
    let mut next: Vec<(String, ShortcutAction)> = vec![];
    for a in ALL {
        if let Some(stroke) = k.binding(a).and_then(|b| b.keystroke()) {
            next.push((stroke, a));
        }
    }
    let previous: Vec<(String, &'static str)> = k.bound.iter().cloned().collect();
    let mut bindings = vec![];
    for (stroke, name) in &previous {
        if let Ok(b) = KeyBinding::load(stroke, Box::new(Unbind(SharedString::from(*name))), None, false, None, cx) {
            bindings.push(b);
        }
    }
    let mut bound = BTreeSet::new();
    for (stroke, a) in next {
        let action = a.action();
        let name = action.name();
        match KeyBinding::load(&stroke, action, None, false, None, cx) {
            Ok(b) => {
                bindings.push(b);
                bound.insert((stroke, name));
            }
            Err(e) => tracing::warn!("skipping shortcut {stroke}: {e}"),
        }
    }
    cx.bind_keys(bindings);
    cx.update_global::<KeyBindings, _>(|k, _| k.bound = bound);
}

#[cfg(target_os = "macos")]
fn load() -> Option<Overrides> {
    use objc2_foundation::{NSString, NSUserDefaults};
    let defaults = NSUserDefaults::standardUserDefaults();
    let data = defaults.dataForKey(&NSString::from_str(DEFAULTS_KEY))?;
    Some(decode(&data.to_vec()))
}

#[cfg(target_os = "macos")]
fn save(data: &[u8]) {
    use objc2_foundation::{NSData, NSString, NSUserDefaults};
    let defaults = NSUserDefaults::standardUserDefaults();
    let value = NSData::with_bytes(data);
    unsafe { defaults.setObject_forKey(Some(&value), &NSString::from_str(DEFAULTS_KEY)) };
}

#[cfg(not(target_os = "macos"))]
fn load() -> Option<Overrides> {
    None
}

#[cfg(not(target_os = "macos"))]
fn save(_: &[u8]) {}

#[cfg(test)]
mod tests {
    use super::{ALL, Binding, COMMAND, KeyBindings, S, SHIFT, decode, encode};

    #[test]
    fn shifted_punctuation_matches_macos_keystrokes() {
        let b = |key: &str, modifiers| Binding { key: key.into(), modifiers }.keystroke();
        assert_eq!(b("[", COMMAND | SHIFT).as_deref(), Some("cmd-{"));
        assert_eq!(b("]", COMMAND | SHIFT).as_deref(), Some("cmd-}"));
        assert_eq!(b("1", COMMAND | SHIFT).as_deref(), Some("cmd-!"));
        assert_eq!(b("u", COMMAND | SHIFT).as_deref(), Some("shift-cmd-u"));
        assert_eq!(b("[", COMMAND).as_deref(), Some("cmd-["));
    }
    use gpui_kit::{Keystroke, OperatingSystem};

    #[test]
    fn reads_swift_json() {
        let json = r#"{"archive":{"key":"j","modifiers":1048576},"mute":null,"nextChat":{"key":"↓","modifiers":524288}}"#;
        let o = decode(json.as_bytes());
        let k = KeyBindings { overrides: o, ..Default::default() };
        assert_eq!(k.binding(S::Archive).and_then(|b| b.keystroke()).as_deref(), Some("cmd-j"));
        assert_eq!(k.binding(S::Mute), None);
        assert!(k.is_custom(S::Mute));
        assert_eq!(k.binding(S::NextChat).and_then(|b| b.keystroke()).as_deref(), Some("alt-down"));
        assert_eq!(k.binding(S::Palette).and_then(|b| b.keystroke()).as_deref(), Some("cmd-k"));
        assert_eq!(k.hint(S::ToggleSidebar).as_deref(), Some("⌃⌘S"));
    }

    #[test]
    fn writes_swift_json() {
        let mut k = KeyBindings::default();
        k.set(Some(Binding { key: "e".into(), modifiers: COMMAND }), S::Mute);
        assert_eq!(k.binding(S::Archive), None);
        let text = String::from_utf8(encode(&k.overrides)).unwrap_or_default();
        assert_eq!(text, r#"{"archive":null,"mute":{"key":"e","modifiers":1048576}}"#);
        k.set(Some(Binding { key: "m".into(), modifiers: COMMAND | SHIFT }), S::Mute);
        assert!(!k.is_custom(S::Mute));
    }

    #[test]
    fn recording_rules() {
        let ks = |s: &str| Keystroke::parse_with_os(s, OperatingSystem::Mac).ok();
        let rec = |s: &str| ks(s).and_then(|k| Binding::from_keystroke(&k));
        assert_eq!(rec("cmd-shift-}"), Some(Binding { key: "]".into(), modifiers: COMMAND | SHIFT }));
        assert_eq!(rec("shift-a"), None);
        assert_eq!(rec("a"), None);
        assert_eq!(rec("shift-up").map(|b| b.display()).as_deref(), Some("⇧↑"));
        assert_eq!(rec("cmd-k").and_then(|b| b.keystroke()).as_deref(), Some("cmd-k"));
        for reserved in ["cmd-q", "cmd-w", "cmd-c", "cmd-v", "cmd-x", "cmd-a", "cmd-z"] {
            assert!(rec(reserved).is_some_and(|b| b.is_reserved()), "{reserved}");
        }
        assert!(!rec("cmd-shift-z").is_some_and(|b| b.is_reserved()));
        assert!(!rec("cmd-k").is_some_and(|b| b.is_reserved()));
    }

    #[test]
    fn workspace_hotkeys_default_to_control_digits_and_arrows() {
        let stroke = |a: super::ShortcutAction| a.default_binding().and_then(|b| b.keystroke());
        for n in 1..=9u8 {
            assert_eq!(stroke(S::Workspace(n)), Some(format!("ctrl-{n}")));
            assert_eq!(S::Workspace(n).group(), "Workspaces");
            assert_eq!(S::Workspace(n).raw(), format!("workspace{n}"));
        }
        assert_eq!(stroke(S::NextWorkspace).as_deref(), Some("ctrl-right"));
        assert_eq!(stroke(S::PreviousWorkspace).as_deref(), Some("ctrl-left"));
        assert_eq!(S::Workspace(1).default_binding().map(|b| b.display()).as_deref(), Some("⌃1"));
        assert_eq!(super::ShortcutAction::workspace(0), Some(S::Workspace(1)));
        assert_eq!(super::ShortcutAction::workspace(8), Some(S::Workspace(9)));
        assert_eq!(super::ShortcutAction::workspace(9), None);
        assert!(ALL.contains(&S::Workspace(9)) && ALL.contains(&S::NextWorkspace) && ALL.contains(&S::PreviousWorkspace));
    }

    #[test]
    fn workspace_hotkeys_rebind_and_persist_like_the_rest() {
        let mut k = KeyBindings::default();
        k.set(Some(Binding { key: "1".into(), modifiers: super::OPTION }), S::Workspace(1));
        assert_eq!(k.hint(S::Workspace(1)).as_deref(), Some("⌥1"));
        let text = String::from_utf8(encode(&k.overrides)).unwrap_or_default();
        assert_eq!(text, r#"{"workspace1":{"key":"1","modifiers":524288}}"#);
        let back = KeyBindings { overrides: decode(text.as_bytes()), ..Default::default() };
        assert_eq!(back.binding(S::Workspace(1)).and_then(|b| b.keystroke()).as_deref(), Some("alt-1"));
        k.set(Some(Binding { key: super::RIGHT.into(), modifiers: super::CONTROL }), S::NextChat);
        assert_eq!(k.binding(S::NextWorkspace), None);
    }

    #[test]
    fn defaults_and_names_are_unique() {
        let mut strokes = std::collections::BTreeSet::new();
        let mut raws = std::collections::BTreeSet::new();
        for a in ALL {
            assert!(raws.insert(a.raw()), "{}", a.raw());
            if let Some(s) = a.default_binding().and_then(|b| b.keystroke()) {
                assert!(strokes.insert(s.clone()), "{s}");
            }
            assert!(super::GROUPS.contains(&a.group()));
        }
    }

    #[test]
    fn defaults_parse_as_keystrokes() {
        for a in ALL {
            if let Some(stroke) = a.default_binding().and_then(|b| b.keystroke()) {
                assert!(Keystroke::parse_with_os(&stroke, OperatingSystem::Mac).is_ok(), "{stroke}");
            }
        }
    }
}
