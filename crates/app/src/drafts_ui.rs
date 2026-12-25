//! Labels for the Drafts to approve sheet.

use birdsong_core::OutboxItem;

/// Who wrote the draft, in words. `created_by` is the origin the MCP server records
/// (`--origin`), or the writer inside the app.
pub fn origin(created_by: &str) -> &'static str {
    match created_by {
        "auto-draft" => "Auto-draft",
        o if o.starts_with(crate::assistant::ASSISTANT_ORIGIN) => "Assistant",
        "agent" | "assistant" => "Assistant",
        crate::assistant::COMPANION_ORIGIN => "Birdsong chat",
        "check-in" => "Check-in",
        "mcp-client" => "MCP client",
        // Before origins were recorded, every MCP draft said "agent-mcp", whichever client wrote it.
        "agent-mcp" => "Agent (MCP)",
        "cli" => "Command line",
        _ => "Draft",
    }
}

/// "just now", "5 min ago", "2 h ago", "3 d ago".
pub fn age(created_at: i64, now: i64) -> String {
    let mins = (now - created_at).max(0) / 60_000;
    match mins {
        0 => "just now".into(),
        1..=59 => format!("{mins} min ago"),
        60..=1439 => format!("{} h ago", mins / 60),
        _ => format!("{} d ago", mins / 1440),
    }
}

/// The person or chat the draft goes to.
pub fn recipient(item: &OutboxItem) -> String {
    match &item.envelope {
        Some(e) if !e.to.is_empty() => e.to.join(", "),
        _ => item.conversation_title.clone(),
    }
}

/// Up to two initials for the recipient's avatar.
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| c.is_whitespace() || c == '@' || c == '.' || c == ',').filter(|w| !w.is_empty()).collect();
    let pick = |w: &str| w.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    let picked = match words.as_slice() {
        [] => String::new(),
        [one] => pick(one),
        [first, second, ..] => format!("{}{}", pick(first), pick(second)),
    };
    // Uppercase can grow a letter (ß → SS): keep two characters at most.
    let picked: String = picked.chars().take(2).collect();
    if picked.is_empty() { "?".into() } else { picked }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_names_each_writer() {
        assert_eq!(origin("auto-draft"), "Auto-draft");
        assert_eq!(origin("agent-mcp"), "Agent (MCP)");
        assert_eq!(origin("agent"), "Assistant");
        assert_eq!(origin("assistant:1F2E-AB"), "Assistant");
        assert_eq!(origin("companion"), "Birdsong chat");
        assert_eq!(origin("mcp-client"), "MCP client");
        assert_eq!(origin("cli"), "Command line");
        assert_eq!(origin("someone"), "Draft");
    }

    #[test]
    fn age_reads_naturally() {
        let now = 10 * 86_400_000;
        assert_eq!(age(now - 10_000, now), "just now");
        assert_eq!(age(now - 5 * 60_000, now), "5 min ago");
        assert_eq!(age(now - 3 * 3_600_000, now), "3 h ago");
        assert_eq!(age(now - 2 * 86_400_000, now), "2 d ago");
        assert_eq!(age(now + 60_000, now), "just now");
    }

    #[test]
    fn initials_from_names_and_addresses() {
        assert_eq!(initials("Priya Shah"), "PS");
        assert_eq!(initials("mom"), "M");
        assert_eq!(initials("ana.ruiz@example.com"), "AR");
        assert_eq!(initials("#design-crit"), "D");
        assert_eq!(initials(""), "?");
        assert_eq!(initials("!!!"), "?");
        assert_eq!(initials("🎉🎉"), "?");
        assert_eq!(initials("ß straße"), "SS");
    }
}
