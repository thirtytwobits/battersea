//! Copyright (c) Scott A Dixon
//!
//! What a kit's node handlers share: a record as a token and back, an output port rendered
//! with its formatter, and a coordinator's refusal as the host's error.
use battersea_flow::{template_engine::render_port_formatter, FlowNodeDefinition};
use battersea_model::Failure;
use battersea_runtime::{error_codes, Error, Token};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{Map, Value};

/// `record` as a token of `token_type`.
pub fn token(token_type: &str, record: &impl Serialize) -> Result<Token, Error> {
    Ok(Token {
        token_type: token_type.into(),
        value: serde_json::to_value(record).map_err(|error| {
            Error::internal(Failure::from("The record cannot be serialised.").caused_by(&error))
        })?,
    })
}

/// The record a token of a kit's type carries.
pub fn record<T: DeserializeOwned>(token: &Token) -> Result<T, Error> {
    serde_json::from_value(token.value.clone()).map_err(|error| {
        Error::invalid_request(
            error_codes::INCOMPATIBLE_TOKEN_TYPE,
            Failure::from("The token is malformed.")
                .with_context("tokenType", token.token_type.as_str())
                .caused_by(&error),
        )
    })
}

/// Renders the output `port` of `definition` with its formatter, `variant` or the default,
/// over `bindings`.
pub fn render(
    definition: &FlowNodeDefinition,
    port: &str,
    variant: Option<&str>,
    bindings: Map<String, Value>,
) -> Result<String, Error> {
    let port = definition
        .output_ports
        .iter()
        .find(|candidate| candidate.name == port)
        .ok_or_else(|| {
            Error::internal(
                Failure::from("The definition declares no such output port.")
                    .with_context("definition", definition.class_name.as_str())
                    .with_context("port", port),
            )
        })?;
    render_port_formatter(port, variant, &bindings).map_err(|error| {
        Error::internal(
            Failure::from("Rendering the output port failed.")
                .with_context("definition", definition.class_name.as_str())
                .with_context("port", port.name.as_str())
                .caused_by_text(error.to_string()),
        )
    })
}

/// A coordinator's refusal as the host's error. An assignment that is not open, or that does
/// not lease the entry, is the recoverable failure `unknown_assignment`, the kit's code for
/// it; any other refusal is an internal error.
pub fn refused(unknown_assignment: &'static str, error: battersea_work::Error) -> Error {
    match error.code {
        battersea_work::codes::UNKNOWN_ASSIGNMENT | battersea_work::codes::NOT_ASSIGNED => {
            Error::recoverable(unknown_assignment, error.failure)
        }
        _ => Error::internal(error.failure),
    }
}
