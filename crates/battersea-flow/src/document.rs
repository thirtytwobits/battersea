//! Version-first document inspection and canonicalisation.
use crate::FlowDocument;
use anyhow::{bail, ensure, Result};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

pub const FLOW_DOCUMENT_VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum DocumentInspection {
    Supported(Box<FlowDocument>),
    Incompatible {
        version: u64,
        flow_key: String,
        title: String,
        raw: Value,
    },
}

/// Inspect the version before interpreting executable fields. Never rewrites the input.
pub fn inspect_document(source: &str) -> Result<DocumentInspection> {
    let raw: Value = serde_json::from_str(source)?;
    inspect_value(raw)
}

pub(crate) fn inspect_value(raw: Value) -> Result<DocumentInspection> {
    let version = raw
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow::anyhow!("A flow requires an unsigned document version"))?;
    if version != u64::from(FLOW_DOCUMENT_VERSION) {
        return Ok(DocumentInspection::Incompatible {
            version,
            flow_key: raw
                .get("flow_key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            title: raw
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            raw,
        });
    }
    Ok(DocumentInspection::Supported(
        serde_path_to_error::deserialize(raw)?,
    ))
}

pub fn load_document(source: &str) -> Result<FlowDocument> {
    match inspect_document(source)? {
        DocumentInspection::Supported(document) => Ok(*document),
        DocumentInspection::Incompatible { version, .. } => bail!("Unsupported flow document version {version}; supported version is {FLOW_DOCUMENT_VERSION}"),
    }
}

pub fn canonicalize_document(flow: &FlowDocument) -> FlowDocument {
    let mut canonical = flow.clone();
    canonical
        .nodes
        .sort_by(|left, right| left.id.cmp(&right.id));
    canonical
        .edges
        .sort_by(|left, right| left.id.cmp(&right.id));
    canonical
}

/// A JSON value whose objects serialise with their keys in order.
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum CanonicalValue {
    Object(BTreeMap<String, CanonicalValue>),
    Array(Vec<CanonicalValue>),
    Scalar(Value),
}
impl From<Value> for CanonicalValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Object(values) => Self::Object(
                values
                    .into_iter()
                    .map(|(key, value)| (key, value.into()))
                    .collect(),
            ),
            Value::Array(values) => Self::Array(values.into_iter().map(Into::into).collect()),
            value => Self::Scalar(value),
        }
    }
}

pub fn serialize_canonical_document(flow: &FlowDocument) -> Result<String> {
    ensure!(
        flow.version == FLOW_DOCUMENT_VERSION,
        "Unsupported flow document version {}",
        flow.version
    );
    let value = CanonicalValue::from(serde_json::to_value(canonicalize_document(flow))?);
    Ok(serde_json::to_string_pretty(&value)?)
}

impl From<FlowDocument> for DocumentInspection {
    fn from(document: FlowDocument) -> Self {
        if document.version == FLOW_DOCUMENT_VERSION {
            Self::Supported(Box::new(document))
        } else {
            Self::Incompatible {
                version: u64::from(document.version),
                flow_key: document.flow_key.clone(),
                title: document.title.clone(),
                raw: serde_json::to_value(document).expect("FlowDocument is JSON-serialisable"),
            }
        }
    }
}
impl DocumentInspection {
    pub fn supported(&self) -> Result<&FlowDocument> {
        match self {
            Self::Supported(document) => {
                ensure!(document.version == FLOW_DOCUMENT_VERSION,
                    "Unsupported flow document version {}", document.version);
                Ok(document)
            },
            Self::Incompatible { version, .. } => bail!("Unsupported flow document version {version}; supported version is {FLOW_DOCUMENT_VERSION}"),
        }
    }
    pub fn flow_key(&self) -> &str {
        match self {
            Self::Supported(document) => &document.flow_key,
            Self::Incompatible { flow_key, .. } => flow_key,
        }
    }
    pub fn title(&self) -> &str {
        match self {
            Self::Supported(document) => &document.title,
            Self::Incompatible { title, .. } => title,
        }
    }
}
