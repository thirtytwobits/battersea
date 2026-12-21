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
