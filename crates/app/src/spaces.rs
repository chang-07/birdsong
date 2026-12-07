use birdsong_core::AccountKind;
use serde::{Deserialize, Serialize};

pub const DEFAULTS_KEY: &str = "birdsong.workspaces";
pub const HOTKEY_SLOTS: usize = 9;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum Members {
    All,
    Chats,
    Mail,
    Accounts { ids: Vec<String> },
}

impl Members {
    pub fn contains(&self, account_id: &str, kind: AccountKind) -> bool {
        match self {
            Self::All => true,
            Self::Chats => kind != AccountKind::Email,
            Self::Mail => kind == AccountKind::Email,
            Self::Accounts { ids } => ids.iter().any(|i| i == account_id),
        }
    }

    pub fn resolve(&self, accounts: &[(String, AccountKind)]) -> Option<Vec<String>> {
        match self {
            Self::All => None,
            Self::Accounts { ids } => Some(ids.clone()),
            _ => Some(accounts.iter().filter(|(id, kind)| self.contains(id, *kind)).map(|(id, _)| id.clone()).collect()),
        }
    }

    pub fn summary(&self, names: &[(String, String)]) -> String {
        match self {
            Self::All => "All accounts".into(),
            Self::Chats => "All chat accounts".into(),
            Self::Mail => "All mail accounts".into(),
            Self::Accounts { ids } if ids.is_empty() => "No accounts".into(),
            Self::Accounts { ids } => {
                let labels: Vec<&str> =
                    ids.iter().filter_map(|id| names.iter().find(|(i, _)| i == id).map(|(_, l)| l.as_str())).collect();
                match labels.len() {
                    0 => format!("{} accounts", ids.len()),
                    1..=2 => labels.join(", "),
                    n => format!("{} +{} more", labels.iter().take(2).copied().collect::<Vec<_>>().join(", "), n - 2),
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    pub id: String,
    pub name: String,
    pub members: Members,
    #[serde(default)]
    pub needs_you: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spaces {
    list: Vec<Space>,
    active: String,
}

impl Default for Spaces {
    fn default() -> Self {
        Self::seeded()
    }
}

fn space(id: &str, name: &str, members: Members, needs_you: bool) -> Space {
    Space { id: id.into(), name: name.into(), members, needs_you }
}

impl Spaces {
    pub fn seeded() -> Self {
        Self {
            list: vec![
                space("inbox", "Inbox", Members::All, true),
                space("chats", "Chats", Members::Chats, false),
                space("mail", "Mail", Members::Mail, false),
            ],
            active: "inbox".into(),
        }
    }

    pub fn decode(data: Option<&[u8]>) -> Self {
        let parsed = data.and_then(|d| serde_json::from_slice::<Self>(d).ok());
        let mut s = match parsed {
            Some(s) if !s.list.is_empty() => s,
            _ => return Self::seeded(),
        };
        let mut seen = std::collections::HashSet::new();
        s.list.retain(|sp| seen.insert(sp.id.clone()));
        if s.get(&s.active).is_none() {
            s.active = s.list.first().map(|sp| sp.id.clone()).unwrap_or_default();
        }
        s
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    pub fn list(&self) -> &[Space] {
        &self.list
    }

    pub fn get(&self, id: &str) -> Option<&Space> {
        self.list.iter().find(|s| s.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Space> {
        self.list.iter_mut().find(|s| s.id == id)
    }

    pub fn active_id(&self) -> &str {
        &self.active
    }

    pub fn current(&self) -> Option<&Space> {
        self.get(&self.active).or_else(|| self.list.first())
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.list.iter().position(|s| s.id == id)
    }

    pub fn nth(&self, index: usize) -> Option<&str> {
        self.list.get(index).map(|s| s.id.as_str())
    }

    pub fn step(&self, offset: isize) -> Option<&str> {
        let n = self.list.len() as isize;
        if n == 0 {
            return None;
        }
        let at = self.position(&self.active).unwrap_or(0) as isize;
        self.nth((at + offset).rem_euclid(n) as usize)
    }

    pub fn activate(&mut self, id: &str) -> bool {
        if self.active == id || self.get(id).is_none() {
            return false;
        }
        self.active = id.to_string();
        true
    }

    pub fn find_containing(&self, account_id: &str, kind: AccountKind) -> Option<&str> {
        let fits = |s: &&Space| s.members.contains(account_id, kind);
        self.current()
            .filter(|s| fits(s) && !s.needs_you)
            .or_else(|| self.list.iter().filter(fits).find(|s| !s.needs_you))
            .or_else(|| self.list.iter().find(fits))
            .map(|s| s.id.as_str())
    }

    pub fn add(&mut self, name: &str, members: Members) -> String {
        let id = loop {
            let candidate = format!("ws-{}", uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect::<String>());
            if self.get(&candidate).is_none() {
                break candidate;
            }
        };
        let name = unique_name(&self.list, name.trim());
        self.list.push(Space { id: id.clone(), name, members, needs_you: false });
        id
    }

    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        let name = name.trim();
        match self.get_mut(id) {
            Some(s) if !name.is_empty() && s.name != name => {
                s.name = name.to_string();
                true
            }
            _ => false,
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        if self.list.len() <= 1 {
            return false;
        }
        let Some(at) = self.position(id) else { return false };
        self.list.remove(at);
        if self.active == id {
            let next = at.min(self.list.len().saturating_sub(1));
            self.active = self.nth(next).unwrap_or_default().to_string();
        }
        true
    }

    pub fn move_by(&mut self, id: &str, offset: isize) -> bool {
        let Some(at) = self.position(id) else { return false };
        let to = (at as isize + offset).clamp(0, self.list.len() as isize - 1) as usize;
        if to == at {
            return false;
        }
        let s = self.list.remove(at);
        self.list.insert(to, s);
        true
    }

    pub fn set_members(&mut self, id: &str, members: Members) -> bool {
        match self.get_mut(id) {
            Some(s) if s.members != members => {
                s.members = members;
                true
            }
            _ => false,
        }
    }

    pub fn toggle_account(&mut self, id: &str, account_id: &str, accounts: &[(String, AccountKind)]) -> bool {
        let Some(s) = self.get_mut(id) else { return false };
        let mut ids = match &s.members {
            Members::Accounts { ids } => ids.clone(),
            m => m.resolve(accounts).unwrap_or_else(|| accounts.iter().map(|(i, _)| i.clone()).collect()),
        };
        match ids.iter().position(|i| i == account_id) {
            Some(at) => {
                ids.remove(at);
            }
            None => ids.push(account_id.to_string()),
        }
        s.members = Members::Accounts { ids };
        true
    }

    pub fn set_needs_you(&mut self, id: &str, on: bool) -> bool {
        match self.get_mut(id) {
            Some(s) if s.needs_you != on => {
                s.needs_you = on;
                true
            }
            _ => false,
        }
    }
}

fn unique_name(list: &[Space], base: &str) -> String {
    let base = if base.is_empty() { "Workspace" } else { base };
    let taken = |n: &str| list.iter().any(|s| s.name.eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap_or_else(|| base.to_string())
}

pub fn persist_enabled() -> bool {
    std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_none()
}

#[cfg(target_os = "macos")]
pub fn load() -> Spaces {
    use objc2_foundation::{NSString, NSUserDefaults};
    if !persist_enabled() {
        return Spaces::seeded();
    }
    let data = NSUserDefaults::standardUserDefaults().dataForKey(&NSString::from_str(DEFAULTS_KEY)).map(|d| d.to_vec());
    Spaces::decode(data.as_deref())
}

#[cfg(target_os = "macos")]
pub fn save(spaces: &Spaces) {
    use objc2_foundation::{NSData, NSString, NSUserDefaults};
    if !persist_enabled() {
        return;
    }
    let value = NSData::with_bytes(&spaces.encode());
    unsafe { NSUserDefaults::standardUserDefaults().setObject_forKey(Some(&value), &NSString::from_str(DEFAULTS_KEY)) };
}

#[cfg(not(target_os = "macos"))]
pub fn load() -> Spaces {
    Spaces::seeded()
}

#[cfg(not(target_os = "macos"))]
pub fn save(_: &Spaces) {}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
    use super::*;

    fn accounts() -> Vec<(String, AccountKind)> {
        vec![
            ("work-mail".into(), AccountKind::Email),
            ("beeper".into(), AccountKind::Matrix),
            ("imessage".into(), AccountKind::Matrix),
            ("home-mail".into(), AccountKind::Email),
        ]
    }

    fn names(s: &Spaces) -> Vec<&str> {
        s.list().iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn nothing_saved_seeds_the_three_old_tabs() {
        for data in [None, Some(&b""[..]), Some(&b"not json"[..]), Some(&br#"{"list":[],"active":"x"}"#[..])] {
            let s = Spaces::decode(data);
            assert_eq!(names(&s), ["Inbox", "Chats", "Mail"]);
            assert_eq!(s.active_id(), "inbox");
            let inbox = s.current().unwrap();
            assert!(inbox.needs_you);
            assert_eq!(inbox.members, Members::All);
            assert_eq!(s.get("chats").unwrap().members, Members::Chats);
            assert_eq!(s.get("mail").unwrap().members, Members::Mail);
            assert!(!s.get("chats").unwrap().needs_you);
        }
    }

    #[test]
    fn round_trips_and_repairs_a_dangling_active_id() {
        let mut s = Spaces::seeded();
        let id = s.add("Work", Members::Accounts { ids: vec!["work-mail".into(), "beeper".into()] });
        s.activate(&id);
        let back = Spaces::decode(Some(&s.encode()));
        assert_eq!(back, s);
        let json = String::from_utf8(s.encode()).unwrap();
        assert!(json.contains(r#""members":{"type":"accounts","ids":["work-mail","beeper"]}"#), "{json}");
        let dangling = json.replace(&format!(r#""active":"{id}""#), r#""active":"gone""#);
        assert_eq!(Spaces::decode(Some(dangling.as_bytes())).active_id(), "inbox");
    }

    #[test]
    fn membership_resolves_to_an_account_set() {
        let a = accounts();
        assert_eq!(Members::All.resolve(&a), None);
        assert_eq!(Members::Chats.resolve(&a), Some(vec!["beeper".into(), "imessage".into()]));
        assert_eq!(Members::Mail.resolve(&a), Some(vec!["work-mail".into(), "home-mail".into()]));
        let work = Members::Accounts { ids: vec!["work-mail".into(), "beeper".into()] };
        assert_eq!(work.resolve(&a), Some(vec!["work-mail".into(), "beeper".into()]));
        assert!(work.contains("beeper", AccountKind::Matrix));
        assert!(!work.contains("imessage", AccountKind::Matrix));
        assert_eq!(Members::Accounts { ids: vec![] }.resolve(&a), Some(vec![]));
    }

    #[test]
    fn next_and_previous_wrap_around() {
        let mut s = Spaces::seeded();
        assert_eq!(s.step(1), Some("chats"));
        assert_eq!(s.step(-1), Some("mail"));
        s.activate("mail");
        assert_eq!(s.step(1), Some("inbox"));
        assert_eq!(s.step(-1), Some("chats"));
        assert_eq!(s.nth(2), Some("mail"));
        assert_eq!(s.nth(3), None);
    }

    #[test]
    fn create_rename_reorder_delete() {
        let mut s = Spaces::seeded();
        let id = s.add("Chats", Members::Accounts { ids: vec![] });
        assert_eq!(s.get(&id).unwrap().name, "Chats 2");
        assert!(s.rename(&id, "  Work "));
        assert!(!s.rename(&id, "   "));
        assert_eq!(s.get(&id).unwrap().name, "Work");
        assert!(s.move_by(&id, -2));
        assert_eq!(names(&s), ["Inbox", "Work", "Chats", "Mail"]);
        assert!(!s.move_by("inbox", -1));
        s.activate(&id);
        assert!(s.remove(&id));
        assert_eq!(s.active_id(), "chats");
        assert!(s.remove("mail"));
        assert!(s.remove("chats"));
        assert_eq!(s.active_id(), "inbox");
        assert!(!s.remove("inbox"));
        assert_eq!(names(&s), ["Inbox"]);
    }

    #[test]
    fn toggling_an_account_pins_dynamic_membership() {
        let a = accounts();
        let mut s = Spaces::seeded();
        assert!(s.toggle_account("chats", "imessage", &a));
        assert_eq!(s.get("chats").unwrap().members, Members::Accounts { ids: vec!["beeper".into()] });
        assert!(s.toggle_account("chats", "work-mail", &a));
        assert_eq!(s.get("chats").unwrap().members, Members::Accounts { ids: vec!["beeper".into(), "work-mail".into()] });
        assert!(s.toggle_account("inbox", "home-mail", &a));
        assert_eq!(
            s.get("inbox").unwrap().members,
            Members::Accounts { ids: vec!["work-mail".into(), "beeper".into(), "imessage".into()] }
        );
        assert!(s.set_needs_you("mail", true));
        assert!(!s.set_needs_you("mail", true));
    }

    #[test]
    fn opening_a_chat_prefers_a_full_workspace_that_holds_it() {
        let mut s = Spaces::seeded();
        assert_eq!(s.find_containing("beeper", AccountKind::Matrix), Some("chats"));
        assert_eq!(s.find_containing("work-mail", AccountKind::Email), Some("mail"));
        let work = s.add("Work", Members::Accounts { ids: vec!["beeper".into()] });
        s.activate(&work);
        assert_eq!(s.find_containing("beeper", AccountKind::Matrix), Some(work.as_str()));
        assert_eq!(s.find_containing("imessage", AccountKind::Matrix), Some("chats"));
    }

    #[test]
    fn summaries_name_the_accounts() {
        let names = vec![("a".to_string(), "Work".to_string()), ("b".to_string(), "Beeper".to_string()), ("c".to_string(), "Home".to_string())];
        assert_eq!(Members::Mail.summary(&names), "All mail accounts");
        assert_eq!(Members::Accounts { ids: vec!["a".into(), "b".into()] }.summary(&names), "Work, Beeper");
        assert_eq!(Members::Accounts { ids: vec!["a".into(), "b".into(), "c".into()] }.summary(&names), "Work, Beeper +1 more");
        assert_eq!(Members::Accounts { ids: vec![] }.summary(&names), "No accounts");
    }
}
