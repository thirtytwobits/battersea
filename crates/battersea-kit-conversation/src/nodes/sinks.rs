//! Copyright (c) Scott A Dixon
//!
//! The sinks: output, staging, the compaction request, the memory write and the revision.
//! Each hands what it receives to the port.
use super::{record, text_of, turns_of, unsigned};
use crate::{compaction, Port, Revision, Summary};
use async_trait::async_trait;
use battersea_flow::{catalog::node_definition, FlowNode};
use battersea_runtime::{ExecutionError, NodeHandler, Retained, Token};
use battersea_work::{Cost, PassName, Staged, Trigger};

/// `conversation.output`: delivers text to the application.
pub struct OutputHandler;
/// `conversation.transcript.output`: stages each turn it receives, in delivery order.
pub struct TranscriptOutputHandler;
/// `conversation.compaction.request`: measures the transcript and has the coordinator
/// evaluate the compaction pass.
pub struct CompactionRequestHandler;
/// `conversation.memory.output`: stages the summary against the assignment it names and
/// writes it.
pub struct MemoryOutputHandler;
/// `conversation.refine.output`: stages a revision against the assignment it names and
/// applies it to its committed turn.
pub struct RefinementOutputHandler;

#[async_trait]
impl<H: Port> NodeHandler<H> for OutputHandler {
    fn handler_id(&self) -> &'static str {
        "conversation.output"
    }
    async fn execute_sink(
        &self,
        host: &H,
        runtime: &mut H::State,
        _node: &FlowNode,
        _port: &str,
        value: Retained<Token>,
    ) -> Result<(), H::Error> {
        let text = text_of::<H::Error>(&value)?;
        host.deliver(runtime, text).await
    }
}

#[async_trait]
impl<H: Port> NodeHandler<H> for TranscriptOutputHandler {
    fn handler_id(&self) -> &'static str {
        "conversation.transcript.output"
    }
    async fn execute_sink(
        &self,
        host: &H,
        runtime: &mut H::State,
        _node: &FlowNode,
        _port: &str,
        value: Retained<Token>,
    ) -> Result<(), H::Error> {
        for turn in turns_of::<H::Extension, H::Error>(&value)? {
            host.stage(runtime, turn).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl<H: Port> NodeHandler<H> for CompactionRequestHandler {
    fn handler_id(&self) -> &'static str {
        "conversation.compaction.request"
    }
    async fn execute_sink(
        &self,
        host: &H,
        runtime: &mut H::State,
        node: &FlowNode,
        _port: &str,
        value: Retained<Token>,
    ) -> Result<(), H::Error> {
        let definition = node_definition(&runtime.definitions, node)
            .ok_or_else(|| H::Error::internal("The compaction request lost its definition."))?
            .clone();
        let added = turns_of::<H::Extension, H::Error>(&value)?;
        let transcript = H::run_state(runtime).transcript.clone();
        let mut memory = host.memory(runtime, &transcript).await?;
        memory.turns.extend(added);
        let mut observation = compaction::measure(host, runtime, &node.id, &memory.turns).await?;
        for (measure, parameter) in [
            (compaction::TURNS, "max_turns"),
            (compaction::TOKENS, "max_tokens"),
        ] {
            if let Some(bound) = unsigned(node, &definition, parameter) {
                observation = observation.bound(measure, bound);
            }
        }
        let evidence = host
            .work(runtime)
            .observe(
                &PassName::from(compaction::PASS),
                &compaction::scope(&transcript),
                Trigger::AfterRun,
                &observation,
            )
            .await
            .map_err(compaction::refused::<H::Error>)?;
        let signal = if evidence.is_due() {
            "requested"
        } else {
            "held"
        };
        host.emit_flow_signal(runtime, node, signal).await
    }
}

#[async_trait]
impl<H: Port> NodeHandler<H> for MemoryOutputHandler {
    fn handler_id(&self) -> &'static str {
        "conversation.memory.output"
    }
    async fn execute_sink(
        &self,
        host: &H,
        runtime: &mut H::State,
        _node: &FlowNode,
        _port: &str,
        value: Retained<Token>,
    ) -> Result<(), H::Error> {
        let summary: Summary<H::Extension> = record(&value)?;
        if let Some(assignment) = &summary.assignment {
            let transcript = H::run_state(runtime).transcript.clone();
            let staged = Staged {
                key: compaction::entry(&transcript),
                output: compaction::summary_digest(&summary),
                cost: Cost::default(),
            };
            host.work(runtime)
                .stage(assignment, staged)
                .await
                .map_err(compaction::refused::<H::Error>)?;
        }
        host.write_summary(runtime, summary).await
    }
}

#[async_trait]
impl<H: Port> NodeHandler<H> for RefinementOutputHandler {
    fn handler_id(&self) -> &'static str {
        "conversation.refine.output"
    }
    async fn execute_sink(
        &self,
        host: &H,
        runtime: &mut H::State,
        _node: &FlowNode,
        _port: &str,
        value: Retained<Token>,
    ) -> Result<(), H::Error> {
        let revision: Revision<H::Extension> = record(&value)?;
        if let Some(assignment) = &revision.assignment {
            let transcript = H::run_state(runtime).transcript.clone();
            let staged = Staged {
                key: compaction::refinement(&transcript, &revision.turn),
                output: compaction::revision_digest(&revision).map_err(|error| {
                    H::Error::internal(
                        battersea_model::Failure::from("The revision cannot be serialised.")
                            .caused_by(&error),
                    )
                })?,
                cost: Cost::default(),
            };
            host.work(runtime)
                .stage(assignment, staged)
                .await
                .map_err(compaction::refused::<H::Error>)?;
        }
        host.revise(runtime, revision).await
    }
}
