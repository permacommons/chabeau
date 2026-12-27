//! What servers say about the progress of tool calls.

use rust_mcp_schema::{ProgressNotificationParams, ProgressToken, RequestId};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Longer messages can't be shown anyway.
const MAX_MESSAGE_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Progress {
    done: f64,
    total: Option<f64>,
    /// A single line without control characters.
    message: Option<String>,
}

impl Progress {
    fn new(params: &ProgressNotificationParams) -> Self {
        let message = params.message.as_deref().unwrap_or_default().chars();
        let message: String = message.take(MAX_MESSAGE_CHARS).collect();
        let words = message.split(|c: char| c.is_whitespace() || c.is_control());
        let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
        Self {
            done: params.progress,
            total: params.total,
            message: (!words.is_empty()).then(|| words.join(" ")),
        }
    }

    pub(crate) fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// How much is done, such as "3/10" or "45%". `None` if the server doesn't say how
    /// much there is.
    pub(crate) fn amount(&self) -> Option<String> {
        let total = self
            .total
            .filter(|total| total.is_finite() && *total > 0.0)?;
        let done = self.done.clamp(0.0, total);
        let is_countable = |number: f64| number.fract() == 0.0 && number < 1000.0;
        // A total of 1 stands for the whole, and 100 for percent.
        let is_share = total == 1.0 || total == 100.0;
        if is_countable(done) && is_countable(total) && !is_share {
            Some(format!("{done}/{total}"))
        } else {
            Some(format!("{:.0}%", (done / total * 100.0).floor()))
        }
    }
}

#[derive(Debug, Default)]
struct Reports {
    count: u64,
    latest: Option<Progress>,
}

/// The latest progress of the tool calls that a server works on. The renderer reads it, so
/// that frequent reports cause no work in the app.
#[derive(Debug, Default)]
pub(crate) struct ProgressReports {
    calls: Mutex<BTreeMap<i64, Reports>>,
}

impl ProgressReports {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<i64, Reports>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Accepts reports until the returned value is dropped. The ID of the request is
    /// also its progress token.
    pub(crate) fn track(self: &Arc<Self>, id: &RequestId) -> Option<TrackedCall> {
        let RequestId::Integer(id) = *id else {
            return None;
        };
        self.lock().insert(id, Reports::default());
        let reports = self.clone();
        Some(TrackedCall { reports, id })
    }

    pub(crate) fn report(&self, params: &ProgressNotificationParams) {
        let ProgressToken::Integer(id) = params.progress_token else {
            return;
        };
        if let Some(reports) = self.lock().get_mut(&id) {
            reports.count += 1;
            reports.latest = Some(Progress::new(params));
        }
    }

    /// The progress of the newest call.
    pub(crate) fn latest(&self) -> Option<Progress> {
        self.lock().values().next_back()?.latest.clone()
    }
}

#[derive(Debug)]
pub(crate) struct TrackedCall {
    reports: Arc<ProgressReports>,
    id: i64,
}

impl TrackedCall {
    /// How many reports there were so far.
    pub(crate) fn report_count(&self) -> u64 {
        self.reports.lock().get(&self.id).map_or(0, |r| r.count)
    }
}

impl Drop for TrackedCall {
    fn drop(&mut self) {
        self.reports.lock().remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn params(params: Value) -> ProgressNotificationParams {
        serde_json::from_value(params).unwrap()
    }

    #[test]
    fn amounts_are_short() {
        let amount = |progress: f64, total: Value| {
            let mut report = json!({"progressToken": 1, "progress": progress});
            if !total.is_null() {
                report["total"] = total;
            }
            Progress::new(&params(report)).amount()
        };
        assert_eq!(amount(3.0, json!(10)).as_deref(), Some("3/10"));
        assert_eq!(amount(12.0, json!(10)).as_deref(), Some("10/10"));
        assert_eq!(amount(0.456, json!(1)).as_deref(), Some("45%"));
        assert_eq!(amount(99.9, json!(100)).as_deref(), Some("99%"));
        assert_eq!(amount(2048.0, json!(4096)).as_deref(), Some("50%"));
        assert_eq!(amount(2.0, json!(0)), None);
        assert_eq!(amount(2.0, Value::Null), None);
    }

    #[test]
    fn messages_are_one_line() {
        let report = params(json!({
            "progressToken": 1, "progress": 1, "message": " Reading\n\u{1b}[31m  files "
        }));
        let progress = Progress::new(&report);
        assert_eq!(progress.message(), Some("Reading [31m files"));
    }

    #[test]
    fn only_reports_about_open_calls_count() {
        let reports = Arc::new(ProgressReports::default());
        let report = |token: Value| {
            reports.report(&params(json!({"progressToken": token, "progress": 1})));
        };
        report(json!(1));
        assert_eq!(reports.latest(), None);

        let call = reports.track(&RequestId::Integer(1)).unwrap();
        report(json!(2));
        report(json!("1"));
        assert_eq!(call.report_count(), 0);
        report(json!(1));
        assert_eq!(call.report_count(), 1);
        assert!(reports.latest().is_some());

        let _next = reports.track(&RequestId::Integer(2)).unwrap();
        assert_eq!(reports.latest(), None, "the next call has just started");
        drop(call);
        report(json!(1));
        assert_eq!(reports.latest(), None);
    }
}
