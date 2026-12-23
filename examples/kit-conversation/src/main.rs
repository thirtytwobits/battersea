//! A separately compiled application host for the conversation kit, keeping each transcript
//! in a file. It runs the kit's conformance suite against those files.
use async_trait::async_trait;
use battersea_flow::{registry::Registry, *};
#[cfg(test)]
use battersea_kit::conformance::Fixture;
use battersea_kit::{Clock, ManualClock};
use battersea_kit_conversation::{
    codes,
    compaction::{self, Policy},
    conformance::{Probe, ScriptedResponse, Snapshot, TranscriptSnapshot, TRANSCRIPT},
    reference::ScriptedEngine,
    register_handlers, CallRecord, Memory, Port, Reservation, Revision, RunState, SpendEstimate,
    Summary, ToolPlan, TranscriptId, Turn, TurnId,
};
use battersea_model::{EngineAdapter, EngineTokenUsage};
use battersea_runtime::*;
use battersea_work::{Coordinator, Digest, MemoryStore};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

/// The application's own refusal code, beside the runtime's `error_codes`.
const STORAGE: &str = "storage";
fn storage(error: impl std::fmt::Display) -> Error {
    Error::invalid_request(
        STORAGE,
        battersea_runtime::Failure::from("Transcript storage failed.")
            .caused_by_text(error.to_string()),
    )
}

/// The application's run state: the scheduler's with the kit's beside it.
type Run = battersea_runtime::Run<RunState<Value>>;

/// A transcript as its file holds it.
#[derive(Default)]
struct Transcript {
    turns: Vec<Turn<Value>>,
    summary: Option<Summary<Value>>,
}

/// A host whose transcripts are files under `dir`, one per transcript, named by the
/// transcript. The coordinator's entries, the spend ledger and the engine's script stay in
/// memory.
struct FileHost {
    dir: PathBuf,
    clock: Arc<ManualClock>,
    handlers: HandlerRegistry<Self>,
    registry: Registry,
    events: Mutex<Vec<ExecutionEvent>>,
    engine: Arc<ScriptedEngine>,
    work: Arc<Coordinator<MemoryStore>>,
    ledger: Mutex<Vec<(Reservation, EngineTokenUsage)>>,
    tools: Mutex<ToolPlan>,
    /// Drops every staged turn but the first: the deliberately wrong port of the tests.
    drops_staged_turns: bool,
    next: AtomicU64,
}
static HOSTS: AtomicU64 = AtomicU64::new(0);
impl FileHost {
    /// A host over a fresh directory under the system's temporary directory.
    fn new(clock: Arc<ManualClock>) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "kit-conversation-{}-{}",
            std::process::id(),
            HOSTS.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        let mut handlers = RegistryBuilder::default();
        register_handlers(&mut handlers).expect("the kit's handlers");
        let passes = vec![
            compaction::pass(&Policy::default(), Digest::of([compaction::PASS])),
            compaction::refinement_pass(Digest::of([compaction::REFINEMENT_PASS])),
        ];
        let work = Coordinator::new(MemoryStore::default(), clock.clone(), passes)
            .expect("the kit's passes");
        Self {
            dir,
            engine: Arc::new(ScriptedEngine::new(clock.clone())),
            clock,
            handlers: handlers.build(),
            registry: datatypes(),
            events: Mutex::default(),
            work: Arc::new(work),
            ledger: Mutex::default(),
            tools: Mutex::default(),
            drops_staged_turns: false,
            next: AtomicU64::new(0),
        }
    }
    fn next(&self, kind: &str) -> String {
        format!("{kind}-{}", self.next.fetch_add(1, Ordering::SeqCst) + 1)
    }
    /// Keeps generated ids clear of a seeded `id` of the generated form.
    fn reserve(&self, id: &str) {
        if let Some(number) = id
            .rsplit_once('-')
            .and_then(|(_, number)| number.parse::<u64>().ok())
        {
            self.next.fetch_max(number, Ordering::SeqCst);
        }
    }
    fn path(&self, transcript: &TranscriptId) -> PathBuf {
        self.dir.join(format!("{transcript}.json"))
    }
    fn read(&self, transcript: &TranscriptId) -> Result<Transcript, Error> {
        let path = self.path(transcript);
        if !path.is_file() {
            return Err(Error::recoverable(
                codes::UNKNOWN_TRANSCRIPT,
                battersea_runtime::Failure::from("Transcript has no file.")
                    .with_context("transcript", transcript.to_string()),
            ));
        }
        let text = std::fs::read_to_string(path).map_err(storage)?;
        let value: Value = serde_json::from_str(&text).map_err(storage)?;
        Ok(Transcript {
            turns: serde_json::from_value(value["turns"].clone()).map_err(storage)?,
            summary: serde_json::from_value(value["summary"].clone()).map_err(storage)?,
        })
    }
    fn write(&self, transcript: &TranscriptId, held: &Transcript) -> Result<(), Error> {
        let value = json!({"turns": held.turns, "summary": held.summary});
        std::fs::write(
            self.path(transcript),
            serde_json::to_vec_pretty(&value).map_err(storage)?,
        )
        .map_err(storage)
    }
    /// Every transcript file, by name.
    fn transcripts(&self) -> Result<BTreeMap<TranscriptId, Transcript>, Error> {
        let mut held = BTreeMap::new();
        for entry in std::fs::read_dir(&self.dir).map_err(storage)? {
            let path = entry.map_err(storage)?.path();
            if let Some(name) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".json"))
            {
                let id = TranscriptId::from(name);
                held.insert(id.clone(), self.read(&id)?);
            }
        }
        Ok(held)
    }
}
/// The datatypes and token types the host's catalogue registers.
fn datatypes() -> Registry {
    let mut registry = Registry::default();
    battersea_kit_conversation::conformance::register_for_suite(&mut registry).unwrap();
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
    /// Commits the run's staged turns to the transcript's file.
    async fn complete_execution(&self, run: &mut Run) -> Result<(), Error> {
        let staged = std::mem::take(&mut run.state.staged);
        if staged.is_empty() {
            return Ok(());
        }
        let transcript = run.state.transcript.clone();
        let mut held = match self.read(&transcript) {
            Ok(held) => held,
            Err(error) if error.reason_code() == Some(codes::UNKNOWN_TRANSCRIPT) => {
                Transcript::default()
            }
            Err(error) => return Err(error),
        };
        held.turns.extend(staged);
        self.write(&transcript, &held)
    }
}

#[async_trait]
impl Port for FileHost {
    type Extension = Value;
    type Work = MemoryStore;
    fn run_state(run: &mut Run) -> &mut RunState<Value> {
        &mut run.state
    }
    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }
    async fn turns(
        &self,
        _run: &Run,
        transcript: &TranscriptId,
    ) -> Result<Vec<Turn<Value>>, Error> {
        Ok(self.read(transcript)?.turns)
    }
    async fn stage(&self, run: &mut Run, mut turn: Turn<Value>) -> Result<TurnId, Error> {
        let id = TurnId::from(self.next("turn"));
        turn.id = Some(id.clone());
        turn.created_at = self.clock.unix_ms();
        if self.drops_staged_turns && !run.state.staged.is_empty() {
            return Ok(id);
        }
        run.state.staged.push(turn);
        Ok(id)
    }
    async fn revise(&self, run: &mut Run, revision: Revision<Value>) -> Result<(), Error> {
        let transcript = run.state.transcript.clone();
        let mut held = self.read(&transcript)?;
        if let Some(turn) = held
            .turns
            .iter_mut()
            .find(|turn| turn.id.as_ref() == Some(&revision.turn))
        {
            turn.content = revision.content;
            turn.revision += 1;
            return self.write(&transcript, &held);
        }
        Err(Error::recoverable(
            codes::UNKNOWN_TURN,
            battersea_runtime::Failure::from("Transcript does not hold the turn.")
                .with_context("transcript", transcript.to_string())
                .with_context("turn", revision.turn.to_string()),
        ))
    }
    async fn memory(&self, _run: &Run, transcript: &TranscriptId) -> Result<Memory<Value>, Error> {
        let held = self.read(transcript)?;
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
        let transcript = run.state.transcript.clone();
        let mut held = self.read(&transcript)?;
        held.summary = Some(summary);
        self.write(&transcript, &held)
    }
    fn engine(&self, _run: &Run, _node: &str) -> Result<Arc<dyn EngineAdapter>, Error> {
        Ok(self.engine.clone())
    }
    fn tool_plan(&self, _run: &Run, _node: &str) -> Result<ToolPlan, Error> {
        Ok(self.tools.lock().unwrap().clone())
    }
    async fn reserve(
        &self,
        run: &mut Run,
        node: &str,
        estimate: SpendEstimate,
    ) -> Result<Reservation, Error> {
        let reservation = Reservation {
            id: self.next("reservation"),
            node: node.into(),
            estimate,
        };
        run.state.reservations.push(reservation.clone());
        Ok(reservation)
    }
    async fn settle(
        &self,
        run: &mut Run,
        reservation: Reservation,
        usage: EngineTokenUsage,
    ) -> Result<(), Error> {
        let open = &mut run.state.reservations;
        let Some(position) = open.iter().position(|held| held.id == reservation.id) else {
            return Err(Error::internal(
                battersea_runtime::Failure::from("Reservation is not open.")
                    .with_context("reservation", reservation.id.to_string()),
            ));
        };
        open.remove(position);
        self.ledger.lock().unwrap().push((reservation, usage));
        Ok(())
    }
    async fn record_call(&self, run: &mut Run, record: CallRecord) -> Result<(), Error> {
        run.state.calls.push(record);
        Ok(())
    }
    fn work(&self, _run: &Run) -> Arc<Coordinator<MemoryStore>> {
        self.work.clone()
    }
    async fn deliver(&self, run: &mut Run, text: String) -> Result<(), Error> {
        run.state.deliveries.push(text);
        Ok(())
    }
}

#[async_trait]
impl Probe for FileHost {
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
            self.reserve(id.as_str());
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
        self.write(&transcript, &Transcript { turns, summary })
    }
    async fn script(&self, _run: &mut Run, responses: Vec<ScriptedResponse>) -> Result<(), Error> {
        self.engine.extend(responses);
        Ok(())
    }
    async fn offer_tools(&self, _run: &mut Run, plan: ToolPlan) -> Result<(), Error> {
        *self.tools.lock().unwrap() = plan;
        Ok(())
    }
    async fn snapshot(&self, run: &Run) -> Result<Snapshot<Value>, Error> {
        Ok(Snapshot {
            transcripts: self
                .transcripts()?
                .into_iter()
                .map(|(id, held)| {
                    (
                        id,
                        TranscriptSnapshot {
                            turns: held.turns,
                            summary: held.summary,
                        },
                    )
                })
                .collect(),
            staged: run.state.staged.clone(),
            calls: run.state.calls.clone(),
            reservations: run.state.reservations.clone(),
            deliveries: run.state.deliveries.clone(),
        })
    }
}

/// The suite's view of this host.
#[cfg(test)]
struct FileFixture;
#[cfg(test)]
impl Fixture for FileFixture {
    type Host = FileHost;
    fn host(&self, clock: Arc<ManualClock>) -> FileHost {
        FileHost::new(clock)
    }
    fn state(&self, _host: &FileHost, scheduler: SchedulerState) -> Run {
        Run::new(scheduler, RunState::new(TRANSCRIPT.into()))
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

/// A run state around the kit's catalogue and a one-node flow, for the standalone run.
fn run(host: &FileHost, id: &str) -> Run {
    let mut registry = datatypes();
    for definition in battersea_kit_conversation::KIT
        .definitions(&datatypes())
        .unwrap()
    {
        registry.register_handler(&definition.handler_id).unwrap();
    }
    let catalog = battersea_flow::catalog::Catalog::from_manifest(
        battersea_kit_conversation::MANIFEST,
        registry,
    )
    .unwrap();
    let limits = serde_json::to_string(&FlowExecutionLimits::default()).unwrap();
    let flow = battersea_flow::dsl::parse_flow_dsl(&format!(
        r#"
flow 1 "{id}" {{
    version = 3;
    title = "Conversation";
    output_encoding = "xml";
    plain_fragment_delimiter = "blank_line";
    whitespace_mode = "trim";
    execution = {{"source_order":["prompt"],"limits":{limits}}};
    node "prompt" "ConversationStaticPrompt" {{"instance_name":"Prompt","parameter_values":{{"text":"hello"}}}}
}}
"#
    ))
    .unwrap();
    assert!(catalog.validate(&flow).valid);
    let _ = host;
    Run::new(
        SchedulerState::new(id.into(), &flow, catalog.definitions().clone()).unwrap(),
        RunState::new(TRANSCRIPT.into()),
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let host = FileHost::new(clock);
    let mut state = run(&host, "standalone");
    host.seed(&mut state, TRANSCRIPT.into(), vec![], None)
        .await?;
    host.stage(
        &mut state,
        Turn::text(
            battersea_model::Role::User,
            "hello",
            json!({"host": "files"}),
        ),
    )
    .await?;
    host.complete_execution(&mut state).await?;
    let turns = host.turns(&state, &TRANSCRIPT.into()).await?;
    println!(
        "{} holds {} turn(s)",
        host.path(&TRANSCRIPT.into()).display(),
        turns.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_conversation_kit_suite_passes_on_this_host() {
        battersea_kit_conversation::conformance::run(&FileFixture)
            .await
            .unwrap();
    }

    /// The fixture of a host whose port drops staged turns.
    struct DroppingFixture;
    impl Fixture for DroppingFixture {
        type Host = FileHost;
        fn host(&self, clock: Arc<ManualClock>) -> FileHost {
            let mut host = FileHost::new(clock);
            host.drops_staged_turns = true;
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
    async fn a_port_that_drops_a_staged_turn_fails_the_suite_with_the_stage_case_named() {
        let failure = battersea_kit_conversation::conformance::run(&DroppingFixture)
            .await
            .unwrap_err();
        assert_eq!(failure.case, "stage");
        assert!(matches!(
            *failure.divergence,
            battersea_kit_conversation::conformance::Divergence::State { .. }
        ));
    }

    #[tokio::test]
    async fn staged_turns_reach_the_file_on_completion_and_not_before() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let host = FileHost::new(clock);
        let mut state = run(&host, "files");
        host.seed(&mut state, TRANSCRIPT.into(), vec![], None)
            .await
            .unwrap();
        host.stage(
            &mut state,
            Turn::text(battersea_model::Role::User, "hello", json!({})),
        )
        .await
        .unwrap();
        assert!(host
            .turns(&state, &TRANSCRIPT.into())
            .await
            .unwrap()
            .is_empty());
        host.complete_execution(&mut state).await.unwrap();
        let turns = host.turns(&state, &TRANSCRIPT.into()).await.unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].created_at, Some(1_700_000_000_000));
        assert!(host.turns(&state, &"other".into()).await.is_err());
        assert!(host.path(&TRANSCRIPT.into()).is_file());
        let dir = host.dir.clone();
        drop(host);
        assert!(!dir.exists());
    }
}
