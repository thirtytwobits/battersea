//! Copyright (c) Scott A Dixon
//!
//! Compaction and refinement as passes of the work coordinator the port holds. A transcript
//! is a scope and its turns are subjects. Compaction reduces the turns after the summary;
//! refinement maps one committed turn.
use crate::{
    codes,
    nodes::{count, messages, provider_failed},
    Port, Revision, Summary, TranscriptId, Turn, TurnId,
};
use battersea_runtime::ExecutionError;
use battersea_work::{
    Any, Bounds, Digest, DuePolicy, EntryKey, Evidence, Idle, Observation, Pass, PassName, ScopeId,
    Threshold, Trigger,
};
use std::{sync::Arc, time::Duration};

/// The compaction pass: a reduce pass with one entry for each transcript.
pub const PASS: &str = "conversation.compaction";
/// The refinement pass: a map pass with one entry for each turn the application makes due.
pub const REFINEMENT_PASS: &str = "conversation.refinement";
/// The measure of the turns after the summary.
pub const TURNS: &str = "turns";
/// The measure of the tokens of the turns after the summary.
pub const TOKENS: &str = "tokens";
/// The node name [`after_run`] and [`idle`] measure under.
pub const NODE: &str = "conversation.compaction";

/// The thresholds that bound a transcript. Each is optional; a flow overrides either size.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    /// Compact after a run once more turns than this follow the summary.
    pub max_turns: Option<u64>,
    /// Compact after a run once the turns after the summary measure more tokens than this.
    pub max_tokens: Option<u64>,
    /// Compact once the transcript has had no run for this long and a turn follows the
    /// summary.
    pub idle: Option<Duration>,
}
impl Policy {
    /// The policy as the compaction pass's due policy: a threshold over [`TURNS`] and
    /// [`TOKENS`], and an idle policy where `idle` is set.
    pub fn due(&self) -> Any {
        let mut threshold = Threshold::default();
        for (measure, bound) in [(TURNS, self.max_turns), (TOKENS, self.max_tokens)] {
            if let Some(bound) = bound {
                threshold = threshold.over(measure, bound);
            }
        }
        let mut policies: Vec<Arc<dyn DuePolicy>> = vec![Arc::new(threshold)];
        if let Some(idle) = self.idle {
            policies.push(Arc::new(Idle::after(idle).over(TURNS, 0)));
        }
        Any(policies)
    }
}

/// The compaction pass under `policy` and `recipe`, bounded to one run for each transcript.
pub fn pass(policy: &Policy, recipe: Digest) -> Pass {
    Pass::reduce(PASS, recipe).due(policy.due()).bounds(Bounds {
        runs: None,
        runs_per_scope: Some(1),
    })
}

/// The refinement pass under `recipe`. It has no due policy: the application makes a turn's
/// entry due with [`refinement`].
pub fn refinement_pass(recipe: Digest) -> Pass {
    Pass::map(REFINEMENT_PASS, recipe)
}

/// The scope of `transcript`.
pub fn scope(transcript: &TranscriptId) -> ScopeId {
    ScopeId::from(transcript.as_str())
}

/// The compaction entry of `transcript`.
pub fn entry(transcript: &TranscriptId) -> EntryKey {
    EntryKey::scope(PASS, scope(transcript))
}

/// The refinement entry of `turn` in `transcript`.
pub fn refinement(transcript: &TranscriptId, turn: &TurnId) -> EntryKey {
    EntryKey::subject(REFINEMENT_PASS, scope(transcript), turn.as_str())
}

/// The digest a summary is staged under: its text and the turn it covers through.
pub fn summary_digest<X>(summary: &Summary<X>) -> Digest {
    Digest::of([summary.through.as_str(), summary.text.as_str()])
}

/// The digest a revision is staged under: its turn and its content.
pub fn revision_digest<X>(revision: &Revision<X>) -> Result<Digest, serde_json::Error> {
    let content = serde_json::to_string(&revision.content)?;
    Ok(Digest::of([revision.turn.as_str(), content.as_str()]))
}

/// What the compaction pass measures of `turns`, the turns after a summary: their number and
/// their tokens as the engine `node` calls counts them.
pub async fn measure<H: Port>(
    host: &H,
    state: &H::State,
    node: &str,
    turns: &[Turn<H::Extension>],
) -> Result<Observation, H::Error> {
    let engine = host.engine(state, node)?;
    let tokens = count(engine.as_ref(), messages(turns))
        .await
        .map_err(|error| provider_failed::<H::Error>(&error))?;
    Ok(Observation::default()
        .measure(TURNS, turns.len() as u64)
        .measure(TOKENS, tokens))
}

/// Tells the coordinator that a run on `transcript` ended: measures the transcript's memory,
/// evaluates the compaction pass with the after-run trigger and arms the transcript's idle
/// timer afresh.
pub async fn after_run<H: Port>(
    host: &H,
    state: &H::State,
    transcript: &TranscriptId,
) -> Result<Evidence, H::Error> {
    let memory = host.memory(state, transcript).await?;
    let observation = measure(host, state, NODE, &memory.turns).await?;
    host.work(state)
        .run_ended(&PassName::from(PASS), &scope(transcript), &observation)
        .await
        .map_err(refused::<H::Error>)
}

/// Evaluates `transcript` with the idle trigger, once the coordinator's `idle_elapsed` names
/// it.
pub async fn idle<H: Port>(
    host: &H,
    state: &H::State,
    transcript: &TranscriptId,
) -> Result<Evidence, H::Error> {
    let memory = host.memory(state, transcript).await?;
    let observation = measure(host, state, NODE, &memory.turns).await?;
    host.work(state)
        .observe(
            &PassName::from(PASS),
            &scope(transcript),
            Trigger::Idle,
            &observation,
        )
        .await
        .map_err(refused::<H::Error>)
}

/// A coordinator's refusal as the host's error: an assignment that is not open, or that does
/// not lease the entry, is `conversation.unknown_assignment`; any other is an internal error.
pub(crate) fn refused<E: ExecutionError>(error: battersea_work::Error) -> E {
    match error.code {
        battersea_work::codes::UNKNOWN_ASSIGNMENT | battersea_work::codes::NOT_ASSIGNED => {
            E::invalid_request(codes::UNKNOWN_ASSIGNMENT, error.failure)
        }
        _ => E::internal(error.failure),
    }
}
