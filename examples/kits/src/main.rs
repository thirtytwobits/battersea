//! A separately compiled application that mounts the conversation kit and the embedding kit
//! on one host, keeping each transcript and each scope's vectors in a file. Its standalone
//! run embeds through the providers' mock adapter; its tests run both kits' conformance
//! suites against those files.
use async_trait::async_trait;
use battersea_flow::registry::Registry;
#[cfg(test)]
use battersea_kit::conformance::Fixture;
use battersea_kit::{Clock, Host, ManualClock, Options};
use battersea_kit_conversation::{
    self as conversation,
    compaction::{self, Policy},
    conformance::ScriptedResponse,
    reference::ScriptedEngine,
    CallRecord, Memory, Revision, Summary, ToolPlan, TranscriptId, Turn, TurnId,
};
use battersea_kit_embedding::{self as embedding, pass, Item, Neighbour, Stored};
use battersea_model::{
    EmbeddingAdapter, EmbeddingBackendConfig, EmbeddingModel, EngineAdapter, Failure,
    ProviderRegistry, Reservation, Usage,
};
use battersea_providers::embedding::MockEmbeddingAdapter;
use battersea_runtime::*;
use battersea_work::{Coordinator, Digest, MemoryStore, Outcome, ScopeId, SubjectId};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use tokio_util::sync::CancellationToken;

/// The application's own refusal code, beside the runtime's `error_codes`.
const STORAGE: &str = "storage";
fn storage(error: impl std::fmt::Display) -> Error {
    Error::invalid_request(
        STORAGE,
        battersea_runtime::Failure::from("File storage failed.").caused_by_text(error.to_string()),
    )
}
/// The JSON `path` holds; `None` where it is no file.
fn load(path: &Path) -> Result<Option<Value>, Error> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(storage)?;
    serde_json::from_str(&text).map(Some).map_err(storage)
}
fn save(path: &Path, value: &Value) -> Result<(), Error> {
    std::fs::write(path, serde_json::to_vec_pretty(value).map_err(storage)?).map_err(storage)
}
/// The names of the JSON files in `dir`.
fn names(dir: &Path) -> Result<Vec<String>, Error> {
    let mut names = vec![];
    for entry in std::fs::read_dir(dir).map_err(storage)? {
        let path = entry.map_err(storage)?.path();
        let name = path.file_name().and_then(|name| name.to_str());
        if let Some(name) = name.and_then(|name| name.strip_suffix(".json")) {
            names.push(name.to_string());
        }
    }
    Ok(names)
}

/// What a run holds for the kits the host mounts: each kit's own state.
struct Kits {
    conversation: conversation::RunState<Value>,
    embedding: embedding::RunState<Value>,
}
impl Kits {
    /// A run on `transcript` and `scope` that has done nothing.
    fn new(transcript: &str, scope: &str) -> Self {
        Self {
            conversation: conversation::RunState::new(transcript.into()),
            embedding: embedding::RunState::new(scope.into()),
        }
    }
}
/// The application's run state: the scheduler's with the kits' beside it.
type Run = battersea_runtime::Run<Kits>;

/// A transcript as its file holds it.
#[derive(Default)]
struct Transcript {
    turns: Vec<Turn<Value>>,
    summary: Option<Summary<Value>>,
}

/// A host whose transcripts and vectors are files under `dir`, one for each transcript and
/// one for each scope. The texts, the coordinator's entries, the spend ledger and the
/// engine's script stay in memory.
struct FileHost {
    dir: PathBuf,
    clock: Arc<ManualClock>,
    handlers: HandlerRegistry<Self>,
    registry: Registry,
    events: Mutex<Vec<ExecutionEvent>>,
    engine: Arc<ScriptedEngine>,
    embedder: Arc<dyn EmbeddingAdapter>,
    work: Arc<Coordinator<MemoryStore>>,
    ledger: Mutex<Vec<(Reservation, Usage)>>,
    tools: Mutex<ToolPlan>,
    texts: Mutex<BTreeMap<(ScopeId, SubjectId), Item<Value>>>,
    /// Drops every staged turn but the first: a deliberately wrong port of the tests.
    drops_staged_turns: bool,
    /// Compares the query with vectors of every model: a deliberately wrong port of the
    /// tests.
    compares_every_model: bool,
    next: AtomicU64,
}
static HOSTS: AtomicU64 = AtomicU64::new(0);
impl FileHost {
    /// A host over a fresh directory under the system's temporary directory, embedding
    /// through `embedder`. Its one coordinator holds the passes of both kits.
    fn new(clock: Arc<ManualClock>, embedder: Arc<dyn EmbeddingAdapter>) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "kits-{}-{}",
            std::process::id(),
            HOSTS.fetch_add(1, Ordering::SeqCst)
        ));
        for held in ["transcripts", "vectors"] {
            std::fs::create_dir_all(dir.join(held)).expect("a temporary directory");
        }
        let mut handlers = RegistryBuilder::default();
        conversation::register_handlers(&mut handlers).expect("the conversation kit's handlers");
        embedding::register_handlers(&mut handlers).expect("the embedding kit's handlers");
        let passes = vec![
            compaction::pass(&Policy::default(), Digest::of([compaction::PASS])),
            compaction::refinement_pass(Digest::of([compaction::REFINEMENT_PASS])),
            pass::pass(Digest::of([pass::PASS]), 8),
        ];
        let work = Coordinator::new(MemoryStore::default(), clock.clone(), passes)
            .expect("the kits' passes");
        Self {
            dir,
            engine: Arc::new(ScriptedEngine::new(clock.clone())),
            clock,
            handlers: handlers.build(),
            registry: datatypes(),
            events: Mutex::default(),
            embedder,
            work: Arc::new(work),
            ledger: Mutex::default(),
            tools: Mutex::default(),
            texts: Mutex::default(),
            drops_staged_turns: false,
            compares_every_model: false,
            next: AtomicU64::new(0),
        }
    }
    fn next(&self, kind: &str) -> String {
        format!("{kind}-{}", self.next.fetch_add(1, Ordering::SeqCst) + 1)
    }
    /// Keeps generated ids clear of a seeded `id` of the generated form.
    fn reserve_id(&self, id: &str) {
        if let Some(number) = id
            .rsplit_once('-')
            .and_then(|(_, number)| number.parse::<u64>().ok())
        {
            self.next.fetch_max(number, Ordering::SeqCst);
        }
    }
    fn transcript_path(&self, transcript: &TranscriptId) -> PathBuf {
        self.dir.join(format!("transcripts/{transcript}.json"))
    }
    /// The transcript its file holds; `None` where it has no file.
    fn transcript(&self, transcript: &TranscriptId) -> Result<Option<Transcript>, Error> {
        let Some(value) = load(&self.transcript_path(transcript))? else {
            return Ok(None);
        };
        Ok(Some(Transcript {
            turns: serde_json::from_value(value["turns"].clone()).map_err(storage)?,
            summary: serde_json::from_value(value["summary"].clone()).map_err(storage)?,
        }))
    }
    /// The transcript its file holds; `conversation.unknown_transcript` where it has none.
    fn held(&self, transcript: &TranscriptId) -> Result<Transcript, Error> {
        self.transcript(transcript)?.ok_or_else(|| {
            Error::recoverable(
                conversation::codes::UNKNOWN_TRANSCRIPT,
                battersea_runtime::Failure::from("Transcript has no file.")
                    .with_context("transcript", transcript.to_string()),
            )
        })
    }
    fn write_transcript(&self, transcript: &TranscriptId, held: &Transcript) -> Result<(), Error> {
        let value = json!({"turns": held.turns, "summary": held.summary});
        save(&self.transcript_path(transcript), &value)
    }
    fn scope_path(&self, scope: &ScopeId) -> PathBuf {
        self.dir.join(format!("vectors/{scope}.json"))
    }
    /// The vectors the scope's file holds, by subject; none where it has no file.
    fn vectors(&self, scope: &ScopeId) -> Result<BTreeMap<SubjectId, Stored<Value>>, Error> {
        let held: Vec<Stored<Value>> = match load(&self.scope_path(scope))? {
            Some(value) => serde_json::from_value(value).map_err(storage)?,
            None => vec![],
        };
        Ok(held
            .into_iter()
            .map(|vector| (vector.subject.clone(), vector))
            .collect())
    }
    fn write_vectors(
        &self,
        scope: &ScopeId,
        held: &BTreeMap<SubjectId, Stored<Value>>,
    ) -> Result<(), Error> {
        save(
            &self.scope_path(scope),
            &json!(held.values().collect::<Vec<_>>()),
        )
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
/// The datatypes and token types the host's catalogue registers: the shared vocabulary and
/// each kit's own.
fn datatypes() -> Registry {
    let mut registry = Registry::default();
    conversation::conformance::suite()
        .register(&mut registry)
        .unwrap();
    let options = Options {
        extension_schema: json!(true),
    };
    embedding::register_token_types(&mut registry, &options).unwrap();
    registry
}
impl Drop for FileHost {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[async_trait]
impl ExecutionHost for FileHost {
    type State = Run;
    fn handlers(&self) -> &HandlerRegistry<Self> {
        &self.handlers
    }
    fn registry(&self) -> &Registry {
        &self.registry
    }
    async fn execution_event(&self, _run: &Run, event: ExecutionEvent) {
        self.events.lock().unwrap().push(event);
    }
}

#[async_trait]
impl ActivationHost for FileHost {
    /// Commits the run's staged turns to its transcript's file and its staged vectors to
    /// its scope's file, each vector replacing its subject's earlier one.
    async fn complete_execution(&self, run: &mut Run) -> Result<(), Error> {
        let turns = std::mem::take(&mut run.state.conversation.staged);
        if !turns.is_empty() {
            let transcript = &run.state.conversation.transcript;
            let mut held = self.transcript(transcript)?.unwrap_or_default();
            held.turns.extend(turns);
            self.write_transcript(transcript, &held)?;
        }
        let vectors = std::mem::take(&mut run.state.embedding.staged);
        if !vectors.is_empty() {
            let scope = &run.state.embedding.scope;
            let mut held = self.vectors(scope)?;
            for vector in vectors {
                held.insert(vector.subject.clone(), vector);
            }
            self.write_vectors(scope, &held)?;
        }
        Ok(())
    }
}

/// What both kits take from the application once: the coordinator and spend.
#[async_trait]
impl Host for FileHost {
    type Work = MemoryStore;
    fn work(&self, _run: &Run) -> Arc<Coordinator<MemoryStore>> {
        self.work.clone()
    }
    async fn reserve(
        &self,
        _run: &mut Run,
        node: &str,
        estimate: Usage,
    ) -> Result<Reservation, Error> {
        Ok(Reservation {
            id: self.next("reservation"),
            node: node.into(),
            estimate,
        })
    }
    async fn settle(
        &self,
        _run: &mut Run,
        reservation: Reservation,
        usage: Usage,
    ) -> Result<(), Error> {
        self.ledger.lock().unwrap().push((reservation, usage));
        Ok(())
    }
}

#[async_trait]
impl conversation::Port for FileHost {
    type Extension = Value;
    fn run_state(run: &mut Run) -> &mut conversation::RunState<Value> {
        &mut run.state.conversation
    }
    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }
    async fn turns(
        &self,
        _run: &Run,
        transcript: &TranscriptId,
    ) -> Result<Vec<Turn<Value>>, Error> {
        Ok(self.held(transcript)?.turns)
    }
    async fn stage(&self, run: &mut Run, mut turn: Turn<Value>) -> Result<TurnId, Error> {
        let id = TurnId::from(self.next("turn"));
        turn.id = Some(id.clone());
        turn.created_at = self.clock.unix_ms();
        let staged = &mut run.state.conversation.staged;
        if self.drops_staged_turns && !staged.is_empty() {
            return Ok(id);
        }
        staged.push(turn);
        Ok(id)
    }
    async fn revise(&self, run: &mut Run, revision: Revision<Value>) -> Result<(), Error> {
        let transcript = &run.state.conversation.transcript;
        let mut held = self.held(transcript)?;
        if let Some(turn) = held
            .turns
            .iter_mut()
            .find(|turn| turn.id.as_ref() == Some(&revision.turn))
        {
            turn.content = revision.content;
            turn.revision += 1;
            return self.write_transcript(transcript, &held);
        }
        Err(Error::recoverable(
            conversation::codes::UNKNOWN_TURN,
            battersea_runtime::Failure::from("Transcript does not hold the turn.")
                .with_context("transcript", transcript.to_string())
                .with_context("turn", revision.turn.to_string()),
        ))
    }
    async fn memory(&self, _run: &Run, transcript: &TranscriptId) -> Result<Memory<Value>, Error> {
        let held = self.held(transcript)?;
        let after = held
            .summary
            .as_ref()
            .and_then(|summary| {
                held.turns
                    .iter()
                    .position(|turn| turn.id.as_ref() == Some(&summary.through))
            })
            .map_or(0, |position| position + 1);
        Ok(Memory {
            transcript: transcript.clone(),
            summary: held.summary,
            turns: held.turns[after..].to_vec(),
        })
    }
    async fn write_summary(&self, run: &mut Run, summary: Summary<Value>) -> Result<(), Error> {
        let transcript = &run.state.conversation.transcript;
        let mut held = self.held(transcript)?;
        held.summary = Some(summary);
        self.write_transcript(transcript, &held)
    }
    fn engine(&self, _run: &Run, _node: &str) -> Result<Arc<dyn EngineAdapter>, Error> {
        Ok(self.engine.clone())
    }
    fn tool_plan(&self, _run: &Run, _node: &str) -> Result<ToolPlan, Error> {
        Ok(self.tools.lock().unwrap().clone())
    }
    async fn record_call(&self, run: &mut Run, record: CallRecord) -> Result<(), Error> {
        run.state.conversation.calls.push(record);
        Ok(())
    }
    async fn deliver(&self, run: &mut Run, text: String) -> Result<(), Error> {
        run.state.conversation.deliveries.push(text);
        Ok(())
    }
}

#[async_trait]
impl embedding::Port for FileHost {
    type Extension = Value;
    fn run_state(run: &mut Run) -> &mut embedding::RunState<Value> {
        &mut run.state.embedding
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
                        Error::recoverable(
                            embedding::codes::UNKNOWN_SUBJECT,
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
    async fn stage(&self, run: &mut Run, vector: Stored<Value>) -> Result<(), Error> {
        run.state.embedding.staged.push(vector);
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
        let mut held = self.vectors(scope)?;
        if self.compares_every_model {
            for stored in held.values_mut() {
                stored.model = model.clone();
            }
        }
        Ok(embedding::reference::nearest(
            held.values(),
            model,
            vector,
            limit,
        ))
    }
}

#[async_trait]
impl conversation::conformance::Probe for FileHost {
    fn extension(&self) -> Value {
        json!({"host": "files"})
    }
    async fn seed(
        &self,
        _run: &mut Run,
        transcript: TranscriptId,
        turns: Vec<Turn<Value>>,
        summary: Option<Summary<Value>>,
    ) -> Result<(), Error> {
        for id in turns.iter().filter_map(|turn| turn.id.as_ref()) {
            self.reserve_id(id.as_str());
        }
        let turns = turns
            .into_iter()
            .map(|mut turn| {
                if turn.id.is_none() {
                    turn.id = Some(TurnId::from(self.next("turn")));
                }
                turn
            })
            .collect();
        self.write_transcript(&transcript, &Transcript { turns, summary })
    }
    async fn script(&self, _run: &mut Run, responses: Vec<ScriptedResponse>) -> Result<(), Error> {
        self.engine.extend(responses);
        Ok(())
    }
    async fn offer_tools(&self, _run: &mut Run, plan: ToolPlan) -> Result<(), Error> {
        *self.tools.lock().unwrap() = plan;
        Ok(())
    }
    async fn snapshot(
        &self,
        run: &Run,
    ) -> Result<conversation::conformance::Snapshot<Value>, Error> {
        let mut transcripts = BTreeMap::new();
        for name in names(&self.dir.join("transcripts"))? {
            let id = TranscriptId::from(name.as_str());
            let held = self.held(&id)?;
            let snapshot = conversation::conformance::TranscriptSnapshot {
                turns: held.turns,
                summary: held.summary,
            };
            transcripts.insert(id, snapshot);
        }
        let run = &run.state.conversation;
        Ok(conversation::conformance::Snapshot {
            transcripts,
            staged: run.staged.clone(),
            calls: run.calls.clone(),
            reservations: run.reservations.clone(),
            deliveries: run.deliveries.clone(),
        })
    }
}

#[async_trait]
impl embedding::conformance::Probe for FileHost {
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
        let mut held = self.vectors(&scope)?;
        for vector in vectors {
            held.insert(vector.subject.clone(), vector);
        }
        self.write_vectors(&scope, &held)
    }
    async fn snapshot(&self, run: &Run) -> Result<embedding::conformance::Snapshot<Value>, Error> {
        let mut vectors = BTreeMap::new();
        for name in names(&self.dir.join("vectors"))? {
            let scope = ScopeId::from(name.as_str());
            let held = self.vectors(&scope)?.into_values().collect();
            vectors.insert(scope, held);
        }
        Ok(embedding::conformance::Snapshot {
            vectors,
            staged: run.state.embedding.staged.clone(),
            reservations: run.state.embedding.reservations.clone(),
            settled: self.ledger.lock().unwrap().clone(),
        })
    }
}

/// Both suites' view of this host: it embeds through the embedding suite's embedder, and
/// each run is on the suites' transcript and scope.
#[cfg(test)]
struct FileFixture;
#[cfg(test)]
impl Fixture for FileFixture {
    type Host = FileHost;
    fn host(&self, clock: Arc<ManualClock>) -> FileHost {
        let embedder = embedding::conformance::LetterEmbedder::new(4, clock.clone());
        FileHost::new(clock, Arc::new(embedder))
    }
    fn state(&self, _host: &FileHost, scheduler: SchedulerState) -> Run {
        let kits = Kits::new(
            conversation::conformance::TRANSCRIPT,
            embedding::conformance::SCOPE,
        );
        Run::new(scheduler, kits)
    }
    fn events(&self, host: &FileHost, run_id: &str) -> Vec<ExecutionEvent> {
        host.run_events(run_id)
    }
}

/// The transcript and the scope of the standalone run.
const LIBRARY: &str = "library";

/// The map flow, which embeds an assignment's texts and stages their vectors.
const MAP: &str = embedding::conformance::MAP;

/// A flow of both kits: the conversation kit's prompt is staged as a turn of the transcript
/// and is the query whose nearest stored vectors the embedding kit finds.
const ASK: &str = r#"    node "prompt" "ConversationPrompt" {"instance_name": "Prompt"}
    node "stage" "ConversationTranscriptOutput" {"instance_name": "Stage"}
    node "embed" "EmbeddingEmbed" {"instance_name": "Embed"}
    node "nearest" "EmbeddingNearest" {"instance_name": "Nearest", "parameter_values": {"limit": 2}}
    edge "e1" "prompt"."turn" -> "stage"."turns" {"order": 0}
    edge "e2" "prompt"."text" -> "embed"."texts" {"order": 0}
    edge "e3" "embed"."vectors" -> "nearest"."query" {"order": 0}"#;

impl FileHost {
    /// The execution events recorded for `run_id`, in order.
    fn run_events(&self, run_id: &str) -> Vec<ExecutionEvent> {
        let events = self.events.lock().unwrap();
        events
            .iter()
            .filter(|event| event.run_id == run_id)
            .cloned()
            .collect()
    }
    /// Activates `node`, the source of a flow of the kits' nodes whose nodes and edges are
    /// `body`, with `values` in a run named `id` on [`LIBRARY`], and returns the run.
    async fn activate(
        &self,
        id: &str,
        body: &str,
        node: &str,
        values: Value,
    ) -> Result<Run, Error> {
        let mut registry = datatypes();
        for id in self.handlers.ids() {
            registry.register_handler(id).unwrap();
        }
        let manifests = [
            (conversation::NAME, conversation::MANIFEST),
            (embedding::NAME, embedding::MANIFEST),
        ];
        let catalog =
            battersea_flow::catalog::Catalog::from_manifests(&manifests, registry).unwrap();
        let source = battersea_kit::conformance::flow(id, &[node], body);
        let flow = battersea_flow::dsl::parse_flow_dsl(&source).unwrap();
        assert!(catalog.validate(&flow).valid);
        let scheduler =
            SchedulerState::new(id.into(), &flow, catalog.definitions().clone()).unwrap();
        let mut run = Run::new(scheduler, Kits::new(LIBRARY, LIBRARY));
        let values = serde_json::from_value(values).unwrap();
        self.run_activation(&mut run, node, values, CancellationToken::new())
            .await?;
        Ok(run)
    }
    /// Carries out every assignment the coordinator yields: one run for each, reported as
    /// committed once its vectors are in the file and abandoned where the run failed.
    async fn embed_what_is_due(&self) -> Result<usize, Error> {
        let work = |error: battersea_work::Error| Error::internal(error.failure);
        let mut runs = 0;
        while let Some(assignment) = self.work.next().await.map_err(work)? {
            runs += 1;
            let values = json!({"assignment": assignment.id});
            let ran = self
                .activate(&self.next("embed"), MAP, "source", values)
                .await;
            let outcome = match ran {
                Ok(_) => Outcome::Committed,
                Err(_) => Outcome::Abandoned,
            };
            self.work
                .assignment_ended(&assignment.id, outcome)
                .await
                .map_err(work)?;
            ran?;
        }
        Ok(runs)
    }
    /// The neighbours the run `id` emitted.
    fn neighbours(&self, id: &str) -> Value {
        self.run_events(id)
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .find(|event| event["detail"]["tokenType"] == "embedding.neighbours")
            .map_or(Value::Null, |event| event["detail"]["value"].clone())
    }
}

/// The embedder the application's configuration names: the providers' mock, built by the
/// registry, which bounds each call by the backend's deadline on `clock`.
fn embedder(clock: Arc<ManualClock>) -> Result<Arc<dyn EmbeddingAdapter>, Failure> {
    let mut registry = ProviderRegistry::default();
    registry.register_embedding("mock", MockEmbeddingAdapter::provider())?;
    registry.create_embedding(
        EmbeddingBackendConfig {
            id: "library".into(),
            provider: "mock".into(),
            timeout_ms: Some(30_000),
            options: [("dimension".into(), json!(8))].into(),
        },
        clock,
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let host = FileHost::new(clock.clone(), embedder(clock).map_err(Error::internal)?);
    let library = ScopeId::from(LIBRARY);
    for (subject, text) in [
        ("cat", "The cat sat on the mat."),
        ("dog", "The dog sleeps by the door."),
    ] {
        host.hold(&library, subject, text).await?;
    }
    let runs = host.embed_what_is_due().await?;
    println!(
        "{} holds {} vector(s) after {runs} run(s)",
        host.scope_path(&library).display(),
        host.vectors(&library)?.len()
    );
    let prompt = json!({"prompt": "The cat sat on the mat."});
    host.activate("ask", ASK, "prompt", prompt).await?;
    println!(
        "{} holds {} turn(s)",
        host.transcript_path(&LIBRARY.into()).display(),
        host.held(&LIBRARY.into())?.turns.len()
    );
    println!("nearest: {}", host.neighbours("ask"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use battersea_kit::conformance::Divergence;

    #[tokio::test]
    async fn the_conversation_kit_suite_passes_on_this_host() {
        conversation::conformance::run(&FileFixture).await.unwrap();
    }

    #[tokio::test]
    async fn the_embedding_kit_suite_passes_on_this_host() {
        embedding::conformance::run(&FileFixture).await.unwrap();
    }

    /// The fixture of a host one of whose ports `wrong` makes deliberately wrong.
    struct WrongFixture(fn(&mut FileHost));
    impl Fixture for WrongFixture {
        type Host = FileHost;
        fn host(&self, clock: Arc<ManualClock>) -> FileHost {
            let mut host = FileFixture.host(clock);
            (self.0)(&mut host);
            host
        }
        fn state(&self, host: &FileHost, scheduler: SchedulerState) -> Run {
            FileFixture.state(host, scheduler)
        }
        fn events(&self, host: &FileHost, run_id: &str) -> Vec<ExecutionEvent> {
            host.run_events(run_id)
        }
    }

    #[tokio::test]
    async fn a_port_that_drops_a_staged_turn_fails_the_suite_with_the_stage_case_named() {
        let dropping = WrongFixture(|host| host.drops_staged_turns = true);
        let failure = conversation::conformance::run(&dropping).await.unwrap_err();
        assert_eq!(failure.case, "stage");
        assert!(matches!(*failure.divergence, Divergence::State { .. }));
        // The embedding kit's port is as the suite expects, so its suite still passes.
        embedding::conformance::run(&dropping).await.unwrap();
    }

    #[tokio::test]
    async fn a_port_that_compares_another_models_vectors_fails_the_suite_with_the_nearest_case_named(
    ) {
        let every_model = WrongFixture(|host| host.compares_every_model = true);
        let failure = embedding::conformance::run(&every_model).await.unwrap_err();
        assert_eq!(failure.case, "nearest");
        assert!(matches!(*failure.divergence, Divergence::Event { .. }));
        conversation::conformance::run(&every_model).await.unwrap();
    }

    fn mock_host() -> FileHost {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        FileHost::new(clock.clone(), embedder(clock).unwrap())
    }

    #[tokio::test]
    async fn the_mock_provider_embeds_what_is_due_and_the_vectors_reach_the_file_once_committed() {
        let host = mock_host();
        let library = ScopeId::from(LIBRARY);
        host.hold(&library, "cat", "The cat sat on the mat.")
            .await
            .unwrap();
        host.hold(&library, "dog", "The dog sleeps by the door.")
            .await
            .unwrap();
        assert!(!host.scope_path(&library).is_file());
        assert_eq!(host.embed_what_is_due().await.unwrap(), 1);
        let held = host.vectors(&library).unwrap();
        assert_eq!(held.len(), 2);
        let cat = &held[&SubjectId::from("cat")];
        assert_eq!((cat.model.provider.as_str(), cat.vector.len()), ("mock", 8));
        assert_eq!(cat.extension, json!({"host": "files"}));
        let counts = host.work.counts().await.unwrap();
        assert_eq!(counts[&pass::PASS.into()].done, 2);
        // Nothing is due until a text changes.
        assert_eq!(host.embed_what_is_due().await.unwrap(), 0);
        host.hold(&library, "dog", "The dog sleeps by the fire.")
            .await
            .unwrap();
        assert_eq!(host.embed_what_is_due().await.unwrap(), 1);
        let dir = host.dir.clone();
        drop(host);
        assert!(!dir.exists());
    }

    /// contracts/kits.md, Port independence: one run reaches both kits' ports.
    #[tokio::test]
    async fn one_run_stages_a_turn_through_one_kit_and_searches_through_the_other() {
        let host = mock_host();
        let library = ScopeId::from(LIBRARY);
        for (subject, text) in [
            ("cat", "The cat sat on the mat."),
            ("dog", "The dog sleeps by the door."),
        ] {
            host.hold(&library, subject, text).await.unwrap();
        }
        host.embed_what_is_due().await.unwrap();
        assert!(!host.transcript_path(&LIBRARY.into()).is_file());
        let prompt = json!({"prompt": "The cat sat on the mat."});
        host.activate("ask", ASK, "prompt", prompt).await.unwrap();
        // The conversation kit's port committed the prompt to the transcript's file.
        let turns = host.held(&LIBRARY.into()).unwrap().turns;
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].created_at, Some(1_700_000_000_000));
        // The embedding kit's port found the text of a stored subject nearest itself.
        let found = host.neighbours("ask");
        assert_eq!(found[0]["subject"], "cat");
        assert_eq!(found[0]["distance"], 0.0);
        assert_eq!(found.as_array().unwrap().len(), 2);
        // The host settled the search's one call beside the call of the embedding run.
        let ledger = host.ledger.lock().unwrap();
        let nodes: Vec<&str> = ledger.iter().map(|(held, _)| held.node.as_str()).collect();
        assert_eq!(nodes, ["embed", "embed"]);
    }

    #[tokio::test]
    async fn staged_turns_reach_the_file_on_completion_and_not_before() {
        let host = mock_host();
        let transcript = TranscriptId::from(LIBRARY);
        let mut run = host
            .activate(
                "files",
                r#"    node "prompt" "ConversationPrompt" {"instance_name": "Prompt"}"#,
                "prompt",
                json!({"prompt": "unused"}),
            )
            .await
            .unwrap();
        let turn = Turn::text(battersea_model::Role::User, "hello", json!({}));
        conversation::Port::stage(&host, &mut run, turn)
            .await
            .unwrap();
        assert!(host.transcript(&transcript).unwrap().is_none());
        host.complete_execution(&mut run).await.unwrap();
        assert_eq!(host.held(&transcript).unwrap().turns.len(), 1);
        assert!(host.held(&"other".into()).is_err());
    }
}
