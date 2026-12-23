//! The mock embedding provider: a vector derived from the text alone.
use async_trait::async_trait;
use battersea_model::{
    check_embeddings, Clock, Embedded, EmbeddingAdapter, EmbeddingModel, EmbeddingProvider,
    ErrorKind, Failure, TimingRecorder, Usage,
};
use std::sync::Arc;

const PROVIDER: &str = "mock";

/// An [`EmbeddingAdapter`] that derives each vector from a hash of its text, so the same
/// text gives the same vector in every process. Its vectors are of unit length and say
/// nothing of what a text means.
pub struct MockEmbeddingAdapter {
    model: EmbeddingModel,
    clock: Arc<dyn Clock>,
}
/// The options of a mock backend.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    /// The number of components in each vector.
    dimension: usize,
}
impl MockEmbeddingAdapter {
    /// The mock's registration with a `ProviderRegistry`. A backend of the mock states the
    /// option `dimension`.
    pub fn provider() -> EmbeddingProvider {
        EmbeddingProvider {
            factory: Arc::new(|backend, clock| {
                let Options { dimension } = super::options(backend)?;
                Ok(Arc::new(Self::new(dimension, clock)?))
            }),
        }
    }
    /// A mock whose vectors have `dimension` components and whose reports are timed by
    /// `clock`. A dimension of zero is refused.
    pub fn new(dimension: usize, clock: Arc<dyn Clock>) -> Result<Self, Failure> {
        if dimension == 0 {
            return Err(Failure::new(
                PROVIDER,
                "Embedding dimension is zero.",
                ErrorKind::InvalidRequest,
            ));
        }
        Ok(Self {
            model: EmbeddingModel {
                provider: PROVIDER.into(),
                id: "mock-hash-1".into(),
                dimension,
            },
            clock,
        })
    }
    fn estimate(texts: &[String]) -> u64 {
        texts
            .iter()
            .map(|text| crate::estimate_mock_token_count(text))
            .sum()
    }
}

/// The vector of `text`: components drawn from a SplitMix64 stream seeded with the text's
/// FNV-1a hash, scaled to unit length.
fn vector(text: &str, dimension: usize) -> Vec<f32> {
    let mut state = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let mut vector: Vec<f32> = (0..dimension)
        .map(|_| {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = state;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            mixed ^= mixed >> 31;
            // The top 24 bits, as a value in [-1, 1).
            (mixed >> 40) as f32 / 8_388_608.0 - 1.0
        })
        .collect();
    let length = vector
        .iter()
        .map(|component| component * component)
        .sum::<f32>()
        .sqrt();
    if length == 0.0 {
        vector[0] = 1.0;
    } else {
        for component in &mut vector {
            *component /= length;
        }
    }
    vector
}

#[async_trait]
impl EmbeddingAdapter for MockEmbeddingAdapter {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }
    /// An estimate: a quarter of each text's characters, rounded up.
    async fn count_tokens(&self, texts: &[String]) -> Result<Usage, Failure> {
        Ok(Usage::input(Self::estimate(texts)))
    }
    /// The report's usage is the estimate [`count_tokens`](Self::count_tokens) gives.
    async fn embed(&self, texts: &[String]) -> Result<Embedded, Failure> {
        let timer = TimingRecorder::start(self.clock.clone());
        let vectors: Vec<Vec<f32>> = texts
            .iter()
            .map(|text| vector(text, self.model.dimension))
            .collect();
        check_embeddings(&self.model, texts.len(), &vectors)?;
        Ok(Embedded {
            vectors,
            report: timer.report(
                battersea_model::report::accepted(1),
                super::read(Self::estimate(texts)),
            ),
        })
    }
}
