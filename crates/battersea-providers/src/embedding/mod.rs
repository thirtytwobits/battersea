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

/// The options of `backend`, read as the record `T` its provider declares. An option the
/// record does not name, a missing one and one of another type are refused.
#[cfg(any(feature = "local-embedding", feature = "mock"))]
fn options<T: serde::de::DeserializeOwned>(
    backend: &EmbeddingBackendConfig,
) -> Result<T, battersea_model::Failure> {
    let options = serde_json::Value::Object(backend.options.clone().into_iter().collect());
    serde_json::from_value(options).map_err(|error| {
        battersea_model::Failure::new(
            backend.provider.clone(),
            "Embedding backend options are invalid.",
            battersea_model::ErrorKind::InvalidRequest,
        )
        .caused_by(&error)
    })
}

/// The usage of an embedding call that read `tokens` tokens. An embedding call writes none.
#[cfg(any(feature = "local-embedding", feature = "mock"))]
fn read(tokens: u64) -> battersea_model::Usage {
    battersea_model::Usage {
        output_tokens: Some(0),
        ..battersea_model::Usage::input(tokens)
    }
}
