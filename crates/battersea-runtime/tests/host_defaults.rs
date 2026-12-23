//! A host that supplies only its handlers, its datatype registry and its event sink.
use async_trait::async_trait;
use battersea_flow::{
    registry::{ParameterType, Registry},
    *,
};
use battersea_runtime::*;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Mutex};
use tokio_util::sync::CancellationToken;

struct Host {
    handlers: HandlerRegistry<Self>,
    registry: Registry,
    events: Mutex<Vec<ExecutionEvent>>,
}
#[async_trait]
impl ExecutionHost for Host {
    type State = Run<()>;
    fn handlers(&self) -> &HandlerRegistry<Self> {
        &self.handlers
    }
    fn registry(&self) -> &Registry {
        &self.registry
    }
    async fn execution_event(&self, _run: &Run<()>, event: ExecutionEvent) {
        self.events.lock().unwrap().push(event);
    }
}
impl ActivationHost for Host {}

/// Emits its `value` parameter on `out`.
struct Emit;
#[async_trait]
impl NodeHandler<Host> for Emit {
    fn handler_id(&self) -> &'static str {
        "test.emit"
    }
    async fn execute_node(
        &self,
        host: &Host,
        run: &mut Run<()>,
        node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _values: Option<&HashMap<String, Value>>,
        token: &CancellationToken,
    ) -> Result<(), Error> {
        let value = Token {
            token_type: "text".into(),
            value: node.parameter_values["value"].clone(),
        };
        host.emit_flow_token(run, &node.id, "out", value, token)
            .await
    }
}

fn definitions() -> HashMap<String, FlowNodeDefinition> {
    [
        json!({"class_name": "Emit", "kind": "source", "short_description": "emit",
            "long_description": "emit", "handler_id": "test.emit",
            "interfaces": ["IFlowNodeActivate"],
            "output_ports": [{"name": "out", "kind": "output", "token_type": "text",
                "mode": "final_value", "phase": "execution"}]}),
        json!({"class_name": "Target", "kind": "sink", "short_description": "target",
            "long_description": "target", "handler_id": "test.emit",
            "parameters": [{"name": "count", "datatype": {"kind": "test.count"},
                "editor": {"kind": "unsigned"}}],
            "automation_ports": [{"name": "count", "parameter_name": "count",
                "token_type": "text"}]}),
    ]
    .into_iter()
    .map(|value| {
        let definition: FlowNodeDefinition = serde_json::from_value(value).unwrap();
        (definition.class_name.clone(), definition)
    })
    .collect()
}

fn fixture(value: Value) -> (Host, Run<()>) {
    let flow: FlowDocument = serde_json::from_value(json!({
        "version": battersea_flow::document::FLOW_DOCUMENT_VERSION, "flow_key": "defaults",
        "title": "defaults", "output_encoding": "xml",
        "plain_fragment_delimiter": "blank_line", "whitespace_mode": "trim",
        "execution": {"source_order": ["emit"], "limits": FlowExecutionLimits::default()},
        "nodes": [
            {"id": "emit", "definition_name": "Emit", "instance_name": "emit",
                "parameter_values": {"value": value}},
            {"id": "target", "definition_name": "Target", "instance_name": "target",
                "parameter_values": {"count": 0}}
        ],
        "edges": [{"id": "write", "source_node_id": "emit", "source_port": "out",
            "target_node_id": "target", "target_port": "count"}]
    }))
    .unwrap();
    let mut handlers = RegistryBuilder::default();
    handlers.register(Emit).unwrap();
    let mut registry = Registry::default();
    registry
        .register_parameter_type(
            "test.count",
            ParameterType::new(json!({"type": "integer"}), None, |_| Ok(()))
                .with_automation_conversion(|value| {
                    value
                        .as_str()
                        .and_then(|text| text.parse::<u64>().ok())
                        .map(|count| json!(count))
                        .ok_or_else(|| "The value is not a count.".to_string())
                }),
        )
        .unwrap();
    let host = Host {
        handlers: handlers.build(),
        registry,
        events: Mutex::default(),
    };
    let scheduler = SchedulerState::new("defaults".into(), &flow, definitions()).unwrap();
    (host, Run::new(scheduler, ()))
}

/// The host converts an automated parameter write through its registry. A value the
/// parameter's datatype cannot hold is rejected and the parameter keeps its value.
#[tokio::test]
async fn a_host_of_handlers_registry_and_events_runs_an_automated_parameter_write() {
    let (host, mut run) = fixture(json!("7"));
    host.run_activation(&mut run, "emit", HashMap::new(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        run.nodes_by_id["target"].parameter_values["count"],
        json!(7)
    );
    assert!(host
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|event| event.kind == EventKind::AutomationWrite));

    let (host, mut run) = fixture(json!("seven"));
    host.run_activation(&mut run, "emit", HashMap::new(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        run.nodes_by_id["target"].parameter_values["count"],
        json!(0)
    );
    let rejected: Vec<_> = host
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.kind == EventKind::AutomationRejected)
        .map(|event| event.summary.clone())
        .collect();
    assert_eq!(rejected, ["Parameter value cannot be converted."]);
    let target = run.nodes_by_id["target"].clone();
    let parameter = run.definitions["Target"].parameters[0].clone();
    let refused = host
        .resolve_parameter_write(&run, &target, &parameter, &json!("seven"))
        .await
        .unwrap_err();
    assert_eq!(refused.class(), ErrorClass::InvalidRequest);
    assert_eq!(
        refused.reason_code(),
        Some(error_codes::INVALID_PARAMETER_WRITE)
    );
}
