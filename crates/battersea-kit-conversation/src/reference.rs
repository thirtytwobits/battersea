//! Copyright (c) Scott A Dixon
//!
//! The port on the kit's reference host: transcripts in memory, a scripted engine, a spend
//! ledger and a work coordinator over an in-memory store, on the host's manual clock. A run's staged turns commit when its activation
//! completes, without durability.
use crate::{
    codes,
    compaction::{self, Policy},
    CallRecord, Memory, Port, Reservation, Revision, RunState, SpendEstimate, Summary, ToolPlan,
    TranscriptId, Turn, TurnId,
};
use async_trait::async_trait;
use battersea_kit::{ManualClock, ReferenceHost};
use battersea_model::{
    report, sleep, utc_now, Clock, EngineAdapter, EngineAdapterDebugContext, EngineLocalToolCall,
    EngineTextStream, EngineTextStreamEvent, EngineTextStreamRequest, ErrorKind, Failure, Origin,
    StopClass, TimingRecorder, ToolCallEvidence, ToolCallOutcome, ToolCode, Usage,
};
use battersea_runtime::Run;
use battersea_runtime::{Error, HandlerRegistry};
use battersea_work::{Coordinator, Digest, MemoryStore};
use futures_util::stream;
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// The reference host's extension: any JSON.
pub type Extension = Value;

/// A transcript the reference host holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transcript {
    pub turns: Vec<Turn<Extension>>,
    pub summary: Option<Summary<Extension>>,
}

/// What the reference host holds across runs.
pub struct Store {
    pub transcripts: BTreeMap<TranscriptId, Transcript>,
    /// The coordinator of the kit's passes.
    pub work: Arc<Coordinator<MemoryStore>>,
    /// Settled reservations with the usage that settled them.
    pub ledger: Vec<(Reservation, Usage)>,
    /// Tokens the host still lets runs reserve; `None` is unbounded.
    pub budget: Option<u64>,
    pub tools: ToolPlan,
    pub engine: Arc<ScriptedEngine>,
    next: u64,
}
impl Store {
    fn next(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    /// Keeps generated ids clear of a seeded `id` of the generated form.
    fn reserve(&mut self, id: &str) {
        if let Some(number) = numbered(id) {
            self.next = self.next.max(number);
        }
    }
}

/// The number of an id of the generated form `KIND-N`.
fn numbered(id: &str) -> Option<u64> {
    id.rsplit_once('-')
        .and_then(|(_, number)| number.parse().ok())
}

/// The kit's state on the reference host: a store shared by every run on it and the run's
/// own [`RunState`].
pub struct State {
    store: Arc<Mutex<Store>>,
    pub run: RunState<Extension>,
}
impl State {
    /// A run on `transcript` with a store of its own, whose engine and coordinator read
    /// `clock`. The compaction pass has no threshold of its own.
    pub fn new(transcript: impl Into<TranscriptId>, clock: Arc<dyn Clock>) -> Self {
        Self::with_policy(transcript, clock, &Policy::default())
    }
    /// A run on `transcript` with a store of its own, whose compaction pass is under
    /// `policy`.
    pub fn with_policy(
        transcript: impl Into<TranscriptId>,
        clock: Arc<dyn Clock>,
        policy: &Policy,
    ) -> Self {
        let passes = vec![
            compaction::pass(policy, Digest::of([compaction::PASS])),
            compaction::refinement_pass(Digest::of([compaction::REFINEMENT_PASS])),
        ];
        let work = Coordinator::new(MemoryStore::default(), clock.clone(), passes)
            .expect("the kit's passes");
        Self {
            store: Arc::new(Mutex::new(Store {
                transcripts: BTreeMap::new(),
                work: Arc::new(work),
                ledger: vec![],
                budget: None,
                tools: ToolPlan::default(),
                engine: Arc::new(ScriptedEngine::new(clock)),
                next: 0,
            })),
            run: RunState::new(transcript.into()),
        }
    }
    /// Another run on `transcript`, sharing this state's store.
    pub fn another_run(&self, transcript: impl Into<TranscriptId>) -> Self {
        Self {
            store: self.store.clone(),
            run: RunState::new(transcript.into()),
        }
    }
    /// The store, locked.
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// The scripted engine every call on this store reaches.
    pub fn engine(&self) -> Arc<ScriptedEngine> {
        self.store().engine.clone()
    }
}

/// Commits the run's staged turns to its transcript: the reference host's completion hook.
pub fn commit(state: &mut Run<State>) -> Result<(), String> {
    let staged = std::mem::take(&mut state.state.run.staged);
    let transcript = state.state.run.transcript.clone();
    state
        .state
        .store()
        .transcripts
        .entry(transcript)
        .or_default()
        .turns
        .extend(staged);
    Ok(())
}

/// A reference host whose port is this module's, committing staged turns on completion.
pub fn host(
    handlers: HandlerRegistry<ReferenceHost<State>>,
    clock: Arc<ManualClock>,
) -> ReferenceHost<State> {
    ReferenceHost::new(handlers, clock).with_completion(commit)
}

fn refuse(reason: &'static str, failure: Failure) -> Error {
    Error::recoverable(reason, failure)
}

#[async_trait]
impl Port for ReferenceHost<State> {
    type Extension = Extension;
    type Work = MemoryStore;
    fn run_state(state: &mut Self::State) -> &mut RunState<Extension> {
        &mut state.state.run
    }
    fn clock(&self) -> Arc<dyn Clock> {
        self.clock().clone()
    }
    async fn turns(
        &self,
        state: &Self::State,
        transcript: &TranscriptId,
    ) -> Result<Vec<Turn<Extension>>, Error> {
        state
            .state
            .store()
            .transcripts
            .get(transcript)
            .map(|held| held.turns.clone())
            .ok_or_else(|| {
                refuse(
                    codes::UNKNOWN_TRANSCRIPT,
                    Failure::from("Transcript is not held.")
                        .with_context("transcript", transcript.to_string()),
                )
            })
    }
    async fn stage(
        &self,
        state: &mut Self::State,
        mut turn: Turn<Extension>,
    ) -> Result<TurnId, Error> {
        let id = TurnId(format!("turn-{}", state.state.store().next()));
        turn.id = Some(id.clone());
        turn.created_at = self.clock().unix_ms();
        state.state.run.staged.push(turn);
        Ok(id)
    }
    async fn revise(
        &self,
        state: &mut Self::State,
        revision: Revision<Extension>,
    ) -> Result<(), Error> {
        let transcript = state.state.run.transcript.clone();
        let mut store = state.state.store();
        let held = store.transcripts.get_mut(&transcript).and_then(|held| {
            held.turns
                .iter_mut()
                .find(|turn| turn.id.as_ref() == Some(&revision.turn))
        });
        match held {
            Some(turn) => {
                turn.content = revision.content;
                turn.revision += 1;
                Ok(())
            }
            None => Err(refuse(
                codes::UNKNOWN_TURN,
                Failure::from("Transcript does not hold the turn.")
                    .with_context("transcript", transcript.to_string())
                    .with_context("turn", revision.turn.to_string()),
            )),
        }
    }
    async fn memory(
        &self,
        state: &Self::State,
        transcript: &TranscriptId,
    ) -> Result<Memory<Extension>, Error> {
        let store = state.state.store();
        let held = store.transcripts.get(transcript).ok_or_else(|| {
            refuse(
                codes::UNKNOWN_TRANSCRIPT,
                Failure::from("Transcript is not held.")
                    .with_context("transcript", transcript.to_string()),
            )
        })?;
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
            summary: held.summary.clone(),
            turns: held.turns[after..].to_vec(),
        })
    }
    async fn write_summary(
        &self,
        state: &mut Self::State,
        summary: Summary<Extension>,
    ) -> Result<(), Error> {
        let transcript = state.state.run.transcript.clone();
        let mut store = state.state.store();
        let held = store.transcripts.get_mut(&transcript).ok_or_else(|| {
            refuse(
                codes::UNKNOWN_TRANSCRIPT,
                Failure::from("Transcript is not held.")
                    .with_context("transcript", transcript.to_string()),
            )
        })?;
        held.summary = Some(summary);
        Ok(())
    }
    fn engine(&self, state: &Self::State, _node: &str) -> Result<Arc<dyn EngineAdapter>, Error> {
        Ok(state.state.store().engine.clone())
    }
    fn tool_plan(&self, state: &Self::State, _node: &str) -> Result<ToolPlan, Error> {
        Ok(state.state.store().tools.clone())
    }
    async fn reserve(
        &self,
        state: &mut Self::State,
        node: &str,
        estimate: SpendEstimate,
    ) -> Result<Reservation, Error> {
        let total = estimate.input_tokens + estimate.max_output_tokens.unwrap_or(0);
        let id = {
            let mut store = state.state.store();
            if let Some(budget) = store.budget {
                if total > budget {
                    return Err(refuse(
                        codes::SPEND_REFUSED,
                        Failure::from("Tokens exceed the budget the host allows.")
                            .with_context("tokens", total)
                            .with_context("budget", budget),
                    ));
                }
                store.budget = Some(budget - total);
            }
            format!("reservation-{}", store.next())
        };
        let reservation = Reservation {
            id,
            node: node.into(),
            estimate,
        };
        state.state.run.reservations.push(reservation.clone());
        Ok(reservation)
    }
    async fn settle(
        &self,
        state: &mut Self::State,
        reservation: Reservation,
        usage: Usage,
    ) -> Result<(), Error> {
        let open = &mut state.state.run.reservations;
        let Some(position) = open.iter().position(|held| held.id == reservation.id) else {
            return Err(Error::internal(
                Failure::from("Reservation is not open.")
                    .with_context("reservation", reservation.id.to_string()),
            ));
        };
        open.remove(position);
        state.state.store().ledger.push((reservation, usage));
        Ok(())
    }
    async fn record_call(&self, state: &mut Self::State, record: CallRecord) -> Result<(), Error> {
        state.state.run.calls.push(record);
        Ok(())
    }
    fn work(&self, state: &Self::State) -> Arc<Coordinator<MemoryStore>> {
        state.state.store().work.clone()
    }
    async fn deliver(&self, state: &mut Self::State, text: String) -> Result<(), Error> {
        state.state.run.deliveries.push(text);
        Ok(())
    }
}

/// One response a [`ScriptedEngine`] returns. A text ends the model's message; a reasoning
/// delta precedes the response after it; a batch of tool calls runs through the request's
/// executor before the next response; a wait sleeps on the engine's clock before the next
/// event.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptedResponse {
    Text(String),
    Reasoning(String),
    ToolCalls(Vec<EngineLocalToolCall>),
    Wait(Duration),
}

/// One item of a scripted stream.
enum Item {
    Event(Box<Result<EngineTextStreamEvent, Failure>>),
    Wait(Duration),
    /// The end of a scripted provider request, which read and wrote this usage.
    Report(Usage),
}
fn event(event: Result<EngineTextStreamEvent, Failure>) -> Item {
    Item::Event(Box::new(event))
}

/// An [`EngineAdapter`] that returns scripted responses in order and counts a request's
/// input tokens as the words of its messages. Each scripted text or batch of tool calls is
/// one provider request, and the stream reports each as an engine the model registry
/// builds does.
pub struct ScriptedEngine {
    clock: Arc<dyn Clock>,
    script: Mutex<VecDeque<ScriptedResponse>>,
}
impl ScriptedEngine {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            script: Mutex::default(),
        }
    }
    /// Appends responses to the script.
    pub fn extend(&self, responses: impl IntoIterator<Item = ScriptedResponse>) {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(responses);
    }
    /// The responses not yet returned.
    pub fn remaining(&self) -> usize {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
    fn take(&self) -> Option<ScriptedResponse> {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
    /// The words of the request's messages: the scripted engine's token count.
    pub fn words(request: &EngineTextStreamRequest) -> u64 {
        request
            .shared
            .messages
            .iter()
            .map(|message| message.text_content().split_whitespace().count() as u64)
            .sum()
    }
    fn now(&self) -> String {
        battersea_model::clock::rfc3339(utc_now(self.clock.as_ref()))
    }
}

#[async_trait]
impl EngineAdapter for ScriptedEngine {
    fn describe_debug_context(&self) -> EngineAdapterDebugContext {
        EngineAdapterDebugContext {
            provider: "reference".into(),
            backend: "scripted".into(),
            model: "scripted".into(),
            sdk: "battersea-kit-conversation".into(),
            base_url: None,
            timeout_ms: None,
            max_retries: None,
        }
    }
    async fn count_tokens(&self, request: EngineTextStreamRequest) -> Result<Usage, Failure> {
        Ok(Usage::input(Self::words(&request)))
    }
    async fn stream_text(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<EngineTextStream, Failure> {
        let input = Self::words(&request);
        // Events already produced, tool evidence among them, reach the caller before an
        // error ends the stream.
        let mut items: Vec<Item> = vec![];
        let mut produced = false;
        let mut open = false;
        let mut round = 0u32;
        loop {
            let Some(response) = self.take() else {
                let error = Failure::new(
                    "reference",
                    "The script has no response left.",
                    ErrorKind::Mock,
                );
                if !produced {
                    return Err(error);
                }
                items.push(event(Err(error)));
                break;
            };
            if let ScriptedResponse::Wait(duration) = response {
                items.push(Item::Wait(duration));
                continue;
            }
            if !open {
                items.push(event(Ok(EngineTextStreamEvent::MessageStart {
                    turn_index: round,
                })));
                open = true;
            }
            match response {
                ScriptedResponse::Wait(_) => unreachable!("waits are queued above"),
                ScriptedResponse::Reasoning(text) => {
                    produced = true;
                    items.push(event(Ok(EngineTextStreamEvent::ReasoningDelta { text })));
                }
                ScriptedResponse::Text(text) => {
                    let output = text.split_whitespace().count() as u64;
                    items.push(event(Ok(EngineTextStreamEvent::TextDelta { text })));
                    items.push(Item::Report(Usage {
                        output_tokens: Some(output),
                        ..Usage::input(input)
                    }));
                    items.push(event(Ok(EngineTextStreamEvent::MessageStop {
                        class: StopClass::Complete,
                        native: Value::Null,
                    })));
                    break;
                }
                ScriptedResponse::ToolCalls(calls) => {
                    if round as usize >= request.max_tool_rounds {
                        let error = Failure::new(
                            "reference",
                            "The script asks for more tool rounds than the request allows.",
                            ErrorKind::Request,
                        )
                        .with_tool_code(ToolCode::ToolRoundsExceeded);
                        if !produced {
                            return Err(error);
                        }
                        items.push(event(Err(error)));
                        break;
                    }
                    produced = true;
                    // The request that asked for the calls ends before they run.
                    items.push(Item::Report(Usage {
                        output_tokens: Some(0),
                        ..Usage::input(input)
                    }));
                    for call in calls {
                        items.push(event(Ok(EngineTextStreamEvent::ToolCallStarted {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                            started_at: self.now(),
                        })));
                        let result = match &request.local_tool_executor {
                            Some(executor) => executor.call(call.clone()).await,
                            None => Err(Failure::new(
                                "reference",
                                "Tool has no executor.",
                                ErrorKind::InvalidRequest,
                            )),
                        };
                        // An executor's own evidence stands; a failure without any is
                        // uncertain, as the model crate's tool loop records it.
                        let evidence = match &result {
                            Ok(_) => ToolCallEvidence {
                                call_id: call.id.clone(),
                                tool_name: call.name.clone(),
                                outcome: ToolCallOutcome::Completed,
                                request_id: None,
                            },
                            Err(error) => {
                                error.tool_call.as_deref().cloned().unwrap_or_else(|| {
                                    ToolCallEvidence {
                                        call_id: call.id.clone(),
                                        tool_name: call.name.clone(),
                                        outcome: ToolCallOutcome::Uncertain,
                                        request_id: error
                                            .exchange
                                            .request_id
                                            .as_deref()
                                            .map(String::from),
                                    }
                                })
                            }
                        };
                        items.push(event(Ok(match result {
                            Ok(result) => EngineTextStreamEvent::ToolCallCompleted {
                                id: call.id,
                                name: call.name,
                                ok: !result.is_error(),
                                result: result.provider_content().unwrap_or(Value::Null),
                                failure: None,
                                tool_result: Some(Box::new(result)),
                                tool_call: Some(evidence),
                                finished_at: self.now(),
                            },
                            Err(error) => EngineTextStreamEvent::ToolCallCompleted {
                                id: call.id,
                                name: call.name,
                                ok: false,
                                result: Value::Null,
                                failure: Some(error),
                                tool_result: None,
                                tool_call: Some(evidence),
                                finished_at: self.now(),
                            },
                        })));
                    }
                    items.push(event(Ok(EngineTextStreamEvent::MessageStop {
                        class: StopClass::ToolUse,
                        native: Value::Null,
                    })));
                    open = false;
                    round += 1;
                }
            }
        }
        let clock = self.clock.clone();
        let timer = TimingRecorder::start(clock.clone());
        Ok(Box::pin(stream::unfold(
            (VecDeque::from(items), clock, timer),
            |(mut items, clock, timer)| async move {
                loop {
                    match items.pop_front()? {
                        Item::Wait(duration) => sleep(clock.as_ref(), duration).await,
                        Item::Event(event) => return Some((*event, (items, clock, timer))),
                        Item::Report(usage) => {
                            // The scripted engine is admitted by no registry, so it names
                            // the origin of its own reports.
                            let report = battersea_model::CallReport {
                                origin: Origin {
                                    operation: Some("stream_text".into()),
                                    provider: Some("reference".into()),
                                    backend: Some("scripted".into()),
                                    model: Some("scripted".into()),
                                },
                                ..timer.report(report::accepted(1), usage)
                            };
                            // The next request's time starts where this one's ends.
                            let timer = TimingRecorder::start(clock.clone());
                            let event = EngineTextStreamEvent::Report {
                                report: Box::new(report),
                            };
                            return Some((Ok(event), (items, clock, timer)));
                        }
                    }
                }
            },
        )))
    }
}

#[cfg(feature = "conformance")]
#[async_trait]
impl crate::conformance::Probe for ReferenceHost<State> {
    fn extension(&self) -> Extension {
        Value::Null
    }
    async fn seed(
        &self,
        state: &mut Self::State,
        transcript: TranscriptId,
        turns: Vec<Turn<Extension>>,
        summary: Option<Summary<Extension>>,
    ) -> Result<(), Error> {
        let mut store = state.state.store();
        for id in turns.iter().filter_map(|turn| turn.id.as_ref()) {
            store.reserve(id.as_str());
        }
        let turns = turns
            .into_iter()
            .map(|mut turn| {
                if turn.id.is_none() {
                    turn.id = Some(TurnId(format!("turn-{}", store.next())));
                }
                turn
            })
            .collect();
        store
            .transcripts
            .insert(transcript, Transcript { turns, summary });
        Ok(())
    }
    async fn script(
        &self,
        state: &mut Self::State,
        responses: Vec<ScriptedResponse>,
    ) -> Result<(), Error> {
        state.state.engine().extend(responses);
        Ok(())
    }
    async fn offer_tools(&self, state: &mut Self::State, plan: ToolPlan) -> Result<(), Error> {
        state.state.store().tools = plan;
        Ok(())
    }
    async fn snapshot(
        &self,
        state: &Self::State,
    ) -> Result<crate::conformance::Snapshot<Extension>, Error> {
        let store = state.state.store();
        Ok(crate::conformance::Snapshot {
            transcripts: store
                .transcripts
                .iter()
                .map(|(id, held)| {
                    (
                        id.clone(),
                        crate::conformance::TranscriptSnapshot {
                            turns: held.turns.clone(),
                            summary: held.summary.clone(),
                        },
                    )
                })
                .collect(),
            staged: state.state.run.staged.clone(),
            calls: state.state.run.calls.clone(),
            reservations: state.state.run.reservations.clone(),
            deliveries: state.state.run.deliveries.clone(),
        })
    }
}
