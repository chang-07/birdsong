//! Preferences live in `NSUserDefaults`, which is keyed by bundle id. After the
//! rename the new id starts empty, so the few settings Birdsong saves (shortcuts,
//! zoom, link previews, auto-draft) are copied from the old id's plist once.
//! A key that already has a value under the new id is never overwritten.

use plist::{Dictionary, Value};

/// Every key the app stores in `NSUserDefaults`. Add new keys here too, or they
/// are not carried over.
pub const KEYS: [&str; 5] = ["agent.autoDraft", "embeds.linkPreviews", "uiZoom", "birdsong.keyBindings", "birdsong.workspaces"];

pub trait Sink {
    fn has(&self, key: &str) -> bool;
    fn set_bool(&mut self, key: &str, value: bool);
    fn set_double(&mut self, key: &str, value: f64);
    fn set_data(&mut self, key: &str, value: &[u8]);
}

/// Copies each known key from `old` that `sink` does not have yet. Returns how many.
pub fn copy_missing(old: &Dictionary, sink: &mut impl Sink) -> usize {
    let mut copied = 0;
    for key in KEYS {
        if sink.has(key) {
            continue;
        }
        match old.get(key) {
            Some(Value::Boolean(b)) => sink.set_bool(key, *b),
            Some(Value::Real(f)) => sink.set_double(key, *f),
            #[allow(clippy::cast_precision_loss)]
            Some(Value::Integer(i)) => match i.as_signed() {
                Some(n) => sink.set_double(key, n as f64),
                None => continue,
            },
            Some(Value::Data(d)) => sink.set_data(key, d),
            _ => continue,
        }
        copied += 1;
    }
    copied
}

/// Reads the old bundle id's preferences file. Skipped unless this process really is
/// the Birdsong bundle (not `cargo run`, not a test, not a snapshot run).
pub fn migrate_from_legacy_bundle() {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::NSBundle;
        let ours = NSBundle::mainBundle().bundleIdentifier().is_some_and(|id| id.to_string() == crate::BUNDLE_ID);
        if !ours || std::env::var_os("BIRDSONG_HOME").is_some() || std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some() {
            return;
        }
        let Some(home) = dirs::home_dir() else { return };
        let file = home.join("Library/Preferences").join(format!("{}.plist", crate::migrate::LEGACY_BUNDLE_ID));
        let Ok(Value::Dictionary(old)) = Value::from_file(&file) else { return };
        let n = copy_missing(&old, &mut macos::Defaults);
        if n > 0 {
            tracing::info!("copied {n} preference(s) from {}", crate::migrate::LEGACY_BUNDLE_ID);
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2_foundation::{NSData, NSString, NSUserDefaults};

    pub struct Defaults;

    impl super::Sink for Defaults {
        fn has(&self, key: &str) -> bool {
            NSUserDefaults::standardUserDefaults().objectForKey(&NSString::from_str(key)).is_some()
        }

        fn set_bool(&mut self, key: &str, value: bool) {
            NSUserDefaults::standardUserDefaults().setBool_forKey(value, &NSString::from_str(key));
        }

        fn set_double(&mut self, key: &str, value: f64) {
            NSUserDefaults::standardUserDefaults().setDouble_forKey(value, &NSString::from_str(key));
        }

        fn set_data(&mut self, key: &str, value: &[u8]) {
            let data = NSData::with_bytes(value);
            unsafe { NSUserDefaults::standardUserDefaults().setObject_forKey(Some(&data), &NSString::from_str(key)) };
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
    use std::collections::HashMap;

    use super::*;

    #[derive(Default)]
    struct Memory(HashMap<String, String>);

    impl Sink for Memory {
        fn has(&self, key: &str) -> bool {
            self.0.contains_key(key)
        }
        fn set_bool(&mut self, key: &str, value: bool) {
            self.0.insert(key.into(), format!("bool:{value}"));
        }
        fn set_double(&mut self, key: &str, value: f64) {
            self.0.insert(key.into(), format!("double:{value}"));
        }
        fn set_data(&mut self, key: &str, value: &[u8]) {
            self.0.insert(key.into(), format!("data:{}", value.len()));
        }
    }

    fn old_prefs() -> Dictionary {
        let mut d = Dictionary::new();
        d.insert("agent.autoDraft".into(), Value::Boolean(true));
        d.insert("embeds.linkPreviews".into(), Value::Boolean(false));
        d.insert("uiZoom".into(), Value::Real(1.25));
        d.insert("birdsong.keyBindings".into(), Value::Data(vec![1, 2, 3]));
        d.insert("NSWindow Frame main".into(), Value::String("not ours".into()));
        d
    }

    #[test]
    fn copies_only_the_apps_own_keys() {
        let mut sink = Memory::default();
        assert_eq!(copy_missing(&old_prefs(), &mut sink), 4);
        assert_eq!(sink.0["agent.autoDraft"], "bool:true");
        assert_eq!(sink.0["embeds.linkPreviews"], "bool:false");
        assert_eq!(sink.0["uiZoom"], "double:1.25");
        assert_eq!(sink.0["birdsong.keyBindings"], "data:3");
        assert!(!sink.0.contains_key("NSWindow Frame main"));
    }

    #[test]
    fn never_overwrites_a_value_already_set_under_the_new_id() {
        let mut sink = Memory::default();
        sink.0.insert("agent.autoDraft".into(), "bool:false".into());
        assert_eq!(copy_missing(&old_prefs(), &mut sink), 3);
        assert_eq!(sink.0["agent.autoDraft"], "bool:false");
        assert_eq!(copy_missing(&old_prefs(), &mut sink), 0);
    }

    #[test]
    fn empty_old_prefs_copy_nothing() {
        assert_eq!(copy_missing(&Dictionary::new(), &mut Memory::default()), 0);
    }
}
