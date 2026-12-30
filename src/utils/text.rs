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

/// A number with its noun, as in `1 line` and `2 matches`.
pub fn count_noun(count: usize, noun: &str) -> String {
    let ending = match noun {
        _ if count == 1 => "",
        noun if noun.ends_with("ch") => "es",
        _ => "s",
    };
    format!("{count} {noun}{ending}")
}

/// Shortens text that takes more columns than this, and marks where it ends.
pub(crate) fn truncate_to_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if unicode_width::UnicodeWidthStr::width(text) <= max_width {
        return text.to_string();
    }

    let graphemes: Vec<&str> =
        unicode_segmentation::UnicodeSegmentation::graphemes(text, true).collect();
    let mut truncated = String::new();
    for grapheme in graphemes {
        let next = format!("{}{}", truncated, grapheme);
        if unicode_width::UnicodeWidthStr::width(next.as_str()) > max_width.saturating_sub(1) {
            truncated.push('…');
            return truncated;
        }
        truncated.push_str(grapheme);
    }
    truncated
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

/// Text that can go into the input: no control characters except line breaks and tabs.
pub fn sanitize_pasted_text(text: &str) -> String {
    let without_crlf = text.replace("\r\n", "\n");
    let without_cr = without_crlf.replace('\r', "\n");
    without_control_codes(&without_cr)
}

/// Text that can be written to the terminal directly. Terminals act on control codes, for
/// example to change the clipboard, so text from models and servers must not contain any.
pub fn without_control_codes(text: &str) -> String {
    text.chars()
        .filter(|&c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

/// Text without characters that are invisible or change the order of others, as it can
/// come from elsewhere and shouldn't look different from what it is.
pub fn plain_text(text: &str) -> String {
    let is_hidden = |c: char| matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    crate::core::text_wrapping::display_text(&sanitize_pasted_text(text)).replace(is_hidden, "")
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
