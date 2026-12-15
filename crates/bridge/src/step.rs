//! What a sign-in shows next. These carry codes and cookies, so their `Debug` output
//! names only the shape of a step.

use std::fmt;

use serde::{Deserialize, Deserializer};

/// Go writes an empty list as `null`.
pub(crate) fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// One way to sign in to a network, such as "QR code" or "Phone number".
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Flow {
    pub id: String,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub description: String,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Step {
    /// Draw `data` as a QR code, then call `Login::wait`.
    Qr { instructions: String, data: String, image_url: Option<String> },
    /// Show `data` (a code or an emoji), then call `Login::wait`.
    Code { instructions: String, data: String, image_url: Option<String> },
    /// Nothing to show; call `Login::wait`.
    Pending { instructions: String },
    /// Ask for `fields`, then call `Login::input`.
    Input { instructions: String, fields: Vec<Field> },
    /// Open a web page and collect `cookies`, then call `Login::cookies`.
    Browser { instructions: String, cookies: CookieRequest },
    /// Signed in. Call `Login::finish`.
    Done { id: String, name: String },
}

/// A value to ask for. `kind` is one of `text`, `phone_number`, `email`, `username`,
/// `password`, `2fa_code`, `token`, `url`, `domain`, `select`, `captcha_code`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Field {
    pub id: String,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub description: String,
    #[serde(default = "text", alias = "type")]
    pub kind: String,
    /// A regular expression the value should match.
    #[serde(default)]
    pub pattern: Option<String>,
    /// The choices of a `select` field.
    #[serde(default, deserialize_with = "nullable")]
    pub options: Vec<FieldOption>,
    /// The person may leave it empty.
    #[serde(default, deserialize_with = "nullable")]
    pub optional: bool,
    #[serde(default)]
    pub default_value: Option<String>,
    #[serde(default)]
    pub placeholder: Option<String>,
}

fn text() -> String {
    "text".into()
}

/// Submit `value`, show `label`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldOption {
    pub value: String,
    pub label: String,
}

impl<'de> Deserialize<'de> for FieldOption {
    /// Takes `"value"` as well as `{"value", "label"}`.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Plain(String),
            Labelled { value: String, label: Option<String> },
        }
        Ok(match Raw::deserialize(d)? {
            Raw::Plain(value) => Self { label: value.clone(), value },
            Raw::Labelled { value, label } => Self { label: label.filter(|l| !l.is_empty()).unwrap_or_else(|| value.clone()), value },
        })
    }
}

/// bridgev2's `LoginCookiesParams`: a page to open and the values to collect from it.
#[derive(Clone, PartialEq, Eq, Default, Deserialize)]
pub struct CookieRequest {
    pub url: String,
    #[serde(default)]
    pub user_agent: Option<String>,
    /// `desktop` and `native`; `native` wins.
    #[serde(default, deserialize_with = "nullable")]
    pub user_agent_hints: Vec<String>,
    /// Set these before loading `url`.
    #[serde(default, deserialize_with = "nullable")]
    pub initial_cookies: Vec<InitialCookie>,
    #[serde(default, deserialize_with = "nullable")]
    pub fields: Vec<CookieField>,
    /// Evaluates to a promise for an object with some or all of the fields. Run it once in
    /// every main-frame document after DOMContentLoaded.
    #[serde(default)]
    pub extract_js: Option<String>,
    /// Run it at document start in every main-frame document.
    #[serde(default)]
    pub init_js: Option<String>,
    #[serde(default)]
    pub wait_for_url_pattern: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub hidden: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub js_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct CookieField {
    /// The key to submit the value under.
    pub id: String,
    #[serde(default, deserialize_with = "nullable")]
    pub required: bool,
    /// Any one of these gives the value.
    #[serde(default, deserialize_with = "nullable")]
    pub sources: Vec<CookieSource>,
    #[serde(default)]
    pub pattern: Option<String>,
}

/// `kind` is one of `cookie`, `local_storage`, `request_header`, `request_body`,
/// `redirect_url`, `special`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct CookieSource {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default)]
    pub request_url_regex: Option<String>,
    #[serde(default)]
    pub cookie_domain: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Default, Deserialize)]
pub struct InitialCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub secure: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub http_only: bool,
}

impl fmt::Debug for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Qr { .. } => "Qr",
            Self::Code { .. } => "Code",
            Self::Pending { .. } => "Pending",
            Self::Input { .. } => "Input",
            Self::Browser { .. } => "Browser",
            Self::Done { .. } => "Done",
        })
    }
}

impl fmt::Debug for CookieRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieRequest").field("fields", &self.fields.len()).field("hidden", &self.hidden).finish_non_exhaustive()
    }
}

impl fmt::Debug for InitialCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitialCookie").field("name", &self.name).finish_non_exhaustive()
    }
}

impl<'de> Deserialize<'de> for Step {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Account {
            id: String,
            #[serde(default, deserialize_with = "nullable")]
            name: String,
        }
        #[derive(Deserialize)]
        struct Raw {
            step: String,
            #[serde(default, deserialize_with = "nullable")]
            instructions: String,
            #[serde(default, deserialize_with = "nullable")]
            data: String,
            image_url: Option<String>,
            #[serde(default, deserialize_with = "nullable")]
            fields: Vec<Field>,
            cookies: Option<CookieRequest>,
            login: Option<Account>,
        }
        use serde::de::Error;
        let r = Raw::deserialize(d)?;
        let (instructions, data) = (r.instructions, r.data);
        let image_url = r.image_url.filter(|u| !u.is_empty());
        Ok(match r.step.as_str() {
            "qr" => Self::Qr { instructions, data, image_url },
            "code" => Self::Code { instructions, data, image_url },
            "pending" => Self::Pending { instructions },
            "input" => Self::Input { instructions, fields: r.fields },
            "browser" => Self::Browser { instructions, cookies: r.cookies.ok_or_else(|| D::Error::missing_field("cookies"))? },
            "done" => {
                let login = r.login.ok_or_else(|| D::Error::missing_field("login"))?;
                Self::Done { id: login.id, name: login.name }
            }
            _ => return Err(D::Error::custom("unknown sign-in step")),
        })
    }
}
