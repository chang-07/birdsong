use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

pub fn normalize(s: &str) -> String {
    let folded: String = s.nfkd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase).collect();
    let mapped: String = folded.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn folds_case_diacritics_width_and_punctuation() {
        assert_eq!(super::normalize("  Zoë  O'Brien!! "), "zoe o brien");
        assert_eq!(super::normalize("ＡＢＣ"), "abc");
        assert_eq!(super::normalize("+1 (555)"), "1 555");
        assert_eq!(super::normalize("..."), "");
    }
}
