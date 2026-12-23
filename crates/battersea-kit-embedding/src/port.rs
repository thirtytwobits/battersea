//! Copyright (c) Scott A Dixon
//!
//! The port: what an application supplies for the kit's handlers, in the kit's terms.
use crate::{Item, Neighbour, Reservation, RunState, SpendEstimate, Stored};
use async_trait::async_trait;
use battersea_model::{EmbeddingAdapter, EmbeddingModel};
use battersea_runtime::Error;
use battersea_runtime::ExecutionHost;
use battersea_work::{Coordinator, ScopeId, SubjectId};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::Arc;

/// The application's texts, embedding model, spend, vector store and work, reached by the
/// kit's handlers. `contracts/kit-embedding.md` states each operation's contract.
#[async_trait]
pub trait Port: ExecutionHost {
    /// What the application adds to the kit's records. A record the kit creates carries the
    /// default; a vector carries the extension of the item it was made from.
    type Extension: Serialize + DeserializeOwned + Clone + Default + Send + Sync + 'static;
    /// The store the application keeps the coordinator's entries in.
    type Work: battersea_work::Store + 'static;
    /// The kit's state in the run.
    fn run_state(state: &mut Self::State) -> &mut RunState<Self::Extension>;

    /// The texts of `subjects` in `scope`, one item for each subject in the order given. A
    /// subject the application holds no text for is `embedding.unknown_subject`.
    async fn items(
        &self,
        state: &Self::State,
        scope: &ScopeId,
        subjects: &[SubjectId],
    ) -> Result<Vec<Item<Self::Extension>>, Error>;

    /// The embedding adapter `node` calls.
    fn embedder(&self, state: &Self::State, node: &str)
        -> Result<Arc<dyn EmbeddingAdapter>, Error>;
    /// Sets spend aside for one call, estimated as its texts and the tokens the adapter
    /// counts for them; a refusal is `embedding.spend_refused`.
    async fn reserve(
        &self,
        state: &mut Self::State,
        node: &str,
        estimate: SpendEstimate,
    ) -> Result<Reservation, Error>;
    /// Settles a reservation with the tokens the call read: those its report states, the
    /// estimate's where the report states none, or none where the call failed.
    async fn settle(
        &self,
        state: &mut Self::State,
        reservation: Reservation,
        tokens: u64,
    ) -> Result<(), Error>;

    /// Stages `vector` in the run's scope for the application to commit. A committed vector
    /// replaces the subject's earlier vector, whatever model made that one.
    async fn stage(
        &self,
        state: &mut Self::State,
        vector: Stored<Self::Extension>,
    ) -> Result<(), Error>;
    /// The committed vectors of `scope` that `model` made, each with its distance from
    /// `vector`: at most `limit` of them, the nearest first. A vector made under another
    /// model identity is never compared. The distance is [`crate::distance`].
    async fn nearest(
        &self,
        state: &Self::State,
        scope: &ScopeId,
        model: &EmbeddingModel,
        vector: &[f32],
        limit: usize,
    ) -> Result<Vec<Neighbour<Self::Extension>>, Error>;

    /// The coordinator that holds the kit's pass, `pass::PASS`.
    fn work(&self, state: &Self::State) -> Arc<Coordinator<Self::Work>>;
}
