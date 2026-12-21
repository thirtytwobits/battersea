//! Copyright (c) Scott A Dixon
//!
//! The kit's conformance suite: plays its cases on the reference host and on an
//! application's host, reached through [`Port`] and [`Probe`] alone.
use crate::{
    pass, reference, register_handlers, register_token_types, Item, Options, Port, Reservation,
    Stored, KIT, MANIFEST,
};
use async_trait::async_trait;
use battersea_flow::{registry::Registry, FlowExecutionLimits};
pub use battersea_kit::conformance::{CaseFailure, Divergence, Fixture, Outcome, Played, Side};
use battersea_kit::{
    conformance::{Case, PortAccess, Suite},
    ManualClock, ReferenceHost, ReferenceState,
};
use battersea_model::{EmbeddingAdapter, EmbeddingModel, Failure};
use battersea_runtime::{ExecutionError, ExecutionEvent, RegistryBuilder, SchedulerState};
use battersea_work::{PassName, ScopeId, Store, SubjectId};
pub use reference::LetterEmbedder;
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};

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
    ) -> Result<(), Self::Error>;
    /// Holds `vectors` as committed vectors of `scope`.
    async fn seed_vectors(
        &self,
        state: &mut Self::State,
        scope: ScopeId,
        vectors: Vec<Stored<Self::Extension>>,
    ) -> Result<(), Self::Error>;
    /// The observable state.
    async fn snapshot(&self, state: &Self::State)
        -> Result<Snapshot<Self::Extension>, Self::Error>;
}

/// A host's observable state beside its coordinator: its committed vectors, each scope's in
/// subject order, the run's staged vectors and open reservations, and the settled
/// reservations with the tokens each call read.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot<X> {
    pub vectors: BTreeMap<ScopeId, Vec<Stored<X>>>,
    pub staged: Vec<Stored<X>>,
    pub reservations: Vec<Reservation>,
    pub settled: Vec<(Reservation, u64)>,
}

/// Reservation ids, each replaced by its order of appearance.
#[derive(Default)]
struct Aliases(BTreeMap<String, String>);
impl Aliases {
    fn alias(&mut self, id: &str) -> String {
        let next = self.0.len();
        self.0
            .entry(id.to_string())
            .or_insert_with(|| format!("reservation#{next}"))
            .clone()
    }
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
    events
        .iter()
        .map(|event| {
            let mut event = event.clone();
            let token_type = event["detail"]["tokenType"].as_str().map(str::to_owned);
            if let (Some(token_type), Some(value)) =
                (token_type, event.pointer_mut("/detail/value"))
            {
                match token_type.as_str() {
                    "embedding.items" => strip(value.get_mut("items")),
                    "embedding.vectors" => strip(value.get_mut("embeddings")),
                    "embedding.neighbours" => strip(Some(value)),
                    _ => {}
                }
            }
            event
        })
        .collect()
}

impl<X> Snapshot<X> {
    /// The snapshot as the suite compares it: the kit records' extensions removed, every
    /// reservation id replaced by its order of appearance, since each host names them, and a
    /// scope without vectors left out.
    pub fn comparable(&self) -> Value {
        let mut reservations = Aliases::default();
        let stored = |stored: &Stored<X>| {
            json!({
                "subject": stored.subject,
                "model": stored.model,
                "vector": stored.vector,
            })
        };
        let mut reservation = |reservation: &Reservation| {
            json!({
                "id": reservations.alias(&reservation.id),
                "node": reservation.node,
                "estimate": reservation.estimate,
            })
        };
        let settled: Vec<Value> = self
            .settled
            .iter()
            .map(|(settled, tokens)| json!({"reservation": reservation(settled), "tokens": tokens}))
            .collect();
        let open: Vec<Value> = self.reservations.iter().map(&mut reservation).collect();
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

/// A port operation a case performs before its activation.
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

/// The kit's port access: applies [`Op`]s through [`Probe`] and observes its snapshot.
pub struct Access;
impl<H: Probe> PortAccess<H, Op> for Access {
    async fn prepare(&self, host: &H, state: &mut H::State, operation: &Op) -> Result<(), String> {
        let message = |error: H::Error| error.message().to_string();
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
                host.seed_items(state, scope, items).await.map_err(message)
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
                    .map_err(message)
            }
            Op::Lease { subjects } => {
                let work = host.work(state);
                let keys: Vec<_> = subjects
                    .iter()
                    .map(|subject| pass::entry(&scope, subject))
                    .collect();
                for key in &keys {
                    work.make_due(key.clone(), None)
                        .await
                        .map_err(|error| error.to_string())?;
                }
                match work.next().await.map_err(|error| error.to_string())? {
                    Some(assignment) if assignment.entries == keys => Ok(()),
                    other => Err(format!("the coordinator leased {other:?}")),
                }
            }
        }
    }
    async fn observe(&self, host: &H, state: &H::State) -> Result<Value, String> {
        let mut observed = host
            .snapshot(state)
            .await
            .map_err(|error| error.message().to_string())?
            .comparable();
        // The kit's entries, and what is staged against each open assignment of its pass.
        let work = host.work(state);
        let store = work.store();
        let text = |failure: Failure| failure.to_string();
        let entries = store
            .entries(&PassName::from(pass::PASS))
            .await
            .map_err(text)?;
        let mut assignments = vec![];
        for assignment in store.assignments().await.map_err(text)? {
            if assignment.pass.as_str() == pass::PASS {
                let staged = store.staged(&assignment.id).await.map_err(text)?;
                assignments.push(json!({
                    "id": assignment.id,
                    "entries": assignment.entries,
                    "staged": staged,
                }));
            }
        }
        observed["entries"] = json!(entries);
        observed["assignments"] = json!(assignments);
        Ok(observed)
    }
}

/// The scope every case's run is on.
pub const SCOPE: &str = "conformance";

/// Registers the kit's token types with the extension schema `true`, and the shared
/// vocabulary the kit references, as the generic kit registers it.
pub fn register_for_suite(registry: &mut Registry) -> Result<(), String> {
    for name in battersea_kit::SHARED_TOKEN_TYPES {
        registry
            .register_token_type(name, json!(true))
            .map_err(|error| error.to_string())?;
    }
    register_token_types(
        registry,
        &Options {
            extension_schema: json!(true),
        },
    )
}

/// A flow of the kit's nodes: `sources` in materialisation order, `body` its nodes and edges.
fn flow(key: &str, sources: &[&str], body: &str) -> String {
    let limits = serde_json::to_string(&FlowExecutionLimits::default()).expect("limits");
    let sources = serde_json::to_string(sources).expect("sources");
    format!(
        r#"flow 1 "{key}" {{
    version = 3;
    title = "{key}";
    output_encoding = "xml";
    plain_fragment_delimiter = "blank_line";
    whitespace_mode = "trim";
    execution = {{"source_order": {sources}, "limits": {limits}}};
{body}
}}"#
    )
}

/// A case activating `node` with `values`.
fn case(name: &str, body: &str, node: &str, values: Value, before: Vec<Op>) -> Case<Op> {
    Case {
        name: name.into(),
        flow: flow(name, &[node], body),
        node: node.into(),
        values: serde_json::from_value(values).expect("activation values"),
        steps: vec![],
        cancel: false,
        before,
    }
}

/// The model of [`LetterEmbedder::new`] with four components.
pub fn letters() -> EmbeddingModel {
    LetterEmbedder::new(4).model().clone()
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

/// The suite: the kit, its manifest and its cases.
pub fn suite() -> Suite<Op> {
    Suite {
        kit: &KIT,
        manifests: vec![(crate::NAME, MANIFEST)],
        register_token_types: register_for_suite,
        comparable_events,
        cases: cases(),
    }
}

/// The reference host with the kit's handlers, as the suite's oracle.
pub fn reference_host(clock: Arc<ManualClock>) -> ReferenceHost<reference::State> {
    let mut builder = RegistryBuilder::default();
    register_handlers(&mut builder).expect("the kit's handlers");
    reference::host(builder.build(), clock)
}

/// The reference host as the suite's oracle.
pub struct ReferenceFixture;
impl Fixture for ReferenceFixture {
    type Host = ReferenceHost<reference::State>;
    fn host(&self, clock: Arc<ManualClock>) -> Self::Host {
        reference_host(clock)
    }
    fn state(
        &self,
        host: &Self::Host,
        scheduler: SchedulerState,
    ) -> ReferenceState<reference::State> {
        host.state(
            scheduler,
            reference::State::new(SCOPE, host.clock().clone()),
        )
    }
    fn events(&self, host: &Self::Host, run_id: &str) -> Vec<ExecutionEvent> {
        host.run_events(run_id)
    }
}

/// Plays every case on the reference host and on `fixture`'s host and reports the first
/// divergence.
pub async fn run<F: Fixture>(fixture: &F) -> Result<(), CaseFailure>
where
    F::Host: Probe,
{
    battersea_kit::conformance::run(&suite(), &ReferenceFixture, fixture, &Access).await
}
