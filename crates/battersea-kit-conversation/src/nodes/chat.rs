//! Copyright (c) Scott A Dixon
//!
//! `conversation.chat`: one model call. The handler builds the request, checks the budget,
//! reserves spend and registers the stream with the driver; the stream maps the engine's
//! events to deltas and ends with one completion event, which the handler applies: it
//! publishes the reply, the status and the tool rounds, settles the reservation and records
//! the call.
use super::{
    messages as messages_of, now, provider_failed, request, text_of, token, turns_of, unsigned,
};
use crate::{codes, CallOutcome, CallRecord, CallStatus, Port, ToolCall, ToolRound, Turn};
use async_trait::async_trait;
use battersea_flow::{FlowNode, FlowNodeDefinition};
use battersea_model::{
    engine::EngineChatParameters, CallReport, EngineTextStream, EngineTextStreamEvent, ErrorKind,
    Failure, Message, Role, ToolCallEvidence, ToolCode, Usage,
};
use battersea_runtime::{Error, NodeHandler, ProviderEvent, Token};
use futures_util::{stream, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use tokio_util::sync::CancellationToken;

pub struct ChatHandler;

/// What the stream reports when it ends: the driver hands it to the handler as the
/// provider's last event.
#[derive(Debug, Serialize, Deserialize)]
struct Completion {
    text: String,
    rounds: Vec<ToolRound>,
    /// The report of each provider request the call made, in order.
    reports: Vec<CallReport>,
    stop_reason: Option<String>,
    started_at: u64,
    failure: Option<Failure>,
}

/// The stream's accumulation.
struct Progress {
    stream: EngineTextStream,
    text: String,
    rounds: Vec<ToolRound>,
    /// The tool calls of the round in progress.
    open: Vec<ToolCall>,
    /// The report of each provider request so far.
    reports: Vec<CallReport>,
    stop_reason: Option<String>,
    started_at: u64,
    done: bool,
}
impl Progress {
    /// Closes the round in progress, if it holds a call.
    fn flush_round(&mut self) {
        if !self.open.is_empty() {
            let round = self.rounds.len() as u32;
            self.rounds.push(ToolRound {
                round,
                calls: std::mem::take(&mut self.open),
            });
        }
    }
    /// Attaches `evidence` to the call it names, in the round in progress or a closed one;
    /// a call the stream never started is added to the round in progress.
    fn attest(&mut self, evidence: &ToolCallEvidence) {
        let call = self
            .open
            .iter_mut()
            .chain(
                self.rounds
                    .iter_mut()
                    .flat_map(|round| round.calls.iter_mut()),
            )
            .find(|call| call.id == evidence.call_id);
        match call {
            Some(call) => call.evidence = Some(evidence.clone()),
            None => self.open.push(ToolCall {
                id: evidence.call_id.clone(),
                name: evidence.tool_name.clone(),
                arguments: Value::Null,
                ok: false,
                result: Value::Null,
                evidence: Some(evidence.clone()),
            }),
        }
    }
    fn completion(&mut self, failure: Option<Failure>) -> ProviderEvent {
        self.done = true;
        if let Some(evidence) = failure
            .as_ref()
            .and_then(|error| error.tool_call.as_deref())
        {
            self.attest(evidence);
        }
        self.flush_round();
        let completion = Completion {
            text: std::mem::take(&mut self.text),
            rounds: std::mem::take(&mut self.rounds),
            reports: std::mem::take(&mut self.reports),
            stop_reason: self.stop_reason.take(),
            started_at: self.started_at,
            failure,
        };
        ProviderEvent::Data {
            value: serde_json::to_value(completion).expect("a completion serialises"),
        }
    }
}

fn raw(port: &str, text: String) -> ProviderEvent {
    ProviderEvent::Token {
        port: port.into(),
        value: Token {
            token_type: "chat.raw".into(),
            value: Value::String(text),
        },
    }
}

/// The engine's events as the driver's: each text and reasoning delta on its port, tool
/// events accumulated, and one completion event last.
fn provider_events(
    stream: EngineTextStream,
    started_at: u64,
) -> impl Stream<Item = ProviderEvent> + Send + 'static {
    let progress = Progress {
        stream,
        text: String::new(),
        rounds: vec![],
        open: vec![],
        reports: Vec::new(),
        stop_reason: None,
        started_at,
        done: false,
    };
    stream::unfold(progress, |progress| async move {
        let mut progress = progress;
        if progress.done {
            return None;
        }
        loop {
            let event = match progress.stream.next().await {
                None => progress.completion(None),
                Some(Err(error)) => progress.completion(Some(error)),
                Some(Ok(EngineTextStreamEvent::TextDelta { text })) => {
                    progress.text.push_str(&text);
                    raw("text", text)
                }
                Some(Ok(EngineTextStreamEvent::ReasoningDelta { text })) => raw("reasoning", text),
                Some(Ok(event)) => {
                    match event {
                        EngineTextStreamEvent::ToolCallStarted {
                            id,
                            name,
                            arguments,
                            ..
                        } => progress.open.push(ToolCall {
                            id,
                            name,
                            arguments,
                            ok: false,
                            result: Value::Null,
                            evidence: None,
                        }),
                        EngineTextStreamEvent::ToolCallCompleted {
                            id,
                            name,
                            ok,
                            result,
                            tool_call,
                            ..
                        } => match progress.open.iter_mut().find(|call| call.id == id) {
                            Some(call) => {
                                call.ok = ok;
                                call.result = result;
                                call.evidence = tool_call;
                            }
                            None => progress.open.push(ToolCall {
                                id,
                                name,
                                arguments: Value::Null,
                                ok,
                                result,
                                evidence: tool_call,
                            }),
                        },
                        EngineTextStreamEvent::MessageStop { class, .. } => {
                            progress.flush_round();
                            progress.stop_reason = Some(class.as_str().into());
                        }
                        EngineTextStreamEvent::MessageStart { .. } => progress.flush_round(),
                        EngineTextStreamEvent::Report { report } => progress.reports.push(*report),
                        // The engine's report states what its announcements announced.
                        EngineTextStreamEvent::TokenUsage { .. }
                        | EngineTextStreamEvent::ContentBlock { .. }
                        | EngineTextStreamEvent::ResponseOpened { .. }
                        | EngineTextStreamEvent::RequestFinished { .. }
                        | EngineTextStreamEvent::StructuredOutput { .. }
                        | EngineTextStreamEvent::TextDelta { .. }
                        | EngineTextStreamEvent::ReasoningDelta { .. } => {}
                    }
                    continue;
                }
            };
            return Some((event, progress));
        }
    })
}

/// Settles the node's open reservation, if any, and records the call.
async fn record_call<H: Port>(
    host: &H,
    runtime: &mut H::State,
    node: &str,
    status: CallStatus,
    reports: Vec<CallReport>,
    started_at: u64,
) -> Result<(), Error> {
    let reservation = H::run_state(runtime)
        .reservations
        .iter()
        .find(|reservation| reservation.node == node)
        .cloned();
    // The reservation stays open in the run state until the host has settled it.
    if let Some(reservation) = &reservation {
        host.settle(runtime, reservation.clone(), status.usage.clone())
            .await?;
        H::run_state(runtime)
            .reservations
            .retain(|open| open.id != reservation.id);
    }
    let finished_at = now(host)?;
    host.record_call(
        runtime,
        CallRecord {
            node: node.into(),
            status,
            reports,
            reservation,
            started_at,
            finished_at,
        },
    )
    .await
}

/// Sets `chat`'s round limit to `parameter`, capped by `cap` where the plan sets one, and
/// returns the limit the adapters accept: `parameter` normalised to their range of 1 to 32.
fn tool_rounds(chat: &mut EngineChatParameters, parameter: u64, cap: usize) -> usize {
    let mut rounds = u32::try_from(parameter).unwrap_or(u32::MAX);
    if cap > 0 {
        rounds = rounds.min(u32::try_from(cap).unwrap_or(u32::MAX));
    }
    chat.max_tool_rounds = rounds;
    let rounds = chat.max_tool_rounds();
    chat.max_tool_rounds = rounds as u32;
    rounds
}

#[async_trait]
impl<H: Port> NodeHandler<H> for ChatHandler {
    fn handler_id(&self) -> &'static str {
        "conversation.chat"
    }
    async fn execute_node(
        &self,
        host: &H,
        runtime: &mut H::State,
        node: &FlowNode,
        definition: &FlowNodeDefinition,
        _values: Option<&HashMap<String, Value>>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let connected: HashSet<String> = host
            .connected_input_ports(runtime, &node.id)
            .into_iter()
            .collect();
        let mut messages = vec![];
        if connected.contains("system") {
            let system = text_of(&*host.take_flow_input_token(runtime, &node.id, "system")?)?;
            if !system.trim().is_empty() {
                messages.push(Message::text(Role::System, system));
            }
        }
        if connected.contains("history") {
            let history: Vec<Turn<H::Extension>> =
                turns_of(&*host.take_flow_input_token(runtime, &node.id, "history")?)?;
            messages.extend(messages_of(&history));
        }
        let prompt = text_of(&*host.take_flow_input_token(runtime, &node.id, "prompt")?)?;
        messages.push(Message::text(Role::User, prompt));

        let budget = unsigned(node, definition, "budget").unwrap_or(8000);
        let max_output_tokens = unsigned(node, definition, "max_output_tokens").unwrap_or(1024);
        let plan = host.tool_plan(runtime, &node.id)?;
        let mut chat = EngineChatParameters::neutral();
        chat.max_output_tokens = Some(u32::try_from(max_output_tokens).unwrap_or(u32::MAX));
        let rounds = tool_rounds(
            &mut chat,
            unsigned(node, definition, "max_tool_rounds").unwrap_or(4),
            plan.max_rounds,
        );
        let request = request(messages, chat, &plan, rounds);
        let engine = host.engine(runtime, &node.id)?;
        let started_at = now(host)?;

        let input_tokens = match engine.count_tokens(request.clone()).await {
            Ok(usage) => super::counted(usage),
            Err(error) => Err(error),
        }
        .map_err(|error| provider_failed(&error))?;
        if input_tokens > budget {
            let status = CallStatus {
                outcome: CallOutcome::OverBudget,
                stop_reason: None,
                usage: Usage::input(input_tokens),
                rounds: 0,
            };
            record_call(
                host,
                runtime,
                &node.id,
                status.clone(),
                Vec::new(),
                started_at,
            )
            .await?;
            host.emit_flow_token(
                runtime,
                &node.id,
                "status",
                token("conversation.call_status", &status)?,
                cancel,
            )
            .await?;
            host.emit_flow_signal(runtime, node, "over_budget").await?;
            return Err(Error::recoverable(
                codes::OVER_BUDGET,
                battersea_model::Failure::from("Input tokens exceed the budget.")
                    .with_context("inputTokens", input_tokens)
                    .with_context("budget", budget),
            ));
        }
        let estimate = Usage {
            input_tokens: Some(input_tokens),
            output_tokens: Some(max_output_tokens),
            ..Usage::default()
        };
        let reservation = host.reserve(runtime, &node.id, estimate).await?;
        H::run_state(runtime).reservations.push(reservation);
        match engine.stream_text(request).await {
            Ok(stream) => {
                host.start_provider(runtime, &node.id, provider_events(stream, started_at))
                    .await
            }
            Err(error) => {
                let status = CallStatus {
                    outcome: CallOutcome::Failed,
                    stop_reason: None,
                    usage: Usage::default(),
                    rounds: 0,
                };
                record_call(
                    host,
                    runtime,
                    &node.id,
                    status.clone(),
                    Vec::new(),
                    started_at,
                )
                .await?;
                host.emit_flow_token(
                    runtime,
                    &node.id,
                    "status",
                    token("conversation.call_status", &status)?,
                    cancel,
                )
                .await?;
                Err(provider_failed(&error))
            }
        }
    }
    async fn receive_provider_event(
        &self,
        host: &H,
        runtime: &mut H::State,
        node: &FlowNode,
        _definition: &FlowNodeDefinition,
        value: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let completion: Completion = serde_json::from_value(value.clone()).map_err(|error| {
            Error::internal(
                battersea_model::Failure::from("The chat completion is malformed.")
                    .caused_by(&error),
            )
        })?;
        let (outcome, failure) = match &completion.failure {
            None => (CallOutcome::Completed, None),
            Some(error) if error.tool_code == Some(ToolCode::ToolRoundsExceeded) => {
                (CallOutcome::Failed, Some(codes::TOOL_ROUNDS_EXHAUSTED))
            }
            Some(error) if error.kind == ErrorKind::Cancelled => {
                (CallOutcome::Cancelled, Some(codes::PROVIDER_FAILED))
            }
            Some(_) => (CallOutcome::Failed, Some(codes::PROVIDER_FAILED)),
        };
        let status = CallStatus {
            outcome,
            stop_reason: completion.stop_reason.clone(),
            usage: Usage::sum(completion.reports.iter().map(|report| &report.usage)),
            rounds: completion.rounds.len() as u32,
        };
        record_call(
            host,
            runtime,
            &node.id,
            status.clone(),
            completion.reports,
            completion.started_at,
        )
        .await?;
        if failure.is_none() {
            let reply = Turn::text(Role::Assistant, completion.text, H::Extension::default());
            host.emit_flow_token(
                runtime,
                &node.id,
                "reply",
                token("conversation.turn", &reply)?,
                cancel,
            )
            .await?;
        }
        host.emit_flow_token(
            runtime,
            &node.id,
            "status",
            token("conversation.call_status", &status)?,
            cancel,
        )
        .await?;
        host.emit_flow_token(
            runtime,
            &node.id,
            "tool_rounds",
            token("conversation.tool_rounds", &completion.rounds)?,
            cancel,
        )
        .await?;
        match (failure, completion.failure) {
            (Some(code), Some(error)) => Err(Error::recoverable(code, error)),
            _ => host.emit_flow_signal(runtime, node, "completed").await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use battersea_model::{Failure, ToolCallOutcome};
    use serde_json::json;

    /// The completion the stream of `events` ends with.
    async fn completion_of(
        events: Vec<Result<EngineTextStreamEvent, Failure>>,
    ) -> (Vec<ProviderEvent>, Completion) {
        let mut events = provider_events(Box::pin(stream::iter(events)), 7)
            .collect::<Vec<_>>()
            .await;
        let last = events.pop().expect("a completion event");
        let ProviderEvent::Data { value } = last else {
            panic!("the stream ends with its completion, not {last:?}");
        };
        (events, serde_json::from_value(value).expect("a completion"))
    }

    /// The report of a provider request that read `input` tokens and wrote `output`.
    fn reported(input: u64, output: u64) -> EngineTextStreamEvent {
        let clock = std::sync::Arc::new(battersea_model::ManualClock::new(0));
        EngineTextStreamEvent::Report {
            report: Box::new(battersea_model::TimingRecorder::start(clock).report(
                battersea_model::report::accepted(1),
                Usage {
                    output_tokens: Some(output),
                    ..Usage::input(input)
                },
            )),
        }
    }

    fn started(id: &str) -> EngineTextStreamEvent {
        EngineTextStreamEvent::ToolCallStarted {
            id: id.into(),
            name: "echo".into(),
            arguments: json!({}),
            started_at: String::new(),
        }
    }

    #[test]
    fn the_round_limit_is_capped_by_the_plan_and_normalised_to_the_adapters_range() {
        let mut chat = EngineChatParameters::neutral();
        assert_eq!(tool_rounds(&mut chat, 4, 0), 4);
        assert_eq!(tool_rounds(&mut chat, 4, 2), 2);
        assert_eq!(tool_rounds(&mut chat, 0, 0), 1);
        assert_eq!(tool_rounds(&mut chat, 100, 0), 32);
        assert_eq!(chat.max_tool_rounds, 32);
    }

    #[tokio::test]
    async fn the_completion_holds_the_report_of_each_provider_request() {
        let (deltas, completion) = completion_of(vec![
            Ok(EngineTextStreamEvent::MessageStart { turn_index: 0 }),
            // An announcement is the engine's to fold into its report.
            Ok(EngineTextStreamEvent::TokenUsage {
                usage: Usage::input(999),
            }),
            Ok(EngineTextStreamEvent::TextDelta { text: "Hel".into() }),
            Ok(EngineTextStreamEvent::TextDelta { text: "lo".into() }),
            Ok(reported(10, 5)),
            Ok(EngineTextStreamEvent::MessageStart { turn_index: 1 }),
            Ok(reported(4, 2)),
            Ok(EngineTextStreamEvent::MessageStop {
                class: battersea_model::StopClass::Complete,
                native: Value::Null,
            }),
        ])
        .await;
        assert_eq!(deltas.len(), 2);
        assert_eq!(completion.text, "Hello");
        let usage: Vec<_> = completion
            .reports
            .iter()
            .map(|report| (report.usage.input_tokens, report.usage.output_tokens))
            .collect();
        assert_eq!(usage, [(Some(10), Some(5)), (Some(4), Some(2))]);
        assert_eq!(completion.stop_reason.as_deref(), Some("complete"));
        assert!(completion.failure.is_none());
    }

    #[tokio::test]
    async fn tool_rounds_close_at_the_next_message_and_at_a_failed_end() {
        let mut error = Failure::new("test", "rounds", ErrorKind::Request)
            .with_tool_code(ToolCode::ToolRoundsExceeded);
        error.tool_call = Some(Box::new(ToolCallEvidence {
            call_id: "call-2".into(),
            tool_name: "echo".into(),
            outcome: ToolCallOutcome::Uncertain,
            request_id: None,
        }));
        let (_, completion) = completion_of(vec![
            Ok(EngineTextStreamEvent::MessageStart { turn_index: 0 }),
            Ok(started("call-1")),
            Ok(EngineTextStreamEvent::ToolCallCompleted {
                id: "call-1".into(),
                name: "echo".into(),
                ok: true,
                result: json!(1),
                failure: None,
                tool_result: None,
                tool_call: None,
                finished_at: String::new(),
            }),
            Ok(EngineTextStreamEvent::MessageStart { turn_index: 1 }),
            Ok(started("call-2")),
            Err(error),
        ])
        .await;
        assert_eq!(completion.rounds.len(), 2);
        assert_eq!(completion.rounds[0].calls[0].id, "call-1");
        assert!(completion.rounds[0].calls[0].ok);
        assert_eq!(completion.rounds[1].round, 1);
        assert_eq!(completion.rounds[1].calls[0].id, "call-2");
        assert_eq!(
            completion.rounds[1].calls[0]
                .evidence
                .as_ref()
                .map(|evidence| evidence.outcome),
            Some(ToolCallOutcome::Uncertain)
        );
        assert_eq!(
            completion.failure.and_then(|error| error.tool_code),
            Some(ToolCode::ToolRoundsExceeded)
        );
    }
}
