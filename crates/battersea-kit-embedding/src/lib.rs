//! Copyright (c) Scott A Dixon
//!
//! The embedding kit `embedding`: the nodes that embed the subjects of a work assignment and
//! find the stored vectors nearest a query, reaching the application's texts, embedding
//! model, spend and vector store through [`Port`]. `contracts/kit-embedding.md` defines its
//! parts.
use battersea_flow::registry::Registry;
use serde_json::Value;

pub mod nodes;
pub mod pass;
pub mod port;
pub mod reference;
pub mod types;
pub use nodes::register_handlers;
pub use port::Port;
pub use types::*;
#[cfg(feature = "conformance")]
pub mod conformance;

/// The kit's name and namespace.
pub const NAME: &str = "embedding";
/// The kit's manifest: its node definitions and formatter blocks.
pub const MANIFEST: &str = include_str!("nodes.yaml");
/// The token types the kit registers.
pub const TOKEN_TYPES: &[&str] = &[
    "embedding.items",
    "embedding.vectors",
    "embedding.neighbours",
];
/// The kit's descriptor.
pub const KIT: battersea_kit::Kit = battersea_kit::Kit {
    name: NAME,
    manifest: MANIFEST,
    token_types: TOKEN_TYPES,
};

/// The kit's recoverable node failure codes and the port's refusal codes.
pub mod codes {
    /// The port refused a spend reservation; nothing was dispatched.
    pub const SPEND_REFUSED: &str = "embedding.spend_refused";
    /// The embedding adapter failed, or returned a batch the interface refuses.
    pub const PROVIDER_FAILED: &str = "embedding.provider_failed";
    /// An assignment that is not open, is not of the kit's pass or the run's scope, or does
    /// not lease the subject a vector is staged for.
    pub const UNKNOWN_ASSIGNMENT: &str = "embedding.unknown_assignment";
    /// A subject the port holds no text for, or a vector that names no subject.
    pub const UNKNOWN_SUBJECT: &str = "embedding.unknown_subject";
    /// A query that is not one vector.
    pub const INVALID_QUERY: &str = "embedding.invalid_query";
}

/// What the application supplies when registering the kit's token types.
#[derive(Debug, Clone)]
pub struct Options {
    /// The schema of the `extension` every record carries. The reference host uses `true`.
    pub extension_schema: Value,
}

/// Registers the kit's token types, each embedding `options.extension_schema` at its
/// record's `extension` key.
pub fn register_token_types(registry: &mut Registry, options: &Options) -> Result<(), String> {
    for (name, schema) in types::token_schemas(&options.extension_schema) {
        registry
            .register_token_type(name, schema)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}
