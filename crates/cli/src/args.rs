use serde_json::{Map, Value};

pub struct ToolArgs {
    raw: Map<String, Value>,
}

fn swift_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace())
}

fn trim_spaces(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() && !matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'))
}

const I64_BOUND: f64 = 9_223_372_036_854_775_808.0;

fn exact_int(x: f64) -> Option<i64> {
    let t = x.trunc();
    if t.is_finite() && (-I64_BOUND..I64_BOUND).contains(&t) { Some(t as i64) } else { None }
}

pub fn swift_double(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let a = x.abs();
    if a != 0.0 && !(1e-4..1e16).contains(&a) {
        let s = format!("{x:e}");
        return match s.split_once('e') {
            Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
            Some((m, e)) => format!("{m}e{e}"),
            None => s,
        };
    }
    let s = format!("{x}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

fn number_string(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    let f = n.as_f64().unwrap_or(f64::NAN);
    if f.fract() == 0.0
        && let Some(i) = exact_int(f) {
            return i.to_string();
        }
    swift_double(f)
}

impl ToolArgs {
    pub fn new(raw: Map<String, Value>) -> Self {
        Self { raw }
    }

    pub fn from_value(v: Option<&Value>) -> Self {
        match v {
            Some(Value::Object(m)) => Self { raw: m.clone() },
            _ => Self { raw: Map::new() },
        }
    }

    /// The value as sent, before any trimming or conversion.
    pub fn raw(&self, key: &str) -> Option<&Value> {
        self.raw.get(key)
    }

    fn value(&self, keys: &[&str]) -> Option<&Value> {
        keys.iter().filter_map(|k| self.raw.get(*k)).find(|v| !v.is_null())
    }

    pub fn string(&self, keys: &[&str]) -> Option<String> {
        keys.iter().find_map(|k| self.string_single(k))
    }

    fn string_single(&self, key: &str) -> Option<String> {
        let s = match self.value(&[key])? {
            Value::String(s) => s.clone(),
            Value::Number(n) => number_string(n),
            Value::Bool(b) => if *b { "1".into() } else { "0".into() },
            _ => return None,
        };
        let t = swift_trim(&s);
        if t.is_empty() { None } else { Some(t.to_string()) }
    }

    pub fn int(&self, keys: &[&str]) -> Option<i64> {
        match self.value(keys)? {
            Value::Number(n) => n.as_i64().or_else(|| n.as_f64().and_then(exact_int)),
            Value::Bool(b) => Some(i64::from(*b)),
            Value::String(s) => {
                let t = swift_trim(s);
                t.parse::<i64>().ok().or_else(|| parse_swift_double(t).and_then(exact_int))
            }
            _ => None,
        }
    }

    pub fn int_in(&self, key: &str, default: i64, lo: i64, hi: i64) -> i64 {
        self.int(&[key]).unwrap_or(default).clamp(lo, hi)
    }

    pub fn bool(&self, keys: &[&str]) -> bool {
        self.bool_or(keys, false)
    }

    pub fn bool_or(&self, keys: &[&str], default: bool) -> bool {
        match self.value(keys) {
            None => default,
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => match n.as_i64() {
                Some(i) => i != 0,
                None => n.as_f64().and_then(exact_int).is_some_and(|i| i != 0),
            },
            Some(Value::String(s)) => match trim_spaces(s).to_lowercase().as_str() {
                "true" | "yes" | "1" | "y" | "on" => true,
                "false" | "no" | "0" | "n" | "off" | "" => false,
                _ => default,
            },
            Some(_) => default,
        }
    }

    pub fn list(&self, keys: &[&str], split: bool) -> Vec<String> {
        let items: Vec<String> = match self.value(keys) {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(number_string(n)),
                    Value::Bool(b) => Some(if *b { "1".into() } else { "0".into() }),
                    _ => None,
                })
                .collect(),
            Some(Value::String(s)) => {
                if split {
                    s.split([',', ';', '\n']).filter(|p| !p.is_empty()).map(str::to_string).collect()
                } else {
                    vec![s.clone()]
                }
            }
            _ => vec![],
        };
        items.iter().map(|s| swift_trim(s).to_string()).filter(|s| !s.is_empty()).collect()
    }
}

fn parse_swift_double(t: &str) -> Option<f64> {
    let lower = t.to_ascii_lowercase();
    let body = lower.trim_start_matches(['+', '-']);
    if body.starts_with("inf") || body.starts_with("nan") {
        return None;
    }
    t.parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn a(v: Value) -> ToolArgs {
        ToolArgs::from_value(Some(&v))
    }

    #[test]
    fn ints() {
        assert_eq!(a(json!({"limit": 12})).int(&["limit"]), Some(12));
        assert_eq!(a(json!({"limit": 12.0})).int(&["limit"]), Some(12));
        assert_eq!(a(json!({"limit": " 12 "})).int(&["limit"]), Some(12));
        assert_eq!(a(json!({"limit": "lots"})).int(&["limit"]), None);
        assert_eq!(a(json!({"limit": 500})).int_in("limit", 20, 1, 50), 50);
        assert_eq!(a(json!({"limit": 0})).int_in("limit", 20, 1, 50), 1);
        assert_eq!(a(json!({"limit": -7})).int_in("limit", 20, 1, 50), 1);
        assert_eq!(a(json!({})).int_in("limit", 20, 1, 50), 20);
        assert_eq!(a(json!({"limit": 1e300})).int(&["limit"]), None);
        assert_eq!(a(json!({"limit": "1e300"})).int(&["limit"]), None);
        assert_eq!(a(json!({"limit": "nan"})).int(&["limit"]), None);
        assert_eq!(a(json!({"limit": 12.7})).int(&["limit"]), Some(12));
        assert_eq!(a(json!({"limit": 1e300})).int_in("limit", 20, 1, 50), 20);
        assert_eq!(a(json!({"limit": 18446744073709551615u64})).int_in("limit", 20, 1, 50), 20);
        assert_eq!(a(json!({"limit": [3]})).int_in("limit", 20, 1, 50), 20);
    }

    #[test]
    fn bools() {
        assert!(a(json!({"all": true})).bool(&["all"]));
        assert!(a(json!({"all": "yes"})).bool(&["all"]));
        assert!(a(json!({"all": 1})).bool(&["all"]));
        assert!(!a(json!({"all": "false"})).bool(&["all"]));
        assert!(a(json!({"unread": true})).bool(&["unread_only", "unread"]));
        assert!(!a(json!({})).bool(&["all"]));
        assert!(!a(json!({"all": {"x": 1}})).bool(&["all"]));
    }

    #[test]
    fn strings() {
        assert_eq!(a(json!({"chat_id": "abc"})).string(&["chat", "chat_id"]).as_deref(), Some("abc"));
        assert_eq!(a(json!({"chat": "  ", "chat_id": "abc"})).string(&["chat", "chat_id"]).as_deref(), Some("abc"));
        assert_eq!(a(json!({"uid": 42})).string(&["uid"]).as_deref(), Some("42"));
        assert_eq!(a(json!({"chat": null})).string(&["chat"]), None);
        assert_eq!(a(json!({"id": 1e300})).string(&["id"]).as_deref(), Some("1e+300"));
        assert_eq!(a(json!({"id": 42.0})).string(&["id"]).as_deref(), Some("42"));
        assert_eq!(a(json!({"id": 1.5})).string(&["id"]).as_deref(), Some("1.5"));
    }

    #[test]
    fn lists() {
        assert_eq!(a(json!({"to": ["a@x.com", " b@x.com "]})).list(&["to"], true), vec!["a@x.com", "b@x.com"]);
        assert_eq!(a(json!({"to": "a@x.com, b@x.com;c@x.com"})).list(&["to"], true), vec!["a@x.com", "b@x.com", "c@x.com"]);
        assert_eq!(a(json!({"chats": "Ann, Ben"})).list(&["chats"], false), vec!["Ann, Ben"]);
        assert!(a(json!({})).list(&["to"], true).is_empty());
        assert!(a(json!({"to": 5})).list(&["to"], true).is_empty());
    }
}
