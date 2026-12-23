//! Copyright (c) Scott A Dixon
//!
//! The schema of a kit's record with the application's extension embedded at its reserved
//! `extension` key.
use battersea_flow::registry::Registry;
use schemars::JsonSchema;
use serde_json::Value;

/// What the application supplies when registering a kit's token types.
#[derive(Debug, Clone)]
pub struct Options {
    /// The schema of the `extension` every record carries. The reference host uses `true`.
    pub extension_schema: Value,
}

/// The schema of the record `T` with `extension` embedded at each `extension` key.
pub fn of<T: JsonSchema>(extension: &Value) -> Value {
    let mut schema = serde_json::to_value(schemars::schema_for!(T)).expect("a schema");
    embed_extension(&mut schema, extension);
    schema
}

/// Registers each of `schemas` as the token type it names.
pub fn register(
    registry: &mut Registry,
    schemas: Vec<(&'static str, Value)>,
) -> Result<(), String> {
    for (name, schema) in schemas {
        registry
            .register_token_type(name, schema)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Replaces every `extension` property's schema with `extension`. A local reference in the
/// extension schema is rebased onto the place it is embedded, so a self-contained schema
/// stays valid; a schema with an `$id` of its own keeps its references.
pub fn embed_extension(node: &mut Value, extension: &Value) {
    embed_at(node, extension, &mut String::new());
}
fn embed_at(node: &mut Value, extension: &Value, pointer: &mut String) {
    match node {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                let length = pointer.len();
                pointer.push('/');
                pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
                embed_at(value, extension, pointer);
                pointer.truncate(length);
            }
            if let Some(Value::Object(properties)) = map.get_mut("properties") {
                if let Some(slot) = properties.get_mut("extension") {
                    let mut embedded = extension.clone();
                    rebase(&mut embedded, &format!("{pointer}/properties/extension"));
                    *slot = embedded;
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                let length = pointer.len();
                pointer.push('/');
                pointer.push_str(&index.to_string());
                embed_at(item, extension, pointer);
                pointer.truncate(length);
            }
        }
        _ => {}
    }
}
/// Prefixes every local pointer `$ref` under `node` with `pointer`. A subschema with an
/// `$id` of its own is a resource of its own and keeps its references, wherever it sits. A
/// reference to a named anchor stays as it is: without an `$id`, the anchor belongs to the
/// token schema the extension is embedded in.
fn rebase(node: &mut Value, pointer: &str) {
    match node {
        Value::Object(map) => {
            if map.contains_key("$id") {
                return;
            }
            if let Some(Value::String(target)) = map.get_mut("$ref") {
                if let Some(local) = target.strip_prefix('#') {
                    if local.is_empty() || local.starts_with('/') {
                        *target = format!("#{pointer}{local}");
                    }
                }
            }
            for value in map.values_mut() {
                rebase(value, pointer);
            }
        }
        Value::Array(items) => {
            for item in items {
                rebase(item, pointer);
            }
        }
        _ => {}
    }
}
