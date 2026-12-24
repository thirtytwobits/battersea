//! Copyright (c) Scott A Dixon
//!
//! The port: what an application supplies for the kit's handlers, in the kit's terms.
use crate::{Item, Neighbour, RunState, Stored};
use async_trait::async_trait;
use battersea_kit::Host;
use battersea_model::{EmbeddingAdapter, EmbeddingModel};
use battersea_runtime::Error;
use battersea_work::{ScopeId, SubjectId};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::Arc;

/// The application's texts, embedding model and vector store, reached by the kit's handlers
/// beside the coordinator and spend of [`Host`]. The coordinator holds the kit's pass,
/// `pass::PASS`. `contracts/kit-embedding.md` states each operation's contract.
#[async_trait]
pub trait Port: Host {
    /// What the application adds to the kit's records. A record the kit creates carries the
    /// default; a vector carries the extension of the item it was made from.
    type Extension: Serialize + DeserializeOwned + Clone + Default + Send + Sync + 'static;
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
}
