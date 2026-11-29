//! A separately compiled application implementing nodes through the public SDK.
use async_trait::async_trait;
use battersea_flow::{
    catalog::{Catalog, NodeDefinition},
    registry::Registry,
    *,
};
use battersea_runtime::*;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    ops::{Deref, DerefMut},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

/// The application's own refusal codes, beside the runtime's `error_codes`.
mod codes {
    pub const INVALID_PARAMETER_WRITE: &str = "invalid_parameter_write";
    pub const INVALID_FLOW: &str = "invalid_flow";
    pub const ALREADY_ACCEPTED: &str = "already_accepted";
}
#[derive(Debug)]
struct Error {
    code: &'static str,
    reason: Option<&'static str>,
    failure: battersea_runtime::Failure,
}
impl Error {
    fn new(
        code: &'static str,
        reason: Option<&'static str>,
        failure: impl Into<battersea_runtime::Failure>,
    ) -> Self {
        Self {
            code,
            reason,
            failure: failure.into(),
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.failure)
    }
}
impl std::error::Error for Error {}
impl ExecutionError for Error {
    fn invalid_request(
        reason: &'static str,
        failure: impl Into<battersea_runtime::Failure>,
    ) -> Self {
        Self::new("invalid_request", Some(reason), failure)
    }
    fn internal(failure: impl Into<battersea_runtime::Failure>) -> Self {
        Self::new("internal", None, failure)
    }
    fn cancelled(reason: &'static str, failure: impl Into<battersea_runtime::Failure>) -> Self {
        Self::new("cancelled", Some(reason), failure)
    }
    fn interrupted(reason: &'static str, failure: impl Into<battersea_runtime::Failure>) -> Self {
        Self::new("interrupted", Some(reason), failure)
    }
    fn code(&self) -> &str {
        self.code
    }
    fn reason_code(&self) -> Option<&str> {
        self.reason
    }
    fn failure(&self) -> &battersea_runtime::Failure {
        &self.failure
    }
}
struct Run {
    scheduler: SchedulerState,
    output: Vec<Retained<Value>>,
    order: Vec<&'static str>,
}
impl Deref for Run {
    type Target = SchedulerState;
    fn deref(&self) -> &Self::Target {
        &self.scheduler
    }
}
impl DerefMut for Run {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.scheduler
    }
}
struct Application {
    handlers: HandlerRegistry<Self>,
    phases: Mutex<HashMap<String, RunPhase>>,
    events: Mutex<Vec<ExecutionEvent>>,
    fail_accept: bool,
    fail_completion: bool,
}
#[derive(battersea_derive::NodeDefinition)]
#[node_definition(manifest = r#"
node_definitions:
  - class_name: Source
    short_description: Source
    long_description: Source
    handler_id: example.source
    kind: source
    output_ports:
      - {name: text, kind: output, token_type: prompt.fragment, mode: final_value, phase: snapshot}
"#)]
struct Source;
#[derive(battersea_derive::NodeDefinition)]
#[node_definition(manifest = r#"
node_definitions:
  - class_name: Sink
    short_description: Sink
    long_description: Sink
    handler_id: example.sink
    kind: sink
    input_ports:
      - {name: text, kind: input, token_type: prompt.fragment, mode: final_value, phase: execution}
"#)]
struct Sink;
#[async_trait]
impl NodeHandler<Application> for Source {
    fn handler_id(&self) -> &'static str {
        "example.source"
    }
    async fn execute_node(
        &self,
        host: &Application,
        run: &mut Run,
        node: &FlowNode,
        _definition: &FlowNodeDefinition,
        values: Option<&HashMap<String, Value>>,
        token: &CancellationToken,
    ) -> Result<(), Error> {
        run.order.push("source");
        let value = values
            .and_then(|v| v.get("text"))
            .cloned()
            .unwrap_or(Value::Null);
        if value == json!("panic") {
            panic!("fixture unwinding panic");
        }
        host.emit_flow_token(
            run,
            &node.id,
            "text",
            Token {
                token_type: if value == json!("wrong-type") {
                    "invalid".into()
                } else {
                    "prompt.fragment".into()
                },
                value,
            },
            token,
        )
        .await
    }
}
#[async_trait]
impl NodeHandler<Application> for Sink {
    fn handler_id(&self) -> &'static str {
        "example.sink"
    }
    async fn execute_sink(
        &self,
        _host: &Application,
        run: &mut Run,
        _node: &FlowNode,
        _port: &str,
        token: Retained<Token>,
    ) -> Result<(), Error> {
        run.order.push("sink");
        run.output.push(
            run.retention
                .retain("output", token.value.clone())
                .map_err(|message| {
                    Error::invalid_request(
                        error_codes::CAPACITY_EXHAUSTED,
                        battersea_runtime::Failure::from("Output retention capacity is exhausted.")
                            .caused_by_text(message),
                    )
                })?,
        );
        Ok(())
    }
}
#[async_trait]
impl ExecutionHost for Application {
    type State = Run;
    type Error = Error;
    fn controller_activation_effects(
        &self,
        run: &mut Run,
        _node: &str,
        _values: &HashMap<String, Value>,
    ) {
        run.order.push("controller");
    }
    fn handlers(&self) -> &HandlerRegistry<Self> {
        &self.handlers
    }
    async fn execution_event(&self, _run: &Run, event: ExecutionEvent) {
        self.events.lock().unwrap().push(event);
    }
    async fn resolve_parameter_write(
        &self,
        _run: &Run,
        _node: &FlowNode,
        parameter: &FlowParameterDefinition,
        value: &Value,
    ) -> Result<Value, Error> {
        Registry::default()
            .convert_automation_value(parameter, value)
            .map_err(|e| {
                Error::invalid_request(
                    codes::INVALID_PARAMETER_WRITE,
                    battersea_runtime::Failure::from("Parameter value cannot be converted.")
                        .caused_by_text(e.to_string()),
                )
            })
    }
    async fn commit_parameter_write(
        &self,
        _run: &mut Run,
        _node: &FlowNode,
        _parameter: &FlowParameterDefinition,
        _value: &Value,
    ) -> Result<(), Error> {
        Ok(())
    }
    fn prepare_logic_outputs(
        &self,
        node: &FlowNode,
        definition: &FlowNodeDefinition,
        actions: &[FlowActionPortDefinition],
        signals: &[FlowSignalPortDefinition],
        fired: &HashSet<String>,
        enabled: bool,
    ) -> Result<Vec<String>, Error> {
        battersea_nodes::logic::prepare_logic_outputs(
            node, definition, actions, signals, fired, enabled,
        )
        .map_err(battersea_nodes::NodeError::into_host)
    }
    fn logic_gate_label(&self, _node: &FlowNode, definition: &FlowNodeDefinition) -> String {
        definition.class_name.clone()
    }
}
#[async_trait]
impl ActivationHost for Application {
    fn validate_activation(&self, run: &Run) -> Result<(), Error> {
        let mut registry = Registry::default();
        battersea_nodes::register_token_types(&mut registry).unwrap();
        for id in self.handlers.ids() {
            registry.register_handler(id).unwrap();
        }

        let validation =
            battersea_flow::validation::validate_document(&run.flow, &run.definitions, &registry);
        if validation.valid {
            Ok(())
        } else {
            Err(Error::invalid_request(
                codes::INVALID_FLOW,
                battersea_runtime::Failure::from("Flow is invalid.")
                    .caused_by_text(format!("{:?}", validation.issues)),
            ))
        }
    }

    async fn accept_activation(&self, run: &Run, _node: &str) -> Result<(), Error> {
        if self.fail_accept {
            return Err(Error::internal("storage unavailable"));
        }
        let mut phases = self.phases.lock().unwrap();
        if phases.contains_key(&run.run_id) {
            return Err(Error::invalid_request(
                codes::ALREADY_ACCEPTED,
                "already accepted",
            ));
        }
        phases.insert(run.run_id.clone(), RunPhase::Accepted);
        Ok(())
    }
    async fn preflight_activation(&self, run: &mut Run) -> Result<(), Error> {
        run.order.push("preflight");
        Ok(())
    }
    async fn complete_execution(&self, run: &mut Run) -> Result<(), Error> {
        run.order.push("complete");
        Ok(())
    }
    async fn retain_execution_phase(&self, run: &Run, phase: RunPhase) -> Result<(), Error> {
        if self.fail_completion {
            return Err(Error::internal("completion storage unavailable"));
        }
        self.phases
            .lock()
            .unwrap()
            .insert(run.run_id.clone(), phase);
        Ok(())
    }
}
fn application() -> Application {
    let mut builder = RegistryBuilder::default();
    let mut registry = Registry::default();
    battersea_nodes::register_token_types(&mut registry).unwrap();
    builder.register_defined(Source, &registry).unwrap();
    builder.register_defined(Sink, &registry).unwrap();
    battersea_nodes::register_handlers(&mut builder).unwrap();
    battersea_nodes::conformance::register_probe_handlers(&mut builder).unwrap();
    Application {
        handlers: builder.build(),
        phases: Mutex::default(),
        events: Mutex::default(),
        fail_accept: false,
        fail_completion: false,
    }
}
fn run(id: &str) -> Run {
    let mut registry = Registry::default();
    battersea_nodes::register_token_types(&mut registry).unwrap();
    registry.register_handler("example.source").unwrap();
    registry.register_handler("example.sink").unwrap();
    for id in application().handlers.ids() {
        if id != "example.source" && id != "example.sink" {
            registry.register_handler(id).unwrap();
        }
    }

    let mut definitions =
        battersea_flow::catalog::parse_definition_manifest(&registry, battersea_nodes::MANIFEST)
            .unwrap();
    definitions.extend([
        Source::definition(&registry).unwrap(),
        Sink::definition(&registry).unwrap(),
    ]);
    let catalog = Catalog::from_definitions(definitions, registry).unwrap();
    let limits = serde_json::to_string(&FlowExecutionLimits::default()).unwrap();
    let flow = battersea_flow::dsl::parse_flow_dsl(&format!(
        r#"
flow 1 "example" {{
    version = 3;
    title = "Example";
    output_encoding = "xml";
    plain_fragment_delimiter = "blank_line";
    whitespace_mode = "trim";
    execution = {{"source_order":["source"],"limits":{limits}}};
    node "source" "Source" {{"instance_name":"Source"}}
    node "sink" "Sink" {{"instance_name":"Sink"}}
    edge "delivery" "source"."text" -> "sink"."text" {{"order":0}}
}}
"#
    ))
    .unwrap();
    let catalog = application().handlers.bind_catalog(catalog).unwrap();
    assert!(catalog.validate(&flow).valid);
    Run {
        scheduler: SchedulerState::new(id.into(), &flow, catalog.definitions().clone()).unwrap(),
        output: vec![],
        order: vec![],
    }
}
fn fanout_run(id: &str) -> Run {
    let mut state = run(id);
    let mut flow = serde_json::to_value(&state.flow).unwrap();
    flow["nodes"].as_array_mut().unwrap().push(json!({"id":"copy", "definition_name":"Multiplexer", "instance_name":"Copy", "parameter_values":{"output_ports":2}}));
    flow["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"second", "definition_name":"Sink", "instance_name":"Second"}));
    flow["edges"] = json!([
        {"id":"input", "source_node_id":"source", "source_port":"text", "target_node_id":"copy", "target_port":"input", "kind":"token", "order":0},
        {"id":"first", "source_node_id":"copy", "source_port":"output-0", "target_node_id":"sink", "target_port":"text", "kind":"token", "order":0},
        {"id":"second", "source_node_id":"copy", "source_port":"output-1", "target_node_id":"second", "target_port":"text", "kind":"token", "order":1}
    ]);
    let flow = battersea_flow::document::load_document(&flow.to_string()).unwrap();
    state.scheduler = SchedulerState::new(id.into(), &flow, state.definitions.clone()).unwrap();
    state
}
async fn demonstrate_generic_fanout() -> Result<(), Error> {
    let app = application();
    let mut state = fanout_run("generic-fanout");
    let payload = json!("Application-owned content");
    app.run_activation(
        &mut state,
        "source",
        HashMap::from([("text".into(), payload.clone())]),
        CancellationToken::new(),
    )
    .await?;
    assert_eq!(
        state
            .output
            .iter()
            .map(|value| (**value).clone())
            .collect::<Vec<_>>(),
        vec![payload.clone(), payload]
    );
    Ok(())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let app = application();
    let mut run = run("standalone");
    let payload = json!("Application-owned content");
    app.run_activation(
        &mut run,
        "source",
        HashMap::from([("text".into(), payload.clone())]),
        CancellationToken::new(),
    )
    .await?;
    assert_eq!(
        run.output
            .iter()
            .map(|value| (**value).clone())
            .collect::<Vec<_>>(),
        vec![payload]
    );
    demonstrate_generic_fanout().await?;
    Ok(())
}
#[cfg(test)]
mod tests {
    #[test]
    fn defined_registration_rejects_mismatches_and_duplicates_without_replacing_handlers() {
        use super::*;
        struct Mismatch;
        impl NodeDefinition for Mismatch {
            const DEFINITION_MANIFEST: &'static str = Source::DEFINITION_MANIFEST;
        }
        #[async_trait]
        impl NodeHandler<Application> for Mismatch {
            fn handler_id(&self) -> &'static str {
                "example.other"
            }
        }
        let mut registry = Registry::default();
        battersea_nodes::register_token_types(&mut registry).unwrap();
        let mut builder = RegistryBuilder::<Application>::default();
        assert!(builder.register_defined(Mismatch, &registry).is_err());
        builder.register_defined(Source, &registry).unwrap();
        assert!(builder.register_defined(Source, &registry).is_err());
        let handlers = builder.build();
        assert!(handlers.get("example.other").is_err());
        assert!(handlers.get("example.source").is_ok());
        assert_eq!(handlers.ids().count(), 1);
    }

    use super::*;
    #[tokio::test]
    async fn generic_multiplexer_preserves_each_routed_payload() {
        demonstrate_generic_fanout().await.unwrap();
    }
    #[tokio::test]
    async fn a_separately_compiled_node_runs_without_a_product_session() {
        let app = application();
        let mut run = run("custom-node");
        let payload = json!("authored value");
        app.run_activation(
            &mut run,
            "source",
            HashMap::from([("text".into(), payload.clone())]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            run.output
                .iter()
                .map(|value| (**value).clone())
                .collect::<Vec<_>>(),
            vec![payload]
        );
        assert_eq!(
            run.order,
            ["preflight", "source", "sink", "controller", "complete"]
        );
        assert!(matches!(
            app.phases.lock().unwrap().get(&run.run_id),
            Some(RunPhase::CompletionPending)
        ));
        let events = app.events.lock().unwrap();
        assert!(events
            .iter()
            .all(|e| e.run_id == run.run_id && e.flow_key == run.flow.flow_key));
        assert!(events.windows(2).all(|w| w[1].sequence > w[0].sequence));
        assert!(matches!(
            events.last().unwrap().kind,
            EventKind::ActivationExecutionFinished
        ));
    }
    /// The generic kit's suite reaches this host only through its fixture.
    struct Fixture;
    impl battersea_kit::conformance::Fixture for Fixture {
        type Host = Application;
        fn host(&self, _clock: std::sync::Arc<battersea_kit::ManualClock>) -> Application {
            application()
        }
        fn state(&self, _host: &Application, scheduler: SchedulerState) -> Run {
            Run {
                scheduler,
                output: vec![],
                order: vec![],
            }
        }
        fn events(&self, host: &Application, run_id: &str) -> Vec<ExecutionEvent> {
            host.events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event.run_id == run_id)
                .cloned()
                .collect()
        }
    }
    #[tokio::test]
    async fn the_generic_kit_suite_passes_on_this_host() {
        battersea_nodes::conformance::run(&Fixture).await.unwrap();
    }
    #[test]
    fn a_host_without_durable_state_refuses_checkpoints() {
        let app = application();
        let state = run("no-checkpoints");
        let Err(capture) = app.checkpoint_host_state(&state) else {
            panic!("the host has no checkpoint format");
        };
        assert_eq!(
            capture.reason_code(),
            Some(error_codes::UNSUPPORTED_HOST_OPERATION)
        );
        let saved = recovery::VersionedState {
            version: 1,
            value: json!({}),
        };
        let Err(restore) = app.restore_host_state(state.scheduler, saved) else {
            panic!("the host has no checkpoint format");
        };
        assert_eq!(
            restore.reason_code(),
            Some(error_codes::UNSUPPORTED_HOST_OPERATION)
        );
    }
    #[test]
    fn duplicate_registration_cannot_replace_a_handler() {
        let mut builder = RegistryBuilder::<Application>::default();
        builder.register(Source).unwrap();
        assert!(builder.register(Source).is_err());
        assert!(builder.build().get("example.source").is_ok());
    }
    #[tokio::test]
    async fn missing_handlers_fail_before_acceptance() {
        let mut app = application();
        app.handlers = RegistryBuilder::default().build();
        let mut run = run("missing");
        let error = app
            .run_activation(&mut run, "source", HashMap::new(), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.reason_code(), Some(error_codes::UNKNOWN_HANDLER));
        assert!(app.phases.lock().unwrap().is_empty());
        assert!(run.order.is_empty());
    }
    #[tokio::test]
    async fn failures_cancellation_and_panics_keep_the_accepted_identity() {
        for (input, reason) in [
            ("wrong-type", error_codes::INCOMPATIBLE_TOKEN_TYPE),
            ("panic", error_codes::ACTIVATION_PANICKED),
            ("cancel", error_codes::ACTIVATION_CANCELLED),
        ] {
            let app = application();
            let mut run = run(input);
            let token = CancellationToken::new();
            if input == "cancel" {
                token.cancel();
            }
            let error = app
                .run_activation(
                    &mut run,
                    "source",
                    HashMap::from([("text".into(), json!(input))]),
                    token,
                )
                .await
                .unwrap_err();
            assert_eq!(error.reason_code(), Some(reason), "{input}");
            let phases = app.phases.lock().unwrap();
            let Some(RunPhase::Terminal { outcome }) = phases.get(&run.run_id) else {
                panic!("terminal outcome required")
            };
            assert!(matches!(
                (input, outcome),
                ("wrong-type", Outcome::Failed { .. })
                    | ("panic", Outcome::Interrupted { .. })
                    | ("cancel", Outcome::Cancelled { .. })
            ));
            assert!(run.output.is_empty());
        }
    }
    #[tokio::test]
    async fn storage_failures_never_report_durable_success_or_repeat_execution() {
        let mut app = application();
        let mut state = run("storage");
        app.fail_accept = true;
        assert!(app
            .run_activation(
                &mut state,
                "source",
                HashMap::new(),
                CancellationToken::new()
            )
            .await
            .is_err());
        assert!(state.order.is_empty());
        app.fail_accept = false;
        app.fail_completion = true;
        assert!(app
            .run_activation(
                &mut state,
                "source",
                HashMap::new(),
                CancellationToken::new()
            )
            .await
            .is_err());
        assert!(matches!(
            app.phases.lock().unwrap().get(&state.run_id),
            Some(RunPhase::Accepted)
        ));
        let calls = state.output.len();
        assert!(app
            .run_activation(
                &mut state,
                "source",
                HashMap::new(),
                CancellationToken::new()
            )
            .await
            .is_err());
        assert_eq!(state.output.len(), calls);
    }
}
