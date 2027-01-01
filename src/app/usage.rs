//! `/usage`: how full the context is, and what the requests of this run used.

use super::App;
use crate::api::neutral::Usage;
use crate::api::ModelInfo;
use crate::core::usage::{ModelUsage, UsageTotals};

impl App {
    /// Tokens of the latest request and its reply, which the next request repeats.
    fn context_tokens(&self) -> Option<u64> {
        let usage = self.session.usage.as_ref()?;
        Some(usage.input_tokens? + usage.output_tokens.unwrap_or(0))
    }

    /// Most tokens that fit into the context of the current model, if known.
    fn context_limit(&self) -> Option<u64> {
        let session = &self.session;
        session
            .provider_protocol
            .max_context_tokens
            .map(u64::from)
            .or_else(|| {
                self.model_target()
                    .read_info(ModelInfo::context_limit)
                    .flatten()
            })
            .filter(|limit| *limit > 0)
    }

    /// How much of the context is used, in percent.
    pub(crate) fn context_percentage(&self) -> Option<u64> {
        Some(self.context_tokens()? * 100 / self.context_limit()?)
    }

    /// Finds out in the background how much fits into the context, once it is in use.
    pub(crate) fn check_context_limit(&self) {
        if self.context_tokens().is_some() && self.context_limit().is_none() {
            self.model_target().look_up_in_background();
        }
    }

    pub(crate) fn describe_usage(&self) -> String {
        let models = self.usage_log.models();
        let mut sections = vec![format!("Context: {}", self.describe_context())];
        if models.is_empty() {
            sections.push("No requests since Chabeau started.".to_owned());
            return sections.join("\n\n");
        }

        let mut total = UsageTotals::default();
        for entry in &models {
            total.add(&entry.totals);
        }
        let turn = self.usage_log.turn();
        let mut columns = vec![("Since start", &total)];
        if turn.requests > 0 {
            columns.insert(0, ("Last turn", &turn));
        }
        let table = build_table(&columns);
        let has_gaps = table.contains(" -");
        sections.push(table);
        sections.push(describe_models(&models));

        if total.incomplete > 0 {
            let requests = match total.incomplete {
                1 => "1 request".to_owned(),
                count => format!("{count} requests"),
            };
            sections.push(format!(
                "+ The real number is higher, as {requests} had no final token counts. This \
                 happens if a reply is interrupted, or if the provider doesn't report tokens."
            ));
        } else if total.usage.cost.is_some() && total.without_cost > 0 {
            sections.push("+ Some requests had no reported cost.".to_owned());
        }
        if has_gaps {
            sections.push("- The provider didn't report this.".to_owned());
        }
        sections.join("\n\n")
    }

    fn describe_context(&self) -> String {
        let limit = self.context_limit();
        let Some(used) = self.context_tokens() else {
            return match limit {
                Some(limit) => format!("up to {} tokens", format_count(limit)),
                None => "not known until the provider reports tokens for a reply".to_owned(),
            };
        };
        let used_text = format_count(used);
        match limit {
            Some(limit) => format!(
                "{used_text} of {} tokens ({}%), {} left",
                format_count(limit),
                used * 100 / limit,
                format_count(limit.saturating_sub(used))
            ),
            None => format!("{used_text} tokens. The provider doesn't report the model's limit."),
        }
    }
}

/// Lays out totals side by side, with the numbers aligned to the right. A dash
/// stands for a number that wasn't reported. Rows without any number above zero are
/// left out, except for the main ones.
fn build_table(columns: &[(&str, &UsageTotals)]) -> String {
    type Cell = fn(&UsageTotals) -> Option<String>;
    let rows: [(&str, bool, Cell); 10] = [
        ("Requests", true, |totals| {
            Some(format_count(totals.requests))
        }),
        ("  MCP sampling", false, |totals| {
            Some(format_count(totals.sampling))
        }),
        ("  Run prompt", false, |totals| {
            Some(format_count(totals.run_prompt))
        }),
        ("  Compaction", false, |totals| {
            Some(format_count(totals.compactions))
        }),
        ("Input tokens", true, |totals| {
            format_partial(totals, totals.usage.input_tokens)
        }),
        ("  from cache", false, |totals| {
            let cached = totals.usage.cached_input_tokens?;
            let share = cached_share(&totals.usage)?;
            Some(format!("{share}%  {}", format_count(cached)))
        }),
        ("  written to cache", false, |totals| {
            totals.usage.cache_write_tokens.map(format_count)
        }),
        ("Output tokens", true, |totals| {
            format_partial(totals, totals.usage.output_tokens)
        }),
        ("  for thinking", false, |totals| {
            totals.usage.reasoning_tokens.map(format_count)
        }),
        ("Reported cost", false, format_total_cost),
    ];

    let mut lines: Vec<Vec<String>> = vec![std::iter::once(String::new())
        .chain(columns.iter().map(|(title, _)| (*title).to_owned()))
        .collect()];
    for (label, is_required, cell) in rows {
        let cells: Vec<_> = columns.iter().map(|(_, totals)| cell(totals)).collect();
        if is_required || cells.iter().flatten().any(|cell| cell != "0") {
            let cells = cells.into_iter().map(|cell| cell.unwrap_or("-".to_owned()));
            lines.push(std::iter::once(label.to_owned()).chain(cells).collect());
        }
    }

    let widths: Vec<usize> = (0..=columns.len())
        .map(|column| {
            let cells = lines.iter().map(|line| line[column].trim_end_matches('+'));
            cells.map(|cell| cell.chars().count()).max().unwrap_or(0)
        })
        .collect();
    let lines = lines.iter().map(|line| {
        let mut text = format!("{:<1$}", line[0], widths[0]);
        for (cell, width) in line.iter().zip(&widths).skip(1) {
            // The mark goes next to the column, so that the digits line up.
            let number = cell.trim_end_matches('+');
            let mark = if number == cell { " " } else { "+" };
            text.push_str(&format!("  {number:>width$}{mark}"));
        }
        text.trim_end().to_owned()
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// Names the models, with a summary of each if there are several.
fn describe_models(models: &[ModelUsage]) -> String {
    if let [entry] = models {
        return format!("Model: {} ({})", entry.model, entry.provider);
    }
    let entries = models.iter().map(|entry| {
        let totals = &entry.totals;
        let count = |tokens| format_partial(totals, tokens).unwrap_or("unknown".to_owned());
        let mut parts = vec![match totals.requests {
            1 => "1 request".to_owned(),
            requests => format!("{} requests", format_count(requests)),
        }];
        let cached = cached_share(&totals.usage)
            .map(|share| format!(" ({share}% from cache)"))
            .unwrap_or_default();
        parts.push(format!("{} in{cached}", count(totals.usage.input_tokens)));
        parts.push(format!("{} out", count(totals.usage.output_tokens)));
        parts.extend(format_total_cost(totals));
        format!(
            "{} ({})\n  {}",
            entry.model,
            entry.provider,
            parts.join(" • ")
        )
    });
    std::iter::once("By model, since start:".to_owned())
        .chain(entries)
        .collect::<Vec<_>>()
        .join("\n")
}

/// How much of the input came from the cache, in percent, if that was reported.
fn cached_share(usage: &Usage) -> Option<u64> {
    let (cached, input) = (usage.cached_input_tokens?, usage.input_tokens?);
    Some(cached.min(input) * 100 / input.max(1))
}

/// Marks a count that is too low because some requests didn't report theirs.
fn format_partial(totals: &UsageTotals, count: Option<u64>) -> Option<String> {
    let mark = if totals.incomplete > 0 { "+" } else { "" };
    count.map(|count| format!("{}{mark}", format_count(count)))
}

fn format_total_cost(totals: &UsageTotals) -> Option<String> {
    let mark = if totals.without_cost > 0 { "+" } else { "" };
    let cost = totals.usage.cost?;
    Some(format!("{}{mark}", format_cost(cost)))
}

/// Formats a count with separators, such as `12,345`.
fn format_count(count: u64) -> String {
    let digits: Vec<char> = count.to_string().chars().collect();
    let mut groups: Vec<String> = digits
        .rchunks(3)
        .map(|group| group.iter().collect())
        .collect();
    groups.reverse();
    groups.join(",")
}

fn format_cost(cost: f64) -> String {
    if cost > 0.0 && cost < 0.1 {
        format!("${cost:.4}")
    } else {
        format!("${cost:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::usage::RequestKind;
    use crate::utils::test_utils::create_test_app;

    #[test]
    fn usage_is_described() {
        let mut app = create_test_app();
        assert!(app
            .describe_usage()
            .ends_with("No requests since Chabeau started."));

        app.session.provider_protocol.max_context_tokens = Some(200_000);
        app.session.usage = Some(Usage {
            input_tokens: Some(48_000),
            output_tokens: Some(200),
            ..Default::default()
        });
        let send = |app: &crate::app::App, model: &str, kind, usage: Usage, is_finished: bool| {
            let mut request = app.usage_log.track("p", model, kind);
            request.accept();
            request.update(usage);
            if is_finished {
                request.finish();
            }
        };
        let first = Usage {
            input_tokens: Some(1_234_567),
            cached_input_tokens: Some(1_000_000),
            output_tokens: Some(900),
            reasoning_tokens: Some(100),
            cost: Some(0.41),
            ..Default::default()
        };
        send(&app, "a", RequestKind::Chat, first, true);
        assert_eq!(app.context_percentage(), Some(24));
        let expected = "\
Context: 48,200 of 200,000 tokens (24%), 151,800 left

                     Last turn      Since start
Requests                     1                1
Input tokens         1,234,567        1,234,567
  from cache    81%  1,000,000   81%  1,000,000
Output tokens              900              900
  for thinking             100              100
Reported cost            $0.41            $0.41

Model: a (p)";
        assert_eq!(app.describe_usage(), expected);

        app.usage_log.start_turn();
        assert!(!app.describe_usage().contains("Last turn"));
        let second = Usage {
            input_tokens: Some(50),
            cache_write_tokens: Some(40),
            output_tokens: Some(7),
            reasoning_tokens: Some(0),
            ..Default::default()
        };
        send(&app, "b", RequestKind::Sampling, second, false);
        let expected = "\
                    Last turn      Since start
Requests                    1                2
  MCP sampling              1                1
Input tokens               50+       1,234,617+
  from cache                -   80%  1,000,000
  written to cache         40               40
Output tokens               7+             907+
  for thinking              0              100
Reported cost               -            $0.41+

By model, since start:
a (p)
  1 request • 1,234,567 in (81% from cache) • 900 out • $0.41
b (p)
  1 request • 50+ in • 7+ out

+ The real number is higher, as 1 request had no final token counts.";
        let text = app.describe_usage();
        assert!(text.contains(expected), "{text}");
        assert!(text.ends_with("- The provider didn't report this."));
    }

    #[test]
    fn small_costs_keep_their_digits() {
        assert_eq!(format_cost(0.0012), "$0.0012");
        assert_eq!(format_cost(0.0), "$0.00");
        assert_eq!(format_cost(12.345), "$12.35");
    }
}
