//! Chat, media and embedding providers using Battersea's shared model and tool contracts.
pub mod adapter;
mod connection;
mod content;
pub mod embedding;
#[cfg(any(
    feature = "openai",
    feature = "anthropic",
    feature = "google",
    feature = "replicate",
    feature = "runway"
))]
mod http_payload;
pub mod media;
pub mod registry;
#[cfg(any(feature = "openai", feature = "anthropic", feature = "google"))]
mod retry;
#[cfg(feature = "mock")]
pub use adapter::mock::estimate_mock_token_count;
#[cfg(test)]
mod test_binding;
#[cfg(test)]
#[path = "test_endpoints.rs"]
mod test_endpoints;
pub use battersea_model::adapter::error::Failure;
pub use battersea_model::adapter::*;
pub use battersea_model::media::*;
pub(crate) use registry::builtin_registry;

mod protocols;
pub use protocols::register_builtin_adapters;

/// A clock no unit test advances unless it exercises a deadline.
#[cfg(test)]
pub(crate) fn test_clock() -> std::sync::Arc<dyn battersea_model::Clock> {
    std::sync::Arc::new(battersea_model::ManualClock::new(0))
}
