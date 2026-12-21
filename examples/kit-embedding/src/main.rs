//! A separately compiled application host for the embedding kit, keeping each scope's vectors
//! in a file. Its standalone run embeds through the providers' mock adapter; its tests run
//! the kit's conformance suite against those files.
use async_trait::async_trait;
use battersea_flow::{registry::Registry, *};
#[cfg(test)]
use battersea_kit::conformance::Fixture;
use battersea_kit::ManualClock;
#[cfg(test)]
use battersea_kit_embedding::conformance::{LetterEmbedder, SCOPE};
use battersea_kit_embedding::{
    codes,
    conformance::{register_for_suite, Probe, Snapshot, MAP, SEARCH},
    pass, reference, register_handlers, Item, Neighbour, Port, Reservation, RunState,
    SpendEstimate, Stored, MANIFEST, NAME,
};
use battersea_model::{EmbeddingAdapter, EmbeddingModel};
use battersea_providers::embedding::MockEmbeddingAdapter;
use battersea_runtime::*;
use battersea_work::{Coordinator, Digest, MemoryStore, Outcome, ScopeId, SubjectId};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use tokio_util::sync::CancellationToken;

/// The application's own refusal codes, beside the runtime's `error_codes`.
mod app_codes {
    pub const INVALID_PARAMETER_WRITE: &str = "invalid_parameter_write";
    pub const INVALID_FLOW: &str = "invalid_flow";
    pub const ALREADY_ACCEPTED: &str = "already_accepted";
    pub const STORAGE: &str = "storage";
}
#[derive(Debug)]
struct Error {
    code: &'static str,
    reason: Option<&'static str>,
    failure: battersea_runtime::Failure,
}
impl Error {
    fn new(
        code: &'static str,
        reason: Option<&'static str>,
        failure: impl Into<battersea_runtime::Failure>,
    ) -> Self {
        Self {
            code,
            reason,
            failure: failure.into(),
        }
    }
    fn storage(error: impl std::fmt::Display) -> Self {
        Self::invalid_request(
            app_codes::STORAGE,
            battersea_runtime::Failure::from("Vector storage failed.")
                .caused_by_text(error.to_string()),
        )
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.failure)
    }
}
impl std::error::Error for Error {}
impl ExecutionError for Error {
    /// A refusal with one of the kit's codes has settled effects, so `emit` and `skip` apply.
    fn recoverable_node_failure(&self) -> Option<RecoverableNodeFailure> {
        let reason = self.reason?;
        (self.code == "invalid_request" && reason.starts_with("embedding.")).then(|| {
            RecoverableNodeFailure {
                code: reason.into(),
                failure: self.failure.clone(),
            }
        })
    }
    fn invalid_request(
        reason: &'static str,
        failure: impl Into<battersea_runtime::Failure>,
    ) -> Self {
        Self::new("invalid_request", Some(reason), failure)
    }
    fn internal(failure: impl Into<battersea_runtime::Failure>) -> Self {
        Self::new("internal", None, failure)
    }
    fn cancelled(reason: &'static str, failure: impl Into<battersea_runtime::Failure>) -> Self {
        Self::new("cancelled", Some(reason), failure)
    }
    fn interrupted(reason: &'static str, failure: impl Into<battersea_runtime::Failure>) -> Self {
        Self::new("interrupted", Some(reason), failure)
    }
    fn code(&self) -> &str {
        self.code
    }
    fn reason_code(&self) -> Option<&str> {
        self.reason
    }
    fn failure(&self) -> &battersea_runtime::Failure {
        &self.failure
    }
}

/// The application's run state: the scheduler's and the kit's.
struct Run {
    scheduler: SchedulerState,
    kit: RunState<Value>,
}
impl Deref for Run {
    type Target = SchedulerState;
    fn deref(&self) -> &Self::Target {
        &self.scheduler
    }
}
impl DerefMut for Run {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.scheduler
    }
}

/// A host whose vectors are files under `dir`, one per scope, named by the scope. The
/// texts, the coordinator's entries and the spend ledger stay in memory.
struct FileHost {
    dir: PathBuf,
    handlers: HandlerRegistry<Self>,
    phases: Mutex<HashMap<String, RunPhase>>,
    events: Mutex<Vec<ExecutionEvent>>,
    embedder: Arc<dyn EmbeddingAdapter>,
    work: Arc<Coordinator<MemoryStore>>,
    texts: Mutex<BTreeMap<(ScopeId, SubjectId), Item<Value>>>,
    ledger: Mutex<Vec<(Reservation, u64)>>,
    /// Compares the query with vectors of every model: the deliberately wrong port of the
    /// tests.
    compares_every_model: bool,
    reservations: AtomicU64,
    runs: AtomicU64,
}
static HOSTS: AtomicU64 = AtomicU64::new(0);
impl FileHost {
    /// A host over a fresh directory under the system's temporary directory, embedding
    /// through `embedder`.
    fn new(clock: Arc<ManualClock>, embedder: Arc<dyn EmbeddingAdapter>) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "kit-embedding-{}-{}",
            std::process::id(),
            HOSTS.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        let mut handlers = RegistryBuilder::default();
        register_handlers(&mut handlers).expect("the kit's handlers");
        let passes = vec![pass::pass(Digest::of([pass::PASS]), 8)];
        let work = Coordinator::new(MemoryStore::default(), clock, passes).expect("the kit's pass");
        Self {
            dir,
            handlers: handlers.build(),
            phases: Mutex::default(),
            events: Mutex::default(),
            embedder,
            work: Arc::new(work),
            texts: Mutex::default(),
            ledger: Mutex::default(),
            compares_every_model: false,
            reservations: AtomicU64::new(0),
            runs: AtomicU64::new(0),
        }
    }
    fn path(&self, scope: &ScopeId) -> PathBuf {
        self.dir.join(format!("{scope}.json"))
    }
    /// The vectors the scope's file holds, by subject; none where it has no file.
    fn read(&self, scope: &ScopeId) -> Result<BTreeMap<SubjectId, Stored<Value>>, Error> {
        let path = self.path(scope);
        if !path.is_file() {
            return Ok(BTreeMap::new());
        }
        let text = std::fs::read_to_string(path).map_err(Error::storage)?;
        let held: Vec<Stored<Value>> = serde_json::from_str(&text).map_err(Error::storage)?;
        Ok(held
            .into_iter()
            .map(|vector| (vector.subject.clone(), vector))
            .collect())
    }
    fn write(
        &self,
        scope: &ScopeId,
        held: &BTreeMap<SubjectId, Stored<Value>>,
    ) -> Result<(), Error> {
        let vectors: Vec<&Stored<Value>> = held.values().collect();
        std::fs::write(
            self.path(scope),
            serde_json::to_vec_pretty(&vectors).map_err(Error::storage)?,
        )
        .map_err(Error::storage)
    }
    /// Every scope with a file, and its vectors in subject order.
    fn scopes(&self) -> Result<BTreeMap<ScopeId, Vec<Stored<Value>>>, Error> {
        let mut held = BTreeMap::new();
        for entry in std::fs::read_dir(&self.dir).map_err(Error::storage)? {
            let path = entry.map_err(Error::storage)?.path();
            if let Some(name) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".json"))
            {
                let scope = ScopeId::from(name);
                let vectors = self.read(&scope)?.into_values().collect();
                held.insert(scope, vectors);
            }
        }
        Ok(held)
    }
    fn registry() -> Registry {
        let mut registry = Registry::default();
        register_for_suite(&mut registry).unwrap();
        registry
    }
    /// Holds `text` as the subject's and tells the coordinator the subject changed.
    async fn hold(&self, scope: &ScopeId, subject: &str, text: &str) -> Result<(), Error> {
        let subject = SubjectId::from(subject);
        let item = Item {
            subject: Some(subject.clone()),
            text: text.into(),
            extension: json!({"host": "files"}),
        };
        self.texts
            .lock()
            .unwrap()
            .insert((scope.clone(), subject.clone()), item);
        self.work
            .subject_changed(&pass::subject(scope, &subject, text))
            .await
            .map_err(|error| Error::internal(error.failure))?;
        Ok(())
    }
}
impl Drop for FileHost {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[async_trait]
impl ExecutionHost for FileHost {
    type State = Run;
    type Error = Error;
    fn controller_activation_effects(
        &self,
        _run: &mut Run,
        _node: &str,
        _values: &HashMap<String, Value>,
    ) {
    }
    fn handlers(&self) -> &HandlerRegistry<Self> {
        &self.handlers
    }
    async fn execution_event(&self, _run: &Run, event: ExecutionEvent) {
        self.events.lock().unwrap().push(event);
    }
    async fn resolve_parameter_write(
        &self,
        _run: &Run,
        _node: &FlowNode,
        parameter: &FlowParameterDefinition,
        value: &Value,
    ) -> Result<Value, Error> {
        Self::registry()
            .convert_automation_value(parameter, value)
            .map_err(|e| {
                Error::invalid_request(
                    app_codes::INVALID_PARAMETER_WRITE,
                    battersea_runtime::Failure::from("Parameter value cannot be converted.")
                        .caused_by_text(e.to_string()),
                )
            })
    }
    async fn commit_parameter_write(
        &self,
        _run: &mut Run,
        _node: &FlowNode,
        _parameter: &FlowParameterDefinition,
        _value: &Value,
    ) -> Result<(), Error> {
        Ok(())
    }
    fn prepare_logic_outputs(
        &self,
        _node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _actions: &[FlowActionPortDefinition],
        _signals: &[FlowSignalPortDefinition],
        _fired: &HashSet<String>,
        _enabled: bool,
    ) -> Result<Vec<String>, Error> {
        Err(Error::invalid_request(
            error_codes::UNSUPPORTED_HANDLER_OPERATION,
            "This host has no logic nodes.",
        ))
    }
    fn logic_gate_label(&self, _node: &FlowNode, definition: &FlowNodeDefinition) -> String {
        definition.class_name.clone()
    }
}

#[async_trait]
impl ActivationHost for FileHost {
    fn validate_activation(&self, run: &Run) -> Result<(), Error> {
        let mut registry = Self::registry();
        for id in self.handlers.ids() {
            registry.register_handler(id).unwrap();
        }
        let validation =
            battersea_flow::validation::validate_document(&run.flow, &run.definitions, &registry);
        if validation.valid {
            Ok(())
        } else {
            Err(Error::invalid_request(
                app_codes::INVALID_FLOW,
                battersea_runtime::Failure::from("Flow is invalid.")
                    .caused_by_text(format!("{:?}", validation.issues)),
            ))
        }
    }
    async fn accept_activation(&self, run: &Run, _node: &str) -> Result<(), Error> {
        let mut phases = self.phases.lock().unwrap();
        if phases.contains_key(&run.run_id) {
            return Err(Error::invalid_request(
                app_codes::ALREADY_ACCEPTED,
                "already accepted",
            ));
        }
        phases.insert(run.run_id.clone(), RunPhase::Accepted);
        Ok(())
    }
    async fn preflight_activation(&self, _run: &mut Run) -> Result<(), Error> {
        Ok(())
    }
    /// Commits the run's staged vectors to its scope's file, each replacing its subject's
    /// earlier vector.
    async fn complete_execution(&self, run: &mut Run) -> Result<(), Error> {
        let staged = std::mem::take(&mut run.kit.staged);
        if staged.is_empty() {
            return Ok(());
        }
        let mut held = self.read(&run.kit.scope)?;
        for vector in staged {
            held.insert(vector.subject.clone(), vector);
        }
        self.write(&run.kit.scope, &held)
    }
    async fn retain_execution_phase(&self, run: &Run, phase: RunPhase) -> Result<(), Error> {
        self.phases
            .lock()
            .unwrap()
            .insert(run.run_id.clone(), phase);
        Ok(())
    }
}

#[async_trait]
impl Port for FileHost {
    type Extension = Value;
    type Work = MemoryStore;
    fn run_state(run: &mut Run) -> &mut RunState<Value> {
        &mut run.kit
    }
    async fn items(
        &self,
        _run: &Run,
        scope: &ScopeId,
        subjects: &[SubjectId],
    ) -> Result<Vec<Item<Value>>, Error> {
        let texts = self.texts.lock().unwrap();
        subjects
            .iter()
            .map(|subject| {
                texts
                    .get(&(scope.clone(), subject.clone()))
                    .cloned()
                    .ok_or_else(|| {
                        Error::invalid_request(
                            codes::UNKNOWN_SUBJECT,
                            battersea_runtime::Failure::from("Subject has no text.")
                                .with_context("scope", scope.to_string())
                                .with_context("subject", subject.to_string()),
                        )
                    })
            })
            .collect()
    }
    fn embedder(&self, _run: &Run, _node: &str) -> Result<Arc<dyn EmbeddingAdapter>, Error> {
        Ok(self.embedder.clone())
    }
    async fn reserve(
        &self,
        run: &mut Run,
        node: &str,
        estimate: SpendEstimate,
    ) -> Result<Reservation, Error> {
        let reservation = Reservation {
            id: format!(
                "spend-{}",
                self.reservations.fetch_add(1, Ordering::SeqCst) + 1
            ),
            node: node.into(),
            estimate,
        };
        run.kit.reservations.push(reservation.clone());
        Ok(reservation)
    }
    async fn settle(
        &self,
        run: &mut Run,
        reservation: Reservation,
        tokens: u64,
    ) -> Result<(), Error> {
        run.kit
            .reservations
            .retain(|held| held.id != reservation.id);
        self.ledger.lock().unwrap().push((reservation, tokens));
        Ok(())
    }
    async fn stage(&self, run: &mut Run, vector: Stored<Value>) -> Result<(), Error> {
        run.kit.staged.push(vector);
        Ok(())
    }
    async fn nearest(
        &self,
        _run: &Run,
        scope: &ScopeId,
        model: &EmbeddingModel,
        vector: &[f32],
        limit: usize,
    ) -> Result<Vec<Neighbour<Value>>, Error> {
        let mut held = self.read(scope)?;
        if self.compares_every_model {
            for stored in held.values_mut() {
                stored.model = model.clone();
            }
        }
        Ok(reference::nearest(held.values(), model, vector, limit))
    }
    fn work(&self, _run: &Run) -> Arc<Coordinator<MemoryStore>> {
        self.work.clone()
    }
}

#[async_trait]
impl Probe for FileHost {
    fn extension(&self) -> Value {
        json!({"host": "files"})
    }
    async fn seed_items(
        &self,
        _run: &mut Run,
        scope: ScopeId,
        items: Vec<(SubjectId, Item<Value>)>,
    ) -> Result<(), Error> {
        let mut texts = self.texts.lock().unwrap();
        for (subject, item) in items {
            texts.insert((scope.clone(), subject), item);
        }
        Ok(())
    }
    async fn seed_vectors(
        &self,
        _run: &mut Run,
        scope: ScopeId,
        vectors: Vec<Stored<Value>>,
    ) -> Result<(), Error> {
        let mut held = self.read(&scope)?;
        for vector in vectors {
            held.insert(vector.subject.clone(), vector);
        }
        self.write(&scope, &held)
    }
    async fn snapshot(&self, run: &Run) -> Result<Snapshot<Value>, Error> {
        Ok(Snapshot {
            vectors: self.scopes()?,
            staged: run.kit.staged.clone(),
            reservations: run.kit.reservations.clone(),
            settled: self.ledger.lock().unwrap().clone(),
        })
    }
}

/// The suite's view of this host: it embeds through the suite's embedder.
#[cfg(test)]
struct FileFixture;
#[cfg(test)]
impl Fixture for FileFixture {
    type Host = FileHost;
    fn host(&self, clock: Arc<ManualClock>) -> FileHost {
        FileHost::new(clock, Arc::new(LetterEmbedder::new(4)))
    }
    fn state(&self, _host: &FileHost, scheduler: SchedulerState) -> Run {
        Run {
            scheduler,
            kit: RunState::new(SCOPE.into()),
        }
    }
    fn events(&self, host: &FileHost, run_id: &str) -> Vec<ExecutionEvent> {
        host.events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.run_id == run_id)
            .cloned()
            .collect()
    }
}

/// Activates `node` of the kit's flow `body` with `values` on `scope`, and returns the run.
async fn activate(
    host: &FileHost,
    id: &str,
    scope: &ScopeId,
    body: &str,
    node: &str,
    values: Value,
) -> Result<Run, Error> {
    let mut registry = FileHost::registry();
    for id in host.handlers.ids() {
        registry.register_handler(id).unwrap();
    }
    let catalog =
        battersea_flow::catalog::Catalog::from_manifests(&[(NAME, MANIFEST)], registry).unwrap();
    let limits = serde_json::to_string(&FlowExecutionLimits::default()).unwrap();
    let flow = battersea_flow::dsl::parse_flow_dsl(&format!(
        r#"
flow 1 "{id}" {{
    version = 3;
    title = "Embedding";
    output_encoding = "xml";
    plain_fragment_delimiter = "blank_line";
    whitespace_mode = "trim";
    execution = {{"source_order":["{node}"],"limits":{limits}}};
{body}
}}
"#
    ))
    .unwrap();
    assert!(catalog.validate(&flow).valid);
    let mut run = Run {
        scheduler: SchedulerState::new(id.into(), &flow, catalog.definitions().clone()).unwrap(),
        kit: RunState::new(scope.clone()),
    };
    host.run_activation(
        &mut run,
        node,
        serde_json::from_value(values).unwrap(),
        CancellationToken::new(),
    )
    .await?;
    Ok(run)
}

/// Carries out every assignment the coordinator yields: one run for each, reported as
/// committed once its vectors are in the file and abandoned where the run failed.
async fn embed_what_is_due(host: &FileHost) -> Result<usize, Error> {
    let work = |error: battersea_work::Error| Error::internal(error.failure);
    let mut runs = 0;
    while let Some(assignment) = host.work.next().await.map_err(work)? {
        runs += 1;
        let ran = activate(
            host,
            &format!("embed-{}", host.runs.fetch_add(1, Ordering::SeqCst) + 1),
            &assignment.scope,
            MAP,
            "source",
            json!({"assignment": assignment.id}),
        )
        .await;
        let outcome = match ran {
            Ok(_) => Outcome::Committed,
            Err(_) => Outcome::Abandoned,
        };
        host.work
            .assignment_ended(&assignment.id, outcome)
            .await
            .map_err(work)?;
        ran?;
    }
    Ok(runs)
}

/// The neighbours the search flow emitted in the run `id`.
fn neighbours(host: &FileHost, id: &str) -> Value {
    host.events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.run_id == id)
        .map(|event| serde_json::to_value(event).unwrap())
        .find(|event| event["detail"]["tokenType"] == "embedding.neighbours")
        .map_or(Value::Null, |event| event["detail"]["value"].clone())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let embedder = MockEmbeddingAdapter::new(8).map_err(Error::internal)?;
    let host = FileHost::new(clock, Arc::new(embedder));
    let scope = ScopeId::from("library");
    for (subject, text) in [
        ("cat", "The cat sat on the mat."),
        ("dog", "The dog sleeps by the door."),
    ] {
        host.hold(&scope, subject, text).await?;
    }
    let runs = embed_what_is_due(&host).await?;
    let held = host.read(&scope)?;
    println!(
        "{} holds {} vector(s) after {runs} run(s)",
        host.path(&scope).display(),
        held.len()
    );
    activate(
        &host,
        "search",
        &scope,
        SEARCH,
        "query",
        json!({"query": "The cat sat on the mat."}),
    )
    .await?;
    println!("nearest: {}", neighbours(&host, "search"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_embedding_kit_suite_passes_on_this_host() {
        battersea_kit_embedding::conformance::run(&FileFixture)
            .await
            .unwrap();
    }

    /// The fixture of a host whose port compares vectors of every model.
    struct EveryModelFixture;
    impl Fixture for EveryModelFixture {
        type Host = FileHost;
        fn host(&self, clock: Arc<ManualClock>) -> FileHost {
            let mut host = FileFixture.host(clock);
            host.compares_every_model = true;
            host
        }
        fn state(&self, host: &FileHost, scheduler: SchedulerState) -> Run {
            FileFixture.state(host, scheduler)
        }
        fn events(&self, host: &FileHost, run_id: &str) -> Vec<ExecutionEvent> {
            FileFixture.events(host, run_id)
        }
    }

    #[tokio::test]
    async fn a_port_that_compares_another_models_vectors_fails_the_suite_with_the_nearest_case_named(
    ) {
        let failure = battersea_kit_embedding::conformance::run(&EveryModelFixture)
            .await
            .unwrap_err();
        assert_eq!(failure.case, "nearest");
        assert!(matches!(
            *failure.divergence,
            battersea_kit_embedding::conformance::Divergence::Event { .. }
        ));
    }

    #[tokio::test]
    async fn the_mock_provider_embeds_what_is_due_and_the_vectors_reach_the_file_once_committed() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let host = FileHost::new(clock, Arc::new(MockEmbeddingAdapter::new(8).unwrap()));
        let scope = ScopeId::from("library");
        host.hold(&scope, "cat", "The cat sat on the mat.")
            .await
            .unwrap();
        host.hold(&scope, "dog", "The dog sleeps by the door.")
            .await
            .unwrap();
        assert!(!host.path(&scope).is_file());
        assert_eq!(embed_what_is_due(&host).await.unwrap(), 1);
        let held = host.read(&scope).unwrap();
        assert_eq!(held.len(), 2);
        let cat = &held[&SubjectId::from("cat")];
        assert_eq!((cat.model.provider.as_str(), cat.vector.len()), ("mock", 8));
        assert_eq!(cat.extension, json!({"host": "files"}));
        let counts = host.work.counts().await.unwrap();
        assert_eq!(counts[&pass::PASS.into()].done, 2);
        // Nothing is due until a text changes.
        assert_eq!(embed_what_is_due(&host).await.unwrap(), 0);
        host.hold(&scope, "dog", "The dog sleeps by the fire.")
            .await
            .unwrap();
        assert_eq!(embed_what_is_due(&host).await.unwrap(), 1);

        // The text of a stored subject is its own nearest neighbour.
        activate(
            &host,
            "search",
            &scope,
            SEARCH,
            "query",
            json!({"query": "The cat sat on the mat."}),
        )
        .await
        .unwrap();
        let found = neighbours(&host, "search");
        assert_eq!(found[0]["subject"], "cat");
        assert_eq!(found[0]["distance"], 0.0);
        assert_eq!(found.as_array().unwrap().len(), 2);

        let dir = host.dir.clone();
        drop(host);
        assert!(!dir.exists());
    }
}
