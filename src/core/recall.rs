//! Reading stored tool results back into a request.
//!
//! A stored result can be much larger than what the model needs from it, so a
//! recall returns a limited range or the passages around a search term. Positions
//! are counted in characters.

use serde_json::{Map, Value};

/// How much text a recall returns unless the model sets a limit, not counting the
/// notes that describe it.
pub const DEFAULT_RECALL_CHARS: usize = 32 * 1024;
/// Text shown on each side of a match.
const MATCH_CONTEXT_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallArguments {
    pub tool_call_id: String,
    offset: usize,
    limit: usize,
    query: Option<String>,
}

impl RecallArguments {
    pub fn parse(arguments: &Map<String, Value>) -> Result<Self, String> {
        let tool_call_id = arguments
            .get("tool_call_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or("Instant recall requires tool_call_id.")?
            .to_string();
        let query = match arguments.get("query") {
            None | Some(Value::Null) => None,
            Some(Value::String(query)) => Some(query.clone()).filter(|q| !q.trim().is_empty()),
            Some(_) => return Err("Instant recall query must be a string.".to_string()),
        };
        let limit = match parse_count(arguments, "limit")? {
            None => DEFAULT_RECALL_CHARS,
            Some(0) => usize::MAX,
            Some(limit) => limit,
        };
        Ok(Self {
            tool_call_id,
            offset: parse_count(arguments, "offset")?.unwrap_or(0),
            limit,
            query,
        })
    }

    /// How often the search term occurs in `content`, if there is one.
    pub fn count_matches(&self, content: &str) -> Option<usize> {
        let chars: Vec<char> = content.chars().collect();
        let query: Vec<char> = self.query.as_ref()?.chars().map(fold_case).collect();
        Some(find_matches(&chars, &query, self.offset).len())
    }

    /// Picks the requested part of `content`. A short result is returned as it is.
    pub fn select(&self, content: &str) -> Result<String, String> {
        let chars: Vec<char> = content.chars().collect();
        if self.offset > 0 && self.offset >= chars.len() {
            return Err(format!(
                "Offset {} is past the end of the result, which has {} characters.",
                self.offset,
                chars.len()
            ));
        }
        match &self.query {
            Some(query) => Ok(self.search(&chars, query)),
            None => Ok(self.page(&chars)),
        }
    }

    fn page(&self, chars: &[char]) -> String {
        let total = chars.len();
        let end = self.offset.saturating_add(self.limit).min(total);
        let text: String = chars[self.offset..end].iter().collect();
        if self.offset == 0 && end == total {
            return text;
        }
        let more = if end < total {
            format!(
                "; use offset {end} to continue, limit 0 to read everything, or query to search"
            )
        } else {
            String::new()
        };
        format!(
            "[characters {}-{end} of {total}{more}]\n{text}",
            self.offset
        )
    }

    fn search(&self, chars: &[char], query: &str) -> String {
        let total = chars.len();
        let query_chars: Vec<char> = query.chars().map(fold_case).collect();
        let matches = find_matches(chars, &query_chars, self.offset);
        if matches.is_empty() {
            return format!(
                "[no matches for {query:?} in characters {}-{total} of {total}]",
                self.offset
            );
        }

        let context = MATCH_CONTEXT_CHARS.min(self.limit.saturating_sub(query_chars.len()) / 2);
        let mut excerpts: Vec<(usize, usize)> = Vec::new();
        let mut used = 0;
        let mut next_offset = None;
        for &position in &matches {
            let start = position.saturating_sub(context);
            let end = (position + query_chars.len() + context).min(total);
            let joined = excerpts.last_mut().filter(|last| start <= last.1);
            let added = end - joined.as_ref().map_or(start, |last| last.1);
            // The first match is always shown, so that a search can move forward.
            if used > 0 && used + added > self.limit {
                next_offset = Some(position);
                break;
            }
            used += added;
            match joined {
                Some(last) => last.1 = end,
                None => excerpts.push((start, end)),
            }
        }

        let more = next_offset
            .map(|offset| format!("; not all are shown, use offset {offset} to continue"))
            .unwrap_or_default();
        let mut output = format!(
            "[{} match(es) for {query:?} in characters {}-{total} of {total}{more}]",
            matches.len(),
            self.offset
        );
        for (start, end) in excerpts {
            output.push_str(&format!("\n[characters {start}-{end}]\n"));
            output.extend(&chars[start..end]);
        }
        output
    }
}

fn parse_count(arguments: &Map<String, Value>, name: &str) -> Result<Option<usize>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .map(Some)
            .ok_or_else(|| format!("Instant recall {name} must be a non-negative integer.")),
    }
}

/// Lowercases without changing the number of characters, so positions stay valid.
fn fold_case(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn find_matches(chars: &[char], query: &[char], offset: usize) -> Vec<usize> {
    let folded: Vec<char> = chars.iter().copied().map(fold_case).collect();
    let mut matches = Vec::new();
    let mut position = offset;
    while position + query.len() <= folded.len() {
        if folded[position..].starts_with(query) {
            matches.push(position);
            position += query.len();
        } else {
            position += 1;
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(mut arguments: Value) -> Result<RecallArguments, String> {
        arguments["tool_call_id"] = json!("call-1");
        RecallArguments::parse(arguments.as_object().expect("object"))
    }

    fn select(content: &str, arguments: Value) -> String {
        parse(arguments)
            .and_then(|arguments| arguments.select(content))
            .expect("selection")
    }

    #[test]
    fn short_results_are_returned_unchanged() {
        assert_eq!(select("héllo", json!({})), "héllo");
        assert_eq!(select("", json!({})), "");
        let unset = json!({"offset": null, "limit": null, "query": ""});
        assert_eq!(select("héllo", unset), "héllo");
    }

    #[test]
    fn long_results_are_shortened_unless_more_is_asked_for() {
        let content = "é".repeat(DEFAULT_RECALL_CHARS + 5);
        let page = select(&content, json!({}));
        let (note, text) = page.split_once('\n').expect("note");
        assert!(note.contains(&format!("use offset {DEFAULT_RECALL_CHARS} to continue")));
        assert_eq!(text.chars().count(), DEFAULT_RECALL_CHARS);

        for limit in [0, DEFAULT_RECALL_CHARS * 2] {
            assert_eq!(select(&content, json!({"limit": limit})), content);
        }
        let rest = select(&content, json!({"offset": 1, "limit": 0}));
        assert!(!rest.contains("continue"));
        let found = select(&content, json!({"query": "é", "limit": 0}));
        assert!(!found.contains("continue"));
        assert!(found.ends_with(&content));
        let rest = select(&content, json!({"offset": DEFAULT_RECALL_CHARS}));
        assert!(rest.ends_with("]\nééééé"), "{rest}");
        assert!(!rest.contains("continue"));
    }

    #[test]
    fn ranges_count_characters() {
        assert_eq!(
            select("aéîöz", json!({"offset": 1, "limit": 3})),
            "[characters 1-4 of 5; use offset 4 to continue, limit 0 to read everything, or query to search]\néîö"
        );
    }

    #[test]
    fn searches_ignore_case_and_join_nearby_matches() {
        let gap = "-".repeat(1000);
        let content = format!("{gap}Érror one, érror two{gap}ÉRROR three");
        let found = select(&content, json!({"query": "érror"}));

        assert!(found.starts_with("[3 match(es)"), "{found}");
        assert_eq!(found.matches("\n[characters ").count(), 2);
        assert!(found.contains("Érror one, érror two"));
        assert!(found.ends_with("ÉRROR three"));
        assert!(found.chars().count() < 1200);
    }

    #[test]
    fn continued_searches_reach_every_match() {
        let content = format!("{}needle", "-".repeat(500)).repeat(4);
        let mut offset = 0;
        let mut shown = 0;
        loop {
            let query = json!({"query": "needle", "limit": 900, "offset": offset});
            let found = select(&content, query);
            shown += found.matches("-needle").count();
            let Some((_, rest)) = found.split_once("use offset ") else {
                break;
            };
            let next = rest.split(' ').next().unwrap().parse().unwrap();
            assert!(next > offset);
            offset = next;
        }
        assert_eq!(shown, 4);
    }

    #[test]
    fn a_limit_shorter_than_the_query_still_moves_forward() {
        let found = select("needle needle", json!({"query": "needle", "limit": 1}));
        assert!(found.contains("use offset 7 to continue"), "{found}");
    }

    #[test]
    fn missing_matches_and_bad_arguments_are_reported() {
        assert!(select("text", json!({"query": "absent"})).starts_with("[no matches"));
        let past_end = parse(json!({"offset": 4})).unwrap().select("text");
        assert!(past_end.unwrap_err().contains("4 characters"));
        for arguments in [
            json!({"offset": -1}),
            json!({"limit": "many"}),
            json!({"query": 1}),
        ] {
            assert!(parse(arguments).is_err());
        }
        assert!(RecallArguments::parse(&Map::new()).is_err());
    }
}
