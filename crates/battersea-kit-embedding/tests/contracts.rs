//! Distinguishing cases from contracts/kit-embedding.md: names, model-facing text, the
//! records, the port on the reference host and embedding on the work coordinator.
use async_trait::async_trait;
use battersea_flow::{
    catalog::Catalog, dsl::parse_flow_dsl, registry::Registry, FlowExecutionLimits, FlowNode,
    FlowNodeDefinition,
};
use battersea_kit::{
    conformance::{play, Outcome, Played, EPOCH_MS},
    KitError, ManualClock, ReferenceHost,
};
use battersea_kit_embedding::{
    codes,
    conformance::{assignment, letters, suite, Access, MAP, REFERENCE, SCOPE, SEARCH},
    distance, pass,
    reference::{self, LetterEmbedder, State},
    register_handlers, Item, Options, Port, RunState, Stored, Versioned, KIT, MANIFEST, NAME,
};
use battersea_model::{
    Clock, DispatchState, EmbeddingAdapter, EmbeddingModel, ErrorKind, Reservation, Usage,
};
use battersea_runtime::Run;
use battersea_runtime::{
    ActivationHost, Error, ExecutionHost, NodeHandler, RegistryBuilder, SchedulerState, Token,
};
use battersea_work::{
    AssignmentId, EntryState, Outcome as Ended, PassName, ScopeId, Store, SubjectId,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};
use tokio_util::sync::CancellationToken;

fn registry() -> Registry {
    let mut registry = Registry::default();
    suite().register(&mut registry).unwrap();
    registry
}

/// A manifest an application lists after the kit's: it replaces the item block.
const PASSAGE: &str = r#"formatter_blocks:
  embedding.item:
    bindings:
      - text
    template:
      kind: text
      text: "passage: {text}"
"#;

/// A source the tests add beside the kit's nodes: emits the activation's `vectors` value as
/// an `embedding.vectors` token, as an application's own node may.
const VECTORS: &str = r#"node_definitions:
  - class_name: TestVectors
    handler_id: test.vectors
    short_description: Vectors from the activation.
    long_description: Emits the activation's vectors value.
    kind: source
    interfaces:
      - IFlowNodeActivate
    output_ports:
      - name: vectors
        kind: output
        token_type: embedding.vectors
        mode: final_value
        phase: snapshot
"#;
struct VectorsHandler;
#[async_trait]
impl NodeHandler<ReferenceHost<State>> for VectorsHandler {
    fn handler_id(&self) -> &'static str {
        "test.vectors"
    }
    async fn execute_node(
        &self,
        host: &ReferenceHost<State>,
        runtime: &mut Run<State>,
        node: &FlowNode,
        _definition: &FlowNodeDefinition,
        values: Option<&HashMap<String, Value>>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let token = Token {
            token_type: "embedding.vectors".into(),
            value: values.unwrap()["vectors"].clone(),
        };
        host.emit_flow_token(runtime, &node.id, "vectors", token, cancel)
            .await
    }
}

/// The reference host with the kit's handlers and the tests' source.
fn host() -> ReferenceHost<State> {
    let mut builder = RegistryBuilder::default();
    register_handlers(&mut builder).unwrap();
    builder.register(VectorsHandler).unwrap();
    reference::host(builder.build(), Arc::new(ManualClock::new(EPOCH_MS)))
}

/// A clock for an embedder whose timing a test does not read.
fn clock() -> Arc<dyn Clock> {
    Arc::new(ManualClock::new(EPOCH_MS))
}

/// A run on the suite's scope with a store of its own.
fn fresh(host: &ReferenceHost<State>) -> State {
    reference::state(SCOPE, host.clock().clone())
}

/// One run of a flow on the reference host.
struct Ran {
    outcome: Result<(), Error>,
    state: Run<State>,
    events: Vec<Value>,
}
impl Ran {
    /// The value `node` emitted on `port`.
    fn emitted(&self, node: &str, port: &str) -> Value {
        self.events
            .iter()
            .find(|event| {
                event["kind"] == "token_emit"
                    && event["node_id"] == node
                    && event["detail"]["sourcePort"] == port
            })
            .unwrap_or_else(|| panic!("{node}.{port} emitted nothing: {:?}", self.outcome))
            ["detail"]["value"]
            .clone()
    }
    /// The kit's reason code of the failure.
    fn reason(&self) -> Option<&str> {
        self.outcome
            .as_ref()
            .err()
            .and_then(|error| error.reason_code())
    }
}

/// Activates `node` of the flow `body` with `values` on `kit`, composing `overrides` after
/// the kit's manifest.
async fn run(
    host: &ReferenceHost<State>,
    kit: State,
    name: &str,
    overrides: &[(&'static str, &'static str)],
    body: &str,
    node: &str,
    values: Value,
) -> Ran {
    let mut manifests = vec![(NAME, MANIFEST), ("test", VECTORS)];
    manifests.extend_from_slice(overrides);
    let mut registry = registry();
    for id in host.handlers().ids() {
        registry.register_handler(id).unwrap();
    }
    let catalog = host
        .handlers()
        .bind_catalog(Catalog::from_manifests(&manifests, registry).unwrap())
        .unwrap();
    let limits = serde_json::to_string(&FlowExecutionLimits::default()).unwrap();
    let flow = parse_flow_dsl(&format!(
        r#"flow 1 "{name}" {{
    version = 3;
    title = "{name}";
    output_encoding = "xml";
    plain_fragment_delimiter = "blank_line";
    whitespace_mode = "trim";
    execution = {{"source_order": ["{node}"], "limits": {limits}}};
{body}
}}"#
    ))
    .unwrap();
    let validation = catalog.validate(&flow);
    assert!(validation.valid, "{:?}", validation.issues);
    let scheduler = SchedulerState::new(name.into(), &flow, catalog.definitions().clone()).unwrap();
    let mut state = host.state(scheduler, kit);
    let outcome = host
        .run_activation(
            &mut state,
            node,
            serde_json::from_value(values).unwrap(),
            CancellationToken::new(),
        )
        .await;
    let events = host
        .run_events(name)
        .iter()
        .map(|event| serde_json::to_value(event).unwrap())
        .collect();
    Ran {
        outcome,
        state,
        events,
    }
}

fn item(subject: &str, text: &str, extension: Value) -> (SubjectId, Item<Value>) {
    let item = Item {
        subject: Some(subject.into()),
        text: text.into(),
        extension,
    };
    (subject.into(), item)
}

/// Holds `texts` as the scope's subjects and tells the coordinator each changed.
async fn hold(host: &ReferenceHost<State>, state: &State, texts: &[(&str, &str)]) {
    let scope = ScopeId::from(SCOPE);
    let work = host.coordinator().clone();
    for (subject, text) in texts {
        state
            .store()
            .items
            .entry(scope.clone())
            .or_default()
            .extend([item(subject, text, Value::Null)]);
        work.subject_changed(&pass::subject(&scope, &(*subject).into(), text))
            .await
            .unwrap();
    }
}

/// The subjects whose vectors the scope holds, in order.
fn held(state: &State) -> Vec<String> {
    state
        .store()
        .vectors
        .get(&ScopeId::from(SCOPE))
        .map(|held| held.keys().map(ToString::to_string).collect())
        .unwrap_or_default()
}

/// The state of each of the pass's entries, by subject.
async fn entries(host: &ReferenceHost<State>) -> Vec<(String, EntryState)> {
    host.coordinator()
        .store()
        .entries(&PassName::from(pass::PASS))
        .await
        .unwrap()
        .into_iter()
        .map(|entry| {
            let subject = serde_json::to_value(&entry.key.unit).unwrap()["subject"]
                .as_str()
                .unwrap()
                .to_string();
            (subject, entry.state)
        })
        .collect()
}

#[test]
fn the_kit_keeps_its_names_and_normalises_its_manifest() {
    KIT.check().unwrap();
    let definitions = KIT.definitions(&registry()).unwrap();
    let classes: Vec<&str> = definitions
        .iter()
        .map(|definition| definition.class_name.as_str())
        .collect();
    assert_eq!(
        classes,
        [
            "EmbeddingSource",
            "EmbeddingQuery",
            "EmbeddingEmbed",
            "EmbeddingOutput",
            "EmbeddingNearest",
        ]
    );
    assert!(matches!(
        battersea_kit::Kit {
            manifest: Box::leak(
                MANIFEST
                    .replace(
                        "handler_id: embedding.nearest",
                        "handler_id: vector.nearest"
                    )
                    .into_boxed_str()
            ),
            ..KIT
        }
        .check(),
        Err(KitError::HandlerId { .. })
    ));
}

#[test]
fn model_facing_text_has_the_two_blocks_and_the_references_to_them() {
    let text = KIT.model_facing_text().unwrap();
    assert_eq!(
        text.keys().cloned().collect::<Vec<_>>(),
        [
            "EmbeddingQuery.text.default",
            "EmbeddingSource.items.default",
            "formatter_blocks.embedding.item",
            "formatter_blocks.embedding.query",
        ]
    );
    assert_eq!(
        text["EmbeddingSource.items.default"],
        text["formatter_blocks.embedding.item"]
    );
    let changed = battersea_kit::Kit {
        manifest: Box::leak(
            MANIFEST
                .replacen("\"{text}\"", "\"passage: {text}\"", 1)
                .into_boxed_str(),
        ),
        ..KIT
    }
    .model_facing_text()
    .unwrap();
    assert_ne!(
        changed["EmbeddingSource.items.default"],
        text["EmbeddingSource.items.default"]
    );
    assert_eq!(
        changed["EmbeddingQuery.text.default"],
        text["EmbeddingQuery.text.default"]
    );
}

#[tokio::test]
async fn the_text_the_model_embeds_is_the_manifests_rendering_of_the_item() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a")]).await;
    let work = host.coordinator().clone();
    let leased = work.next().await.unwrap().unwrap();
    let ran = run(
        &host,
        kit,
        "passage",
        &[("application", PASSAGE)],
        MAP,
        "source",
        json!({"assignment": leased.id}),
    )
    .await;
    ran.outcome.as_ref().unwrap();
    assert_eq!(
        ran.emitted("source", "items")["items"][0]["text"],
        "passage: a"
    );
    let embedder = LetterEmbedder::new(4, clock());
    assert_eq!(
        ran.emitted("embed", "vectors")["embeddings"][0]["vector"],
        json!(embedder.vector("passage: a"))
    );
    assert_ne!(embedder.vector("passage: a"), embedder.vector("a"));
}

#[test]
fn token_types_embed_the_extension_schema() {
    let mut registry = Registry::default();
    battersea_kit_embedding::register_token_types(
        &mut registry,
        &Options {
            extension_schema: json!({"type": "object", "required": ["source"]}),
        },
    )
    .unwrap();
    let items = |extension: Value| json!({"items": [{"subject": "a", "text": "a", "extension": extension}]});
    registry
        .validate_token("embedding.items", &items(json!({"source": "wiki"})))
        .unwrap();
    assert!(registry
        .validate_token("embedding.items", &items(json!({})))
        .is_err());
    let vectors = |extension: Value| json!({"model": letters(), "embeddings": [{"vector": [0.0, 1.0], "extension": extension}]});
    registry
        .validate_token("embedding.vectors", &vectors(json!({"source": "wiki"})))
        .unwrap();
    assert!(registry
        .validate_token("embedding.vectors", &vectors(json!({})))
        .is_err());
    let neighbours =
        |extension: Value| json!([{"subject": "a", "distance": 0.5, "extension": extension}]);
    registry
        .validate_token(
            "embedding.neighbours",
            &neighbours(json!({"source": "wiki"})),
        )
        .unwrap();
    assert!(registry
        .validate_token("embedding.neighbours", &neighbours(json!({})))
        .is_err());
}

#[test]
fn run_state_is_versioned_and_another_version_is_refused() {
    let mut state = RunState::<Value>::new(SCOPE.into());
    state.staged.push(Stored {
        subject: "a".into(),
        model: letters(),
        vector: vec![0.0, 1.0, 0.0, 0.0],
        extension: json!({"source": "wiki"}),
    });
    state.reservations.push(Reservation {
        id: "reservation-1".into(),
        node: "embed".into(),
        estimate: Usage::input(1),
    });
    let mut versioned = state.to_versioned().unwrap();
    assert_eq!(versioned["version"], RunState::<Value>::STATE_VERSION);
    assert_eq!(
        RunState::<Value>::from_versioned(&versioned).unwrap(),
        state
    );
    versioned["version"] = json!(RunState::<Value>::STATE_VERSION + 1);
    assert!(RunState::<Value>::from_versioned(&versioned)
        .unwrap_err()
        .contains("is not 2"));
}

#[test]
fn distance_is_the_cosine_distance() {
    assert_eq!(distance(&[0.0, 2.0], &[0.0, 5.0]), 0.0);
    assert_eq!(distance(&[1.0, 0.0], &[0.0, 1.0]), 1.0);
    assert_eq!(distance(&[1.0, 0.0], &[-3.0, 0.0]), 2.0);
    assert!((distance(&[0.0, 1.0], &[1.0, 1.0]) - 0.292_893_2).abs() < 1e-6);
    // A vector with no length has no direction.
    assert_eq!(distance(&[0.0, 0.0], &[0.0, 1.0]), 1.0);
    assert_eq!(distance(&[0.0, 0.0], &[0.0, 0.0]), 1.0);
}

#[tokio::test]
async fn the_letter_embedder_counts_bytes_and_refuses_more_than_its_limit() {
    let clock = Arc::new(ManualClock::new(EPOCH_MS));
    let embedder = LetterEmbedder::new(4, clock.clone()).with_limit(2);
    assert_eq!(
        embedder.model(),
        &EmbeddingModel {
            provider: "reference".into(),
            id: "letters-4".into(),
            dimension: 4,
        }
    );
    assert_eq!(embedder.batch_limit(), Some(2));
    // One token for each byte.
    assert_eq!(
        embedder
            .count_tokens(&["a".into(), "abc".into(), String::new()])
            .await
            .unwrap(),
        Usage::input(4)
    );
    let texts = |texts: &[&str]| texts.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        embedder
            .embed(&texts(&["a", "ab", ""]))
            .await
            .unwrap_err()
            .kind,
        ErrorKind::InvalidRequest
    );
    let embedded = embedder.embed(&texts(&["ab", ""])).await.unwrap();
    assert_eq!(embedded.vectors, [[0.0, 1.0, 1.0, 0.0], [0.0; 4]]);
    // The call reports its exchange, the tokens it counts and its time.
    let report = &embedded.report;
    assert_eq!(report.exchange.dispatch, DispatchState::Accepted);
    assert_eq!(
        report.usage,
        Usage {
            output_tokens: Some(0),
            ..Usage::input(2)
        }
    );
    assert_eq!(report.timing.started_at, "2023-11-14T22:13:20+00:00");
    // A report can state more than the count, or nothing.
    embedder.report_overhead(5);
    let padded = embedder.embed(&texts(&["ab"])).await.unwrap().report;
    assert_eq!(padded.usage.input_tokens, Some(7));
    embedder.report_nothing(true);
    let silent = embedder.embed(&texts(&["ab"])).await.unwrap().report;
    assert_eq!(silent.usage, Usage::default());
    embedder.report_nothing(false);
    embedder.report_overhead(0);
    embedder.fail(true);
    assert_eq!(
        embedder.embed(&texts(&["a"])).await.unwrap_err().kind,
        ErrorKind::Mock
    );
    assert_eq!(
        embedder.count_tokens(&texts(&["a"])).await.unwrap(),
        Usage::input(1)
    );
    embedder.fail_counts(true);
    assert_eq!(
        embedder
            .count_tokens(&texts(&["a"]))
            .await
            .unwrap_err()
            .kind,
        ErrorKind::Mock
    );
    assert_eq!(embedder.calls(), [3, 2, 1, 1, 1]);
    assert_eq!(LetterEmbedder::new(4, clock).batch_limit(), None);
}

#[tokio::test]
async fn a_map_pass_embeds_its_assignment_and_its_vectors_are_done_only_when_the_run_commits() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a"), ("b", "ab"), ("c", "b")]).await;
    let work = host.coordinator().clone();
    let leased = work.next().await.unwrap().unwrap();
    assert_eq!(leased.id, AssignmentId::from(assignment("a").as_str()));
    assert_eq!(leased.entries.len(), 3);
    assert!(work.next().await.unwrap().is_none());

    let ran = run(
        &host,
        kit,
        "map",
        &[],
        MAP,
        "source",
        json!({"assignment": leased.id}),
    )
    .await;
    ran.outcome.as_ref().unwrap();
    let kit = &ran.state.state;
    // The run completed, so the host committed its staged vectors.
    assert!(kit.run.staged.is_empty());
    assert_eq!(held(kit), ["a", "b", "c"]);
    let stored = kit.store().vectors[&ScopeId::from(SCOPE)][&SubjectId::from("b")].clone();
    assert_eq!(stored.model, letters());
    assert_eq!(stored.vector, [0.0, 1.0, 1.0, 0.0]);
    // One call, reserved for the four tokens counted and settled with the tokens it read.
    assert_eq!(kit.store().embedder.calls(), [3]);
    assert!(kit.run.reservations.is_empty());
    let ledger = host.ledger();
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].0.estimate, Usage::input(4));
    assert_eq!(ledger[0].1.input_tokens, Some(4));

    // The entries stay leased, their outputs staged, until the application reports the
    // run committed.
    assert!(entries(&host)
        .await
        .iter()
        .all(|(_, state)| *state == EntryState::Assigned));
    assert_eq!(work.store().staged(&leased.id).await.unwrap().len(), 3);
    let done = work
        .assignment_ended(&leased.id, Ended::Committed)
        .await
        .unwrap();
    assert!(done.iter().all(|entry| entry.state == EntryState::Done));
    assert_eq!(
        done[1].done.as_ref().unwrap().output,
        pass::output_digest(&letters(), &[0.0, 1.0, 1.0, 0.0])
    );
    assert!(work.next().await.unwrap().is_none());
}

#[tokio::test]
async fn a_staged_vector_reaches_the_store_on_completion_and_not_before() {
    let host = host();
    let ran = run(
        &host,
        fresh(&host),
        "stage",
        &[],
        SEARCH,
        "query",
        json!({"query": "a"}),
    )
    .await;
    let mut state = ran.state;
    let vector = Stored {
        subject: "a".into(),
        model: letters(),
        vector: vec![0.0, 1.0, 0.0, 0.0],
        extension: json!({"source": "wiki"}),
    };
    host.stage(&mut state, vector.clone()).await.unwrap();
    assert_eq!(state.state.run.staged, std::slice::from_ref(&vector));
    assert!(held(&state.state).is_empty());
    host.complete_execution(&mut state).await.unwrap();
    assert!(state.state.run.staged.is_empty());
    assert_eq!(
        state.state.store().vectors[&ScopeId::from(SCOPE)][&SubjectId::from("a")],
        vector
    );
}

#[tokio::test]
async fn a_failed_run_leaves_no_vector_and_its_subjects_are_assigned_again() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a"), ("b", "ab")]).await;
    let work = host.coordinator().clone();
    let embedder = kit.store().embedder.clone();
    let first = work.next().await.unwrap().unwrap();

    embedder.fail(true);
    let failed = run(
        &host,
        kit,
        "failed",
        &[],
        MAP,
        "source",
        json!({"assignment": first.id}),
    )
    .await;
    assert_eq!(failed.reason(), Some(codes::PROVIDER_FAILED));
    let kit = &failed.state.state;
    assert!(held(kit).is_empty());
    assert!(kit.run.staged.is_empty());
    assert!(work.store().staged(&first.id).await.unwrap().is_empty());
    // The failed call's reservation is settled with no usage.
    assert!(kit.run.reservations.is_empty());
    assert_eq!(host.ledger()[0].1, Usage::default());

    let released = work
        .assignment_ended(&first.id, Ended::Abandoned)
        .await
        .unwrap();
    assert!(released
        .iter()
        .all(|entry| entry.state == EntryState::Waiting && entry.done.is_none()));
    let second = work.next().await.unwrap().unwrap();
    assert_eq!(second.entries, first.entries);
    assert_eq!(
        second.id,
        AssignmentId::from(format!("{}/{SCOPE}/a#2", pass::PASS))
    );

    embedder.fail(false);
    let again = run(
        &host,
        kit.another_run(RunState::new(SCOPE.into())),
        "again",
        &[],
        MAP,
        "source",
        json!({"assignment": second.id}),
    )
    .await;
    again.outcome.as_ref().unwrap();
    assert_eq!(held(&again.state.state), ["a", "b"]);
    let done = work
        .assignment_ended(&second.id, Ended::Committed)
        .await
        .unwrap();
    assert!(done.iter().all(|entry| entry.state == EntryState::Done));
}

#[tokio::test]
async fn a_failed_token_count_fails_the_run_before_anything_is_reserved_or_embedded() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a"), ("b", "ab")]).await;
    let work = host.coordinator().clone();
    let embedder = kit.store().embedder.clone();
    let leased = work.next().await.unwrap().unwrap();

    embedder.fail_counts(true);
    let ran = run(
        &host,
        kit,
        "uncounted",
        &[],
        MAP,
        "source",
        json!({"assignment": leased.id}),
    )
    .await;
    assert_eq!(ran.reason(), Some(codes::PROVIDER_FAILED));
    let kit = &ran.state.state;
    assert!(embedder.calls().is_empty());
    assert!(kit.run.reservations.is_empty());
    assert!(host.ledger().is_empty());
    assert!(kit.run.staged.is_empty());
    assert!(held(kit).is_empty());
    assert!(work.store().staged(&leased.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_unchanged_text_is_not_embedded_again_and_a_changed_one_is() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a"), ("b", "ab")]).await;
    let work = host.coordinator().clone();
    let first = work.next().await.unwrap().unwrap();
    let ran = run(
        &host,
        kit,
        "first",
        &[],
        MAP,
        "source",
        json!({"assignment": first.id}),
    )
    .await;
    ran.outcome.as_ref().unwrap();
    work.assignment_ended(&first.id, Ended::Committed)
        .await
        .unwrap();
    let kit = &ran.state.state;

    hold(&host, kit, &[("a", "a")]).await;
    assert!(work.next().await.unwrap().is_none());

    hold(&host, kit, &[("b", "b")]).await;
    assert_eq!(
        entries(&host).await,
        [
            ("a".to_string(), EntryState::Done),
            ("b".to_string(), EntryState::Stale)
        ]
    );
    let second = work.next().await.unwrap().unwrap();
    assert_eq!(second.entries, [pass::entry(&SCOPE.into(), &"b".into())]);
    let ran = run(
        &host,
        kit.another_run(RunState::new(SCOPE.into())),
        "second",
        &[],
        MAP,
        "source",
        json!({"assignment": second.id}),
    )
    .await;
    ran.outcome.as_ref().unwrap();
    assert_eq!(
        ran.state.state.store().vectors[&ScopeId::from(SCOPE)][&SubjectId::from("b")].vector,
        [0.0, 0.0, 1.0, 0.0]
    );
    assert_eq!(ran.state.state.store().embedder.calls(), [2, 1]);
}

/// contracts/kit-embedding.md, Spend: a call is settled with the tokens its report states,
/// and with the count where the report states none.
#[tokio::test]
async fn a_call_is_settled_with_the_tokens_its_report_states() {
    for (overhead, silent, settled) in [(5, false, 9), (0, true, 4)] {
        let host = host();
        let kit = fresh(&host);
        kit.store().embedder.report_overhead(overhead);
        kit.store().embedder.report_nothing(silent);
        hold(&host, &kit, &[("a", "a"), ("b", "ab"), ("c", "b")]).await;
        let work = host.coordinator().clone();
        let leased = work.next().await.unwrap().unwrap();
        let ran = run(
            &host,
            kit,
            "reported",
            &[],
            MAP,
            "source",
            json!({"assignment": leased.id}),
        )
        .await;
        ran.outcome.as_ref().unwrap();
        let ledger = host.ledger();
        // The call was reserved for the four tokens the embedder counted.
        assert_eq!(ledger.len(), 1);
        assert_eq!(ledger[0].0.estimate, Usage::input(4));
        assert_eq!(
            ledger[0].1.input_tokens,
            Some(settled),
            "overhead {overhead}, silent {silent}"
        );
        // A report that states no usage leaves the estimate as the settlement.
        assert_eq!(ledger[0].1 == ledger[0].0.estimate, silent);
    }
}

#[tokio::test]
async fn the_embed_node_batches_within_the_adapters_limit_and_settles_each_batch() {
    let host = host();
    let kit = fresh(&host);
    kit.store().embedder = Arc::new(LetterEmbedder::new(4, clock()).with_limit(2));
    hold(
        &host,
        &kit,
        &[
            ("a", "a"),
            ("b", "ab"),
            ("c", "b"),
            ("d", "abc"),
            ("e", "c"),
        ],
    )
    .await;
    let work = host.coordinator().clone();
    let leased = work.next().await.unwrap().unwrap();
    let ran = run(
        &host,
        kit,
        "batches",
        &[],
        MAP,
        "source",
        json!({"assignment": leased.id}),
    )
    .await;
    ran.outcome.as_ref().unwrap();
    let kit = &ran.state.state;
    assert_eq!(kit.store().embedder.calls(), [2, 2, 1]);
    let settled: Vec<(Option<u64>, Option<u64>)> = host
        .ledger()
        .iter()
        .map(|(reservation, usage)| (reservation.estimate.input_tokens, usage.input_tokens))
        .collect();
    assert_eq!(
        settled,
        [(Some(3), Some(3)), (Some(4), Some(4)), (Some(1), Some(1))]
    );
    // The vectors keep the order of the items across batches.
    let embeddings = ran.emitted("embed", "vectors")["embeddings"].clone();
    let subjects: Vec<&str> = embeddings
        .as_array()
        .unwrap()
        .iter()
        .map(|embedding| embedding["subject"].as_str().unwrap())
        .collect();
    assert_eq!(subjects, ["a", "b", "c", "d", "e"]);
    assert_eq!(embeddings[3]["vector"], json!([0.0, 1.0, 1.0, 1.0]));
    assert_eq!(held(kit), ["a", "b", "c", "d", "e"]);
}

#[tokio::test]
async fn spend_is_refused_beyond_the_budget_and_nothing_is_dispatched() {
    let host = host();
    let kit = fresh(&host);
    host.set_budget(Some(2));
    hold(&host, &kit, &[("a", "a"), ("b", "ab")]).await;
    let work = host.coordinator().clone();
    let leased = work.next().await.unwrap().unwrap();
    let ran = run(
        &host,
        kit,
        "budget",
        &[],
        MAP,
        "source",
        json!({"assignment": leased.id}),
    )
    .await;
    assert_eq!(ran.reason(), Some(battersea_kit::codes::SPEND_REFUSED));
    let kit = &ran.state.state;
    assert!(kit.store().embedder.calls().is_empty());
    assert!(kit.run.reservations.is_empty());
    assert!(host.ledger().is_empty());
    assert_eq!(host.budget(), Some(2));
    assert!(held(kit).is_empty());
}

#[tokio::test]
async fn a_vector_carries_the_extension_of_its_item_to_the_store() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a")]).await;
    kit.store()
        .items
        .get_mut(&ScopeId::from(SCOPE))
        .unwrap()
        .extend([item("a", "a", json!({"source": "wiki"}))]);
    let work = host.coordinator().clone();
    let leased = work.next().await.unwrap().unwrap();
    let ran = run(
        &host,
        kit,
        "extension",
        &[],
        MAP,
        "source",
        json!({"assignment": leased.id}),
    )
    .await;
    ran.outcome.as_ref().unwrap();
    assert_eq!(
        ran.state.state.store().vectors[&ScopeId::from(SCOPE)][&SubjectId::from("a")].extension,
        json!({"source": "wiki"})
    );
}

/// A flow that stages the activation's vectors.
const STAGE: &str = r#"    node "vectors" "TestVectors" {"instance_name": "Vectors"}
    node "store" "EmbeddingOutput" {"instance_name": "Store"}
    edge "e1" "vectors"."vectors" -> "store"."vectors" {"order": 0}"#;

#[tokio::test]
async fn the_output_refuses_a_vector_its_assignment_does_not_lease_and_stages_nothing() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a"), ("b", "b")]).await;
    let work = host.coordinator().clone();
    let leased = work.next().await.unwrap().unwrap();
    assert_eq!(leased.entries.len(), 2);
    let removed = work.subject_removed(&SCOPE.into(), &"b".into()).await;
    assert_eq!(removed.unwrap(), [pass::entry(&SCOPE.into(), &"b".into())]);
    let embedding = |subject: Option<&str>| json!({"subject": subject, "vector": [0.0, 1.0, 0.0, 0.0], "extension": null});
    let cases = [
        // No assignment.
        (None, vec![embedding(Some("a"))], codes::UNKNOWN_ASSIGNMENT),
        // An assignment that is not open.
        (
            Some(assignment("z")),
            vec![embedding(Some("a"))],
            codes::UNKNOWN_ASSIGNMENT,
        ),
        // A leased subject, then one the assignment never leased.
        (
            Some(leased.id.to_string()),
            vec![embedding(Some("a")), embedding(Some("c"))],
            codes::UNKNOWN_ASSIGNMENT,
        ),
        // A leased subject, then one removed since the assignment leased it.
        (
            Some(leased.id.to_string()),
            vec![embedding(Some("a")), embedding(Some("b"))],
            codes::UNKNOWN_ASSIGNMENT,
        ),
        // A leased subject, then a vector naming no subject.
        (
            Some(leased.id.to_string()),
            vec![embedding(Some("a")), embedding(None)],
            codes::UNKNOWN_SUBJECT,
        ),
    ];
    let mut run_kit = kit.another_run(RunState::new(SCOPE.into()));
    for (index, (assignment, embeddings, code)) in cases.into_iter().enumerate() {
        let vectors =
            json!({"model": letters(), "assignment": assignment, "embeddings": embeddings});
        let ran = run(
            &host,
            run_kit,
            &format!("refused-{index}"),
            &[],
            STAGE,
            "vectors",
            json!({"vectors": vectors}),
        )
        .await;
        assert_eq!(ran.reason(), Some(code), "case {index}");
        assert!(ran.state.state.run.staged.is_empty(), "case {index}");
        assert!(work.store().staged(&leased.id).await.unwrap().is_empty());
        assert!(held(&ran.state.state).is_empty());
        run_kit = ran.state.state.another_run(RunState::new(SCOPE.into()));
    }

    // The leased subject alone is staged.
    let vectors =
        json!({"model": letters(), "assignment": leased.id, "embeddings": [embedding(Some("a"))]});
    let ran = run(
        &host,
        run_kit,
        "staged",
        &[],
        STAGE,
        "vectors",
        json!({"vectors": vectors}),
    )
    .await;
    ran.outcome.as_ref().unwrap();
    assert_eq!(held(&ran.state.state), ["a"]);
    assert_eq!(work.store().staged(&leased.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_source_refuses_an_assignment_of_another_scope() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a")]).await;
    let work = host.coordinator().clone();
    let leased = work.next().await.unwrap().unwrap();
    let ran = run(
        &host,
        kit.another_run(RunState::new("elsewhere".into())),
        "scope",
        &[],
        MAP,
        "source",
        json!({"assignment": leased.id}),
    )
    .await;
    assert_eq!(ran.reason(), Some(codes::UNKNOWN_ASSIGNMENT));
    assert!(ran.state.state.store().embedder.calls().is_empty());
}

fn vector(subject: &str, model: EmbeddingModel, vector: [f32; 4]) -> Stored<Value> {
    Stored {
        subject: subject.into(),
        model,
        vector: vector.to_vec(),
        extension: json!({"of": subject}),
    }
}

#[tokio::test]
async fn nearest_orders_subjects_by_distance_and_omits_vectors_of_another_model() {
    let host = host();
    let kit = fresh(&host);
    let another = EmbeddingModel {
        id: "another".into(),
        ..letters()
    };
    kit.store().vectors.entry(SCOPE.into()).or_default().extend(
        [
            vector("far", letters(), [0.0, 0.0, 1.0, 0.0]),
            vector("near", letters(), [0.0, 1.0, 1.0, 0.0]),
            vector("same", letters(), [0.0, 3.0, 0.0, 0.0]),
            // Equal to the query, and made under another model identity.
            vector("other", another, [0.0, 1.0, 0.0, 0.0]),
            // At the distance of `far`: subjects are in order at one distance.
            vector("away", letters(), [1.0, 0.0, 0.0, 0.0]),
        ]
        .map(|vector| (vector.subject.clone(), vector)),
    );
    // Another scope's vectors are not searched.
    kit.store()
        .vectors
        .entry("elsewhere".into())
        .or_default()
        .extend([(
            "stray".into(),
            vector("stray", letters(), [0.0, 1.0, 0.0, 0.0]),
        )]);

    let search = |limit: u64| SEARCH.replace("\"limit\": 2", &format!("\"limit\": {limit}"));
    let ran = run(
        &host,
        kit,
        "all",
        &[],
        &search(10),
        "query",
        json!({"query": "a"}),
    )
    .await;
    ran.outcome.as_ref().unwrap();
    let neighbours = ran.emitted("nearest", "neighbours");
    let found: Vec<(&str, f64)> = neighbours
        .as_array()
        .unwrap()
        .iter()
        .map(|neighbour| {
            (
                neighbour["subject"].as_str().unwrap(),
                (neighbour["distance"].as_f64().unwrap() * 10_000.0).round() / 10_000.0,
            )
        })
        .collect();
    assert_eq!(
        found,
        [("same", 0.0), ("near", 0.2929), ("away", 1.0), ("far", 1.0)]
    );
    assert_eq!(neighbours[0]["extension"], json!({"of": "same"}));

    let ran = run(
        &host,
        ran.state.state.another_run(RunState::new(SCOPE.into())),
        "two",
        &[],
        &search(2),
        "query",
        json!({"query": "a"}),
    )
    .await;
    let neighbours = ran.emitted("nearest", "neighbours");
    assert_eq!(neighbours.as_array().unwrap().len(), 2);
    assert_eq!(neighbours[1]["subject"], "near");
    // The query is embedded and settled as any call is.
    assert_eq!(ran.state.state.store().embedder.calls(), [1, 1]);
    assert_eq!(host.ledger().len(), 2);
}

#[tokio::test]
async fn a_query_of_several_vectors_is_refused() {
    let host = host();
    let kit = fresh(&host);
    hold(&host, &kit, &[("a", "a"), ("b", "ab")]).await;
    let work = host.coordinator().clone();
    let leased = work.next().await.unwrap().unwrap();
    let body = r#"    node "source" "EmbeddingSource" {"instance_name": "Source"}
    node "embed" "EmbeddingEmbed" {"instance_name": "Embed"}
    node "nearest" "EmbeddingNearest" {"instance_name": "Nearest"}
    edge "e1" "source"."items" -> "embed"."texts" {"order": 0}
    edge "e2" "embed"."vectors" -> "nearest"."query" {"order": 0}"#;
    let ran = run(
        &host,
        kit,
        "several",
        &[],
        body,
        "source",
        json!({"assignment": leased.id}),
    )
    .await;
    assert_eq!(ran.reason(), Some(codes::INVALID_QUERY));
}

#[tokio::test]
async fn the_suite_passes_on_the_reference_host() {
    battersea_kit_embedding::conformance::run(&REFERENCE)
        .await
        .unwrap();
}

async fn played(name: &str) -> Played {
    let suite = suite();
    let case = suite
        .cases
        .iter()
        .find(|case| case.name == name)
        .unwrap_or_else(|| panic!("no case {name}"));
    play(&suite, &REFERENCE, case, &Access).await.unwrap()
}

fn failed_with(played: &Played, reason: &str) -> bool {
    matches!(&played.outcome, Outcome::Failed { reason: Some(held), .. } if held == reason)
}

#[tokio::test]
async fn the_suites_cases_change_the_port_as_their_rows_say() {
    let map = played("map").await;
    assert_eq!(map.outcome, Outcome::Completed);
    assert_eq!(map.state["vectors"][SCOPE][1]["subject"], "b");
    assert_eq!(
        map.state["vectors"][SCOPE][1]["vector"],
        json!([0.0, 1.0, 1.0, 0.0])
    );
    assert_eq!(map.state["staged"], json!([]));
    assert_eq!(
        map.state["assignments"][0]["staged"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        map.state["settled"][0],
        json!({"reservation": {"id": "reservation#0", "node": "embed", "estimate": {"input_tokens": 3}}, "usage": {"input_tokens": 3, "output_tokens": 0}})
    );
    assert_eq!(map.state["entries"][0]["state"], "assigned");

    let replace = played("replace").await;
    assert_eq!(replace.state["vectors"][SCOPE].as_array().unwrap().len(), 1);
    assert_eq!(
        replace.state["vectors"][SCOPE][0]["model"]["id"],
        "letters-4"
    );
    assert_eq!(
        replace.state["vectors"][SCOPE][0]["vector"],
        json!([0.0, 0.0, 1.0, 0.0])
    );

    let unknown_subject = played("unknown-subject").await;
    assert!(failed_with(&unknown_subject, codes::UNKNOWN_SUBJECT));
    assert_eq!(unknown_subject.state["settled"], json!([]));

    let unknown_assignment = played("unknown-assignment").await;
    assert!(failed_with(&unknown_assignment, codes::UNKNOWN_ASSIGNMENT));

    let nearest = played("nearest").await;
    let emitted = nearest
        .events
        .iter()
        .find(|event| event["detail"]["tokenType"] == "embedding.neighbours")
        .unwrap();
    let subjects: Vec<&str> = emitted["detail"]["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|neighbour| neighbour["subject"].as_str().unwrap())
        .collect();
    assert_eq!(subjects, ["same", "near"]);

    let empty = played("empty").await;
    let emitted = empty
        .events
        .iter()
        .find(|event| event["detail"]["tokenType"] == "embedding.neighbours")
        .unwrap();
    assert_eq!(emitted["detail"]["value"], json!([]));
}
