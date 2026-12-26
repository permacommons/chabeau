//! Counts the tokens that Chabeau's chat requests used, as far as providers report it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::api::neutral::Usage;

/// What the requests to one model used. Counts are `None` if no request reported them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ModelUsage {
    pub provider: String,
    pub model: String,
    pub requests: u64,
    /// Requests without final token counts, such as interrupted ones.
    pub incomplete: u64,
    pub usage: Usage,
}

/// Totals since Chabeau started, by model. Clones share the same totals.
#[derive(Clone, Debug, Default)]
pub struct UsageLog(Arc<Mutex<Vec<ModelUsage>>>);

impl UsageLog {
    /// Follows a request that is about to be sent.
    pub(crate) fn track(&self, provider: &str, model: &str) -> RequestUsage {
        RequestUsage {
            log: self.clone(),
            provider: provider.to_owned(),
            model: model.to_owned(),
            usage: Usage::default(),
            accepted: false,
            finished: false,
        }
    }

    /// The totals of each model, in the order in which they were first used.
    pub(crate) fn models(&self) -> Vec<ModelUsage> {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<ModelUsage>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What one request used. It is added to the totals when this is dropped, so that
/// cancelled requests count too.
#[derive(Debug, Default)]
pub struct RequestUsage {
    log: UsageLog,
    provider: String,
    model: String,
    usage: Usage,
    accepted: bool,
    finished: bool,
}

impl RequestUsage {
    /// The provider started to answer. Rejected requests aren't counted.
    pub fn accept(&mut self) {
        self.accepted = true;
    }

    /// Applies a report. Later ones replace earlier ones.
    pub fn update(&mut self, usage: Usage) {
        self.usage.update(usage);
    }

    /// The response is complete, so the counts are final.
    pub fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for RequestUsage {
    fn drop(&mut self) {
        if !self.accepted {
            return;
        }
        let mut models = self.log.lock();
        let index = models
            .iter()
            .position(|entry| entry.provider == self.provider && entry.model == self.model)
            .unwrap_or_else(|| {
                models.push(ModelUsage {
                    provider: self.provider.clone(),
                    model: self.model.clone(),
                    ..Default::default()
                });
                models.len() - 1
            });
        let entry = &mut models[index];
        entry.requests += 1;
        let is_reported = self.usage.input_tokens.is_some() && self.usage.output_tokens.is_some();
        if !self.finished || !is_reported {
            entry.incomplete += 1;
        }
        entry.usage.add(&self.usage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, output: u64) -> Usage {
        Usage {
            input_tokens: Some(input),
            output_tokens: Some(output),
            ..Default::default()
        }
    }

    #[test]
    fn requests_are_added_up_by_model() {
        let log = UsageLog::default();
        for (model, input) in [("a", 10), ("b", 5), ("a", 20)] {
            let mut request = log.track("p", model);
            request.accept();
            request.update(usage(input, 1));
            request.update(usage(input, 3));
            request.finish();
        }
        drop(log.track("p", "rejected"));

        let models = log.models();
        assert_eq!(models.len(), 2);
        assert_eq!((models[0].requests, models[0].incomplete), (2, 0));
        assert_eq!(models[0].usage, usage(30, 6));
        assert_eq!(models[1].usage, usage(5, 3));
    }

    #[test]
    fn requests_without_final_counts_are_marked() {
        let log = UsageLog::default();
        let mut interrupted = log.track("p", "m");
        interrupted.accept();
        interrupted.update(usage(10, 1));
        drop(interrupted);
        let mut unreported = log.track("p", "m");
        unreported.accept();
        unreported.finish();
        drop(unreported);

        let models = log.models();
        assert_eq!((models[0].requests, models[0].incomplete), (2, 2));
        assert_eq!(models[0].usage, usage(10, 1));
    }
}
