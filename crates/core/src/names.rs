//! Checks for the user's own name, as taken from a mail account's display name.
//!
//! Account setup used to fill the display name with the address's local part, and a
//! display name can also hold a chat id, an emoji or nothing. Such a value must not
//! greet the user, go into prompts, or become the From name of outgoing mail.

fn name_char(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '-' | '\'' | '\u{2019}' | '.')
}

/// True for a word that can start a person's name: letters (with an inner hyphen,
/// apostrophe or period), starting with an uppercase letter or with a letter of a
/// script that has no case. Rejects ids such as `U02ABCDEF` and shouted words.
fn plausible_first_word(w: &str) -> bool {
    let Some(first) = w.chars().next() else { return false };
    let caseless = first.is_alphabetic() && !first.is_lowercase() && !first.is_uppercase();
    if !(first.is_uppercase() || caseless) || w.chars().count() > 40 || !w.chars().all(name_char) {
        return false;
    }
    // "UABCDEF": a long, all-uppercase Latin word is an id or a label, not a name.
    let letters: Vec<char> = w.chars().filter(|c| c.is_alphabetic()).collect();
    let shouted = letters.len() > 3 && letters.iter().all(|c| c.is_ascii_uppercase());
    !shouted && w.chars().last().is_some_and(char::is_alphabetic)
}

fn local_part(address: &str) -> &str {
    address.split('@').next().unwrap_or_default()
}

/// The display name when it looks like a person's name, else None. `address` is the
/// account's address: a display name equal to its local part is the old setup default.
pub fn display_name(raw: Option<&str>, address: &str) -> Option<String> {
    let name = raw?.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut words = name.split(' ');
    let ok = !name.is_empty()
        && name.chars().count() <= 80
        && !name.eq_ignore_ascii_case(local_part(address))
        && words.next().is_some_and(plausible_first_word)
        && words.all(|w| w.chars().all(name_char) && w.chars().any(char::is_alphabetic));
    ok.then_some(name)
}

/// The first word of a plausible display name: the given name, as in "Good morning, Ana".
pub fn first_name(raw: Option<&str>, address: &str) -> Option<String> {
    display_name(raw, address).and_then(|n| n.split(' ').next().map(str::to_string))
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::{display_name, first_name};

    #[test]
    fn real_names_pass() {
        assert_eq!(first_name(Some("Ana Ruiz"), "ana@example.com").as_deref(), Some("Ana"));
        assert_eq!(first_name(Some("  Jean-Luc   Picard "), "jl@example.com").as_deref(), Some("Jean-Luc"));
        assert_eq!(first_name(Some("O'Brien"), "x@example.com").as_deref(), Some("O'Brien"));
        assert_eq!(first_name(Some("Zoë"), "x@example.com").as_deref(), Some("Zoë"));
        assert_eq!(first_name(Some("王小明"), "x@example.com").as_deref(), Some("王小明"));
        assert_eq!(first_name(Some("Иван"), "x@example.com").as_deref(), Some("Иван"));
        assert_eq!(display_name(Some("Maria de la Cruz"), "m@example.com").as_deref(), Some("Maria de la Cruz"));
        assert_eq!(first_name(Some("Ana"), "ana.ruiz@example.com").as_deref(), Some("Ana"));
    }

    #[test]
    fn junk_is_refused() {
        for junk in ["", "   ", "jsmith", "jsmith123", "U02ABCDEF", "UABCDEFG", "🎉", "🎉 Party", "1234", "-Ana", "Ana-", "a@b.c", "Ana 2"] {
            assert_eq!(display_name(Some(junk), "someone@example.com"), None, "{junk:?}");
            assert_eq!(first_name(Some(junk), "someone@example.com"), None, "{junk:?}");
        }
        assert_eq!(first_name(None, "x@example.com"), None);
        // The old setup default: the address's local part.
        assert_eq!(first_name(Some("Ana"), "ana@example.com"), None);
        assert_eq!(first_name(Some("ANA"), "Ana@example.com"), None);
    }
}
