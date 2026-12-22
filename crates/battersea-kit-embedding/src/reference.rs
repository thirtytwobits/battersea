//! Copyright (c) Scott A Dixon
//!
//! The port on the kit's reference host: texts and vectors in memory, a deterministic
//! embedder, a spend ledger and a work coordinator over an in-memory store. A run's staged
//! vectors commit when its activation completes, without durability.
use crate::{
    codes, distance, pass, Item, Neighbour, Port, Reservation, RunState, SpendEstimate, Stored,
};
use async_trait::async_trait;
use battersea_kit::{ManualClock, ReferenceError, ReferenceHost, ReferenceState};
use battersea_model::{Clock, EmbeddingAdapter, EmbeddingModel, ErrorKind, Failure};
use battersea_runtime::{ExecutionError, HandlerRegistry};
use battersea_work::{Coordinator, Digest, MemoryStore, ScopeId, SubjectId};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
};

/// The reference host's extension: any JSON.
pub type Extension = Value;

/// The subjects each assignment of the reference host's pass leases at most.
pub const BATCH: usize = 8;

/// What the reference host holds across runs.
pub struct Store {
    /// The text of each subject, by scope.
    pub items: BTreeMap<ScopeId, BTreeMap<SubjectId, Item<Extension>>>,
    /// The committed vector of each subject, by scope.
    pub vectors: BTreeMap<ScopeId, BTreeMap<SubjectId, Stored<Extension>>>,
    /// The coordinator of the kit's pass.
    pub work: Arc<Coordinator<MemoryStore>>,
    /// Settled reservations with the tokens each call read.
    pub ledger: Vec<(Reservation, u64)>,
    /// Tokens the host still lets runs reserve; `None` is unbounded.
    pub budget: Option<u64>,
    /// The embedder every call on this store reaches.
    pub embedder: Arc<LetterEmbedder>,
    next: u64,
}

/// The kit's state on the reference host: a store shared by every run on it and the run's
/// own [`RunState`].
pub struct State {
    store: Arc<Mutex<Store>>,
    pub run: RunState<Extension>,
}
impl State {
    /// A run on `scope` with a store of its own, whose coordinator reads `clock` and whose
    /// embedder is `LetterEmbedder::new(4)`.
    pub fn new(scope: impl Into<ScopeId>, clock: Arc<dyn Clock>) -> Self {
        let passes = vec![pass::pass(Digest::of([pass::PASS]), BATCH)];
        let work = Coordinator::new(MemoryStore::default(), clock, passes).expect("the kit's pass");
        Self {
            store: Arc::new(Mutex::new(Store {
                items: BTreeMap::new(),
                vectors: BTreeMap::new(),
                work: Arc::new(work),
                ledger: vec![],
                budget: None,
                embedder: Arc::new(LetterEmbedder::new(4)),
                next: 0,
            })),
            run: RunState::new(scope.into()),
        }
    }
    /// Another run on `scope`, sharing this state's store.
    pub fn another_run(&self, scope: impl Into<ScopeId>) -> Self {
        Self {
            store: self.store.clone(),
            run: RunState::new(scope.into()),
        }
    }
    /// The store, locked.
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Commits the run's staged vectors to its scope, each replacing its subject's earlier
/// vector: the reference host's completion hook.
pub fn commit(state: &mut ReferenceState<State>) -> Result<(), String> {
    let staged = std::mem::take(&mut state.kit.run.staged);
    if staged.is_empty() {
        return Ok(());
    }
    let scope = state.kit.run.scope.clone();
    let mut store = state.kit.store();
    let held = store.vectors.entry(scope).or_default();
    for vector in staged {
        held.insert(vector.subject.clone(), vector);
    }
    Ok(())
}

/// A reference host whose port is this module's, committing staged vectors on completion.
pub fn host(
    handlers: HandlerRegistry<ReferenceHost<State>>,
    clock: Arc<ManualClock>,
) -> ReferenceHost<State> {
    ReferenceHost::new(handlers, clock).with_completion(commit)
}

fn refuse(reason: &'static str, failure: Failure) -> ReferenceError {
    ReferenceError::invalid_request(reason, failure)
}

/// The committed vectors among `held` that `model` made, each with its distance from
/// `vector`: at most `limit`, the nearest first and subjects in order at one distance.
pub fn nearest<'a, X: Clone + 'a>(
    held: impl IntoIterator<Item = &'a Stored<X>>,
    model: &EmbeddingModel,
    vector: &[f32],
    limit: usize,
) -> Vec<Neighbour<X>> {
    let mut neighbours: Vec<Neighbour<X>> = held
        .into_iter()
        .filter(|stored| &stored.model == model)
        .map(|stored| Neighbour {
            subject: stored.subject.clone(),
            distance: distance(vector, &stored.vector),
            extension: stored.extension.clone(),
        })
        .collect();
    neighbours.sort_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then_with(|| a.subject.cmp(&b.subject))
    });
    neighbours.truncate(limit);
    neighbours
}

#[async_trait]
impl Port for ReferenceHost<State> {
    type Extension = Extension;
    type Work = MemoryStore;
    fn run_state(state: &mut Self::State) -> &mut RunState<Extension> {
        &mut state.kit.run
    }
    async fn items(
        &self,
        state: &Self::State,
        scope: &ScopeId,
        subjects: &[SubjectId],
    ) -> Result<Vec<Item<Extension>>, ReferenceError> {
        let store = state.kit.store();
        let held = store.items.get(scope);
        subjects
            .iter()
            .map(|subject| {
                held.and_then(|held| held.get(subject))
                    .cloned()
                    .ok_or_else(|| {
                        refuse(
                            codes::UNKNOWN_SUBJECT,
                            Failure::from("Subject has no text.")
                                .with_context("scope", scope.to_string())
                                .with_context("subject", subject.to_string()),
                        )
                    })
            })
            .collect()
    }
    fn embedder(
        &self,
        state: &Self::State,
        _node: &str,
    ) -> Result<Arc<dyn EmbeddingAdapter>, ReferenceError> {
        Ok(state.kit.store().embedder.clone())
    }
    async fn reserve(
        &self,
        state: &mut Self::State,
        node: &str,
        estimate: SpendEstimate,
    ) -> Result<Reservation, ReferenceError> {
        let id = {
            let mut store = state.kit.store();
            if let Some(budget) = store.budget {
                if estimate.tokens > budget {
                    return Err(refuse(
                        codes::SPEND_REFUSED,
                        Failure::from("Tokens exceed the budget the host allows.")
                            .with_context("tokens", estimate.tokens)
                            .with_context("budget", budget),
                    ));
                }
                store.budget = Some(budget - estimate.tokens);
            }
            store.next += 1;
            format!("reservation-{}", store.next)
        };
        let reservation = Reservation {
            id,
            node: node.into(),
            estimate,
        };
        state.kit.run.reservations.push(reservation.clone());
        Ok(reservation)
    }
    async fn settle(
        &self,
        state: &mut Self::State,
        reservation: Reservation,
        tokens: u64,
    ) -> Result<(), ReferenceError> {
        let open = &mut state.kit.run.reservations;
        let Some(position) = open.iter().position(|held| held.id == reservation.id) else {
            return Err(ReferenceError::internal(
                Failure::from("Reservation is not open.")
                    .with_context("reservation", reservation.id.to_string()),
            ));
        };
        open.remove(position);
        state.kit.store().ledger.push((reservation, tokens));
        Ok(())
    }
    async fn stage(
        &self,
        state: &mut Self::State,
        vector: Stored<Extension>,
    ) -> Result<(), ReferenceError> {
        state.kit.run.staged.push(vector);
        Ok(())
    }
    async fn nearest(
        &self,
        state: &Self::State,
        scope: &ScopeId,
        model: &EmbeddingModel,
        vector: &[f32],
        limit: usize,
    ) -> Result<Vec<Neighbour<Extension>>, ReferenceError> {
        let store = state.kit.store();
        Ok(store.vectors.get(scope).map_or_else(Vec::new, |held| {
            nearest(held.values(), model, vector, limit)
        }))
    }
    fn work(&self, state: &Self::State) -> Arc<Coordinator<MemoryStore>> {
        state.kit.store().work.clone()
    }
}

/// An [`EmbeddingAdapter`] whose vectors a reader can work out: component `i` of a text's
/// vector counts the text's bytes that leave remainder `i` when divided by the dimension.
/// With four components, `a` is `[0, 1, 0, 0]` and `ab` is `[0, 1, 1, 0]`.
pub struct LetterEmbedder {
    model: EmbeddingModel,
    limit: Option<usize>,
    calls: Mutex<Vec<usize>>,
    failing: AtomicBool,
    failing_counts: AtomicBool,
}
impl LetterEmbedder {
    /// An embedder of `dimension` components with no batch limit, whose model is
    /// `reference`, `letters-DIMENSION`.
    pub fn new(dimension: usize) -> Self {
        Self {
            model: EmbeddingModel {
                provider: "reference".into(),
                id: format!("letters-{dimension}"),
                dimension,
            },
            limit: None,
            calls: Mutex::default(),
            failing: AtomicBool::new(false),
            failing_counts: AtomicBool::new(false),
        }
    }
    /// This embedder, taking at most `limit` texts in one call and refusing more.
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
    /// Whether every call to `embed` from now fails.
    pub fn fail(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }
    /// Whether every token count from now fails.
    pub fn fail_counts(&self, failing: bool) {
        self.failing_counts.store(failing, Ordering::SeqCst);
    }
    /// The number of texts each call so far was given, in order.
    pub fn calls(&self) -> Vec<usize> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    /// The vector of `text`.
    pub fn vector(&self, text: &str) -> Vec<f32> {
        let mut vector = vec![0.0; self.model.dimension];
        for byte in text.bytes() {
            vector[usize::from(byte) % self.model.dimension] += 1.0;
        }
        vector
    }
}

#[async_trait]
impl EmbeddingAdapter for LetterEmbedder {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }
    fn batch_limit(&self) -> Option<usize> {
        self.limit
    }
    /// One token for each byte of each text.
    async fn count_tokens(&self, texts: &[String]) -> Result<u64, Failure> {
        if self.failing_counts.load(Ordering::SeqCst) {
            return Err(Failure::new(
                "reference",
                "The embedder is set to fail its token counts.",
                ErrorKind::Mock,
            ));
        }
        Ok(texts.iter().map(|text| text.len() as u64).sum())
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, Failure> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(texts.len());
        if self.failing.load(Ordering::SeqCst) {
            return Err(Failure::new(
                "reference",
                "The embedder is set to fail.",
                ErrorKind::Mock,
            ));
        }
        if self.limit.is_some_and(|limit| texts.len() > limit) {
            return Err(Failure::new(
                "reference",
                "Batch holds more texts than the embedder takes.",
                ErrorKind::InvalidRequest,
            )
            .with_context("texts", texts.len()));
        }
        Ok(texts.iter().map(|text| self.vector(text)).collect())
    }
}

#[cfg(feature = "conformance")]
#[async_trait]
impl crate::conformance::Probe for ReferenceHost<State> {
    fn extension(&self) -> Extension {
        Value::Null
    }
    async fn seed_items(
        &self,
        state: &mut Self::State,
        scope: ScopeId,
        items: Vec<(SubjectId, Item<Extension>)>,
    ) -> Result<(), ReferenceError> {
        state
            .kit
            .store()
            .items
            .entry(scope)
            .or_default()
            .extend(items);
        Ok(())
    }
    async fn seed_vectors(
        &self,
        state: &mut Self::State,
        scope: ScopeId,
        vectors: Vec<Stored<Extension>>,
    ) -> Result<(), ReferenceError> {
        state.kit.store().vectors.entry(scope).or_default().extend(
            vectors
                .into_iter()
                .map(|vector| (vector.subject.clone(), vector)),
        );
        Ok(())
    }
    async fn snapshot(
        &self,
        state: &Self::State,
    ) -> Result<crate::conformance::Snapshot<Extension>, ReferenceError> {
        let store = state.kit.store();
        Ok(crate::conformance::Snapshot {
            vectors: store
                .vectors
                .iter()
                .map(|(scope, held)| (scope.clone(), held.values().cloned().collect()))
                .collect(),
            staged: state.kit.run.staged.clone(),
            reservations: state.kit.run.reservations.clone(),
            settled: store.ledger.clone(),
        })
    }
}
