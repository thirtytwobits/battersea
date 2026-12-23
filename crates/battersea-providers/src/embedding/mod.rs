//! Embedding providers: the mock and the local model. `contracts/embeddings.md` states the
//! interface they implement.
pub use battersea_model::embedding::*;

#[cfg(feature = "local-embedding")]
mod local;
#[cfg(feature = "mock")]
mod mock;
#[cfg(feature = "local-embedding")]
pub use local::LocalEmbeddingAdapter;
#[cfg(feature = "mock")]
pub use mock::MockEmbeddingAdapter;

/// The usage of an embedding call that read `tokens` tokens. An embedding call writes none.
#[cfg(any(feature = "local-embedding", feature = "mock"))]
fn read(tokens: u64) -> battersea_model::Usage {
    battersea_model::Usage {
        output_tokens: Some(0),
        ..battersea_model::Usage::input(tokens)
    }
}
