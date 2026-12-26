//! Helpers for shortening text shown in summaries and labels.

/// Join whitespace-separated words with single spaces, dropping line breaks.
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Keep at most `max_chars` characters, appending `…` when text was cut.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

pub fn longest_common_prefix(names: &[&str]) -> String {
    if names.is_empty() {
        return String::new();
    }

    let mut prefix: Vec<char> = names[0].chars().collect();

    for name in &names[1..] {
        let mut new_len = 0;
        for (a, b) in prefix.iter().copied().zip(name.chars()) {
            if a == b {
                new_len += 1;
            } else {
                break;
            }
        }
        prefix.truncate(new_len);
        if prefix.is_empty() {
            break;
        }
    }

    prefix.into_iter().collect()
}

/// Text that can go into the input: no control characters, and spaces for tabs.
pub fn sanitize_pasted_text(text: &str) -> String {
    let without_crlf = text.replace("\r\n", "\n");
    let without_cr = without_crlf.replace('\r', "\n");
    let expanded_tabs = without_cr.replace('\t', "    ");
    expanded_tabs
        .chars()
        .filter(|&c| c == '\n' || !c.is_control())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_whitespace_yields_one_trimmed_line() {
        assert_eq!(collapse_whitespace("  a\n\tb  c "), "a b c");
        assert_eq!(collapse_whitespace(" \n "), "");
    }

    #[test]
    fn truncate_chars_marks_only_text_that_was_cut() {
        assert_eq!(truncate_chars("abc", 3), "abc");
        assert_eq!(truncate_chars("abcd", 3), "abc…");
        assert_eq!(truncate_chars("äöü", 3), "äöü");
        assert_eq!(truncate_chars("äöüß", 3), "äöü…");
        assert_eq!(truncate_chars("", 0), "");
    }
}
