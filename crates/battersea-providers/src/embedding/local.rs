//! The local embedding provider: a static embedding model run in the host's process.
use async_trait::async_trait;
use battersea_model::{
    check_embeddings, Clock, Embedded, EmbeddingAdapter, EmbeddingModel, EmbeddingProvider,
    ErrorKind, Failure, TimingRecorder, Usage,
};
use model2vec_rs::model::StaticModel;
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};

const PROVIDER: &str = "local";
/// The files of a model directory, in the order the model's identifier digests them.
const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];
/// The texts the adapter works on before it yields to the host.
const STRIDE: usize = 64;

/// An [`EmbeddingAdapter`] that runs a Model2Vec static embedding model from files the host
/// supplies. It makes no network call and takes no credential. The adapter yields to the host
/// after every 64 texts of a call, so that a deadline on the call is observed while the model
/// works.
pub struct LocalEmbeddingAdapter {
    model: EmbeddingModel,
    runtime: StaticModel,
    clock: Arc<dyn Clock>,
}
/// The options of a local backend.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    /// The directory that holds the model's files.
    directory: std::path::PathBuf,
}
impl LocalEmbeddingAdapter {
    /// The local provider's registration with a `ProviderRegistry`. A backend of the local
    /// provider states the option `directory`, which [`open`](Self::open) reads.
    pub fn provider() -> EmbeddingProvider {
        EmbeddingProvider {
            factory: Arc::new(|backend, clock| {
                let Options { directory } = super::options(backend)?;
                Ok(Arc::new(Self::open(directory, clock)?))
            }),
        }
    }
    /// Opens the model in `directory`, which holds `config.json`, `tokenizer.json` and
    /// `model.safetensors`. `clock` times the adapter's reports.
    pub fn open(directory: impl AsRef<Path>, clock: Arc<dyn Clock>) -> Result<Self, Failure> {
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
        Self::from_bytes(&config?, &tokenizer?, &weights?, clock)
    }
    /// Loads a model from the contents of its `config.json`, `tokenizer.json` and
    /// `model.safetensors`. The model's identifier is the SHA-256 of the three. `clock`
    /// times the adapter's reports.
    pub fn from_bytes(
        config: &[u8],
        tokenizer: &[u8],
        weights: &[u8],
        clock: Arc<dyn Clock>,
    ) -> Result<Self, Failure> {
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
            clock,
        })
    }
    /// The tokens the model pools: each text through the model's tokeniser, cut to the
    /// model's maximum length, without the tokens the vocabulary does not hold.
    fn pooled(&self, texts: &[String]) -> u64 {
        let tokenizer = self.runtime.tokenizer();
        let max_length = self.runtime.max_length();
        texts
            .iter()
            .map(|text| tokenizer.tokenize(text, max_length).len() as u64)
            .sum()
    }
}

/// The strides of `texts`, each of at most [`STRIDE`] texts, numbered from zero.
fn strides(texts: &[String]) -> impl Iterator<Item = (usize, &[String])> {
    texts.chunks(STRIDE).enumerate()
}

/// Yields to the host before every stride after the first.
async fn pause(stride: usize) {
    if stride > 0 {
        tokio::task::yield_now().await;
    }
}

#[async_trait]
impl EmbeddingAdapter for LocalEmbeddingAdapter {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }
    /// The tokens the model pools for `texts`.
    async fn count_tokens(&self, texts: &[String]) -> Result<Usage, Failure> {
        let mut tokens = 0;
        for (stride, texts) in strides(texts) {
            pause(stride).await;
            tokens += self.pooled(texts);
        }
        Ok(Usage::input(tokens))
    }
    /// The report's usage is the tokens the model pooled.
    async fn embed(&self, texts: &[String]) -> Result<Embedded, Failure> {
        let timer = TimingRecorder::start(self.clock.clone());
        let mut vectors = Vec::with_capacity(texts.len());
        let mut tokens = 0;
        for (stride, texts) in strides(texts) {
            pause(stride).await;
            vectors.extend(self.runtime.encode(texts));
            tokens += self.pooled(texts);
        }
        check_embeddings(&self.model, texts.len(), &vectors)?;
        Ok(Embedded {
            vectors,
            report: timer.report(battersea_model::report::accepted(1), super::read(tokens)),
        })
    }
}
