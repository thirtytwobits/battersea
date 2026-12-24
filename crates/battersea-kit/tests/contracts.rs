//! Distinguishing cases from contracts/kits.md: names, model-facing text, the reference
//! host and the conformance harness.
use async_trait::async_trait;
use battersea_flow::{
    registry::{ParameterType, Registry},
    FlowNode, FlowNodeDefinition, FlowParameterDataType, FlowParameterDefinition,
    FlowParameterEditor, FlowParameterEditorKind,
};
use battersea_kit::conformance::{self, Case, Divergence, Fixture, PortAccess, Suite, EPOCH_MS};
use battersea_kit::{
    reference::Shared, Clock, Host, Kit, KitError, ManualClock, ReferenceHost, Versioned,
};
use battersea_model::{Failure, Usage};
use battersea_runtime::Run;
use battersea_runtime::{
    Error, EventKind, ExecutionEvent, ExecutionHost, NodeHandler, RegistryBuilder, Retained,
    RunPhase, SchedulerState, Token,
};
use battersea_work::{Digest, Pass};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const MANIFEST: &str = r#"
formatter_blocks:
  greeting:
    bindings: [name]
    template:
      kind: text
      text: "Hello {name}"
  farewell:
    bindings: [name]
    template:
      kind: text
      text: "Goodbye {name}"
node_definitions:
  - class_name: ExampleSource
    handler_id: example.source
    short_description: Source
    long_description: Source
    kind: source
    interfaces: [IFlowNodeActivate]
    output_ports:
      - name: text
        kind: output
        token_type: example.text
        mode: final_value
        phase: execution
        formatter:
          kind: prompt_template
          default:
            ref: greeting
          variants:
            shout:
              template:
                kind: text
                text: "HELLO"
  - class_name: ExampleSink
    handler_id: example.sink
    short_description: Sink
    long_description: Sink
    kind: sink
    input_ports:
      - name: text
        kind: input
        token_type: example.text
        mode: final_value
        phase: execution
"#;
const TOKEN_TYPES: &[&str] = &["example.text"];
const KIT: Kit = Kit {
    name: "example",
    manifest: MANIFEST,
    token_types: TOKEN_TYPES,
};

fn kit(manifest: &'static str) -> Kit {
    Kit { manifest, ..KIT }
}
fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

#[test]
fn check_refuses_each_name_outside_the_namespace() {
    KIT.check().unwrap();
    assert!(matches!(
        Kit {
            name: "Example",
            ..KIT
        }
        .check(),
        Err(KitError::Name(_))
    ));
    assert!(matches!(
        Kit {
            token_types: &["other.text"],
            ..KIT
        }
        .check(),
        Err(KitError::RegisteredTokenType { .. })
    ));
    assert!(matches!(
        kit(leak(MANIFEST.replace("example.sink", "other.sink"))).check(),
        Err(KitError::HandlerId { .. })
    ));
    assert!(matches!(
        kit(leak(MANIFEST.replace("ExampleSink", "Sink"))).check(),
        Err(KitError::ClassName { .. })
    ));
    assert!(matches!(
        kit(leak(MANIFEST.replacen(
            "token_type: example.text",
            "token_type: other.text",
            1
        )))
        .check(),
        Err(KitError::ReferencedTokenType { .. })
    ));
    assert!(matches!(
        kit(leak(MANIFEST.replacen(
            "token_type: example.text",
            "token_type: example.other",
            1
        )))
        .check(),
        Err(KitError::UnregisteredTokenType { .. })
    ));
}

#[test]
fn a_manifest_whose_root_is_a_list_of_definitions_is_refused() {
    let (_, definitions) = MANIFEST.split_once("node_definitions:\n").unwrap();
    let list: String = definitions
        .lines()
        .map(|line| format!("{}\n", line.strip_prefix("  ").unwrap_or(line)))
        .collect();
    assert!(list.starts_with("- class_name:"));
    assert!(matches!(
        kit(leak(list)).check(),
        Err(KitError::Manifest { .. })
    ));
}

#[test]
fn check_reads_the_manifest_without_the_kits_datatypes() {
    let manifest = leak(MANIFEST.replace(
        "    kind: sink\n",
        "    kind: sink\n    parameters:\n      - name: volume\n        datatype: {kind: example.shout}\n        editor: {}\n",
    ));
    kit(manifest).check().unwrap();
    assert!(matches!(
        kit(manifest).definitions(&Registry::default()),
        Err(KitError::Manifest { .. })
    ));
    let mut registry = Registry::default();
    registry
        .register_parameter_type(
            "example.shout",
            ParameterType::new(
                json!({"type": "string"}),
                Some(FlowParameterEditorKind::String),
                |_| Ok(()),
            ),
        )
        .unwrap();
    let definitions = kit(manifest).definitions(&registry).unwrap();
    let sink = definitions
        .iter()
        .find(|definition| definition.class_name == "ExampleSink")
        .unwrap();
    assert_eq!(
        sink.parameters[0].editor.kind,
        FlowParameterEditorKind::String
    );
    assert!(matches!(
        kit("class_name: [").check(),
        Err(KitError::Manifest { .. })
    ));
}

#[test]
fn check_accepts_the_shared_vocabulary_only_from_the_generic_kit() {
    let shared = leak(
        MANIFEST
            .replace("example.text", "prompt.fragment")
            .replace("ExampleS", "S"),
    );
    let generic = Kit {
        name: battersea_kit::GENERIC_KIT,
        manifest: leak(shared.replace("example.", "battersea.")),
        token_types: battersea_kit::SHARED_TOKEN_TYPES,
    };
    generic.check().unwrap();
    let other = Kit {
        token_types: &["prompt.fragment"],
        ..kit(shared)
    };
    assert!(matches!(
        other.check(),
        Err(KitError::RegisteredTokenType { .. })
    ));
    let referencing = Kit {
        token_types: &[],
        manifest: leak(
            shared
                .replace("Source\n", "ExampleSource\n")
                .replace("Sink\n", "ExampleSink\n"),
        ),
        ..KIT
    };
    referencing.check().unwrap();
}

#[test]
fn model_facing_text_changes_with_a_block_a_reference_or_an_inline_template() {
    let text = KIT.model_facing_text().unwrap();
    assert_eq!(
        text.keys().collect::<Vec<_>>(),
        [
            "ExampleSource.text.default",
            "ExampleSource.text.variants.shout",
            "formatter_blocks.farewell",
            "formatter_blocks.greeting"
        ]
    );
    assert_eq!(
        text["ExampleSource.text.default"],
        text["formatter_blocks.greeting"]
    );
    let block = kit(leak(MANIFEST.replace("Hello {name}", "Good day {name}")))
        .model_facing_text()
        .unwrap();
    assert_ne!(
        text["formatter_blocks.greeting"],
        block["formatter_blocks.greeting"]
    );
    assert_ne!(
        text["ExampleSource.text.default"],
        block["ExampleSource.text.default"]
    );
    assert_eq!(
        text["ExampleSource.text.variants.shout"],
        block["ExampleSource.text.variants.shout"]
    );
    let reference = kit(leak(MANIFEST.replace("ref: greeting", "ref: farewell")))
        .model_facing_text()
        .unwrap();
    assert_eq!(
        reference["ExampleSource.text.default"],
        text["formatter_blocks.farewell"]
    );
    assert_eq!(
        reference["formatter_blocks.greeting"],
        text["formatter_blocks.greeting"]
    );
    let inline = kit(leak(MANIFEST.replace("HELLO", "HEY")))
        .model_facing_text()
        .unwrap();
    assert_ne!(
        text["ExampleSource.text.variants.shout"],
        inline["ExampleSource.text.variants.shout"]
    );
    assert!(matches!(
        kit(leak(MANIFEST.replace("ref: greeting", "ref: missing"))).model_facing_text(),
        Err(KitError::Manifest { .. })
    ));
}

#[test]
fn model_facing_text_keeps_the_default_template_apart_from_a_variant_named_default() {
    let manifest = leak(MANIFEST.replace("shout:", "default:"));
    kit(manifest).check().unwrap();
    let text = kit(manifest).model_facing_text().unwrap();
    assert_eq!(
        text["ExampleSource.text.default"],
        text["formatter_blocks.greeting"]
    );
    assert_ne!(
        text["ExampleSource.text.variants.default"],
        text["ExampleSource.text.default"]
    );
    let changed = kit(leak(manifest.replace("Hello {name}", "Good day {name}")))
        .model_facing_text()
        .unwrap();
    assert_ne!(
        changed["ExampleSource.text.default"],
        text["ExampleSource.text.default"]
    );
    assert_eq!(
        changed["ExampleSource.text.variants.default"],
        text["ExampleSource.text.variants.default"]
    );
}

struct Source;
struct Sink {
    fail_on: Option<&'static str>,
    message: &'static str,
}
/// A sink that waits on the host's clock before accepting each token, within `timeout` when
/// one is set.
struct SleepySink {
    wait: Duration,
    timeout: Option<Duration>,
}
#[async_trait]
impl<H: ExecutionHost> NodeHandler<H> for Source {
    fn handler_id(&self) -> &'static str {
        "example.source"
    }
    async fn execute_node(
        &self,
        host: &H,
        runtime: &mut H::State,
        node: &FlowNode,
        _definition: &FlowNodeDefinition,
        values: Option<&HashMap<String, Value>>,
        token: &CancellationToken,
    ) -> Result<(), Error> {
        let value = values
            .and_then(|values| values.get("text"))
            .cloned()
            .unwrap_or(Value::Null);
        host.emit_flow_token(
            runtime,
            &node.id,
            "text",
            Token {
                token_type: "example.text".into(),
                value,
            },
            token,
        )
        .await
    }
}
#[async_trait]
impl<H: ExecutionHost> NodeHandler<H> for Sink {
    fn handler_id(&self) -> &'static str {
        "example.sink"
    }
    async fn execute_sink(
        &self,
        _host: &H,
        runtime: &mut H::State,
        _node: &FlowNode,
        _port: &str,
        value: Retained<Token>,
    ) -> Result<(), Error> {
        if self.fail_on.is_some_and(|run| runtime.run_id == run) {
            return Err(Error::internal(
                battersea_runtime::Failure::from(self.message)
                    .with_context("value", format!("{:?}", value.value)),
            ));
        }
        Ok(())
    }
}
#[async_trait]
impl NodeHandler<ReferenceHost<Vec<String>>> for SleepySink {
    fn handler_id(&self) -> &'static str {
        "example.sink"
    }
    async fn execute_sink(
        &self,
        host: &ReferenceHost<Vec<String>>,
        _runtime: &mut Run<Vec<String>>,
        _node: &FlowNode,
        _port: &str,
        _value: Retained<Token>,
    ) -> Result<(), battersea_runtime::Error> {
        let clock = host.clock().as_ref();
        let work = battersea_kit::clock::sleep(clock, self.wait);
        match self.timeout {
            Some(limit) => battersea_kit::clock::timeout(clock, limit, work)
                .await
                .map_err(|_elapsed| battersea_runtime::Error::internal("the work timed out")),
            None => {
                work.await;
                Ok(())
            }
        }
    }
}

fn register_token_types(registry: &mut Registry) -> Result<(), String> {
    registry
        .register_token_type("example.text", json!({"type": "string"}))
        .map_err(|error| error.to_string())
}

#[derive(Default)]
struct Example {
    fail_on: Option<&'static str>,
    message: &'static str,
    /// A sink that waits this long on the clock replaces the plain sink.
    wait: Option<Duration>,
    /// The sleepy sink's wait is bounded by this timeout.
    timeout: Option<Duration>,
    /// The kit state every run starts with.
    state: Vec<String>,
}
impl Fixture for Example {
    type Host = ReferenceHost<Vec<String>>;
    fn host(&self, clock: Arc<ManualClock>) -> Self::Host {
        let mut builder = RegistryBuilder::default();
        builder.register(Source).unwrap();
        match self.wait {
            Some(wait) => builder
                .register(SleepySink {
                    wait,
                    timeout: self.timeout,
                })
                .unwrap(),
            None => builder
                .register(Sink {
                    fail_on: self.fail_on,
                    message: self.message,
                })
                .unwrap(),
        }
        ReferenceHost::new(builder.build(), clock)
    }
    fn state(&self, host: &Self::Host, scheduler: SchedulerState) -> Run<Vec<String>> {
        host.state(scheduler, self.state.clone())
    }
    fn events(&self, host: &Self::Host, run_id: &str) -> Vec<ExecutionEvent> {
        host.run_events(run_id)
    }
}
/// The example kit's port access: no operations; the kit state is the observable state.
struct Access;
impl PortAccess<ReferenceHost<Vec<String>>, ()> for Access {
    async fn prepare(
        &self,
        _host: &ReferenceHost<Vec<String>>,
        _state: &mut Run<Vec<String>>,
        _operation: &(),
    ) -> Result<(), String> {
        Ok(())
    }
    async fn observe(
        &self,
        _host: &ReferenceHost<Vec<String>>,
        state: &Run<Vec<String>>,
    ) -> Result<Value, String> {
        Ok(json!(state.state))
    }
}

fn flow(key: &str) -> String {
    let limits = serde_json::to_string(&battersea_flow::FlowExecutionLimits::default()).unwrap();
    format!(
        r#"flow 1 "{key}" {{
    version = 3;
    title = "{key}";
    output_encoding = "xml";
    plain_fragment_delimiter = "blank_line";
    whitespace_mode = "trim";
    execution = {{"source_order": ["source"], "limits": {limits}}};
    node "source" "ExampleSource" {{"instance_name": "Source"}}
    node "sink" "ExampleSink" {{"instance_name": "Sink"}}
    edge "delivery" "source"."text" -> "sink"."text" {{"order": 0}}
}}"#
    )
}

fn case(name: &str, text: &str) -> Case {
    Case {
        name: name.into(),
        flow: flow(name),
        node: "source".into(),
        values: HashMap::from([("text".to_string(), json!(text))]),
        steps: vec![],
        cancel: false,
        before: vec![],
    }
}

fn suite_of(cases: Vec<Case>) -> Suite {
    Suite {
        kit: &KIT,
        manifests: vec![("example", MANIFEST)],
        register_token_types: |registry, _| register_token_types(registry),
        comparable_events: battersea_kit::conformance::same_events,
        cases,
    }
}
fn suite() -> Suite {
    suite_of(vec![case("first", "one"), case("second", "two")])
}

/// The scheduler state of the example flow `name` on `host`.
fn scheduler(host: &ReferenceHost<Vec<String>>, name: &str) -> SchedulerState {
    let mut registry = Registry::default();
    register_token_types(&mut registry).unwrap();
    for id in host.handlers().ids() {
        registry.register_handler(id).unwrap();
    }
    let catalog = battersea_flow::catalog::Catalog::from_manifest(MANIFEST, registry).unwrap();
    let catalog = host.handlers().bind_catalog(catalog).unwrap();
    let flow = battersea_flow::dsl::parse_flow_dsl(&flow(name)).unwrap();
    SchedulerState::new(name.into(), &flow, catalog.definitions().clone()).unwrap()
}

#[tokio::test]
async fn the_reference_host_converts_automation_writes_with_the_kits_registry() {
    let mut registry = Registry::default();
    registry
        .register_parameter_type(
            "example.shout",
            ParameterType::new(json!({"type": "string"}), None, |_| Ok(()))
                .with_automation_conversion(|value| {
                    Ok(json!(value.as_str().unwrap_or_default().to_uppercase()))
                }),
        )
        .unwrap();
    let clock = Arc::new(ManualClock::new(EPOCH_MS));
    let bare = Example::default().host(clock.clone());
    let kit = Example::default().host(clock).with_registry(registry);
    let parameter = FlowParameterDefinition {
        name: "volume".into(),
        datatype: FlowParameterDataType::named("example.shout"),
        editor: FlowParameterEditor {
            kind: FlowParameterEditorKind::String,
            min: None,
            max: None,
            values: vec![],
            source: None,
            default_value: None,
        },
        controller: None,
        short_description: None,
        long_description: None,
        shapes_output: true,
    };
    let state = kit.state(scheduler(&kit, "writes"), vec![]);
    let node = state.flow.nodes[0].clone();
    assert_eq!(
        kit.resolve_parameter_write(&state, &node, &parameter, &json!("loud"))
            .await
            .unwrap(),
        json!("LOUD")
    );
    let refused = bare
        .resolve_parameter_write(&state, &node, &parameter, &json!("loud"))
        .await
        .unwrap_err();
    assert_eq!(
        refused.reason_code(),
        Some(battersea_runtime::error_codes::INVALID_PARAMETER_WRITE)
    );
    assert!(
        format!("{:?}", refused.failure().cause).contains("Unknown datatype"),
        "{:?}",
        refused.failure()
    );
}

#[tokio::test]
async fn the_reference_host_runs_a_flow_on_its_manual_clock() {
    let fixture = Example::default();
    let played = conformance::play(&suite(), &fixture, &case("alone", "value"), &Access)
        .await
        .unwrap();
    assert_eq!(played.outcome, conformance::Outcome::Completed);
    let kinds = played
        .events
        .iter()
        .map(|event| event["kind"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds.first().map(String::as_str),
        Some("activation_accepted")
    );
    assert_eq!(
        kinds.last().map(String::as_str),
        Some("activation_execution_finished")
    );
    assert!(played
        .events
        .iter()
        .any(|event| event["kind"] == "token_receive" && event["detail"]["value"] == "value"));
    let clock = Arc::new(ManualClock::new(EPOCH_MS));
    let host = fixture.host(clock.clone());
    let mut state = host.state(scheduler(&host, "direct"), vec!["kit state".into()]);
    battersea_runtime::ActivationHost::run_activation(
        &host,
        &mut state,
        "source",
        HashMap::from([("text".to_string(), json!("direct"))]),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(state.state, ["kit state"]);
    assert!(matches!(
        host.phase("direct"),
        Some(RunPhase::CompletionPending)
    ));
    assert!(matches!(
        host.run_events("direct").last().map(|event| event.kind),
        Some(EventKind::ActivationExecutionFinished)
    ));
    assert_eq!(clock.unix_ms(), Some(EPOCH_MS));
    assert!(host.checkpoint_host_state(&state).is_err());
}

#[tokio::test]
async fn the_harness_passes_an_equal_host_and_names_the_first_diverging_case() {
    let suite = suite();
    let reference = Example::default();
    conformance::run(&suite, &reference, &Example::default(), &Access)
        .await
        .unwrap();
    let failure = conformance::run(
        &suite,
        &reference,
        &Example {
            fail_on: Some("second"),
            message: "refused",
            ..Example::default()
        },
        &Access,
    )
    .await
    .unwrap_err();
    assert_eq!(failure.case, "second");
    assert!(
        matches!(&*failure.divergence, Divergence::Outcome { candidate: conformance::Outcome::Failed { code, .. }, .. } if code == "internal"),
        "{failure}"
    );
    assert!(failure.to_string().starts_with("case \"second\""));
}

#[tokio::test]
async fn the_harness_compares_the_ports_observable_state() {
    let failure = conformance::run(
        &suite(),
        &Example::default(),
        &Example {
            state: vec!["a write the port acknowledged but lost".into()],
            ..Example::default()
        },
        &Access,
    )
    .await
    .unwrap_err();
    assert_eq!(failure.case, "first");
    assert!(
        matches!(&*failure.divergence, Divergence::State { reference, .. } if *reference == json!([])),
        "{failure}"
    );
}

#[tokio::test]
async fn the_harness_ignores_the_hosts_own_error_wording() {
    let suite = suite_of(vec![case("refused", "value")]);
    let failing = |message| Example {
        fail_on: Some("refused"),
        message,
        ..Example::default()
    };
    conformance::run(
        &suite,
        &failing("the reference says"),
        &failing("the candidate says"),
        &Access,
    )
    .await
    .unwrap();
    let played = conformance::play(&suite, &failing("wording"), &suite.cases[0], &Access)
        .await
        .unwrap();
    let error = played
        .events
        .iter()
        .find(|event| event["kind"] == "node_error")
        .expect("a failure record");
    assert!(error["summary"].as_str().unwrap().starts_with("wording"));
    let stripped = conformance::comparable(error);
    assert_eq!(stripped["summary"], "");
    assert_eq!(stripped["detail"]["error"]["message"], "");
    assert_eq!(stripped["detail"]["error"]["failure"]["message"], "");
    assert_eq!(
        stripped["detail"]["error"]["code"],
        error["detail"]["error"]["code"]
    );
    let finished = played.events.last().unwrap();
    assert_eq!(finished["kind"], "activation_execution_finished");
    assert_eq!(
        conformance::comparable(finished)["detail"]["outcome"]["message"],
        ""
    );
}

#[tokio::test]
async fn a_step_completes_a_wait_that_races_a_longer_timeout() {
    let (work, limit) = (Duration::from_secs(1), Duration::from_secs(5));
    let racing = |wait| Example {
        wait: Some(wait),
        timeout: Some(limit),
        ..Example::default()
    };
    let stepped = suite_of(vec![Case {
        steps: vec![work],
        ..case("raced", "value")
    }]);
    let played = conformance::play(&stepped, &racing(work), &stepped.cases[0], &Access)
        .await
        .unwrap();
    assert_eq!(played.outcome, conformance::Outcome::Completed);
    assert_eq!(played.unused_steps, 0);
    conformance::run(&stepped, &racing(work), &racing(work), &Access)
        .await
        .unwrap();
    let late = suite_of(vec![Case {
        steps: vec![limit],
        ..case("late", "value")
    }]);
    let played = conformance::play(&late, &racing(limit * 2), &late.cases[0], &Access)
        .await
        .unwrap();
    assert!(
        matches!(&played.outcome, conformance::Outcome::Failed { code, .. } if code == "internal"),
        "{:?}",
        played.outcome
    );
    assert_eq!(played.unused_steps, 0);
}

#[tokio::test]
async fn a_wait_the_case_does_not_step_fails_on_the_clock() {
    let second = Duration::from_secs(1);
    let stepped = suite_of(vec![Case {
        steps: vec![second],
        ..case("timed", "value")
    }]);
    let waits = |wait| Example {
        wait: Some(wait),
        ..Example::default()
    };
    conformance::run(&stepped, &waits(second), &waits(second), &Access)
        .await
        .unwrap();
    let failure = conformance::run(&stepped, &waits(second), &waits(second * 2), &Access)
        .await
        .unwrap_err();
    assert!(
        matches!(*failure.divergence, Divergence::WaitBeyondSteps { side: conformance::Side::Candidate, remaining } if remaining == second),
        "{failure}"
    );
    let unstepped = suite_of(vec![case("untimed", "value")]);
    let failure = conformance::run(&unstepped, &waits(second), &waits(second), &Access)
        .await
        .unwrap_err();
    assert!(
        matches!(
            *failure.divergence,
            Divergence::WaitBeyondSteps {
                side: conformance::Side::Reference,
                ..
            }
        ),
        "{failure}"
    );
    let failure = conformance::run(&stepped, &Example::default(), &Example::default(), &Access)
        .await
        .unwrap_err();
    assert!(
        matches!(
            *failure.divergence,
            Divergence::UnusedClockSteps {
                side: conformance::Side::Reference,
                remaining: 1
            }
        ),
        "{failure}"
    );
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Held {
    count: u32,
}
impl Versioned for Held {
    const STATE_VERSION: u32 = 7;
}

#[test]
fn a_run_state_round_trips_its_versioned_form_and_another_version_is_refused() {
    let versioned = Held { count: 3 }.to_versioned().unwrap();
    assert_eq!(versioned, json!({"version": 7, "state": {"count": 3}}));
    assert_eq!(Held::from_versioned(&versioned).unwrap(), Held { count: 3 });
    let other = json!({"version": 8, "state": {"count": 3}});
    assert!(Held::from_versioned(&other)
        .unwrap_err()
        .contains("is not 7"));
    assert!(Held::from_versioned(&json!({"state": {"count": 3}})).is_err());
}

/// contracts/kits.md, Host: the reference host admits a reservation within its budget,
/// refuses one beyond it with the kits' code and keeps what is settled.
#[tokio::test]
async fn the_reference_host_reserves_within_its_budget_and_keeps_what_is_settled() {
    let host = Example::default().host(Arc::new(ManualClock::new(EPOCH_MS)));
    let mut state = host.state(scheduler(&host, "spend"), vec![]);
    host.set_budget(Some(100));
    let estimate = Usage {
        output_tokens: Some(10),
        ..Usage::input(60)
    };
    let reservation = host
        .reserve(&mut state, "chat", estimate.clone())
        .await
        .unwrap();
    assert_eq!(
        (reservation.node.as_str(), &reservation.estimate),
        ("chat", &estimate)
    );
    assert_eq!(host.budget(), Some(30));
    let refused = host
        .reserve(&mut state, "chat", estimate.clone())
        .await
        .unwrap_err();
    let failure = refused.recoverable_node_failure().unwrap();
    assert_eq!(failure.code, battersea_kit::codes::SPEND_REFUSED);
    assert_eq!(host.budget(), Some(30));
    // A host with no budget admits every estimate, under an id of its own.
    host.set_budget(None);
    let second = host.reserve(&mut state, "embed", estimate).await.unwrap();
    assert_ne!(second.id, reservation.id);
    assert!(host.ledger().is_empty());
    let usage = Usage {
        output_tokens: Some(4),
        ..Usage::input(60)
    };
    host.settle(&mut state, reservation.clone(), usage.clone())
        .await
        .unwrap();
    assert_eq!(host.ledger(), [(reservation, usage)]);
}

/// contracts/kits.md, Host: the reference host's coordinator holds the passes it was built
/// with, and every run reaches that coordinator.
#[tokio::test]
async fn the_reference_host_coordinates_the_passes_it_was_built_with() {
    let clock = Arc::new(ManualClock::new(EPOCH_MS));
    let none = Example::default().host(clock.clone());
    let state = none.state(scheduler(&none, "none"), vec![]);
    assert!(none.work(&state).counts().await.unwrap().is_empty());
    let host = Example::default()
        .host(clock)
        .with_passes(vec![Pass::map("example.pass", Digest::of(["example"]))]);
    let state = host.state(scheduler(&host, "held"), vec![]);
    let work = host.work(&state);
    assert!(Arc::ptr_eq(&work, host.coordinator()));
    let counts = work.counts().await.unwrap();
    assert_eq!(
        counts.keys().map(ToString::to_string).collect::<Vec<_>>(),
        ["example.pass"]
    );
}

/// contracts/kits.md, Reference host: runs on one host share the kit's store and each keeps
/// its own run state; a state made afresh shares nothing.
#[test]
fn runs_share_the_reference_store_and_keep_their_own_run_state() {
    let first = Shared::new(vec!["seeded"], 1);
    let second = first.another_run(2);
    second.store().push("written by the second run");
    assert_eq!(*first.store(), ["seeded", "written by the second run"]);
    assert_eq!((first.run, second.run), (1, 2));
    assert_eq!(*Shared::new(vec!["seeded"], 3).store(), ["seeded"]);
}

#[test]
fn a_coordinators_refusal_of_an_assignment_is_the_kits_recoverable_code() {
    let refusal = |code| battersea_work::Error {
        code,
        failure: Failure::from("refused"),
    };
    for code in [
        battersea_work::codes::UNKNOWN_ASSIGNMENT,
        battersea_work::codes::NOT_ASSIGNED,
    ] {
        let error = battersea_kit::node::refused("example.unknown_assignment", refusal(code));
        let failure = error.recoverable_node_failure().unwrap();
        assert_eq!(failure.code, "example.unknown_assignment");
    }
    let error = battersea_kit::node::refused(
        "example.unknown_assignment",
        refusal(battersea_work::codes::STORE),
    );
    assert_eq!(error.code(), "internal");
    assert!(error.recoverable_node_failure().is_none());
}

#[test]
fn a_suite_registers_the_shared_vocabulary_for_a_kit_other_than_the_generic_kit() {
    let mut registry = Registry::default();
    suite().register(&mut registry).unwrap();
    for name in battersea_kit::SHARED_TOKEN_TYPES {
        assert!(
            registry.register_token_type(name, json!(true)).is_err(),
            "{name} is registered"
        );
    }
}
