//! A stand-in for `birdsong-bridge`, scripted through files in its data folder:
//!
//! - `login`: present when the account is signed in.
//! - `queue`: lines to send after `start`, read as the test appends them. A line with a
//!   `seq` is sent again after a restart until it is acknowledged, any other line once.
//!   `!big <seq>` sends an event longer than the protocol allows.
//! - `crash`: after `start`, send the queue, ignore acknowledgements and exit.
//! - `acked`, `runs`, `pid`, `requests`: what happened, for the test to read.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

fn say(v: &Value) {
    line(v.to_string().as_bytes());
}

fn line(bytes: &[u8]) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(bytes).and_then(|()| out.write_all(b"\n")).and_then(|()| out.flush());
}

fn append(path: &Path, text: &str) {
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    f.write_all(format!("{text}\n").as_bytes()).unwrap();
}

fn number(path: &Path) -> u64 {
    fs::read_to_string(path).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

fn lines(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    // A line still being written has no line break yet.
    let whole = text.rfind('\n').map_or("", |end| &text[..end]);
    if whole.is_empty() { vec![] } else { whole.split('\n').map(str::to_string).collect() }
}

fn pump(dir: &Path) {
    let (acked, seen) = (number(&dir.join("acked")), number(&dir.join("seen")) as usize);
    let mut next = 0;
    loop {
        let queue = lines(&dir.join("queue"));
        for (i, l) in queue.iter().enumerate().skip(next) {
            if let Some(seq) = l.strip_prefix("!big ") {
                if seq.parse::<u64>().unwrap() > acked {
                    line(format!(r#"{{"event":"message","seq":{seq},"text":"{}"}}"#, "a".repeat(17 * 1024 * 1024)).as_bytes());
                }
                continue;
            }
            let seq = serde_json::from_str::<Value>(l).ok().and_then(|v| v["seq"].as_u64());
            if seq.map_or(i >= seen, |s| s > acked) {
                line(l.as_bytes());
            }
        }
        next = next.max(queue.len());
        fs::write(dir.join("seen"), next.to_string()).unwrap();
        if dir.join("crash").exists() {
            std::thread::sleep(Duration::from_millis(300));
            fs::remove_file(dir.join("crash")).unwrap();
            std::process::exit(3);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn next_seq(dir: &Path) -> u64 {
    lines(&dir.join("queue")).iter().filter_map(|l| serde_json::from_str::<Value>(l).ok()?["seq"].as_u64()).max().unwrap_or(0) + 1
}

fn sent(dir: &Path, params: &Value, extra: Value) -> Value {
    let seq = next_seq(dir);
    let id = format!("sent-{seq}");
    let mut message = json!({"id": id, "sender": {"id": "me", "name": "Me", "me": true}, "sent_at": 5_000 + seq, "text": params["text"], "outbound": true, "read": true});
    message.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let chat = json!({"id": params["chat"], "title": "Ann", "kind": "dm"});
    append(&dir.join("queue"), &json!({"event": "message", "seq": seq, "chat": chat, "message": message}).to_string());
    json!({"message": id, "sent_at": 5_000 + seq})
}

fn fail(code: &str, message: &str) -> Result<Value, Value> {
    Err(json!({"code": code, "message": message}))
}

fn handle(dir: &Path, network: &str, step: &mut u32, method: &str, p: &Value) -> Result<Value, Value> {
    let login = dir.join("login");
    let done = || {
        fs::write(&login, "").unwrap();
        Ok(json!({"step": "done", "login": {"id": "me", "name": "+1 555"}}))
    };
    match method {
        "hello" => {
            let logins = if login.exists() { json!([{"id": "me", "name": "+1 555"}]) } else { Value::Null };
            Ok(json!({"version": 1, "network": network, "logins": logins, "capabilities": {"replies": true, "reactions": true, "files": true, "read_receipts": true}}))
        }
        "start" => {
            say(&json!({"event": "state", "state": "connecting"}));
            say(&json!({"event": "state", "state": "live"}));
            let dir = dir.to_path_buf();
            std::thread::spawn(move || pump(&dir));
            Ok(json!({}))
        }
        "ack" => {
            if !dir.join("crash").exists() {
                fs::write(dir.join("acked"), p["seq"].to_string()).unwrap();
            }
            Ok(json!({}))
        }
        "login_flows" => Ok(json!({"flows": [{"id": "qr", "name": "QR code", "description": "Scan"}, {"id": "phone", "name": "Phone", "description": null}]})),
        "login_start" => match p["flow"].as_str().unwrap() {
            "qr" => Ok(json!({"step": "qr", "instructions": "Scan it", "data": "qr-1", "image_url": null})),
            "phone" => Ok(json!({"step": "input", "instructions": "Your number", "fields": [{"id": "phone", "name": "Phone", "kind": "phone_number"}, {"id": "region", "name": "Region", "kind": "select", "options": ["us", {"value": "ca", "label": "Canada"}]}]})),
            "web" => Ok(json!({"step": "browser", "instructions": "Sign in", "cookies": {"url": "https://x.test", "fields": [{"id": "auth", "required": true, "sources": [{"type": "cookie", "name": "auth_token", "cookie_domain": "x.test"}]}]}})),
            _ => fail("unsupported", "Birdsong can't do that kind of sign-in."),
        },
        "login_wait" => {
            *step += 1;
            match *step {
                1 => Ok(json!({"step": "qr", "instructions": "Scan it", "data": "qr-2"})),
                2 => Ok(json!({"step": "pending", "instructions": "Finishing"})),
                3 => done(),
                _ => fail("bad_request", "nothing to wait for"),
            }
        }
        "login_input" if p["fields"]["phone"] == "+1555" => Ok(json!({"step": "code", "instructions": "Type this on your phone", "data": "ABCD-1234"})),
        "login_input" => fail("rejected", "That isn't a phone number."),
        "login_cookies" if p["fields"]["auth"] == "c00kie" => done(),
        "login_cookies" => fail("rejected", "The site didn't accept the sign-in."),
        "login_cancel" => Ok(json!({})),
        "logout" if dir.join("offline").exists() => fail("network", "No connection."),
        "logout" => {
            fs::remove_file(&login).unwrap();
            fs::write(dir.parent().unwrap().join(format!("{}.logged-out", dir.file_name().unwrap().to_str().unwrap())), "").unwrap();
            Ok(json!({}))
        }
        "send" if p["text"] == "nope" => fail("rejected", "You can't message this person."),
        "send" => {
            let answer = sent(dir, p, json!({}));
            if p["text"] == "event first" {
                std::thread::sleep(Duration::from_millis(200));
            }
            Ok(answer)
        }
        "send_file" => {
            let path = PathBuf::from(p["path"].as_str().unwrap());
            let size = fs::metadata(&path).unwrap().len();
            let file = json!({"media": "up", "name": path.file_name().unwrap().to_str().unwrap(), "mime": "image/png", "size": size});
            Ok(sent(dir, p, json!({"text": p["caption"].as_str().unwrap_or(""), "files": [file]})))
        }
        "react" | "mark_read" => Ok(json!({})),
        "fetch_media" => {
            let id = p["media"].as_str().unwrap();
            let media = dir.join("media");
            fs::create_dir_all(&media).unwrap();
            match id {
                "gone" => fail("not_found", "That file is no longer available."),
                "escape" => Ok(json!({"path": "/etc/hosts"})),
                "escape-relative" => Ok(json!({"path": "../login"})),
                _ => {
                    let path = media.join(id.replace('/', "_"));
                    fs::write(&path, format!("bytes of {id}")).unwrap();
                    Ok(json!({"path": path}))
                }
            }
        }
        _ => fail("bad_request", "unknown method"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    assert_eq!((args[1].as_str(), args[2].as_str(), args[4].as_str()), ("run", "--network", "--data"));
    let dir = Arc::new(PathBuf::from(&args[5]));
    append(&dir.join("runs"), "run");
    fs::write(dir.join("pid"), std::process::id().to_string()).unwrap();
    eprintln!("fake helper up");
    let step = Arc::new(Mutex::new(0));
    for request in std::io::stdin().lock().lines() {
        let Ok(request) = request else { break };
        append(&dir.join("requests"), &request);
        let r: Value = serde_json::from_str(&request).unwrap();
        let answer = handle(&dir, &args[3], &mut step.lock().unwrap(), r["method"].as_str().unwrap(), &r["params"]);
        say(&match answer {
            Ok(result) => json!({"id": r["id"], "result": result}),
            Err(error) => json!({"id": r["id"], "error": error}),
        });
    }
}
