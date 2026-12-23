//! Copyright (c) Scott A Dixon
//!
//! The embedding kit's conformance suite: plays its cases on the reference host and on an
//! application's host, reached through [`Port`] and [`Probe`] alone.
use crate::{pass, reference, register_handlers, register_token_types, Item, Port, Stored, KIT};
use async_trait::async_trait;
use battersea_kit::conformance::{self, Case, CaseFailure, Fixture, PortAccess, Reference, Suite};
use battersea_model::{EmbeddingModel, Reservation, Usage};
use battersea_runtime::Error;
use battersea_work::{ScopeId, SubjectId};
pub use reference::LetterEmbedder;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// What the suite needs of a host beside its port: seeding and observation. The host embeds
/// through [`LetterEmbedder::new`] of four components, as the reference host does, and its
/// pass leases at least two subjects to an assignment.
#[async_trait]
pub trait Probe: Port {
    /// The extension the suite's seeded records carry.
    fn extension(&self) -> Self::Extension;
    /// Holds `items` as the texts of their subjects in `scope`.
    async fn seed_items(
        &self,
        state: &mut Self::State,
        scope: ScopeId,
        items: Vec<(SubjectId, Item<Self::Extension>)>,
    ) -> Result<(), Error>;
    /// Holds `vectors` as committed vectors of `scope`.
    async fn seed_vectors(
        &self,
        state: &mut Self::State,
        scope: ScopeId,
        vectors: Vec<Stored<Self::Extension>>,
    ) -> Result<(), Error>;
    /// The observable state.
    async fn snapshot(&self, state: &Self::State) -> Result<Snapshot<Self::Extension>, Error>;
}

/// A host's observable state beside its coordinator: its committed vectors, each scope's in
/// subject order, the run's staged vectors and open reservations, and the settled
/// reservations with the usage that settled each.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot<X> {
    pub vectors: BTreeMap<ScopeId, Vec<Stored<X>>>,
    pub staged: Vec<Stored<X>>,
    pub reservations: Vec<Reservation>,
    pub settled: Vec<(Reservation, Usage)>,
}

/// `distance` as the suite compares it: to four decimal places, since each vector store
/// sums in its own order.
fn rounded(distance: f64) -> f64 {
    (distance * 10_000.0).round() / 10_000.0
}

/// The run's events as the suite compares them: in every kit record a token carries, the
/// extension is removed, and each neighbour's distance is rounded to four decimal places.
pub fn comparable_events(events: &[Value]) -> Vec<Value> {
    fn strip(records: Option<&mut Value>) {
        for record in records
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object_mut)
        {
            record.remove("extension");
            if let Some(distance) = record.get("distance").and_then(Value::as_f64) {
                record.insert("distance".into(), json!(rounded(distance)));
            }
        }
    }
    conformance::with_tokens(events, |token_type, value| match token_type {
        "embedding.items" => strip(value.get_mut("items")),
        "embedding.vectors" => strip(value.get_mut("embeddings")),
        "embedding.neighbours" => strip(Some(value)),
        _ => {}
    })
}

impl<X> Snapshot<X> {
    /// The snapshot as the suite compares it: the kit records' extensions removed, every
    /// reservation id replaced by its order of appearance, since each host names them, and a
    /// scope without vectors left out.
    pub fn comparable(&self) -> Value {
        let mut reservations = conformance::Aliases::default();
        let stored = |stored: &Stored<X>| {
            json!({
                "subject": stored.subject,
                "model": stored.model,
                "vector": stored.vector,
            })
        };
        let settled: Vec<Value> = self
            .settled
            .iter()
            .map(|(settled, usage)| {
                json!({"reservation": reservations.reservation(settled), "usage": usage})
            })
            .collect();
        let open = reservations.reservations(&self.reservations);
        json!({
            "vectors": self
                .vectors
                .iter()
                .filter(|(_, held)| !held.is_empty())
                .map(|(scope, held)| {
                    (
                        scope.to_string(),
                        json!(held.iter().map(stored).collect::<Vec<_>>()),
                    )
                })
                .collect::<serde_json::Map<_, _>>(),
            "staged": self.staged.iter().map(stored).collect::<Vec<_>>(),
            "reservations": open,
            "settled": settled,
        })
    }
}

/// A port operation a case of the embedding kit performs before its activation.
#[derive(Debug, Clone)]
pub enum Op {
    /// Holds each text as its subject's in the case's scope.
    Items { items: Vec<(SubjectId, String)> },
    /// Holds committed vectors in the case's scope.
    Vectors { vectors: Vec<Stored<()>> },
    /// Makes each subject's entry due through the port's coordinator and leases them all to
    /// the coordinator's next assignment.
    Lease { subjects: Vec<SubjectId> },
}

/// The embedding kit's port access: applies each [`Op`] through [`Probe`] and observes the
/// port's snapshot with the coordinator's entries.
pub struct Access;
impl<H: Probe> PortAccess<H, Op> for Access {
    async fn prepare(&self, host: &H, state: &mut H::State, operation: &Op) -> Result<(), String> {
        let scope = ScopeId::from(SCOPE);
        match operation {
            Op::Items { items } => {
                let items = items
                    .iter()
                    .map(|(subject, text)| {
                        let item = Item {
                            subject: Some(subject.clone()),
                            text: text.clone(),
                            extension: host.extension(),
                        };
                        (subject.clone(), item)
                    })
                    .collect();
                host.seed_items(state, scope, items)
                    .await
                    .map_err(conformance::message)
            }
            Op::Vectors { vectors } => {
                let vectors = vectors
                    .iter()
                    .map(|vector| Stored {
                        subject: vector.subject.clone(),
                        model: vector.model.clone(),
                        vector: vector.vector.clone(),
                        extension: host.extension(),
                    })
                    .collect();
                host.seed_vectors(state, scope, vectors)
                    .await
                    .map_err(conformance::message)
            }
            Op::Lease { subjects } => {
                let keys: Vec<_> = subjects
                    .iter()
                    .map(|subject| pass::entry(&scope, subject))
                    .collect();
                conformance::lease(&host.work(state), &keys).await
            }
        }
    }
    async fn observe(&self, host: &H, state: &H::State) -> Result<Value, String> {
        let snapshot = host.snapshot(state).await;
        let comparable = snapshot.map(|snapshot| snapshot.comparable());
        conformance::observed(comparable, &host.work(state), &[pass::PASS]).await
    }
}

/// The scope every case's run is on.
pub const SCOPE: &str = "conformance";

/// A case that performs `before` and then activates `node`, the one source of a flow of the
/// kit's nodes whose nodes and edges are `body`, with `values`.
fn case(name: &str, body: &str, node: &str, values: Value, before: Vec<Op>) -> Case<Op> {
    Case {
        before,
        ..Case::new(name, conformance::flow(name, &[node], body), node, values)
    }
}

/// The model of a [`LetterEmbedder`] of four components.
pub fn letters() -> EmbeddingModel {
    LetterEmbedder::model_of(4)
}

/// A committed vector of `subject` made by `model`.
fn stored(subject: &str, model: EmbeddingModel, vector: [f32; 4]) -> Stored<()> {
    Stored {
        subject: subject.into(),
        model,
        vector: vector.to_vec(),
        extension: (),
    }
}

fn items(items: &[(&str, &str)]) -> Op {
    Op::Items {
        items: items
            .iter()
            .map(|(subject, text)| ((*subject).into(), (*text).to_string()))
            .collect(),
    }
}

fn lease(subjects: &[&str]) -> Op {
    Op::Lease {
        subjects: subjects.iter().map(|subject| (*subject).into()).collect(),
    }
}

/// The assignment [`Op::Lease`] opens for a first subject `subject` that was never claimed
/// before.
pub fn assignment(subject: &str) -> String {
    format!("{}/{SCOPE}/{subject}#1", pass::PASS)
}

/// The map flow: the assignment's subjects, embedded and staged.
pub const MAP: &str = r#"    node "source" "EmbeddingSource" {"instance_name": "Source"}
    node "embed" "EmbeddingEmbed" {"instance_name": "Embed"}
    node "store" "EmbeddingOutput" {"instance_name": "Store"}
    edge "e1" "source"."items" -> "embed"."texts" {"order": 0}
    edge "e2" "embed"."vectors" -> "store"."vectors" {"order": 0}"#;

/// The search flow: the query, embedded and compared with the stored vectors.
pub const SEARCH: &str = r#"    node "query" "EmbeddingQuery" {"instance_name": "Query"}
    node "embed" "EmbeddingEmbed" {"instance_name": "Embed"}
    node "nearest" "EmbeddingNearest" {"instance_name": "Nearest", "parameter_values": {"limit": 2}}
    edge "e1" "query"."text" -> "embed"."texts" {"order": 0}
    edge "e2" "embed"."vectors" -> "nearest"."query" {"order": 0}"#;

/// The kit's cases.
pub fn cases() -> Vec<Case<Op>> {
    let map = case(
        "map",
        MAP,
        "source",
        json!({"assignment": assignment("a")}),
        vec![items(&[("a", "a"), ("b", "ab")]), lease(&["a", "b"])],
    );
    let replace = case(
        "replace",
        MAP,
        "source",
        json!({"assignment": assignment("a")}),
        vec![
            items(&[("a", "b")]),
            Op::Vectors {
                vectors: vec![stored(
                    "a",
                    EmbeddingModel {
                        id: "earlier".into(),
                        ..letters()
                    },
                    [0.0, 1.0, 0.0, 0.0],
                )],
            },
            lease(&["a"]),
        ],
    );
    let unknown_subject = case(
        "unknown-subject",
        MAP,
        "source",
        json!({"assignment": assignment("absent")}),
        vec![lease(&["absent"])],
    );
    let unknown_assignment = case(
        "unknown-assignment",
        MAP,
        "source",
        json!({"assignment": assignment("a")}),
        vec![items(&[("a", "a")])],
    );
    let nearest = case(
        "nearest",
        SEARCH,
        "query",
        json!({"query": "a"}),
        vec![Op::Vectors {
            vectors: vec![
                stored("far", letters(), [0.0, 0.0, 1.0, 0.0]),
                stored("near", letters(), [0.0, 1.0, 1.0, 0.0]),
                stored("same", letters(), [0.0, 1.0, 0.0, 0.0]),
                // Equal to the query, and made under another model identity.
                stored(
                    "other",
                    EmbeddingModel {
                        id: "another".into(),
                        ..letters()
                    },
                    [0.0, 1.0, 0.0, 0.0],
                ),
            ],
        }],
    );
    let empty = case("empty", SEARCH, "query", json!({"query": "a"}), vec![]);
    vec![
        map,
        replace,
        unknown_subject,
        unknown_assignment,
        nearest,
        empty,
    ]
}

/// The embedding kit's suite: its manifest and its cases.
pub fn suite() -> Suite<Op> {
    Suite::new(&KIT, register_token_types, comparable_events, cases())
}

/// The suite's oracle: the reference host with the kit's handlers, each run on [`SCOPE`].
pub const REFERENCE: Reference<reference::State> = Reference {
    handlers: register_handlers,
    host: reference::host,
    state: |host| reference::State::new(SCOPE, host.clock().clone()),
};

/// Plays every case of the embedding kit on [`REFERENCE`] and on `fixture`'s host and reports
/// the first divergence.
pub async fn run<F: Fixture<Host: Probe>>(fixture: &F) -> Result<(), CaseFailure> {
    conformance::run(&suite(), &REFERENCE, fixture, &Access).await
}
