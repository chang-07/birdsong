//! Which OAuth app registration Birdsong signs in with: the person's own, if they
//! entered one, or the one compiled into this build.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// An installation's OAuth app registrations. The person's own live in a small JSON
/// file next to config.json; Birdsong's are compiled in (see docs/oauth-registration.md).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCredentials {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microsoft_client_id: Option<String>,
}

impl std::fmt::Debug for AppCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppCredentials")
            .field("google_client_id", &self.google_client_id)
            .field("google_client_secret", &self.google_client_secret.as_ref().map(|_| "…"))
            .field("microsoft_client_id", &self.microsoft_client_id)
            .finish()
    }
}

/// Registrations that belong to other mail apps. They are listed only so Birdsong can
/// refuse them and offer to move accounts off them. Prefixes, matched without case.
const OTHER_APPS: [(&str, &str); 4] = [
    ("406964657835-", "Thunderbird"),
    ("9e5f94bc-e8a4-4e73-b8be-63364c29d753", "Thunderbird"),
    ("08162f7c-0fd2-4200-a84a-f25a4db0b584", "Thunderbird"),
    ("35f141ae", "Thunderbird"),
];

/// The other mail app a client id is registered to, if it is a known one.
pub fn other_app(client_id: &str) -> Option<&'static str> {
    let id = client_id.trim().to_ascii_lowercase();
    OTHER_APPS.iter().find(|(prefix, _)| id.starts_with(prefix)).map(|(_, app)| *app)
}

pub(crate) fn nonempty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

impl AppCredentials {
    /// Birdsong's own registrations, if this build has them. `scripts/bundle-rs.sh`
    /// sets the variables from a file outside the repository.
    pub fn built_in() -> Self {
        Self::from_build(
            option_env!("BIRDSONG_GOOGLE_CLIENT_ID"),
            option_env!("BIRDSONG_GOOGLE_CLIENT_SECRET"),
            option_env!("BIRDSONG_MICROSOFT_CLIENT_ID"),
        )
    }

    fn from_build(google_id: Option<&str>, google_secret: Option<&str>, microsoft_id: Option<&str>) -> Self {
        let text = |v: Option<&str>| v.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        let ours = |v: Option<&str>| text(v).filter(|id| other_app(id).is_none());
        let google = ours(google_id).zip(text(google_secret));
        Self {
            google_client_id: google.as_ref().map(|(id, _)| id.clone()),
            google_client_secret: google.map(|(_, secret)| secret),
            microsoft_client_id: ours(microsoft_id),
        }
    }

    /// What a new sign-in uses: the person's own registration first, then `built_in`.
    /// With a built-in one available, another app's id left in the file is ignored.
    pub fn or_built_in(&self, built_in: &Self) -> Self {
        let mut out = self.clone();
        if built_in.google_configured() && !(self.google_configured() && !is_other(&self.google_client_id)) {
            out.google_client_id = built_in.google_client_id.clone();
            out.google_client_secret = built_in.google_client_secret.clone();
        }
        if built_in.microsoft_configured() && !(self.microsoft_configured() && !is_other(&self.microsoft_client_id)) {
            out.microsoft_client_id = built_in.microsoft_client_id.clone();
        }
        out
    }

    /// The registrations in effect on this Mac.
    pub fn in_effect() -> Self {
        Self::load(&Self::default_path()).or_built_in(&Self::built_in())
    }

    pub fn default_path() -> PathBuf {
        birdsong_core::paths::support_dir().join("oauth-clients.json")
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(self)?)?;
            f.sync_all()?;
        }
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn google_configured(&self) -> bool {
        nonempty(&self.google_client_id).is_some() && nonempty(&self.google_client_secret).is_some()
    }

    pub fn microsoft_configured(&self) -> bool {
        nonempty(&self.microsoft_client_id).is_some()
    }

    pub fn set_google(&mut self, client_id: &str, client_secret: &str) -> anyhow::Result<()> {
        let id = client_id.trim();
        let secret = client_secret.trim();
        if id.is_empty() || secret.is_empty() {
            anyhow::bail!("Enter both the client ID and the client secret.");
        }
        if !id.ends_with(".apps.googleusercontent.com") {
            anyhow::bail!(
                "That does not look like a Google client ID \u{2014} it should end in .apps.googleusercontent.com"
            );
        }
        refuse_other_app(id)?;
        self.google_client_id = Some(id.into());
        self.google_client_secret = Some(secret.into());
        Ok(())
    }

    pub fn set_microsoft(&mut self, client_id: &str) -> anyhow::Result<()> {
        let id = client_id.trim();
        refuse_other_app(id)?;
        self.microsoft_client_id = (!id.is_empty()).then(|| id.into());
        Ok(())
    }

    pub fn clear_google(&mut self) {
        self.google_client_id = None;
        self.google_client_secret = None;
    }

    pub fn clear_microsoft(&mut self) {
        self.microsoft_client_id = None;
    }
}

fn is_other(id: &Option<String>) -> bool {
    nonempty(id).is_some_and(|id| other_app(id).is_some())
}

fn refuse_other_app(id: &str) -> anyhow::Result<()> {
    match other_app(id) {
        Some(app) => anyhow::bail!("That client ID belongs to {app}. Register your own and enter its ID."),
        None => Ok(()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const OTHER_GOOGLE: &str = "406964657835-abc.apps.googleusercontent.com";
    const OTHER_MICROSOFT: &str = "9E5F94BC-e8a4-4e73-b8be-63364c29d753";

    fn built_in() -> AppCredentials {
        AppCredentials::from_build(Some("ours.apps.googleusercontent.com"), Some("s"), Some("ours-ms"))
    }

    #[test]
    fn app_credentials_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oauth-clients.json");
        let mut a = AppCredentials::default();
        assert!(a.set_google("nope", "s").is_err());
        a.set_google(" 123.apps.googleusercontent.com ", "sec").unwrap();
        a.set_microsoft("ms-id").unwrap();
        a.save(&path).unwrap();
        let b = AppCredentials::load(&path);
        assert_eq!(a, b);
        assert!(b.google_configured());
        assert_eq!(AppCredentials::load(&dir.path().join("missing")), AppCredentials::default());
        assert!(!format!("{b:?}").contains("sec\""), "the secret stays out of logs");
    }

    #[test]
    fn without_built_in_ids_nothing_changes() {
        let none = AppCredentials::from_build(None, Some("s"), Some("  "));
        assert_eq!(none, AppCredentials::default());
        let file = AppCredentials {
            google_client_id: Some(OTHER_GOOGLE.into()),
            google_client_secret: Some("x".into()),
            microsoft_client_id: None,
        };
        assert_eq!(file.or_built_in(&none), file);
    }

    #[test]
    fn built_in_ids_fill_the_gaps_and_the_persons_own_win() {
        assert_eq!(AppCredentials::default().or_built_in(&built_in()), built_in());

        let mut own = AppCredentials::default();
        own.set_google("mine.apps.googleusercontent.com", "mine-secret").unwrap();
        let used = own.or_built_in(&built_in());
        assert_eq!(used.google_client_id, own.google_client_id);
        assert_eq!(used.google_client_secret, own.google_client_secret);
        assert_eq!(used.microsoft_client_id.as_deref(), Some("ours-ms"));

        // An id without its secret is unusable, and never mixes with ours.
        own.google_client_secret = None;
        assert_eq!(own.or_built_in(&built_in()).google_client_id, built_in().google_client_id);
    }

    #[test]
    fn another_apps_ids_are_refused_and_give_way() {
        let mut a = AppCredentials::default();
        assert!(a.set_google(OTHER_GOOGLE, "s").unwrap_err().to_string().contains("Thunderbird"));
        assert!(a.set_microsoft(OTHER_MICROSOFT).is_err());
        assert_eq!(a, AppCredentials::default());

        let stale = AppCredentials {
            google_client_id: Some(OTHER_GOOGLE.into()),
            google_client_secret: Some("x".into()),
            microsoft_client_id: Some(OTHER_MICROSOFT.into()),
        };
        assert_eq!(stale.or_built_in(&built_in()), built_in());

        // Nor can a build ship them.
        let build = AppCredentials::from_build(Some(OTHER_GOOGLE), Some("x"), Some(OTHER_MICROSOFT));
        assert_eq!(build, AppCredentials::default());
        assert_eq!(other_app("ours-ms"), None);
        assert_eq!(other_app("35f141ae"), Some("Thunderbird"));
    }
}
