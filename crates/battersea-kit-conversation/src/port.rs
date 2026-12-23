//! Copyright (c) Scott A Dixon
//!
//! The port: what an application supplies for the kit's handlers, in the kit's terms.
use crate::{
    CallRecord, Memory, Revision, RunState, Summary, ToolPlan, TranscriptId, Turn, TurnId,
};
use async_trait::async_trait;
use battersea_model::{Clock, EngineAdapter, Reservation, Usage};
use battersea_runtime::Error;
use battersea_runtime::ExecutionHost;
use battersea_work::Coordinator;
use serde::{de::DeserializeOwned, Serialize};
use std::sync::Arc;

/// The application's transcript, memory, model, tools, spend, work and output, reached
/// by the kit's handlers. `contracts/kit-conversation.md` states each operation's contract.
#[async_trait]
pub trait Port: ExecutionHost {
    /// What the application adds to the kit's records. A record the kit creates carries the
    /// default; the port replaces it when it stages, writes or applies the record.
    type Extension: Serialize + DeserializeOwned + Clone + Default + Send + Sync + 'static;
    /// The store the application keeps the coordinator's entries in.
    type Work: battersea_work::Store + 'static;
    /// The kit's state in the run.
    fn run_state(state: &mut Self::State) -> &mut RunState<Self::Extension>;
    /// The clock the kit's records and timers read.
    fn clock(&self) -> Arc<dyn Clock>;

    /// The transcript's committed turns, in order.
    async fn turns(
        &self,
        state: &Self::State,
        transcript: &TranscriptId,
    ) -> Result<Vec<Turn<Self::Extension>>, Error>;
    /// Stages `turn` on the run's transcript for the application to commit, assigning its
    /// `id` and `created_at`.
    async fn stage(
        &self,
        state: &mut Self::State,
        turn: Turn<Self::Extension>,
    ) -> Result<TurnId, Error>;
    /// Replaces a committed turn's content and counts the revision.
    async fn revise(
        &self,
        state: &mut Self::State,
        revision: Revision<Self::Extension>,
    ) -> Result<(), Error>;

    /// The transcript's latest summary and the turns after it.
    async fn memory(
        &self,
        state: &Self::State,
        transcript: &TranscriptId,
    ) -> Result<Memory<Self::Extension>, Error>;
    /// Writes `summary` as the run's transcript's memory.
    async fn write_summary(
        &self,
        state: &mut Self::State,
        summary: Summary<Self::Extension>,
    ) -> Result<(), Error>;

    /// The model `node` calls. The kit reads a call's usage from the reports the engine's
    /// stream carries, which an engine the model registry builds emits.
    fn engine(&self, state: &Self::State, node: &str) -> Result<Arc<dyn EngineAdapter>, Error>;
    /// The tools `node` offers the model.
    fn tool_plan(&self, state: &Self::State, node: &str) -> Result<ToolPlan, Error>;
    /// Sets spend aside for a call, estimated as the input tokens counted for it and the
    /// output tokens it may write; a refusal is `conversation.spend_refused`.
    async fn reserve(
        &self,
        state: &mut Self::State,
        node: &str,
        estimate: Usage,
    ) -> Result<Reservation, Error>;
    /// Settles a reservation with the usage the call's reports state together.
    async fn settle(
        &self,
        state: &mut Self::State,
        reservation: Reservation,
        usage: Usage,
    ) -> Result<(), Error>;
    async fn record_call(&self, state: &mut Self::State, record: CallRecord) -> Result<(), Error>;

    /// The coordinator that holds the kit's passes, `compaction::PASS` and
    /// `compaction::REFINEMENT_PASS`.
    fn work(&self, state: &Self::State) -> Arc<Coordinator<Self::Work>>;

    /// Delivers `text` to the application as the run's output.
    async fn deliver(&self, state: &mut Self::State, text: String) -> Result<(), Error>;
}
