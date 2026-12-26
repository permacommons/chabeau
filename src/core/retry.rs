//! Decides which failed chat requests are sent again, and when.

use crate::api::adapters::{error_object, provider_error};
use crate::api::neutral::ProviderError;
use reqwest::header::HeaderMap;
use serde_json::Value;
use std::time::Duration;

/// Pauses before each retry, unless the provider asks for another.
const PAUSES: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// The longest pause that a provider can ask for. Beyond it, the error is shown.
const MAX_PAUSE: Duration = Duration::from_secs(60);

/// These look like rate limits, but last until the user pays or a month is over.
const SPENDING_LIMITS: [&str; 2] = ["insufficient_quota", "enforced_spend_limit_reached"];

/// A request that failed.
#[derive(Debug)]
pub(crate) struct Failure {
    /// The provider's response or a description of the problem.
    pub error: String,
    /// What went wrong, in a few words, if another attempt may succeed.
    reason: Option<&'static str>,
    /// How long the provider asks to wait.
    requested_pause: Option<Duration>,
    /// Whether the provider objects to something in the request.
    pub is_rejection: bool,
    /// Whether that seems to be the request for thinking.
    pub refuses_thinking: bool,
}

/// An attempt to make after a pause.
#[derive(Debug, PartialEq)]
pub(crate) struct Retry {
    pub pause: Duration,
    /// Tells the user about it.
    pub status: String,
}

impl Failure {
    pub fn permanent(error: impl ToString) -> Self {
        Self {
            error: error.to_string(),
            reason: None,
            requested_pause: None,
            is_rejection: false,
            refuses_thinking: false,
        }
    }

    fn temporary(error: impl ToString, reason: &'static str) -> Self {
        Self {
            reason: Some(reason),
            ..Self::permanent(error)
        }
    }

    /// The request didn't get a response.
    pub fn from_send_error(error: &reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::temporary(error, "Timed out")
        } else if error.is_builder() || error.is_redirect() {
            Self::permanent(error)
        } else {
            Self::temporary(error, "Connection failed")
        }
    }

    /// The response broke off.
    pub fn interrupted(error: impl ToString) -> Self {
        Self::temporary(error, "Connection lost")
    }

    pub fn from_response(status: u16, headers: &HeaderMap, body: String) -> Self {
        let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let value: Value = serde_json::from_str(&body).unwrap_or_default();
        let value = error_object(&value);
        let reason = match header("x-should-retry") {
            Some("false") => None,
            Some("true") => status_reason(status).or(Some("Request failed")),
            _ if is_spending_limit(&provider_error(value, &body)) => None,
            _ => status_reason(status),
        };
        let requested_pause = header("retry-after-ms")
            .and_then(|ms| seconds(ms, 1000.0))
            .or_else(|| header("retry-after").and_then(parse_retry_after))
            .or_else(|| retry_info(value));
        let text = body.to_lowercase();
        let is_rejection = matches!(status, 400 | 422);
        let refuses_thinking = is_rejection
            && ["reasoning", "thinking", "thought", "extra_body"]
                .iter()
                .any(|word| text.contains(word));
        Self {
            error: body,
            reason,
            requested_pause,
            is_rejection,
            refuses_thinking,
        }
    }

    /// The provider reported an error in a stream.
    pub fn from_provider_error(error: ProviderError) -> Self {
        let reason = provider_error_reason(&error);
        Self {
            reason,
            ..Self::permanent(error.raw_payload.unwrap_or(error.message))
        }
    }

    pub fn is_temporary(&self) -> bool {
        self.reason.is_some()
    }

    /// What to do after `retries` earlier retries. `None` means to give up.
    pub fn next_retry(&self, retries: usize) -> Option<Retry> {
        let reason = self.reason?;
        let pause = self.requested_pause.unwrap_or(*PAUSES.get(retries)?);
        if pause > MAX_PAUSE {
            return None;
        }
        let status = format!(
            "{reason}, retrying in {} s ({} of {})",
            pause.as_secs_f64().ceil(),
            retries + 1,
            PAUSES.len()
        );
        Some(Retry { pause, status })
    }
}

fn status_reason(status: u16) -> Option<&'static str> {
    match status {
        408 | 504 => Some("Timed out"),
        429 => Some("Rate limited"),
        503 => Some("Service unavailable"),
        529 => Some("Overloaded"),
        409 | 500..=599 => Some("Server error"),
        _ => None,
    }
}

fn provider_error_reason(error: &ProviderError) -> Option<&'static str> {
    if is_spending_limit(error) {
        return None;
    }
    if let Some(status) = error.code.as_ref().and_then(|code| code.parse().ok()) {
        return status_reason(status);
    }
    [&error.code, &error.kind]
        .into_iter()
        .flatten()
        .find_map(|name| match name.as_str() {
            "overloaded_error" | "server_is_overloaded" => Some("Overloaded"),
            "rate_limit_error" | "rate_limit_exceeded" => Some("Rate limited"),
            "timeout_error" => Some("Timed out"),
            "api_error" | "server_error" => Some("Server error"),
            _ => None,
        })
}

fn is_spending_limit(error: &ProviderError) -> bool {
    [&error.code, &error.kind]
        .into_iter()
        .flatten()
        .any(|name| SPENDING_LIMITS.contains(&name.as_str()))
}

fn seconds(number: &str, per_second: f64) -> Option<Duration> {
    let number: f64 = number.trim().parse().ok()?;
    Duration::try_from_secs_f64(number / per_second).ok()
}

/// Parses a number of seconds or a date.
fn parse_retry_after(value: &str) -> Option<Duration> {
    seconds(value, 1.0).or_else(|| {
        let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
        let pause = date.signed_duration_since(chrono::Utc::now());
        Some(pause.to_std().unwrap_or_default())
    })
}

/// Google puts the pause into the error, such as `"retryDelay": "34s"`.
fn retry_info(value: &Value) -> Option<Duration> {
    let details = value.pointer("/error/details")?.as_array()?;
    details.iter().find_map(|detail| {
        let delay = detail.get("retryDelay")?.as_str()?;
        seconds(delay.strip_suffix('s')?, 1.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn response(status: u16, headers: &[(&'static str, &str)], body: Value) -> Failure {
        let headers = headers
            .iter()
            .map(|(name, value)| {
                let name = reqwest::header::HeaderName::from_static(name);
                (name, value.parse().unwrap())
            })
            .collect();
        Failure::from_response(status, &headers, body.to_string())
    }

    fn pause(failure: &Failure) -> Option<f64> {
        failure.next_retry(0).map(|retry| retry.pause.as_secs_f64())
    }

    #[test]
    fn only_temporary_problems_are_retried() {
        for status in [408, 409, 429, 500, 502, 503, 504, 529] {
            assert!(response(status, &[], json!({})).is_temporary(), "{status}");
        }
        for status in [400, 401, 402, 403, 404, 413, 422] {
            assert!(!response(status, &[], json!({})).is_temporary(), "{status}");
        }
        for error in [
            json!({"error": {"code": "insufficient_quota"}}),
            json!({"error": {"type": "rate_limit_error",
                "details": {"error_code": "enforced_spend_limit_reached"}}}),
        ] {
            assert!(!response(429, &[], error).is_temporary());
        }
        assert!(!response(500, &[("x-should-retry", "false")], json!({})).is_temporary());
        assert!(response(400, &[("x-should-retry", "true")], json!({})).is_temporary());
    }

    #[test]
    fn errors_in_streams_are_classified() {
        for (error, expected) in [
            (json!({"type": "overloaded_error"}), Some("Overloaded")),
            (json!({"code": "rate_limit_exceeded"}), Some("Rate limited")),
            (json!({"code": 502}), Some("Server error")),
            (json!({"code": 400, "type": "server_error"}), None),
            (json!({"type": "invalid_request_error"}), None),
            (
                json!({"type": "server_error", "code": "insufficient_quota"}),
                None,
            ),
        ] {
            let value = json!({ "error": error });
            let failure = Failure::from_provider_error(provider_error(&value, "raw"));
            assert_eq!(failure.reason, expected, "{value}");
            assert_eq!(failure.error, "raw");
        }
    }

    #[test]
    fn pauses_grow_until_retries_run_out() {
        let failure = response(529, &[], json!({}));
        let retries: Vec<_> = (0..4)
            .map(|retries| failure.next_retry(retries).map(|retry| retry.status))
            .collect();
        assert_eq!(
            retries,
            [
                Some("Overloaded, retrying in 2 s (1 of 3)".to_string()),
                Some("Overloaded, retrying in 4 s (2 of 3)".to_string()),
                Some("Overloaded, retrying in 8 s (3 of 3)".to_string()),
                None
            ]
        );
    }

    #[test]
    fn requested_pauses_are_followed_up_to_a_limit() {
        let after = |value: &str| pause(&response(429, &[("retry-after", value)], json!({})));
        assert_eq!(after("7"), Some(7.0));
        assert_eq!(after("0"), Some(0.0));
        assert_eq!(after("61"), None);
        assert_eq!(after("soon"), Some(2.0));
        assert_eq!(after("-1"), Some(2.0));
        assert_eq!(after("Wed, 21 Oct 2015 07:28:00 GMT"), Some(0.0));
        let date = chrono::Utc::now() + chrono::Duration::seconds(30);
        let parsed = after(&date.format("%a, %d %b %Y %H:%M:%S GMT").to_string()).unwrap();
        assert!((25.0..=30.0).contains(&parsed), "{parsed}");
        assert_eq!(
            pause(&response(429, &[("retry-after-ms", "1500")], json!({}))),
            Some(1.5)
        );
        let google = json!([{"error": {"code": 429, "details": [
            {"@type": "type.googleapis.com/google.rpc.Help"},
            {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "34.2s"}
        ]}}]);
        assert_eq!(pause(&response(429, &[], google)), Some(34.2));
    }
}
