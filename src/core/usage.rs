//! Counts the tokens that Chabeau's chat requests used, as far as providers report it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::api::neutral::Usage;

/// What a request was made for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RequestKind {
    /// A reply in the chat, including those that continue after tool calls.
    #[default]
    Chat,
    /// An MCP server asked for it.
    Sampling,
    /// The Run prompt tool.
    RunPrompt,
    Compaction,
}

/// What some requests used. Counts are `None` if no request reported them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UsageTotals {
    pub requests: u64,
    pub sampling: u64,
    pub run_prompt: u64,
    pub compactions: u64,
    /// Requests without final token counts, such as interrupted ones.
    pub incomplete: u64,
    /// Requests without a cost.
    pub without_cost: u64,
    pub usage: Usage,
}

impl UsageTotals {
    pub(crate) fn add(&mut self, other: &Self) {
        self.requests += other.requests;
        self.sampling += other.sampling;
        self.run_prompt += other.run_prompt;
        self.compactions += other.compactions;
        self.incomplete += other.incomplete;
        self.without_cost += other.without_cost;
        self.usage.add(&other.usage);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ModelUsage {
    pub provider: String,
    pub model: String,
    pub totals: UsageTotals,
}

#[derive(Debug, Default)]
struct Totals {
    models: Vec<ModelUsage>,
    /// Requests that belong to the latest user turn.
    turn: UsageTotals,
    turn_number: u64,
}

/// Totals since Chabeau started and for the latest turn. Clones share the same totals.
#[derive(Clone, Debug, Default)]
pub struct UsageLog(Arc<Mutex<Totals>>);

impl UsageLog {
    /// Follows a request that is about to be sent.
    pub(crate) fn track(&self, provider: &str, model: &str, kind: RequestKind) -> RequestUsage {
        RequestUsage {
            log: self.clone(),
            turn_number: self.lock().turn_number,
            provider: provider.to_owned(),
            model: model.to_owned(),
            kind,
            usage: Usage::default(),
            accepted: false,
            finished: false,
        }
    }

    /// Requests from here on belong to a new user turn.
    pub(crate) fn start_turn(&self) {
        let mut totals = self.lock();
        totals.turn_number += 1;
        totals.turn = UsageTotals::default();
    }

    pub(crate) fn turn(&self) -> UsageTotals {
        self.lock().turn.clone()
    }

    /// The totals of each model, in the order in which they were first used.
    pub(crate) fn models(&self) -> Vec<ModelUsage> {
        self.lock().models.clone()
    }

    fn lock(&self) -> MutexGuard<'_, Totals> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What one request used. It is added to the totals when this is dropped, so that
/// cancelled requests count too.
#[derive(Debug, Default)]
pub struct RequestUsage {
    log: UsageLog,
    /// The turn that the request belongs to, even if it ends later.
    turn_number: u64,
    provider: String,
    model: String,
    kind: RequestKind,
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

    fn totals(&mut self) -> UsageTotals {
        let usage = std::mem::take(&mut self.usage);
        let is_reported = usage.input_tokens.is_some() && usage.output_tokens.is_some();
        UsageTotals {
            requests: 1,
            sampling: (self.kind == RequestKind::Sampling).into(),
            run_prompt: (self.kind == RequestKind::RunPrompt).into(),
            compactions: (self.kind == RequestKind::Compaction).into(),
            incomplete: (!self.finished || !is_reported).into(),
            without_cost: usage.cost.is_none().into(),
            usage,
        }
    }
}

impl Drop for RequestUsage {
    fn drop(&mut self) {
        if !self.accepted {
            return;
        }
        let request = self.totals();
        let mut totals = self.log.lock();
        if self.turn_number == totals.turn_number {
            totals.turn.add(&request);
        }
        let known = totals
            .models
            .iter_mut()
            .find(|entry| entry.provider == self.provider && entry.model == self.model);
        match known {
            Some(entry) => entry.totals.add(&request),
            None => totals.models.push(ModelUsage {
                provider: std::mem::take(&mut self.provider),
                model: std::mem::take(&mut self.model),
                totals: request,
            }),
        }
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
            let mut request = log.track("p", model, RequestKind::Chat);
            request.accept();
            request.update(usage(input, 1));
            request.update(usage(input, 3));
            request.finish();
        }
        drop(log.track("p", "rejected", RequestKind::Chat));

        let models = log.models();
        assert_eq!(models.len(), 2);
        assert_eq!(
            (models[0].totals.requests, models[0].totals.incomplete),
            (2, 0)
        );
        assert_eq!(models[0].totals.usage, usage(30, 6));
        assert_eq!(models[1].totals.usage, usage(5, 3));
    }

    #[test]
    fn requests_without_final_counts_are_marked() {
        let log = UsageLog::default();
        let mut interrupted = log.track("p", "m", RequestKind::Chat);
        interrupted.accept();
        interrupted.update(usage(10, 1));
        drop(interrupted);
        let mut unreported = log.track("p", "m", RequestKind::Chat);
        unreported.accept();
        unreported.finish();
        drop(unreported);

        let models = log.models();
        assert_eq!(
            (models[0].totals.requests, models[0].totals.incomplete),
            (2, 2)
        );
        assert_eq!(models[0].totals.usage, usage(10, 1));
    }

    #[test]
    fn requests_count_for_the_turn_they_started_in() {
        let log = UsageLog::default();
        let send = |kind: RequestKind| {
            let mut request = log.track("p", "m", kind);
            request.accept();
            request.update(usage(10, 1));
            request.finish();
            request
        };
        log.start_turn();
        drop(send(RequestKind::Chat));
        let late = send(RequestKind::Chat);
        assert_eq!(log.turn().requests, 1);

        log.start_turn();
        assert_eq!(log.turn(), UsageTotals::default());
        drop(late);
        for kind in [
            RequestKind::Chat,
            RequestKind::Sampling,
            RequestKind::Chat,
            RequestKind::RunPrompt,
            RequestKind::Compaction,
        ] {
            drop(send(kind));
        }
        let turn = log.turn();
        assert_eq!((turn.requests, turn.sampling, turn.run_prompt), (5, 1, 1));
        assert_eq!(turn.compactions, 1);
        assert_eq!(turn.usage, usage(50, 5));
        assert_eq!(log.models()[0].totals.requests, 7);
    }
}
