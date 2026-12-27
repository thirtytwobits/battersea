//! Copyright (c) Scott A Dixon
//!
//! The coordinator: it is told what happened, decides what is due and yields assignments.
use crate::{
    codes,
    pass::{Pass, Shape},
    policy::{Decision, Evidence, Measures, Observation, Standing, Trigger},
    record::{
        Assignment, AssignmentId, Counts, Digest, Ending, Entry, EntryKey, EntryState, PassName,
        ScopeId, Staged, Subject, SubjectId, Unit,
    },
    store::Store,
};
use battersea_failure::{ErrorKind, Failure};
use battersea_model::Clock;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{sync::Notify, time::Instant};

/// A refusal: one of [`crate::codes`] and the failure it classifies.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub code: &'static str,
    pub failure: Failure,
}
impl Error {
    fn refused(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            failure: Failure::local(message, ErrorKind::InvalidRequest),
        }
    }
    fn with(mut self, name: &'static str, value: impl ToString) -> Self {
        self.failure = self.failure.with_context(name, value.to_string());
        self
    }
    fn store(failure: Failure) -> Self {
        Self {
            code: codes::STORE,
            failure,
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.failure)
    }
}
impl std::error::Error for Error {}

/// How the run holding an assignment ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The application's durable commit of the run succeeded.
    Committed,
    /// The run failed, was cancelled or was never committed.
    Abandoned,
}

/// Assigns the work of its passes to runs. It never activates a flow: the application starts
/// a run for each assignment [`Coordinator::next`] yields and reports how the run ended with
/// [`Coordinator::assignment_ended`].
pub struct Coordinator<S: Store> {
    store: S,
    clock: Arc<dyn Clock>,
    passes: Vec<Pass>,
    held: Mutex<Held>,
    changed: Notify,
    /// Serialises the operations that read the store and then write it.
    gate: tokio::sync::Mutex<()>,
}
struct Held {
    paused: bool,
    recipes: BTreeMap<PassName, Digest>,
    /// When each armed scope's idle timer elapses, by pass.
    deadlines: BTreeMap<(PassName, ScopeId), Instant>,
}

impl<S: Store> Coordinator<S> {
    /// A coordinator of `passes` over `store`, on `clock`. It refuses passes that repeat a
    /// name, a map pass that batches nothing and a reduce pass whose input is absent or
    /// reduces it in turn.
    pub fn new(store: S, clock: Arc<dyn Clock>, passes: Vec<Pass>) -> Result<Self, Error> {
        let invalid = |message, pass: &Pass| {
            Error::refused(codes::INVALID_PASS, message).with("pass", &pass.name)
        };
        let mut names = BTreeSet::new();
        for pass in &passes {
            if !names.insert(&pass.name) {
                return Err(invalid("Pass name is repeated.", pass));
            }
            if pass.shape == (Shape::Map { batch: 0 }) {
                return Err(invalid("Map pass batches no subject.", pass));
            }
        }
        for pass in &passes {
            let mut seen = BTreeSet::from([&pass.name]);
            let mut current = pass;
            while let Shape::Reduce { input: Some(input) } = &current.shape {
                current = passes
                    .iter()
                    .find(|candidate| &candidate.name == input)
                    .ok_or_else(|| invalid("Reduce pass names an absent input.", pass))?;
                if !seen.insert(&current.name) {
                    return Err(invalid("Reduce pass reduces itself.", pass));
                }
            }
        }
        let recipes = passes
            .iter()
            .map(|pass| (pass.name.clone(), pass.recipe.clone()))
            .collect();
        Ok(Self {
            store,
            clock,
            passes,
            held: Mutex::new(Held {
                paused: false,
                recipes,
                deadlines: BTreeMap::new(),
            }),
            changed: Notify::new(),
            gate: tokio::sync::Mutex::new(()),
        })
    }
    /// The store the coordinator writes.
    pub fn store(&self) -> &S {
        &self.store
    }
    /// The passes, in the order they were given.
    pub fn passes(&self) -> &[Pass] {
        &self.passes
    }
    /// The recipe `pass` is under now.
    pub fn recipe(&self, pass: &PassName) -> Result<Digest, Error> {
        self.pass(pass)?;
        Ok(self.held().recipes[pass].clone())
    }
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn pass(&self, name: &PassName) -> Result<&Pass, Error> {
        self.passes
            .iter()
            .find(|pass| &pass.name == name)
            .ok_or_else(|| {
                Error::refused(codes::UNKNOWN_PASS, "Pass is not held.").with("pass", name)
            })
    }
    fn reduce_pass(&self, name: &PassName) -> Result<&Pass, Error> {
        let pass = self.pass(name)?;
        match pass.shape {
            Shape::Reduce { .. } => Ok(pass),
            Shape::Map { .. } => Err(Error::refused(
                codes::WRONG_UNIT,
                "Map pass has no scope entry.",
            )
            .with("pass", name)),
        }
    }
    fn now(&self) -> Option<u64> {
        self.clock.unix_ms()
    }

    /// Stops [`Coordinator::next`] yielding. Entries, open assignments and idle timers stay as
    /// they are.
    pub fn pause(&self) {
        self.held().paused = true;
    }
    /// Lets [`Coordinator::next`] yield again.
    pub fn resume(&self) {
        self.held().paused = false;
    }
    pub fn is_paused(&self) -> bool {
        self.held().paused
    }

    /// Tells the coordinator that `subject` is new or its content changed. Each map pass with
    /// a due policy evaluates it with [`Trigger::Changed`]; the result names each pass and its
    /// evidence.
    pub async fn subject_changed(
        &self,
        subject: &Subject,
    ) -> Result<Vec<(PassName, Evidence)>, Error> {
        let _gate = self.gate.lock().await;
        let observation = Observation::of(subject.digest.clone());
        let mut evaluations = vec![];
        for pass in &self.passes {
            let (Shape::Map { .. }, Some(_)) = (&pass.shape, &pass.due) else {
                continue;
            };
            let key =
                EntryKey::subject(pass.name.clone(), subject.scope.clone(), subject.id.clone());
            let evidence = self
                .evaluate(pass, key, Trigger::Changed, &observation)
                .await?;
            evaluations.push((pass.name.clone(), evidence));
        }
        Ok(evaluations)
    }

    /// Tells the coordinator that `subject` of `scope` has gone. Its entry is removed from
    /// every map pass, whatever its state, with any output staged for it; an assignment that
    /// leases the entry stays open without it. Each reduce pass over one of those passes
    /// evaluates the scope without the subject, and a scope left without members is removed
    /// from the reduce pass in turn. The result is the keys removed, whose outputs the caller
    /// may delete.
    pub async fn subject_removed(
        &self,
        scope: &ScopeId,
        subject: &SubjectId,
    ) -> Result<Vec<EntryKey>, Error> {
        let _gate = self.gate.lock().await;
        let mut removed = vec![];
        for pass in &self.passes {
            if matches!(pass.shape, Shape::Map { .. }) {
                let key = EntryKey::subject(pass.name.clone(), scope.clone(), subject.clone());
                if self.store.remove(&key).await.map_err(Error::store)? {
                    removed.push(key);
                    removed.extend(self.reduce(&pass.name, scope).await?);
                }
            }
        }
        Ok(removed)
    }

    /// Tells the coordinator that a run on `scope` ended, with what the caller measured for
    /// the reduce pass `pass`. The pass evaluates the scope with [`Trigger::AfterRun`], and
    /// the scope's idle timer is armed afresh where the pass's policy has an idle duration.
    pub async fn run_ended(
        &self,
        pass: &PassName,
        scope: &ScopeId,
        observation: &Observation,
    ) -> Result<Evidence, Error> {
        let _gate = self.gate.lock().await;
        let pass = self.reduce_pass(pass)?;
        let idle = pass.due.as_ref().and_then(|policy| policy.idle());
        self.arm(pass, scope, idle);
        let key = EntryKey::scope(pass.name.clone(), scope.clone());
        self.evaluate(pass, key, Trigger::AfterRun, observation)
            .await
    }

    /// Evaluates `scope` under the reduce pass `pass` with `trigger`, and makes its entry due
    /// where the policy decides so. A pass without a policy holds.
    pub async fn observe(
        &self,
        pass: &PassName,
        scope: &ScopeId,
        trigger: Trigger,
        observation: &Observation,
    ) -> Result<Evidence, Error> {
        let _gate = self.gate.lock().await;
        let pass = self.reduce_pass(pass)?;
        let key = EntryKey::scope(pass.name.clone(), scope.clone());
        self.evaluate(pass, key, trigger, observation).await
    }

    /// Completes when a scope's idle timer elapses, naming the pass and the scope; pending
    /// while none is armed. The caller then measures the scope and evaluates it with
    /// [`Coordinator::observe`] and [`Trigger::Idle`].
    pub async fn idle_elapsed(&self) -> (PassName, ScopeId) {
        loop {
            let notified = self.changed.notified();
            let next = self
                .held()
                .deadlines
                .iter()
                .min_by_key(|(_, deadline)| **deadline)
                .map(|(timer, deadline)| (timer.clone(), *deadline));
            let Some((timer, deadline)) = next else {
                notified.await;
                continue;
            };
            tokio::select! {
                () = self.clock.sleep_until(deadline) => {
                    let mut held = self.held();
                    if held.deadlines.get(&timer) == Some(&deadline) {
                        held.deadlines.remove(&timer);
                        return timer;
                    }
                }
                () = notified => {}
            }
        }
    }

    /// Makes the entry under `key` due, whatever its pass's policy. `digest` replaces the
    /// content digest the entry holds.
    pub async fn make_due(&self, key: EntryKey, digest: Option<Digest>) -> Result<(), Error> {
        let _gate = self.gate.lock().await;
        let pass = self.pass(&key.pass)?;
        if matches!(pass.shape, Shape::Map { .. }) != matches!(key.unit, Unit::Subject(_)) {
            return Err(
                Error::refused(codes::WRONG_UNIT, "Unit does not suit the pass.")
                    .with("pass", &pass.name),
            );
        }
        let existing = self.store.entry(&key).await.map_err(Error::store)?;
        self.apply(existing, key, digest, &Evidence::direct()).await
    }

    /// Tells the coordinator that `pass` is under `recipe`. Each entry done under another
    /// recipe becomes stale and keeps its output.
    pub async fn recipe_changed(&self, pass: &PassName, recipe: Digest) -> Result<(), Error> {
        let _gate = self.gate.lock().await;
        self.pass(pass)?;
        self.held().recipes.insert(pass.clone(), recipe.clone());
        for mut entry in self.store.entries(pass).await.map_err(Error::store)? {
            let outdated = entry.state == EntryState::Done
                && entry
                    .done
                    .as_ref()
                    .is_some_and(|done| done.recipe != recipe);
            if outdated && entry.make_due(changed(), self.now()) {
                self.store.write(entry).await.map_err(Error::store)?;
            }
        }
        Ok(())
    }

    /// The next assignment: none while paused, when nothing is due or when no bound permits.
    /// Passes are taken by priority, the greater first, then in the order they were given;
    /// among passes of one priority, waiting entries precede stale ones; entries are taken in
    /// the store's order. Assignments past their expiry are released first.
    pub async fn next(&self) -> Result<Option<Assignment>, Error> {
        let _gate = self.gate.lock().await;
        if self.is_paused() {
            return Ok(None);
        }
        self.release_expired().await?;
        let open = self.store.assignments().await.map_err(Error::store)?;
        let priorities: BTreeSet<u32> = self.passes.iter().map(|pass| pass.priority).collect();
        for priority in priorities.into_iter().rev() {
            for wanted in [EntryState::Waiting, EntryState::Stale] {
                for pass in self.passes.iter().filter(|pass| pass.priority == priority) {
                    if let Some(assignment) = self.assign(pass, wanted, &open).await? {
                        return Ok(Some(assignment));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Claims the first entry of `pass` in `wanted` that its bounds and its input permit.
    async fn assign(
        &self,
        pass: &Pass,
        wanted: EntryState,
        open: &[Assignment],
    ) -> Result<Option<Assignment>, Error> {
        let running = |scope: Option<&ScopeId>| {
            open.iter()
                .filter(|held| {
                    held.pass == pass.name && scope.is_none_or(|scope| &held.scope == scope)
                })
                .count() as u64
        };
        if pass
            .bounds
            .runs
            .is_some_and(|bound| running(None) >= u64::from(bound))
        {
            return Ok(None);
        }
        let entries = self.store.entries(&pass.name).await.map_err(Error::store)?;
        let inputs = match &pass.shape {
            Shape::Reduce { input: Some(input) } => {
                Some(self.store.entries(input).await.map_err(Error::store)?)
            }
            _ => None,
        };
        for (position, entry) in entries.iter().enumerate() {
            let scope = &entry.key.scope;
            if entry.state != wanted
                || pass
                    .bounds
                    .runs_per_scope
                    .is_some_and(|bound| running(Some(scope)) >= u64::from(bound))
            {
                continue;
            }
            if inputs.as_ref().is_some_and(|inputs| {
                inputs
                    .iter()
                    .any(|input| &input.key.scope == scope && input.state != EntryState::Done)
            }) {
                continue;
            }
            let batch = match pass.shape {
                Shape::Map { batch } => batch,
                Shape::Reduce { .. } => 1,
            };
            let keys: Vec<EntryKey> = entries[position..]
                .iter()
                .filter(|candidate| candidate.state == wanted && &candidate.key.scope == scope)
                .take(batch)
                .map(|candidate| candidate.key.clone())
                .collect();
            let claims = self.store.claims().await.map_err(Error::store)?;
            let now = self.now();
            let assignment = Assignment {
                id: assignment_id(&entry.key, claims + 1),
                pass: pass.name.clone(),
                scope: scope.clone(),
                entries: keys,
                recipe: self.held().recipes[&pass.name].clone(),
                assigned_at: now,
                expires_at: now
                    .zip(pass.lease)
                    .map(|(now, lease)| now.saturating_add(lease.as_millis() as u64)),
            };
            if self.store.claim(&assignment).await.map_err(Error::store)? {
                return Ok(Some(assignment));
            }
        }
        Ok(None)
    }

    /// The open assignment `id`.
    pub async fn assignment(&self, id: &AssignmentId) -> Result<Assignment, Error> {
        self.store
            .assignment(id)
            .await
            .map_err(Error::store)?
            .ok_or_else(|| {
                Error::refused(codes::UNKNOWN_ASSIGNMENT, "Assignment is not open.")
                    .with("assignment", id)
            })
    }

    /// Stages `staged` against the open assignment `id`. The output is done once the
    /// assignment ends committed.
    pub async fn stage(&self, id: &AssignmentId, staged: Staged) -> Result<(), Error> {
        let _gate = self.gate.lock().await;
        let assignment = self.assignment(id).await?;
        if !assignment.entries.contains(&staged.key) {
            return Err(Error::refused(
                codes::NOT_ASSIGNED,
                "Assignment does not lease the entry.",
            )
            .with("assignment", id));
        }
        self.store.stage(id, staged).await.map_err(Error::store)
    }

    /// Tells the coordinator that the run holding `id` ended. Committed, its staged outputs
    /// are done in staging order and its other entries are released; abandoned, every entry
    /// is released and the staged outputs are discarded. A released entry is waiting, stale
    /// where it holds an output, or failed once its pass's attempts are spent. The result is
    /// the assignment's entries as they then stand.
    pub async fn assignment_ended(
        &self,
        id: &AssignmentId,
        outcome: Outcome,
    ) -> Result<Vec<Entry>, Error> {
        let _gate = self.gate.lock().await;
        let assignment = self.assignment(id).await?;
        let pass = self.pass(&assignment.pass)?;
        self.end(&assignment, pass, outcome == Outcome::Committed)
            .await
    }

    async fn end(
        &self,
        assignment: &Assignment,
        pass: &Pass,
        committed: bool,
    ) -> Result<Vec<Entry>, Error> {
        let ending = Ending {
            committed,
            at: self.now(),
            max_attempts: pass.max_attempts,
        };
        let mut entries = self
            .store
            .end(&assignment.id, ending)
            .await
            .map_err(Error::store)?;
        // An entry's recipe or content may have changed while it was leased.
        let recipe = self.held().recipes[&pass.name].clone();
        for entry in &mut entries {
            let Some(done) = entry
                .done
                .clone()
                .filter(|_| entry.state == EntryState::Done)
            else {
                continue;
            };
            let outdated = done.recipe != recipe
                || (done.digest != entry.digest
                    && pass.due.as_ref().is_some_and(|policy| {
                        let observation = Observation {
                            digest: entry.digest.clone(),
                            ..Observation::default()
                        };
                        let standing = Standing {
                            done: Some(&done),
                            recipe: &recipe,
                        };
                        policy
                            .evaluate(Trigger::Changed, &observation, &standing)
                            .is_due()
                    }));
            if outdated && entry.make_due(changed(), self.now()) {
                self.store
                    .write(entry.clone())
                    .await
                    .map_err(Error::store)?;
            }
        }
        // The scope has members, so only a reduce pass with a due policy may change. An
        // assignment whose every entry was removed leaves its scope as it was.
        let reducing = self.reductions(&pass.name);
        if committed && !entries.is_empty() && reducing.iter().any(|pass| pass.due.is_some()) {
            self.reduce(&pass.name, &assignment.scope).await?;
        }
        Ok(entries)
    }

    /// The reduce passes over `input`.
    fn reductions(&self, input: &PassName) -> Vec<&Pass> {
        let shape = Shape::Reduce {
            input: Some(input.clone()),
        };
        self.passes
            .iter()
            .filter(|pass| pass.shape == shape)
            .collect()
    }

    /// Evaluates `scope` under each reduce pass over `input` once every member is done, with
    /// the digest of their outputs as its content. A scope without members is removed from
    /// those passes, and from the passes over them in turn, whether or not each holds an entry
    /// for it; the result is the keys removed.
    async fn reduce(&self, input: &PassName, scope: &ScopeId) -> Result<Vec<EntryKey>, Error> {
        let mut removed = vec![];
        let mut inputs = vec![input.clone()];
        while let Some(input) = inputs.pop() {
            let passes = self.reductions(&input);
            if passes.is_empty() {
                continue;
            }
            let mut members = self.store.entries(&input).await.map_err(Error::store)?;
            members.retain(|member| &member.key.scope == scope);
            for pass in passes {
                let key = EntryKey::scope(pass.name.clone(), scope.clone());
                if members.is_empty() {
                    self.arm(pass, scope, None);
                    if self.store.remove(&key).await.map_err(Error::store)? {
                        removed.push(key);
                    }
                    inputs.push(pass.name.clone());
                } else if let Some(digest) = outputs(&members) {
                    self.evaluate(pass, key, Trigger::Changed, &Observation::of(digest))
                        .await?;
                }
            }
        }
        Ok(removed)
    }

    /// Arms the idle timer of `scope` in `pass` to elapse after `idle`, or disarms it.
    fn arm(&self, pass: &Pass, scope: &ScopeId, idle: Option<Duration>) {
        let timer = (pass.name.clone(), scope.clone());
        match idle {
            Some(idle) => {
                let deadline = self.clock.instant() + idle;
                self.held().deadlines.insert(timer, deadline);
            }
            None => {
                self.held().deadlines.remove(&timer);
            }
        }
        self.changed.notify_waiters();
    }

    /// Releases every assignment past its expiry and names them.
    pub async fn expire(&self) -> Result<Vec<AssignmentId>, Error> {
        let _gate = self.gate.lock().await;
        self.release_expired().await
    }
    async fn release_expired(&self) -> Result<Vec<AssignmentId>, Error> {
        let Some(now) = self.now() else {
            return Ok(vec![]);
        };
        let mut expired = vec![];
        for assignment in self.store.assignments().await.map_err(Error::store)? {
            if assignment.expires_at.is_some_and(|expiry| now >= expiry) {
                let pass = self.pass(&assignment.pass)?;
                self.end(&assignment, pass, false).await?;
                expired.push(assignment.id);
            }
        }
        Ok(expired)
    }

    /// Each pass's entries by state.
    pub async fn counts(&self) -> Result<BTreeMap<PassName, Counts>, Error> {
        let mut counts = BTreeMap::new();
        for pass in &self.passes {
            let held: &mut Counts = counts.entry(pass.name.clone()).or_default();
            for entry in self.store.entries(&pass.name).await.map_err(Error::store)? {
                held.count(entry.state);
            }
        }
        Ok(counts)
    }

    /// Evaluates the unit under `key` with its pass's policy and applies the evidence.
    async fn evaluate(
        &self,
        pass: &Pass,
        key: EntryKey,
        trigger: Trigger,
        observation: &Observation,
    ) -> Result<Evidence, Error> {
        let Some(policy) = &pass.due else {
            return Ok(Evidence {
                trigger,
                decision: Decision::Hold,
                measured: observation.measures.clone(),
                bounds: Measures::new(),
            });
        };
        let existing = self.store.entry(&key).await.map_err(Error::store)?;
        let recipe = self.held().recipes[&pass.name].clone();
        let standing = Standing {
            done: existing.as_ref().and_then(|entry| entry.done.as_ref()),
            recipe: &recipe,
        };
        let evidence = policy.evaluate(trigger, observation, &standing);
        self.apply(existing, key, observation.digest.clone(), &evidence)
            .await?;
        Ok(evidence)
    }

    /// Records `digest` on the entry under `key` and makes it due where `evidence` says so,
    /// creating the entry when it first becomes due.
    async fn apply(
        &self,
        existing: Option<Entry>,
        key: EntryKey,
        digest: Option<Digest>,
        evidence: &Evidence,
    ) -> Result<(), Error> {
        let entry = match existing {
            None if evidence.is_due() => Entry::due(key, digest, evidence.clone(), self.now()),
            None => return Ok(()),
            Some(mut entry) => {
                let mut changed = false;
                if digest.is_some() && entry.digest != digest {
                    entry.digest = digest;
                    changed = true;
                }
                if evidence.is_due() {
                    changed |= entry.make_due(evidence.clone(), self.now());
                }
                if !changed {
                    return Ok(());
                }
                entry
            }
        };
        self.store.write(entry).await.map_err(Error::store)
    }
}

/// The digest of the outputs of `members`, or none while a member is not done.
fn outputs(members: &[Entry]) -> Option<Digest> {
    let mut outputs = BTreeMap::new();
    for member in members {
        let done = member
            .done
            .as_ref()
            .filter(|_| member.state == EntryState::Done)?;
        outputs.insert(&member.key.unit, done.output.as_str());
    }
    Some(Digest::of(outputs.iter().flat_map(|(unit, output)| {
        let unit = match unit {
            Unit::Scope => "",
            Unit::Subject(subject) => subject.as_str(),
        };
        [unit, output]
    })))
}

/// The evidence of an entry made stale by a changed recipe or content digest.
fn changed() -> Evidence {
    Evidence {
        trigger: Trigger::Changed,
        decision: Decision::Due,
        measured: Measures::new(),
        bounds: Measures::new(),
    }
}

/// The identity of the assignment that claims the entry under `key` first: the key and the
/// claim's number in the store.
fn assignment_id(key: &EntryKey, claim: u64) -> AssignmentId {
    let EntryKey { pass, scope, unit } = key;
    AssignmentId(match unit {
        Unit::Scope => format!("{pass}/{scope}#{claim}"),
        Unit::Subject(subject) => format!("{pass}/{scope}/{subject}#{claim}"),
    })
}
