//! Sign-in pages for chat networks, in a private browser window. The window's data store
//! lives in memory only and goes away with it. Cookie values are never logged or written;
//! they go straight to the bridge helper.

use std::collections::HashMap;

use birdsong_bridge_client::{CookieField, CookieRequest, CookieSource};
use gpui_kit::{App, Task};
use regex::Regex;

#[cfg(target_os = "macos")]
mod native;

/// The person closed the sign-in window.
#[derive(Debug, thiserror::Error)]
#[error("The sign-in window was closed.")]
pub struct Closed;

/// Opens a web view window with a private, throwaway data store, waits until every required
/// field is found (and the URL pattern matches), closes it and returns the fields.
/// Dropping the task closes the window.
#[cfg(target_os = "macos")]
pub fn collect(request: CookieRequest, title: &str, cx: &mut App) -> Task<anyhow::Result<HashMap<String, String>>> {
    let title = title.to_string();
    // The window opens inside the task: AppKit calls back into GPUI while a window takes
    // focus, and that must not happen during the update that started the login.
    cx.spawn(async move |cx| native::run(request, title, cx).await)
}

#[cfg(not(target_os = "macos"))]
pub fn collect(_: CookieRequest, _: &str, _: &mut App) -> Task<anyhow::Result<HashMap<String, String>>> {
    Task::ready(Err(anyhow::anyhow!("Signing in through a web page needs macOS.")))
}

#[derive(Clone, PartialEq, Eq)]
struct Cookie {
    name: String,
    value: String,
    /// As stored: a leading dot means subdomains too.
    domain: String,
    path: String,
    secure: bool,
}

struct Field {
    spec: CookieField,
    pattern: Option<Regex>,
    /// One per source: which request or redirect URLs it reads.
    urls: Vec<Option<Regex>>,
}

/// What the page has given us so far, and what we are still waiting for.
struct Harvest {
    fields: Vec<Field>,
    wait_for: Option<Regex>,
    cookies: Vec<Cookie>,
    /// Values from `extract_js`, by field id or source name.
    extracted: HashMap<String, String>,
    local: HashMap<String, String>,
    /// Values seen in requests and redirects, by field and source index.
    seen: HashMap<(usize, usize), String>,
    /// For a `Cookie` request header: a URL the page requested that the source matches.
    cookie_urls: HashMap<(usize, usize), url::Url>,
    reached: bool,
}

impl Harvest {
    fn new(request: &CookieRequest) -> anyhow::Result<Self> {
        let wait_for = match text(&request.wait_for_url_pattern) {
            Some(p) => Some(Regex::new(p).map_err(|_| anyhow::anyhow!("This sign-in page isn't supported."))?),
            None => None,
        };
        let fields = request
            .fields
            .iter()
            .map(|f| Field {
                pattern: text(&f.pattern).and_then(|p| Regex::new(p).ok()),
                urls: f.sources.iter().map(|s| text(&s.request_url_regex).and_then(|p| Regex::new(p).ok())).collect(),
                spec: f.clone(),
            })
            .collect();
        Ok(Self {
            fields,
            wait_for,
            cookies: Vec::new(),
            extracted: HashMap::new(),
            local: HashMap::new(),
            seen: HashMap::new(),
            cookie_urls: HashMap::new(),
            reached: false,
        })
    }

    /// Notes the address the main window shows or is being sent to.
    fn visit(&mut self, url: &str) {
        self.reached = self.wait_for.as_ref().is_none_or(|p| p.is_match(url));
    }

    /// What our own script read from the page: its local storage, and the user agent it
    /// sends, which request headers may ask for.
    fn probed(&mut self, json: &str) {
        #[derive(serde::Deserialize)]
        struct Probe {
            url: String,
            agent: String,
            local: HashMap<String, String>,
        }
        let Ok(p) = serde_json::from_str::<Probe>(json) else { return };
        // Storage belongs to one site, so a later site must not hide what an earlier one had.
        self.local.extend(p.local);
        for f in 0..self.fields.len() {
            for s in 0..self.fields.get(f).map_or(0, |x| x.spec.sources.len()) {
                let agent = self.source(f, s).is_some_and(|x| kind(x) == Kind::RequestHeader && x.name.eq_ignore_ascii_case("user-agent"));
                if agent && self.url_matches(f, s, &p.url) {
                    self.seen.insert((f, s), p.agent.clone());
                }
            }
        }
    }

    /// A message from the page. Pages can send anything, so only known sources count.
    fn message(&mut self, json: &str) {
        let Ok(m) = serde_json::from_str::<serde_json::Value>(json) else { return };
        let string = |key: &str| m.get(key).and_then(|v| v.as_str()).map(str::to_string);
        let index = |key: &str| m.get(key).and_then(|v| v.as_u64()).and_then(|v| usize::try_from(v).ok());
        match m.get("kind").and_then(|k| k.as_str()) {
            Some("extract") => {
                let Some(values) = m.get("value").and_then(|v| v.as_object()) else { return };
                for (k, v) in values {
                    let v = match v {
                        serde_json::Value::Null => continue,
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    self.extracted.insert(k.clone(), v);
                }
            }
            Some("value") => {
                let (Some(f), Some(s), Some(v)) = (index("field"), index("source"), string("value")) else { return };
                if matches!(self.source(f, s).map(kind), Some(Kind::RequestHeader | Kind::RequestBody)) {
                    self.seen.insert((f, s), v);
                }
            }
            Some("url") => {
                let (Some(f), Some(s), Some(v)) = (index("field"), index("source"), string("value")) else { return };
                self.cookie_url(f, s, &v);
            }
            _ => {}
        }
    }

    fn cookie_url(&mut self, field: usize, source: usize, address: &str) {
        let matches = self.url_matches(field, source, address);
        if let (true, Ok(u)) = (matches, url::Url::parse(address)) {
            self.cookie_urls.insert((field, source), u);
        }
    }

    fn source(&self, field: usize, source: usize) -> Option<&CookieSource> {
        self.fields.get(field)?.spec.sources.get(source)
    }

    fn url_matches(&self, field: usize, source: usize, address: &str) -> bool {
        self.fields.get(field).and_then(|f| f.urls.get(source)).is_some_and(|r| r.as_ref().is_none_or(|r| r.is_match(address)))
    }

    /// A page load: its headers count as request headers, and its address may be the
    /// redirect a source waits for. True means the value is in the address itself, so the
    /// page must not load and use it up.
    fn navigation(&mut self, address: &str, headers: &HashMap<String, String>) -> bool {
        let mut captured = false;
        let sources: Vec<(usize, usize, Kind, String)> = self
            .fields
            .iter()
            .enumerate()
            .flat_map(|(f, field)| field.spec.sources.iter().enumerate().map(move |(s, src)| (f, s, kind(src), src.name.to_lowercase())))
            .collect();
        for (f, s, kind, name) in sources {
            if !self.url_matches(f, s, address) {
                continue;
            }
            match kind {
                Kind::RedirectUrl => {
                    let found = self.fields.get(f).and_then(|x| x.urls.get(s)).and_then(Option::as_ref).and_then(|r| {
                        let c = r.captures(address)?;
                        Some(c.get(1).map_or(address, |g| g.as_str()).to_string())
                    });
                    if let Some(v) = found {
                        self.seen.insert((f, s), v);
                        captured = true;
                    }
                }
                Kind::RequestHeader if name == "cookie" => self.cookie_url(f, s, address),
                Kind::RequestHeader => {
                    if let Some((_, v)) = headers.iter().find(|(k, _)| k.to_lowercase() == name) {
                        self.seen.insert((f, s), v.clone());
                    }
                }
                _ => {}
            }
        }
        captured
    }

    fn value(&self, index: usize, field: &Field) -> Option<String> {
        let good = |v: &String| !v.is_empty() && field.pattern.as_ref().is_none_or(|p| p.is_match(v));
        if let Some(v) = self.extracted.get(&field.spec.id).filter(|v| good(v)) {
            return Some(v.clone());
        }
        field.spec.sources.iter().enumerate().find_map(|(s, source)| {
            let found = match kind(source) {
                Kind::Cookie => self.cookie(&source.name, text(&source.cookie_domain)),
                Kind::LocalStorage => self.local.get(&source.name).cloned(),
                Kind::Special => self.extracted.get(&source.name).cloned(),
                Kind::RequestHeader if source.name.eq_ignore_ascii_case("cookie") => {
                    self.cookie_urls.get(&(index, s)).map(|u| cookie_header(&self.cookies, u))
                }
                Kind::RequestHeader | Kind::RequestBody | Kind::RedirectUrl => self.seen.get(&(index, s)).cloned(),
                Kind::Unknown => None,
            };
            found.filter(good)
        })
    }

    fn cookie(&self, name: &str, domain: Option<&str>) -> Option<String> {
        let plain = |d: &str| d.trim_start_matches('.').to_lowercase();
        let named = || self.cookies.iter().filter(|c| c.name == name && !c.value.is_empty());
        let Some(wanted) = domain.map(plain) else { return named().next().map(|c| c.value.clone()) };
        named()
            .find(|c| plain(&c.domain) == wanted)
            .or_else(|| named().find(|c| plain(&c.domain) == format!("www.{wanted}")))
            .map(|c| c.value.clone())
    }

    fn values(&self) -> HashMap<String, String> {
        self.fields.iter().enumerate().filter_map(|(i, f)| Some((f.spec.id.clone(), self.value(i, f)?))).collect()
    }

    /// Every required field, once the page got where it should. `all` also wants the
    /// optional ones.
    fn complete(&self, all: bool) -> Option<HashMap<String, String>> {
        if !self.reached {
            return None;
        }
        let values = self.values();
        let has = |f: &Field| values.contains_key(&f.spec.id);
        let required = self.fields.iter().filter(|f| f.spec.required).all(has);
        // With nothing required and no address to wait for, something must have been found.
        let anything = self.wait_for.is_some() || self.fields.is_empty() || !values.is_empty();
        (required && anything && (!all || self.fields.iter().all(has))).then_some(values)
    }

    fn local_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .fields
            .iter()
            .flat_map(|f| &f.spec.sources)
            .filter(|s| kind(s) == Kind::LocalStorage)
            .map(|s| s.name.clone())
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    fn hook(&self) -> Option<String> {
        let rules: Vec<serde_json::Value> = self
            .fields
            .iter()
            .enumerate()
            .flat_map(|(f, field)| field.spec.sources.iter().enumerate().map(move |(s, source)| (f, s, source)))
            .filter_map(|(f, s, source)| {
                let (kind, name) = match kind(source) {
                    Kind::RequestHeader => ("request_header", source.name.to_lowercase()),
                    Kind::RequestBody => ("request_body", source.name.clone()),
                    _ => return None,
                };
                let url = text(&source.request_url_regex).unwrap_or_default();
                Some(serde_json::json!({"field": f, "source": s, "type": kind, "name": name, "url": url}))
            })
            .collect();
        if rules.is_empty() {
            return None;
        }
        let rules = serde_json::Value::Array(rules).to_string();
        Some(include_str!("web_login/hook.js").replace("__HANDLER__", HANDLER).replace("__RULES__", &rules))
    }
}

/// The name page scripts report to.
const HANDLER: &str = "birdsongSignIn";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Cookie,
    LocalStorage,
    RequestHeader,
    RequestBody,
    RedirectUrl,
    Special,
    Unknown,
}

fn kind(source: &CookieSource) -> Kind {
    match source.kind.as_str() {
        "cookie" => Kind::Cookie,
        "local_storage" => Kind::LocalStorage,
        "request_header" => Kind::RequestHeader,
        "request_body" => Kind::RequestBody,
        "redirect_url" => Kind::RedirectUrl,
        "special" => Kind::Special,
        _ => Kind::Unknown,
    }
}

fn text(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|s| !s.is_empty())
}

/// The `Cookie` header a browser would send to `url`.
fn cookie_header(cookies: &[Cookie], url: &url::Url) -> String {
    let host = url.host_str().unwrap_or_default().to_lowercase();
    let mut sent: Vec<&Cookie> = cookies
        .iter()
        .filter(|c| {
            let domain = c.domain.to_lowercase();
            let on_host = match domain.strip_prefix('.') {
                Some(d) => host == d || host.ends_with(&domain),
                None => host == domain,
            };
            let path = c.path.trim_end_matches('/');
            let on_path = url.path() == path || url.path().strip_prefix(path).is_some_and(|rest| rest.starts_with('/'));
            on_host && on_path && (!c.secure || url.scheme() == "https")
        })
        .collect();
    sent.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
    sent.iter().map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; ")
}

/// `extract_js` is an expression that gives a promise. Runs once per page.
fn extract_script(js: &str) -> String {
    let js = js.trim().trim_end_matches(';');
    format!(
        "(async () => {{\n  const post = window.webkit?.messageHandlers?.{HANDLER};\n  if (!post) return;\n  const stringify = JSON.stringify;\n  \
         try {{\n    const value = await (\n{js}\n    );\n    if (value && typeof value === \"object\") \
         post.postMessage(stringify({{ kind: \"extract\", value }}));\n  }} catch {{}}\n}})();"
    )
}

#[derive(PartialEq, Eq, Debug)]
enum Agent {
    /// WebKit's own string, unchanged.
    Native,
    /// WebKit's own string plus the Safari suffix that sites look for.
    Safari,
    Custom(String),
}

fn agent(request: &CookieRequest) -> Agent {
    if request.user_agent_hints.iter().any(|h| h == "native") {
        return Agent::Native;
    }
    // WebKit on a Mac is already a desktop browser, so the "desktop" hint needs nothing more.
    text(&request.user_agent).map_or(Agent::Safari, |ua| Agent::Custom(ua.to_string()))
}

/// The address people should check before they type: the site first, then what it is for.
fn window_title(address: Option<&str>, title: &str) -> String {
    let parsed = address.and_then(|a| url::Url::parse(a).ok());
    let host = parsed.as_ref().and_then(|u| Some((u.scheme(), u.host_str()?)));
    match host {
        Some(("https", host)) => format!("{host} – {title}"),
        Some((_, host)) => format!("Not secure: {host} – {title}"),
        None => title.to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::HashMap;

    use super::{Agent, Cookie, CookieRequest, Harvest, agent, cookie_header, extract_script, window_title};

    fn request(json: serde_json::Value) -> CookieRequest {
        serde_json::from_value(json).unwrap()
    }

    fn cookie(name: &str, value: &str, domain: &str) -> Cookie {
        Cookie { name: name.into(), value: value.into(), domain: domain.into(), path: "/".into(), secure: true }
    }

    fn field(id: &str, required: bool, source: serde_json::Value) -> serde_json::Value {
        serde_json::json!({"id": id, "required": required, "sources": [source]})
    }

    #[test]
    fn cookies_match_by_name_and_domain_and_wait_for_the_page() {
        let mut h = Harvest::new(&request(serde_json::json!({
            "url": "https://www.example.com/",
            "wait_for_url_pattern": r"^https://www\.example\.com/home",
            "fields": [
                field("sid", true, serde_json::json!({"type": "cookie", "name": "SID", "cookie_domain": ".example.com"})),
                field("os", false, serde_json::json!({"type": "cookie", "name": "OS", "cookie_domain": "chat.example.com"})),
            ],
        })))
        .unwrap();
        h.cookies = vec![cookie("SID", "wrong", "accounts.example.com"), cookie("OS", "x", ".example.com")];
        h.visit("https://www.example.com/home");
        assert!(h.complete(false).is_none(), "another host's cookie must not count");
        h.cookies.push(cookie("SID", "right", "example.com"));
        h.visit("https://www.example.com/login");
        assert!(h.complete(false).is_none(), "not there yet");
        h.visit("https://www.example.com/home?x=1");
        assert_eq!(h.complete(false).unwrap(), HashMap::from([("sid".to_string(), "right".to_string())]));
        assert!(h.complete(true).is_none(), "the optional one is still missing");
    }

    #[test]
    fn patterns_reject_values_and_the_next_source_is_tried() {
        let mut h = Harvest::new(&request(serde_json::json!({
            "url": "https://slack.example/",
            "fields": [{"id": "token", "required": true, "pattern": "^xoxc-.+$", "sources": [
                {"type": "special", "name": "special.token"},
                {"type": "request_body", "name": "token", "request_url_regex": "/api/"},
            ]}],
        })))
        .unwrap();
        h.visit("https://slack.example/");
        h.message(r#"{"kind":"extract","value":{"special.token":"nope","other":3}}"#);
        assert!(h.complete(false).is_none());
        h.message(r#"{"kind":"value","field":0,"source":0,"value":"xoxc-spoofed"}"#);
        assert!(h.complete(false).is_none(), "a page can't fill a source of another kind");
        h.message(r#"{"kind":"value","field":9,"source":1,"value":"xoxc-1"}"#);
        h.message("not json");
        h.message(r#"{"kind":"value","field":0,"source":1,"value":"xoxc-1"}"#);
        assert_eq!(h.complete(false).unwrap().get("token").map(String::as_str), Some("xoxc-1"));
        h.message(r#"{"kind":"extract","value":{"token":"xoxc-2"}}"#);
        assert_eq!(h.complete(false).unwrap().get("token").map(String::as_str), Some("xoxc-2"), "by field id first");
    }

    #[test]
    fn a_cookie_header_is_built_from_the_store() {
        let mut h = Harvest::new(&request(serde_json::json!({
            "url": "https://www.example.com/login",
            "fields": [field("cookie", true, serde_json::json!({"type": "request_header", "name": "Cookie", "request_url_regex": "https://www.example.com"}))],
        })))
        .unwrap();
        assert!(h.hook().unwrap().contains(r#""name":"cookie""#));
        h.visit("https://www.example.com/feed");
        h.cookies = vec![cookie("a", "1", ".example.com"), cookie("b", "2", "www.example.com"), cookie("c", "3", "other.example.com")];
        h.message(r#"{"kind":"url","field":0,"source":0,"value":"https://evil.test/"}"#);
        assert!(h.complete(false).is_none());
        h.navigation("https://www.example.com/feed", &HashMap::new());
        assert_eq!(h.complete(false).unwrap().get("cookie").map(String::as_str), Some("a=1; b=2"));
    }

    #[test]
    fn cookie_headers_follow_path_and_scheme() {
        let mut deep = cookie("deep", "1", "x.test");
        deep.path = "/api".into();
        let list = [cookie("root", "2", "x.test"), deep];
        let header = |u: &str| cookie_header(&list, &url::Url::parse(u).unwrap());
        assert_eq!(header("https://x.test/api/me"), "deep=1; root=2");
        assert_eq!(header("https://x.test/apis"), "root=2");
        assert_eq!(header("http://x.test/api"), "");
        assert_eq!(header("https://sub.x.test/"), "");
    }

    #[test]
    fn a_redirect_is_caught_before_it_loads() {
        let mut h = Harvest::new(&request(serde_json::json!({
            "url": "https://x.test/",
            "fields": [
                field("code", true, serde_json::json!({"type": "redirect_url", "name": "", "request_url_regex": "^app://done\\?code=(.+)$"})),
                field("ref", false, serde_json::json!({"type": "request_header", "name": "Referer", "request_url_regex": "^https://x.test/"})),
            ],
        })))
        .unwrap();
        h.visit("https://x.test/");
        assert!(!h.navigation("https://x.test/a", &HashMap::from([("referer".to_string(), "r".to_string())])));
        assert!(h.navigation("app://done?code=42", &HashMap::new()));
        let v = h.complete(true).unwrap();
        assert_eq!((v.get("code").map(String::as_str), v.get("ref").map(String::as_str)), (Some("42"), Some("r")));
    }

    #[test]
    fn page_reads_fill_local_storage_and_user_agent() {
        let mut h = Harvest::new(&request(serde_json::json!({
            "url": "https://x.test/",
            "fields": [
                field("token", true, serde_json::json!({"type": "local_storage", "name": "tok"})),
                field("ua", true, serde_json::json!({"type": "request_header", "name": "User-Agent", "request_url_regex": "^https://x.test/"})),
            ],
        })))
        .unwrap();
        h.visit("https://x.test/");
        assert_eq!(h.local_keys(), ["tok"]);
        h.probed(r#"{"url":"https://x.test/","agent":"UA","local":{"tok":"t"}}"#);
        h.probed(r#"{"url":"https://y.test/","agent":"other","local":{}}"#);
        let v = h.complete(true).unwrap();
        assert_eq!((v.get("token").map(String::as_str), v.get("ua").map(String::as_str)), (Some("t"), Some("UA")));
    }

    #[test]
    fn user_agents() {
        let r = |v| agent(&request(v));
        assert_eq!(r(serde_json::json!({"url": "", "user_agent": "Chrome", "user_agent_hints": ["desktop", "native"]})), Agent::Native);
        assert_eq!(r(serde_json::json!({"url": "", "user_agent": "Chrome"})), Agent::Custom("Chrome".into()));
        assert_eq!(r(serde_json::json!({"url": "", "user_agent": "", "user_agent_hints": ["desktop"]})), Agent::Safari);
    }

    #[test]
    fn the_title_starts_with_the_host() {
        assert_eq!(window_title(Some("https://www.example.com/login?next=x"), "Sign in to X"), "www.example.com – Sign in to X");
        assert_eq!(window_title(Some("http://example.com/"), "Sign in to X"), "Not secure: example.com – Sign in to X");
        assert_eq!(window_title(Some("about:blank"), "Sign in to X"), "Sign in to X");
        assert_eq!(window_title(None, "Sign in to X"), "Sign in to X");
    }

    #[test]
    fn a_trailing_semicolon_does_not_break_the_script() {
        assert!(extract_script("new Promise(r => r({}));\n").contains("await (\nnew Promise(r => r({}))\n    )"));
    }
}
