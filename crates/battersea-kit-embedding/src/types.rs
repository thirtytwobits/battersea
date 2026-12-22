//! Copyright (c) Scott A Dixon
//!
//! The kit's records. Each carries the application's extension `X` at its `extension` key.
use battersea_model::EmbeddingModel;
use battersea_work::{AssignmentId, ScopeId, SubjectId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One text to embed. A text the application holds names its subject; a query names none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Item<X> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<SubjectId>,
    pub text: String,
    pub extension: X,
}

/// The texts of one run: the token `embedding.items`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Items<X> {
    /// The assignment whose subjects the items are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<AssignmentId>,
    pub items: Vec<Item<X>>,
}

/// The vector of one text, with the subject and extension of its item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Embedding<X> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<SubjectId>,
    pub vector: Vec<f32>,
    pub extension: X,
}

/// The vectors of one run and the model that made them: the token `embedding.vectors`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Vectors<X> {
    pub model: EmbeddingModel,
    /// The assignment whose subjects the vectors are of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<AssignmentId>,
    pub embeddings: Vec<Embedding<X>>,
}

/// A subject's vector as the application's vector store holds it, with the model that made
/// it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Stored<X> {
    pub subject: SubjectId,
    pub model: EmbeddingModel,
    pub vector: Vec<f32>,
    pub extension: X,
}

/// A subject whose stored vector lies near a query, with its distance from the query. The
/// token `embedding.neighbours` is a list of neighbours, the nearest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Neighbour<X> {
    pub subject: SubjectId,
    pub distance: f32,
    pub extension: X,
}

/// What one call to the embedding adapter sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpendEstimate {
    /// The texts of the batch.
    pub texts: u64,
    /// The tokens the adapter counts for those texts.
    pub tokens: u64,
}

/// Spend the port set aside for one call, settled with the tokens the call read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Reservation {
    pub id: String,
    pub node: String,
    pub estimate: SpendEstimate,
}

/// The kit's state in one run. The application includes it in its versioned host state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunState<X> {
    /// The scope the run embeds and searches.
    pub scope: ScopeId,
    /// The vectors the run has staged, in staging order.
    pub staged: Vec<Stored<X>>,
    /// Reservations not yet settled.
    pub reservations: Vec<Reservation>,
}
impl<X> RunState<X> {
    /// The version of a run's serialised form: this state and the kit's tokens the run holds.
    pub const STATE_VERSION: u32 = 1;
    /// A run on `scope` that has done nothing.
    pub fn new(scope: ScopeId) -> Self {
        Self {
            scope,
            staged: vec![],
            reservations: vec![],
        }
    }
}
impl<X: Serialize> RunState<X> {
    /// The state with its version, for the application's host state.
    pub fn to_versioned(&self) -> Result<Value, String> {
        Ok(json!({
            "version": Self::STATE_VERSION,
            "state": serde_json::to_value(self).map_err(|error| error.to_string())?,
        }))
    }
}
impl<X: serde::de::DeserializeOwned> RunState<X> {
    /// The state `to_versioned` wrote. Another version is refused.
    pub fn from_versioned(value: &Value) -> Result<Self, String> {
        let version = value["version"].as_u64();
        if version != Some(u64::from(Self::STATE_VERSION)) {
            return Err(format!(
                "embedding run state version {version:?} is not {}",
                Self::STATE_VERSION
            ));
        }
        serde_json::from_value(value["state"].clone()).map_err(|error| error.to_string())
    }
}

/// The cosine distance of `a` from `b`, two vectors of one dimension: one less the cosine of
/// the angle between them, from 0 for one direction to 2 for opposite directions. A vector
/// with no length is at distance 1 from every vector.
pub fn distance(a: &[f32], b: &[f32]) -> f32 {
    let (mut dot, mut a_squared, mut b_squared) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (a, b) in a.iter().zip(b) {
        let (a, b) = (f64::from(*a), f64::from(*b));
        dot += a * b;
        a_squared += a * a;
        b_squared += b * b;
    }
    let lengths = (a_squared * b_squared).sqrt();
    if lengths == 0.0 {
        return 1.0;
    }
    (1.0 - dot / lengths).clamp(0.0, 2.0) as f32
}

/// The kit's token types and their schemas, with `extension` embedded at each record's
/// `extension` key.
pub fn token_schemas(extension: &Value) -> Vec<(&'static str, Value)> {
    fn schema<T: JsonSchema>(extension: &Value) -> Value {
        let mut schema = serde_json::to_value(schemars::schema_for!(T)).expect("a schema");
        battersea_kit::schema::embed_extension(&mut schema, extension);
        schema
    }
    vec![
        ("embedding.items", schema::<Items<Value>>(extension)),
        ("embedding.vectors", schema::<Vectors<Value>>(extension)),
        (
            "embedding.neighbours",
            schema::<Vec<Neighbour<Value>>>(extension),
        ),
    ]
}
