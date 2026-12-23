//! Copyright (c) Scott A Dixon
//!
//! The report every model call returns beside its payload: the call's origin, its exchange
//! with the provider, its usage and its timing. `contracts/call-report.md` states its contract.
use crate::{
    clock::{rfc3339, utc_now},
    Clock, DispatchState, Exchange, Origin,
};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

/// An amount of one currency, in millionths of its unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Money {
    pub currency: String,
    pub micros: u64,
}
impl Money {
    /// Whether the amount names a currency by three capital letters and holds a count a JSON
    /// number represents exactly.
    pub fn is_exact(&self) -> bool {
        self.currency.len() == 3
            && self.currency.bytes().all(|byte| byte.is_ascii_uppercase())
            && self.micros <= 9_007_199_254_740_991
    }
}

/// What a model call read and wrote. A figure the provider does not report is absent. A count
/// taken before a call states the figures it knows in the same record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    /// The tokens the model read, inclusive of cache reads and writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub input_tokens: Option<u64>,
    /// The tokens the model wrote, inclusive of billed reasoning tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub output_tokens: Option<u64>,
    /// The input tokens the provider read from its cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub cached_input_tokens: Option<u64>,
    /// The input tokens the provider wrote to its cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub cache_write_input_tokens: Option<u64>,
    /// The output tokens the model spent reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub reasoning_output_tokens: Option<u64>,
    /// The provider's own charge for the call, where it reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Money")]
    pub cost: Option<Money>,
}
/// Spend a host set aside for one model call before the call is made. `estimate` states the
/// figures the call may reach in the record its usage is reported in, and the call's usage
/// settles the reservation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Reservation {
    pub id: String,
    /// The node that makes the call.
    pub node: String,
    pub estimate: Usage,
}

impl Usage {
    /// The usage of a call known to read `tokens` tokens.
    pub fn input(tokens: u64) -> Self {
        Self {
            input_tokens: Some(tokens),
            ..Self::default()
        }
    }
    /// Takes each figure `later` reports. A figure `later` leaves out stands.
    pub fn update(&mut self, later: Usage) {
        let take = |held: &mut Option<u64>, later: Option<u64>| {
            if later.is_some() {
                *held = later;
            }
        };
        take(&mut self.input_tokens, later.input_tokens);
        take(&mut self.output_tokens, later.output_tokens);
        take(&mut self.cached_input_tokens, later.cached_input_tokens);
        take(
            &mut self.cache_write_input_tokens,
            later.cache_write_input_tokens,
        );
        take(
            &mut self.reasoning_output_tokens,
            later.reasoning_output_tokens,
        );
        if later.cost.is_some() {
            self.cost = later.cost;
        }
    }
    /// The usage of several calls together. A figure is the sum over the calls that report
    /// it and is absent when no call reports it. Charges in more than one currency have no
    /// sum, so the cost is then absent.
    pub fn sum<'a>(usages: impl IntoIterator<Item = &'a Usage>) -> Usage {
        let add = |total: &mut Option<u64>, figure: Option<u64>| {
            if let Some(figure) = figure {
                *total = Some(total.unwrap_or(0).saturating_add(figure));
            }
        };
        let mut total = Usage::default();
        let mut currencies_agree = true;
        for usage in usages {
            add(&mut total.input_tokens, usage.input_tokens);
            add(&mut total.output_tokens, usage.output_tokens);
            add(&mut total.cached_input_tokens, usage.cached_input_tokens);
            add(
                &mut total.cache_write_input_tokens,
                usage.cache_write_input_tokens,
            );
            add(
                &mut total.reasoning_output_tokens,
                usage.reasoning_output_tokens,
            );
            match (&mut total.cost, &usage.cost) {
                (Some(total), Some(cost)) if total.currency == cost.currency => {
                    total.micros = total.micros.saturating_add(cost.micros);
                }
                (Some(_), Some(_)) => currencies_agree = false,
                (None, Some(cost)) => total.cost = Some(cost.clone()),
                (_, None) => {}
            }
        }
        if !currencies_agree {
            total.cost = None;
        }
        total
    }
}

/// One named span of a call's time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimingPhase {
    pub name: String,
    pub started_at: String,
    pub finished_at: String,
    pub duration_ms: u64,
    pub category: String,
    /// Whether the adapter counts the phase as time the model spent processing.
    pub included_in_model_processing: bool,
}

/// When a call started and finished on the host's clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    /// The wall time the call started, in RFC 3339.
    pub started_at: String,
    /// The wall time the call finished, in RFC 3339.
    pub finished_at: String,
    /// The time between the two on the clock's monotonic instant.
    pub elapsed_ms: u64,
    /// The adapter's measure of the time the model spent processing: the phases it marks as
    /// model processing, or the whole call where it records no phase. Absent where the
    /// adapter records phases and marks none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub model_processing_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<TimingPhase>,
}

/// What every model call reports beside its payload. A failure of the same call carries the
/// same origin, and the identifiers of the same exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallReport {
    /// The operation, provider, backend and model of the call.
    pub origin: Origin,
    /// The attempts the call made, the status it met and the identifiers the provider issued.
    pub exchange: Exchange,
    pub usage: Usage,
    pub timing: Timing,
}

/// The exchange of a call the provider accepted after `attempts` attempts.
pub fn accepted(attempts: u32) -> Exchange {
    Exchange {
        dispatch: DispatchState::Accepted,
        attempts: attempts.max(1),
        ..Exchange::default()
    }
}

/// Whole milliseconds of `duration`, at most `u64::MAX`.
pub fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Records a call's timing by the host's clock, from [`TimingRecorder::start`] to
/// [`TimingRecorder::finish`].
pub struct TimingRecorder {
    clock: Arc<dyn Clock>,
    started_at: Timestamp,
    started_instant: Instant,
    phases: Vec<TimingPhase>,
}
impl TimingRecorder {
    pub fn start(clock: Arc<dyn Clock>) -> Self {
        let (started_at, started_instant) = (utc_now(clock.as_ref()), clock.instant());
        Self {
            clock,
            started_at,
            started_instant,
            phases: Vec::new(),
        }
    }

    /// The current wall time and instant, to mark the start of a phase.
    pub fn now(&self) -> (Timestamp, Instant) {
        (utc_now(self.clock.as_ref()), self.clock.instant())
    }

    fn elapsed_since(&self, instant: Instant) -> Duration {
        self.clock.instant().saturating_duration_since(instant)
    }

    /// Records the phase that started at `started_at` and finishes now.
    pub fn record_phase(
        &mut self,
        name: impl Into<String>,
        category: impl Into<String>,
        included_in_model_processing: bool,
        started_at: Timestamp,
        started_instant: Instant,
    ) {
        let finished_at = utc_now(self.clock.as_ref());
        let duration_ms = duration_ms(self.elapsed_since(started_instant));
        self.phases.push(TimingPhase {
            name: name.into(),
            started_at: rfc3339(started_at),
            finished_at: rfc3339(finished_at),
            duration_ms,
            category: category.into(),
            included_in_model_processing,
        });
    }

    /// The timing of a call that finishes now.
    pub fn finish(self) -> Timing {
        let finished_at = utc_now(self.clock.as_ref());
        let elapsed_ms = duration_ms(self.elapsed_since(self.started_instant));
        let included: Vec<u64> = self
            .phases
            .iter()
            .filter(|phase| phase.included_in_model_processing)
            .map(|phase| phase.duration_ms)
            .collect();
        let model_processing_ms = if !included.is_empty() {
            Some(included.iter().sum())
        } else if self.phases.is_empty() {
            Some(elapsed_ms)
        } else {
            None
        };
        Timing {
            started_at: rfc3339(self.started_at),
            finished_at: rfc3339(finished_at),
            elapsed_ms,
            model_processing_ms,
            phases: self.phases,
        }
    }

    /// The report of a call that finishes now. The registry that admitted the adapter names
    /// the report's origin.
    pub fn report(self, exchange: Exchange, usage: Usage) -> CallReport {
        CallReport {
            origin: Origin::default(),
            exchange,
            usage,
            timing: self.finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManualClock;

    #[test]
    fn timing_recorder_excludes_poll_and_retry_wait_from_model_processing() {
        let clock = Arc::new(ManualClock::new(784_111_777_000));
        let mut recorder = TimingRecorder::start(clock.clone());
        let (started_at, started) = recorder.now();
        clock.advance(Duration::from_millis(30));
        recorder.record_phase("poll wait", "poll-wait", false, started_at, started);
        let (started_at, started) = recorder.now();
        clock.advance(Duration::from_millis(12));
        recorder.record_phase("poll retry wait", "retry-wait", false, started_at, started);
        assert_eq!(
            recorder
                .phases
                .iter()
                .map(|phase| phase.duration_ms)
                .collect::<Vec<_>>(),
            [30, 12]
        );
        assert_eq!(
            recorder.phases[1].finished_at,
            "1994-11-06T08:49:37.042+00:00"
        );
        assert_eq!(clock.instant(), recorder.now().1);

        let timing = recorder.finish();

        assert_eq!(timing.elapsed_ms, 42);
        assert_eq!(timing.model_processing_ms, None);
        assert_eq!(timing.phases.len(), 2);
        assert!(timing
            .phases
            .iter()
            .all(|phase| !phase.included_in_model_processing));
    }

    #[test]
    fn a_call_without_phases_counts_its_whole_time_as_model_processing() {
        let clock = Arc::new(ManualClock::new(784_111_777_000));
        let recorder = TimingRecorder::start(clock.clone());
        clock.advance(Duration::from_millis(7));
        let timing = recorder.finish();
        assert_eq!(timing.started_at, "1994-11-06T08:49:37+00:00");
        assert_eq!(timing.finished_at, "1994-11-06T08:49:37.007+00:00");
        assert_eq!(timing.elapsed_ms, 7);
        assert_eq!(timing.model_processing_ms, Some(7));
    }

    #[test]
    fn a_sum_holds_what_any_call_reports_and_no_cost_across_currencies() {
        let money = |currency: &str, micros| {
            Some(Money {
                currency: currency.into(),
                micros,
            })
        };
        let first = Usage {
            output_tokens: Some(2),
            cost: money("USD", 5),
            ..Usage::input(10)
        };
        let second = Usage {
            cached_input_tokens: Some(3),
            cost: money("USD", 7),
            ..Usage::input(4)
        };
        let total = Usage::sum([&first, &second, &Usage::default()]);
        assert_eq!(total.input_tokens, Some(14));
        assert_eq!(total.output_tokens, Some(2));
        assert_eq!(total.cached_input_tokens, Some(3));
        assert_eq!(total.reasoning_output_tokens, None);
        assert_eq!(total.cost, money("USD", 12));
        let foreign = Usage {
            cost: money("EUR", 1),
            ..Usage::default()
        };
        assert_eq!(Usage::sum([&first, &foreign]).cost, None);
    }

    #[test]
    fn a_later_snapshot_restates_only_the_figures_it_reports() {
        let mut usage = Usage {
            output_tokens: Some(1),
            ..Usage::input(10)
        };
        usage.update(Usage {
            output_tokens: Some(5),
            ..Usage::default()
        });
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(5));
    }
}
