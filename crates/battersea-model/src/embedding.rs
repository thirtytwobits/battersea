//! Copyright (c) Scott A Dixon
//!
//! The embeddings interface: a batch of texts in, one vector for each text out.
//! `contracts/embeddings.md` states its contract.
use crate::{CallReport, ErrorKind, Failure, Usage};
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The model an embedding adapter runs. A host stores it beside the vectors the adapter
/// returns: vectors stored under another `EmbeddingModel` came from another model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingModel {
    /// The provider that runs the model.
    pub provider: String,
    /// The model's identifier, as its provider names it.
    pub id: String,
    /// The number of components in each vector.
    pub dimension: usize,
}

/// An embedding backend a host configures: which provider runs it and what bounds its calls.
/// `ProviderRegistry::create_embedding` makes its adapter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingBackendConfig {
    /// The backend's name in the host's configuration. Reports and failures state it.
    pub id: String,
    /// The registered provider that makes the backend's adapter.
    pub provider: String,
    /// The deadline of one call, in milliseconds on the host's clock; `None` is unbounded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// What the provider needs to open its model. Each provider states the options it reads.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, serde_json::Value>,
}

/// Defines the behaviour every embedding backend must implement.
// async-trait adds must_use to boxed futures, which already carry it.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait EmbeddingAdapter: Send + Sync {
    /// The model the adapter runs.
    fn model(&self) -> &EmbeddingModel;
    /// The most texts one call to [`embed`](Self::embed) takes; `None` is unbounded. A caller
    /// with more texts makes several calls.
    fn batch_limit(&self) -> Option<usize> {
        None
    }
    /// What the model reads for `texts` in one call to [`embed`](Self::embed): the count
    /// the provider's tokeniser gives, or the adapter's estimate where the provider has none
    /// to ask. A caller reads it to budget a call before making it.
    async fn count_tokens(&self, texts: &[String]) -> Result<Usage, Failure>;
    /// One vector for each of `texts`, in the order given, each of the model's dimension,
    /// with the call's report. The same text gives the same vector on every call.
    async fn embed(&self, texts: &[String]) -> Result<Embedded, Failure>;
}

/// What one call to [`EmbeddingAdapter::embed`] returns.
#[derive(Debug, Clone, PartialEq)]
pub struct Embedded {
    /// One vector for each text, in the order the texts were given.
    pub vectors: Vec<Vec<f32>>,
    /// The call's exchange, usage and timing. The registry that admitted the adapter names
    /// the report's origin.
    pub report: CallReport,
}

/// Checks what an adapter of `model` returned for `texts` texts: one vector for each text,
/// each of the model's dimension and of finite components. An adapter checks its result
/// before returning it; a batch that fails is an invalid response of the model's provider.
pub fn check_embeddings(
    model: &EmbeddingModel,
    texts: usize,
    vectors: &[Vec<f32>],
) -> Result<(), Failure> {
    let invalid =
        |message| Failure::new(model.provider.clone(), message, ErrorKind::InvalidResponse);
    if vectors.len() != texts {
        return Err(
            invalid("Embedding batch does not hold one vector for each text.")
                .with_context("texts", texts)
                .with_context("vectors", vectors.len()),
        );
    }
    for (index, vector) in vectors.iter().enumerate() {
        if vector.len() != model.dimension {
            return Err(invalid("Embedding vector is not of the model's dimension.")
                .with_context("index", index)
                .with_context("dimension", model.dimension)
                .with_context("components", vector.len()));
        }
        if vector.iter().any(|component| !component.is_finite()) {
            return Err(
                invalid("Embedding vector has a component that is not finite.")
                    .with_context("index", index),
            );
        }
    }
    Ok(())
}
