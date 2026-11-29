//! Source order, queue limits and version admission of the execution contract.
use battersea_flow::{
    document::{
        load_document, serialize_canonical_document, DocumentInspection, FLOW_DOCUMENT_VERSION,
    },
    execution::{ordered_sources, validate_execution_contract},
    issue_codes, FlowDocument, FlowExecutionLimits, FlowNodeDefinition, FlowQueueLimits,
};
use serde_json::{json, Value};
use std::collections::HashMap;

fn definitions() -> HashMap<String, FlowNodeDefinition> {
    [
        json!({"class_name":"Source","short_description":"Source","long_description":"Source","kind":"source","handler_id":"test.source",
            "output_ports":[{"name":"out","kind":"output","token_type":"text","mode":"final_value","phase":"snapshot"}]}),
        json!({"class_name":"Hybrid","short_description":"Hybrid","long_description":"Hybrid","kind":"hybrid","handler_id":"test.hybrid",
            "input_ports":[{"name":"budget","kind":"input","token_type":"text","display_class":"source","mode":"final_value","phase":"snapshot"}],
            "output_ports":[{"name":"out","kind":"output","token_type":"text","mode":"final_value","phase":"snapshot"}]}),
        json!({"class_name":"Stream","short_description":"Stream","long_description":"Stream","kind":"inline","handler_id":"test.stream",
            "output_ports":[{"name":"out","kind":"output","token_type":"text","mode":"stream","phase":"execution"}]}),
        json!({"class_name":"Sink","short_description":"Sink","long_description":"Sink","kind":"sink","handler_id":"test.sink",
            "input_ports":[{"name":"in","kind":"input","token_type":"text","mode":"stream","phase":"execution"}]}),
    ].into_iter().map(|v| {
        let definition: FlowNodeDefinition = serde_json::from_value(v).unwrap();
        (definition.class_name.clone(), definition)
    }).collect()
}

fn node(id: &str, definition: &str) -> Value {
    json!({"id":id,"definition_name":definition,"instance_name":format!("Label for {id}"),"parameter_values":{"authored":{"nested":[false,23]}}})
}

/// A document within the execution contract: `hybrid` takes its snapshot input from `a-source`,
/// and `stream` feeds `sink` through a queue.
fn flow() -> Value {
    json!({"version":FLOW_DOCUMENT_VERSION,"flow_key":"execution-fixture","title":"Execution fixture",
        "output_encoding":"xml","plain_fragment_delimiter":"blank_line","whitespace_mode":"trim",
        "execution":{"source_order":["hybrid","z-source","a-source"],"limits":FlowExecutionLimits::default()},
        "nodes":[node("hybrid","Hybrid"),node("z-source","Source"),node("a-source","Source"),node("stream","Stream"),node("sink","Sink")],
        "edges":[
            {"id":"dependency","source_node_id":"a-source","source_port":"out","target_node_id":"hybrid","target_port":"budget","order":7},
            {"id":"stream-edge","source_node_id":"stream","source_port":"out","target_node_id":"sink","target_port":"in","order":3,"queue":FlowQueueLimits::default()}
        ],"layout":{"editor":{"positions":[13,27],"future":["opaque"]}},"metadata":{"extension":{"keep":true}}
    })
}

fn document(raw: Value) -> FlowDocument {
    serde_json::from_value(raw).unwrap()
}

#[test]
fn source_order_follows_dependencies_then_declared_priority_whatever_the_stored_order() {
    let definitions = definitions();
    let flow = document(flow());
    validate_execution_contract(&flow, &definitions).unwrap();
    let order = ordered_sources(&flow, &definitions).unwrap();
    let index = |id: &str| order.iter().position(|v| v == id).unwrap();
    assert!(
        index("a-source") < index("hybrid"),
        "source-phase dependency wins"
    );
    assert!(
        index("z-source") < index("a-source"),
        "independent source priority is preserved"
    );
    let mut shuffled = flow.clone();
    shuffled.nodes.reverse();
    shuffled.edges.reverse();
    for node in &mut shuffled.nodes {
        node.instance_name = "Different title".into();
    }
    assert_eq!(ordered_sources(&shuffled, &definitions).unwrap(), order);
    let round_trip = load_document(&serialize_canonical_document(&flow).unwrap()).unwrap();
    assert_eq!(ordered_sources(&round_trip, &definitions).unwrap(), order);
}

#[test]
fn supported_version_requires_an_explicit_execution_policy() {
    let mut raw = flow();
    load_document(&raw.to_string()).unwrap();
    raw.as_object_mut().unwrap().remove("execution").unwrap();
    assert!(load_document(&raw.to_string()).is_err());
}

#[test]
fn source_order_must_list_every_source_exactly_once_and_reject_cycles() {
    let definitions = definitions();
    for order in [
        vec![],
        vec!["a-source", "a-source", "hybrid"],
        vec!["a-source", "z-source", "missing"],
    ] {
        let mut flow = document(flow());
        flow.execution.source_order = order.into_iter().map(String::from).collect();
        assert!(ordered_sources(&flow, &definitions).is_err());
    }
    let mut cyclic = flow();
    cyclic["nodes"][1] = node("z-source", "Hybrid");
    ordered_sources(&document(cyclic.clone()), &definitions).unwrap();
    cyclic["edges"].as_array_mut().unwrap().extend([
        json!({"id":"cycle-a","source_node_id":"hybrid","source_port":"out","target_node_id":"z-source","target_port":"budget"}),
        json!({"id":"cycle-b","source_node_id":"z-source","source_port":"out","target_node_id":"hybrid","target_port":"budget"}),
    ]);
    let cyclic = document(cyclic);
    assert!(ordered_sources(&cyclic, &definitions).is_err());
    assert_eq!(
        validate_execution_contract(&cyclic, &definitions)
            .unwrap_err()
            .code,
        issue_codes::INVALID_EXECUTION_CONTRACT
    );
}

#[test]
fn invalid_capacities_and_stream_final_mismatch_fail_validation() {
    let definitions = definitions();
    for change in [
        "zero_items",
        "zero_bytes",
        "event_too_large",
        "no_queue",
        "queue_on_final_value",
        "wrong_mode",
    ] {
        let mut raw = flow();
        match change {
            "zero_items" => raw["edges"][1]["queue"]["items"] = json!(0),
            "zero_bytes" => raw["execution"]["limits"]["retained_bytes"] = json!(0),
            "event_too_large" => raw["edges"][1]["queue"]["max_event_bytes"] = json!(u32::MAX),
            "no_queue" => {
                raw["edges"][1].as_object_mut().unwrap().remove("queue");
            }
            "queue_on_final_value" => raw["edges"][0]["queue"] = json!(FlowQueueLimits::default()),
            "wrong_mode" => raw["edges"][1]["source_node_id"] = json!("z-source"),
            _ => unreachable!(),
        }
        assert_eq!(
            validate_execution_contract(&document(raw), &definitions)
                .unwrap_err()
                .code,
            issue_codes::INVALID_EXECUTION_CONTRACT,
            "{change}"
        );
    }
}

#[test]
fn typed_documents_cannot_bypass_version_inspection() {
    let mut flow = document(flow());
    flow.version = FLOW_DOCUMENT_VERSION + 1;
    assert_eq!(
        validate_execution_contract(&flow, &definitions())
            .unwrap_err()
            .code,
        issue_codes::UNSUPPORTED_DOCUMENT_VERSION
    );
    let inspected = DocumentInspection::from(flow.clone());
    assert!(matches!(inspected, DocumentInspection::Incompatible { .. }));
    assert!(inspected.supported().is_err());
    assert!(DocumentInspection::Supported(Box::new(flow))
        .supported()
        .is_err());
}

#[test]
fn catalogue_accepts_token_fanout_but_requires_one_producer_per_input() {
    let definitions = definitions();
    let mut entries = vec![definitions["Stream"].clone(), definitions["Sink"].clone()];
    entries[0].kind = battersea_flow::FlowNodeClass::Source;
    let mut registry = battersea_flow::registry::Registry::default();
    registry.register_token_type("text", json!(true)).unwrap();
    for definition in &entries {
        registry.register_handler(&definition.handler_id).unwrap();
    }
    let catalogue = battersea_flow::catalog::Catalog::from_definitions(entries, registry).unwrap();
    let mut flow: FlowDocument = serde_json::from_value(json!({
        "version":FLOW_DOCUMENT_VERSION,"flow_key":"fanout","title":"Fan-out",
        "output_encoding":"xml","plain_fragment_delimiter":"blank_line","whitespace_mode":"trim",
        "execution":{"source_order":["source"],"limits":FlowExecutionLimits::default()},
        "nodes":[{"id":"source","definition_name":"Stream","instance_name":"Source"},{"id":"a","definition_name":"Sink","instance_name":"A"},{"id":"b","definition_name":"Sink","instance_name":"B"}],
        "edges":[{"id":"a","source_node_id":"source","source_port":"out","target_node_id":"a","target_port":"in","queue":FlowQueueLimits::default()},
            {"id":"b","source_node_id":"source","source_port":"out","target_node_id":"b","target_port":"in","queue":FlowQueueLimits::default()}]
    })).unwrap();
    assert!(catalogue.validate(&flow).valid);
    flow.edges[1].target_node_id = flow.edges[0].target_node_id.clone();
    let result = catalogue.validate(&flow);
    assert!(!result.valid);
    assert!(result.issues.iter().any(|issue| issue.code
        == battersea_flow::issue_codes::DUPLICATE_INPUT_EDGE
        && issue.node_id.as_deref() == Some("a")
        && issue.edge_id.as_deref() == Some("b")));
}
