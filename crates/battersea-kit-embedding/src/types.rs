//! Copyright (c) Scott A Dixon
//!
//! The kit's records. Each carries the application's extension `X` at its `extension` key.
use battersea_kit::Versioned;
use battersea_model::{EmbeddingModel, Reservation};
use battersea_work::{AssignmentId, ScopeId, SubjectId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
impl<X> Versioned for RunState<X> {
    const STATE_VERSION: u32 = 2;
}
impl<X> RunState<X> {
    /// A run on `scope` that has done nothing.
    pub fn new(scope: ScopeId) -> Self {
        Self {
            scope,
            staged: vec![],
            reservations: vec![],
        }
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
    use battersea_kit::schema::of as schema;
    vec![
        ("embedding.items", schema::<Items<Value>>(extension)),
        ("embedding.vectors", schema::<Vectors<Value>>(extension)),
        (
            "embedding.neighbours",
            schema::<Vec<Neighbour<Value>>>(extension),
        ),
    ]
}
