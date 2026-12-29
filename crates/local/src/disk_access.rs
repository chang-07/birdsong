//! Full Disk Access: macOS lets Birdsong read the Messages database and Apple
//! Mail's index only when the user turns it on in System Settings. A change of
//! bundle id, a new signature or a macOS update can turn it off again, so the
//! app checks it at launch and keeps checking while it runs.

use std::path::Path;

use birdsong_core::{AccountConfig, ConfigKind};

/// Opens System Settings › Privacy & Security › Full Disk Access.
pub const SETTINGS_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

/// Protected files and folders, most reliable first. The TCC database exists on
/// every Mac, so it answers even for people with no Messages or Mail data.
const PROBES: [&str; 4] =
    ["Library/Application Support/com.apple.TCC/TCC.db", "Library/Messages/chat.db", "Library/Mail", "Library/Safari"];

pub fn granted() -> bool {
    dirs::home_dir().is_some_and(|home| granted_in(&home))
}

/// True when any protected path under `home` can be read. A path that is
/// missing says nothing either way, so it is skipped.
pub fn granted_in(home: &Path) -> bool {
    PROBES.iter().any(|p| {
        let path = home.join(p);
        if path.is_dir() { std::fs::read_dir(&path).is_ok() } else { std::fs::File::open(&path).is_ok() }
    })
}

/// True when one of these accounts reads a protected local database.
pub fn needed(accounts: &[AccountConfig]) -> bool {
    accounts.iter().any(|a| matches!(a.kind, ConfigKind::Imessage | ConfigKind::Applemail | ConfigKind::Whatsapp))
}

/// Names of the accounts that stop working without Full Disk Access, for a banner.
pub fn affected(accounts: &[AccountConfig]) -> Vec<&'static str> {
    let mut names = Vec::new();
    if accounts.iter().any(|a| a.kind == ConfigKind::Imessage) {
        names.push("iMessage");
    }
    if accounts.iter().any(|a| a.kind == ConfigKind::Applemail) {
        names.push("Apple Mail");
    }
    if accounts.iter().any(|a| a.kind == ConfigKind::Whatsapp) {
        names.push("WhatsApp");
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readable_probe_means_granted() {
        let home = tempfile::tempdir().unwrap();
        assert!(!granted_in(home.path()), "nothing there says nothing");
        std::fs::create_dir_all(home.path().join("Library/Messages")).unwrap();
        std::fs::write(home.path().join("Library/Messages/chat.db"), b"").unwrap();
        assert!(granted_in(home.path()));
    }

    #[test]
    fn only_local_databases_need_it() {
        let cfg = |kind| AccountConfig {
            id: "x".into(),
            kind,
            label: "x".into(),
            color: None,
            address: "x".into(),
            display_name: None,
            auth: None,
            imap: None,
            smtp: None,
            mailbox: None,
            backfill: None,
            oauth_client_id: None,
            oauth_provider: None,
            homeserver: None,
            presents_as: None,
            live_interval: None,
            space: None,
        };
        assert!(!needed(&[cfg(ConfigKind::Imap), cfg(ConfigKind::Beeper)]));
        assert!(needed(&[cfg(ConfigKind::Imap), cfg(ConfigKind::Imessage)]));
        assert_eq!(affected(&[cfg(ConfigKind::Applemail), cfg(ConfigKind::Imessage)]), ["iMessage", "Apple Mail"]);
    }
}
