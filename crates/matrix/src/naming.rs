use std::collections::HashMap;

use birdsong_core::{Millis, now_millis};
use serde_json::Value;

pub const INCREMENTAL_SYNC_FILTER: &str = r#"{"room":{"state":{"lazy_load_members":true}}}"#;
pub const INITIAL_SYNC_FILTER: &str = r#"{"room":{"timeline":{"limit":40},"state":{"lazy_load_members":true}}}"#;
pub const ENCRYPTED_PLACEHOLDER: &str = "🔒 Encrypted message — Birdsong cannot decrypt this yet.";

pub fn localpart(user_id: &str) -> &str {
    let Some(rest) = user_id.strip_prefix('@') else { return user_id };
    match rest.find(':') {
        Some(i) => rest.get(..i).unwrap_or(user_id),
        None => user_id,
    }
}

pub fn describe_members(user_ids: &[String], names: &HashMap<String, String>) -> String {
    let display: Vec<&str> = user_ids.iter().map(|u| names.get(u).map_or_else(|| localpart(u), String::as_str)).collect();
    match display.as_slice() {
        [] => String::new(),
        [a] => (*a).to_string(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} others", rest.len()),
    }
}

pub fn fallback_title(room_id: &str, members: &[String], me: &str) -> String {
    let others: Vec<String> = members.iter().filter(|m| *m != me).cloned().collect();
    if others.is_empty() { room_id.to_string() } else { describe_members(&others, &HashMap::new()) }
}

pub fn strip_reply_fallback(body: &str) -> String {
    let lines: Vec<&str> = body.split('\n').collect();
    let quoted = lines.iter().take_while(|l| l.starts_with('>')).count();
    if quoted == 0 {
        return body.to_string();
    }
    let rest: Vec<&str> = lines.into_iter().skip(quoted).skip_while(|l| l.trim_matches([' ', '\t']).is_empty()).collect();
    let stripped = rest.join("\n");
    if stripped.is_empty() { body.to_string() } else { stripped }
}

pub fn render(msgtype: Option<&str>, body: &str, sender: Option<&str>, members: Option<&HashMap<String, String>>) -> String {
    if msgtype != Some("m.emote") {
        return body.to_string();
    }
    let name = match sender {
        Some(s) => members.and_then(|m| m.get(s)).map_or_else(|| localpart(s).to_string(), Clone::clone),
        None => "someone".to_string(),
    };
    format!("* {name} {body}")
}

pub fn timestamp(event: &Value) -> Millis {
    match event.get("origin_server_ts") {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
            .unwrap_or_else(now_millis),
        _ => now_millis(),
    }
}

pub fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub fn obj<'a>(v: &'a Value, key: &str) -> Option<&'a serde_json::Map<String, Value>> {
    v.get(key).and_then(Value::as_object)
}

pub fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

pub fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}
