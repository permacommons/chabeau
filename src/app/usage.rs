//! `/usage`: how full the context is, and what the requests of this run used.

use super::App;
use crate::api::neutral::Usage;
use crate::api::ModelInfo;
use crate::core::usage::ModelUsage;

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
        } else {
            sections.push("Since Chabeau started:".to_owned());
        }
        sections.extend(models.iter().map(|entry| {
            let name = format!("{} ({})", entry.model, entry.provider);
            describe_model(&name, entry)
        }));
        if models.len() > 1 {
            let mut total = ModelUsage::default();
            for entry in &models {
                total.requests += entry.requests;
                total.usage.add(&entry.usage);
            }
            sections.push(describe_model("All models", &total));
        }
        let incomplete: u64 = models.iter().map(|entry| entry.incomplete).sum();
        if incomplete > 0 {
            let subject = match incomplete {
                1 => "1 request has".to_owned(),
                count => format!("{count} requests have"),
            };
            sections.push(format!(
                "{subject} no final token counts, so the real totals are higher. This happens \
                 if a reply is interrupted, or if the provider doesn't report tokens."
            ));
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

fn describe_model(name: &str, entry: &ModelUsage) -> String {
    let Usage {
        input_tokens,
        cached_input_tokens,
        output_tokens,
        reasoning_tokens,
        cost,
        ..
    } = entry.usage;
    let tokens = |count: Option<u64>| count.map_or("not reported".to_owned(), format_count);
    let mut input = tokens(input_tokens);
    if let (Some(cached), Some(total)) = (cached_input_tokens, input_tokens) {
        let share = cached.min(total) * 100 / total.max(1);
        input.push_str(&format!(" ({} from cache, {share}%)", format_count(cached)));
    }
    let mut output = tokens(output_tokens);
    if let Some(reasoning) = reasoning_tokens.filter(|count| *count > 0) {
        output.push_str(&format!(" ({} for thinking)", format_count(reasoning)));
    }
    let mut lines = vec![
        name.to_owned(),
        format!("- Requests: {}", format_count(entry.requests)),
        format!("- Input tokens: {input}"),
        format!("- Output tokens: {output}"),
    ];
    if let Some(cost) = cost {
        lines.push(format!("- Reported cost: {}", format_cost(cost)));
    }
    lines.join("\n")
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
        for (model, cost) in [("a", Some(0.41)), ("b", None)] {
            let mut request = app.usage_log.track("p", model);
            request.accept();
            request.update(Usage {
                input_tokens: Some(1_234_567),
                cached_input_tokens: cost.map(|_| 1_000_000),
                output_tokens: Some(900),
                reasoning_tokens: cost.map(|_| 100),
                cost,
                ..Default::default()
            });
            if cost.is_some() {
                request.finish();
            }
        }
        assert_eq!(app.context_percentage(), Some(24));
        let expected = "\
Context: 48,200 of 200,000 tokens (24%), 151,800 left

Since Chabeau started:

a (p)
- Requests: 1
- Input tokens: 1,234,567 (1,000,000 from cache, 81%)
- Output tokens: 900 (100 for thinking)
- Reported cost: $0.41

b (p)
- Requests: 1
- Input tokens: 1,234,567
- Output tokens: 900

All models
- Requests: 2
- Input tokens: 2,469,134 (1,000,000 from cache, 40%)
- Output tokens: 1,800 (100 for thinking)
- Reported cost: $0.41

1 request has no final token counts";
        let text = app.describe_usage();
        assert!(text.starts_with(expected), "{text}");
    }

    #[test]
    fn small_costs_keep_their_digits() {
        assert_eq!(format_cost(0.0012), "$0.0012");
        assert_eq!(format_cost(0.0), "$0.00");
        assert_eq!(format_cost(12.345), "$12.35");
    }
}
