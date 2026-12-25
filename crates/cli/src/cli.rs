use std::collections::HashMap;
use std::io::Write;

use crate::commands::Commands;
use crate::error::{Res, fail};
use crate::mcp::Server;

pub const USAGE: &str = "usage: birdsong <command>
  accounts
  chats [--limit N] [--unread] [--source beeper|imessage|telegram|slack|teams|googlechat] [--network NAME] [--query NAME]
  read <chat id or name> [--limit N]
  search <words...> [--source chats|mail|telegram|slack|teams|googlechat] [--limit N]
  mail [--account SUBSTR] [--limit N] [--unread]
  mail-read <account> <uid>
  draft <chat id or name> <body...>
  mail-draft <account> --to a@x,b@y [--cc c@z] --subject S <body...>
  mail-reply <account> <uid> [--all] <body...>
  calendar [--days N]
  outbox [--pending]
  reject <id>
  mcp [--allow-mark-read]  stdio MCP server (read + draft only; no approve).
                           --allow-mark-read adds mark_read for named chats
                           (it sends read receipts; all: true is always refused)
      [--read-only]        no draft tools
      [--origin NAME]      who the drafts come from, shown in Drafts";

const BOOLEAN_FLAGS: [&str; 5] = ["all", "unread", "pending", "allow-mark-read", "read-only"];
const MCP_FLAGS: [&str; 3] = ["allow-mark-read", "read-only", "origin"];

pub fn parse(args: &[String]) -> (Vec<String>, HashMap<String, String>) {
    let mut pos = vec![];
    let mut flags = HashMap::new();
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        if let Some(key) = a.strip_prefix("--") {
            let takes = !BOOLEAN_FLAGS.contains(&key) && it.peek().is_some_and(|n| !n.starts_with("--"));
            // A value flag with no value stays empty, not "true" (no subject "true").
            let value = if takes {
                it.next().cloned().unwrap_or_default()
            } else if BOOLEAN_FLAGS.contains(&key) {
                "true".to_string()
            } else {
                String::new()
            };
            flags.insert(key.to_string(), value);
        } else {
            pos.push(a.clone());
        }
    }
    (pos, flags)
}

fn int_flag(flags: &HashMap<String, String>, key: &str) -> Option<i64> {
    flags.get(key).and_then(|v| v.parse::<i64>().ok())
}

fn list(s: Option<&String>) -> Vec<String> {
    s.map(|s| s.split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect()).unwrap_or_default()
}

pub enum Outcome {
    Print(String),
    Usage(i32),
    Mcp { allow_mark_read: bool, read_only: bool, origin: Option<String> },
}

pub fn dispatch(cmd: &Commands, command: &str, rest: &[String]) -> Res<Outcome> {
    let (pos, flags) = parse(rest);
    let lim = |d: i64| int_flag(&flags, "limit").unwrap_or(d).max(1);
    let joined = |from: usize| pos.iter().skip(from).cloned().collect::<Vec<_>>().join(" ");
    let out = match command {
        "mcp" => {
            if let Some(bad) = flags.keys().find(|k| !MCP_FLAGS.contains(&k.as_str())) {
                return fail(format!("mcp takes only --allow-mark-read, --read-only and --origin NAME, not --{bad}"));
            }
            let origin = flags.get("origin").cloned();
            if let Some(o) = origin.as_deref().filter(|o| !crate::mcp::valid_origin(o)) {
                return fail(format!("--origin must be 1 to 64 letters, digits, -, _ or :, not {o:?}"));
            }
            return Ok(Outcome::Mcp { allow_mark_read: flags.contains_key("allow-mark-read"), read_only: flags.contains_key("read-only"), origin });
        }
        "accounts" => cmd.accounts()?,
        "calendar" => cmd.events(int_flag(&flags, "days").unwrap_or(7))?,
        "chats" => cmd.chats(
            lim(40),
            flags.contains_key("unread"),
            flags.get("source").map(String::as_str),
            flags.get("network").map(String::as_str),
            flags.get("query").map(String::as_str),
        )?,
        "read" => {
            if pos.is_empty() {
                return fail("read needs a <chat id or name>");
            }
            cmd.read(&joined(0), lim(20))?
        }
        "search" => {
            if pos.is_empty() {
                return fail("search needs <words>");
            }
            cmd.search(&joined(0), flags.get("source").map(String::as_str), lim(20))?
        }
        "mail" => cmd.mail(flags.get("account").map(String::as_str), lim(15), flags.contains_key("unread"))?,
        "mail-read" => {
            let uid = pos.get(1).and_then(|u| u.parse::<i64>().ok());
            match (pos.as_slice(), uid) {
                ([account, _], Some(uid)) => cmd.read_mail(Some(account), Some(uid), None)?,
                _ => return fail("mail-read needs <account> <uid>"),
            }
        }
        "draft" => {
            let Some(chat) = pos.first().filter(|_| pos.len() >= 2) else { return fail("draft needs <chatID> <body>") };
            cmd.draft(chat, &joined(1), "cli")?
        }
        "mail-draft" => {
            let (Some(account), Some(to), Some(subject)) = (pos.first().filter(|_| pos.len() >= 2), flags.get("to").filter(|v| !v.is_empty()), flags.get("subject").filter(|v| !v.trim().is_empty())) else {
                return fail("mail-draft needs <account> --to … --subject … <body>");
            };
            cmd.draft_email(Some(account), &list(Some(to)), &list(flags.get("cc")), subject, &joined(1), "cli")?
        }
        "mail-reply" => {
            let uid = pos.get(1).and_then(|u| u.parse::<i64>().ok());
            let (Some(account), Some(uid)) = (pos.first().filter(|_| pos.len() >= 3), uid) else {
                return fail("mail-reply needs <account> <uid> <body>");
            };
            cmd.draft_reply(Some(account), Some(uid), None, &joined(2), flags.contains_key("all"), "cli")?
        }
        "outbox" => cmd.outbox(flags.contains_key("pending"), 20)?,
        "approve" => {
            let Some(id) = pos.first() else { return fail("approve needs an <id>") };
            cmd.approve(id)?
        }
        "reject" => {
            let Some(id) = pos.first() else { return fail("reject needs an <id>") };
            cmd.reject(id)?
        }
        _ => return Ok(Outcome::Usage(1)),
    };
    Ok(Outcome::Print(out))
}

pub fn run(argv: &[String]) -> i32 {
    let Some((command, rest)) = argv.split_first() else {
        println!("{USAGE}");
        return 0;
    };
    // Move a pre-rename data folder first, so this process and the app agree on where it is.
    if let birdsong_core::paths::DirMigration::Failed(why) = birdsong_core::paths::ensure_migrated() {
        let _ = writeln!(std::io::stderr(), "warning: {why}; using the old folder");
    }
    let cmd = Commands::new();
    match dispatch(&cmd, command, rest) {
        Ok(Outcome::Print(s)) => {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{s}");
            let _ = out.flush();
            0
        }
        Ok(Outcome::Usage(code)) => {
            println!("{USAGE}");
            code
        }
        Ok(Outcome::Mcp { allow_mark_read, read_only, origin }) => {
            let server = Server::new(cmd, allow_mark_read).read_only(read_only).origin(origin.as_deref());
            server.run(std::io::stdin().lock(), std::io::stdout().lock());
            0
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn a_value_flag_with_no_value_is_empty() {
        let args: Vec<String> = ["work", "--to", "a@b.co", "body", "--subject"].iter().map(|s| s.to_string()).collect();
        let (pos, flags) = parse(&args);
        assert_eq!(pos, ["work", "body"]);
        assert_eq!(flags.get("to").map(String::as_str), Some("a@b.co"));
        assert_eq!(flags.get("subject").map(String::as_str), Some(""));
        let (_, flags) = parse(&["--all".to_string()]);
        assert_eq!(flags.get("all").map(String::as_str), Some("true"));
    }
}
