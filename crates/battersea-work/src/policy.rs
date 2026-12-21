//! Copyright (c) Scott A Dixon
//!
//! Due policies: pure decisions on whether a unit of work is due.
use crate::record::{Digest, Done};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt::Debug, sync::Arc, time::Duration};

/// Named quantities: what a caller measured, or the bounds a policy applied.
pub type Measures = BTreeMap<String, u64>;

/// What prompted an evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// The unit's content or its pass's recipe changed.
    Changed,
    /// A run on the scope ended.
    AfterRun,
    /// The scope's idle timer elapsed.
    Idle,
    /// The application made the entry due; no policy was evaluated.
    Direct,
}

/// What an evaluation decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Due,
    Hold,
}

/// What the caller observed of a unit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observation {
    /// The digest of the unit's content, where the caller has one.
    pub digest: Option<Digest>,
    pub measures: Measures,
    /// Bounds that replace a threshold policy's own for this evaluation.
    pub bounds: Measures,
}
impl Observation {
    /// An observation of content with `digest`.
    pub fn of(digest: Digest) -> Self {
        Self {
            digest: Some(digest),
            ..Self::default()
        }
    }
    /// This observation with `name` measured as `value`.
    pub fn measure(mut self, name: &str, value: u64) -> Self {
        self.measures.insert(name.into(), value);
        self
    }
    /// This observation with the bound on `name` replaced by `value`.
    pub fn bound(mut self, name: &str, value: u64) -> Self {
        self.bounds.insert(name.into(), value);
        self
    }
}

/// One evaluation: the evidence of why an entry became due or was held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Evidence {
    pub trigger: Trigger,
    pub decision: Decision,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub measured: Measures,
    /// The bounds the policy applied.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bounds: Measures,
}
impl Evidence {
    /// The evidence of an entry the application made due.
    pub fn direct() -> Self {
        Self {
            trigger: Trigger::Direct,
            decision: Decision::Due,
            measured: Measures::new(),
            bounds: Measures::new(),
        }
    }
    fn decided(trigger: Trigger, due: bool, observation: &Observation, bounds: Measures) -> Self {
        Self {
            trigger,
            decision: if due { Decision::Due } else { Decision::Hold },
            measured: observation.measures.clone(),
            bounds,
        }
    }
    /// Whether the evaluation decided the unit is due.
    pub fn is_due(&self) -> bool {
        self.decision == Decision::Due
    }
}

/// What a unit was last done under and its pass's recipe now.
#[derive(Debug, Clone, Copy)]
pub struct Standing<'a> {
    pub done: Option<&'a Done>,
    pub recipe: &'a Digest,
}

/// Decides whether a unit is due. An implementation is pure: the same trigger, observation
/// and standing give the same evidence.
pub trait DuePolicy: Debug + Send + Sync {
    fn evaluate(
        &self,
        trigger: Trigger,
        observation: &Observation,
        standing: &Standing<'_>,
    ) -> Evidence;
    /// How long a scope goes without a run before the coordinator evaluates it with
    /// [`Trigger::Idle`].
    fn idle(&self) -> Option<Duration> {
        None
    }
}

/// Due when the unit has never been done, or its content digest or its pass's recipe differs
/// from what it was done under.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OnChange;
impl DuePolicy for OnChange {
    fn evaluate(
        &self,
        trigger: Trigger,
        observation: &Observation,
        standing: &Standing<'_>,
    ) -> Evidence {
        let due = standing.done.is_none_or(|done| {
            done.digest != observation.digest || &done.recipe != standing.recipe
        });
        Evidence::decided(trigger, due, observation, Measures::new())
    }
}

/// Due when a measure exceeds its bound. It holds on the idle trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Threshold {
    pub bounds: Measures,
}
impl Threshold {
    /// This policy with `name` bounded by `bound`.
    pub fn over(mut self, name: &str, bound: u64) -> Self {
        self.bounds.insert(name.into(), bound);
        self
    }
}
impl DuePolicy for Threshold {
    fn evaluate(
        &self,
        trigger: Trigger,
        observation: &Observation,
        _standing: &Standing<'_>,
    ) -> Evidence {
        let mut bounds = self.bounds.clone();
        bounds.extend(observation.bounds.clone());
        let due = trigger != Trigger::Idle && exceeds(&observation.measures, &bounds);
        Evidence::decided(trigger, due, observation, bounds)
    }
}

/// Due on the idle trigger, once the scope has had no run for `after`. With bounds, it is due
/// only when a measure exceeds one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Idle {
    pub after: Duration,
    pub bounds: Measures,
}
impl Idle {
    /// Due once a scope has had no run for `after`.
    pub fn after(after: Duration) -> Self {
        Self {
            after,
            bounds: Measures::new(),
        }
    }
    /// This policy, due only when `name` exceeds `bound`.
    pub fn over(mut self, name: &str, bound: u64) -> Self {
        self.bounds.insert(name.into(), bound);
        self
    }
}
impl DuePolicy for Idle {
    fn evaluate(
        &self,
        trigger: Trigger,
        observation: &Observation,
        _standing: &Standing<'_>,
    ) -> Evidence {
        let due = trigger == Trigger::Idle
            && (self.bounds.is_empty() || exceeds(&observation.measures, &self.bounds));
        Evidence::decided(trigger, due, observation, self.bounds.clone())
    }
    fn idle(&self) -> Option<Duration> {
        Some(self.after)
    }
}

/// Due when any of its policies is due, with that policy's evidence. Its idle duration is
/// the shortest among them.
#[derive(Debug, Clone, Default)]
pub struct Any(pub Vec<Arc<dyn DuePolicy>>);
impl DuePolicy for Any {
    fn evaluate(
        &self,
        trigger: Trigger,
        observation: &Observation,
        standing: &Standing<'_>,
    ) -> Evidence {
        let mut bounds = Measures::new();
        for policy in &self.0 {
            let evidence = policy.evaluate(trigger, observation, standing);
            if evidence.is_due() {
                return evidence;
            }
            bounds.extend(evidence.bounds);
        }
        Evidence::decided(trigger, false, observation, bounds)
    }
    fn idle(&self) -> Option<Duration> {
        self.0.iter().filter_map(|policy| policy.idle()).min()
    }
}

fn exceeds(measures: &Measures, bounds: &Measures) -> bool {
    bounds
        .iter()
        .any(|(name, bound)| measures.get(name).is_some_and(|measure| measure > bound))
}
