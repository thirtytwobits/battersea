//! The local embedding provider: a static embedding model run in the host's process.
use async_trait::async_trait;
use battersea_model::{check_embeddings, EmbeddingAdapter, EmbeddingModel, ErrorKind, Failure};
use model2vec_rs::model::StaticModel;
use sha2::{Digest, Sha256};
use std::path::Path;

const PROVIDER: &str = "local";
/// The files of a model directory, in the order the model's identifier digests them.
const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];

/// An [`EmbeddingAdapter`] that runs a Model2Vec static embedding model from files the host
/// supplies. It makes no network call and takes no credential.
pub struct LocalEmbeddingAdapter {
    model: EmbeddingModel,
    runtime: StaticModel,
}
impl LocalEmbeddingAdapter {
    /// Opens the model in `directory`, which holds `config.json`, `tokenizer.json` and
    /// `model.safetensors`.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, Failure> {
        let [config, tokenizer, weights] = FILES.map(|file| {
            std::fs::read(directory.as_ref().join(file)).map_err(|error| {
                Failure::new(
                    PROVIDER,
                    "Embedding model file cannot be read.",
                    ErrorKind::InvalidRequest,
                )
                .with_context("file", file)
                .caused_by(&error)
            })
        });
        Self::from_bytes(&config?, &tokenizer?, &weights?)
    }
    /// Loads a model from the contents of its `config.json`, `tokenizer.json` and
    /// `model.safetensors`. The model's identifier is the SHA-256 of the three.
    pub fn from_bytes(config: &[u8], tokenizer: &[u8], weights: &[u8]) -> Result<Self, Failure> {
        let runtime =
            StaticModel::from_bytes(tokenizer, weights, config, None).map_err(|error| {
                Failure::new(
                    PROVIDER,
                    "Embedding model cannot be loaded.",
                    ErrorKind::InvalidRequest,
                )
                .caused_by_text(format!("{error:#}"))
            })?;
        let mut digest = Sha256::new();
        for file in [config, tokenizer, weights] {
            digest.update((file.len() as u64).to_be_bytes());
            digest.update(file);
        }
        Ok(Self {
            model: EmbeddingModel {
                provider: PROVIDER.into(),
                id: format!(
                    "sha256:{}",
                    base16ct::lower::encode_string(&digest.finalize())
                ),
                dimension: runtime.dim(),
            },
            runtime,
        })
    }
}

#[async_trait]
impl EmbeddingAdapter for LocalEmbeddingAdapter {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }
    /// The tokens the model pools: each text through the model's tokeniser, cut to the
    /// model's maximum length, without the tokens the vocabulary does not hold.
    async fn count_tokens(&self, texts: &[String]) -> Result<u64, Failure> {
        let tokenizer = self.runtime.tokenizer();
        let max_length = self.runtime.max_length();
        Ok(texts
            .iter()
            .map(|text| tokenizer.tokenize(text, max_length).len() as u64)
            .sum())
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, Failure> {
        let vectors = self.runtime.encode(texts);
        check_embeddings(&self.model, texts.len(), &vectors)?;
        Ok(vectors)
    }
}
