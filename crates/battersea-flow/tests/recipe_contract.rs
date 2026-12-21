//! The recipe digest clause of the execution contract.
use battersea_flow::{
    document::FLOW_DOCUMENT_VERSION, recipe::digest, FlowDocument, FlowExecutionLimits,
    FlowNodeDefinition, FlowQueueLimits,
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Named edits to the fixture flow.
type Edits = Vec<(&'static str, Box<dyn FnOnce(&mut Value)>)>;

const TEMPLATE: &str = "Answer about {{text}}.";

/// `Text` formats its `text` parameter through a template. `Model` reads `prompt` and `context`,
/// has the output-shaping parameters `system` and `temperature`, the capacity parameter `retain`
/// and an automation port that writes `temperature`. `Tuned` is `Model` under another class.
fn catalogue() -> Value {
    let model = json!({"class_name":"Model","short_description":"Model","long_description":"Model","kind":"inline","handler_id":"test.model",
        "parameters":[
            {"name":"system","datatype":{"kind":"string"},"editor":{"kind":"string","default_value":"Be brief."}},
            {"name":"temperature","datatype":{"kind":"int"},"editor":{"kind":"unsigned","default_value":1}},
            {"name":"retain","datatype":{"kind":"int"},"editor":{"kind":"unsigned","default_value":64},"shapes_output":false}],
        "input_ports":[
            {"name":"prompt","kind":"input","token_type":"text","mode":"final_value","phase":"execution",
                "parameters":[{"name":"role","datatype":{"kind":"string"},"editor":{"kind":"string","default_value":"user"}}]},
            {"name":"context","kind":"input","token_type":"text","mode":"final_value","phase":"execution"}],
        "output_ports":[{"name":"out","kind":"output","token_type":"text","mode":"stream","phase":"execution"}],
        "automation_ports":[{"name":"set_temperature","parameter_name":"temperature","token_type":"text"}]});
    let mut tuned = model.clone();
    tuned["class_name"] = json!("Tuned");
    json!([
        {"class_name":"Text","short_description":"Text","long_description":"Text","kind":"source","handler_id":"test.text",
            "parameters":[{"name":"text","datatype":{"kind":"string"},"editor":{"kind":"string","default_value":"the default subject"}}],
            "output_ports":[{"name":"out","kind":"output","token_type":"text","mode":"final_value","phase":"snapshot",
                "formatter":{"kind":"prompt_template","default":{"bindings":["text"],"template":{"kind":"text","text":TEMPLATE}}}}]},
        model,
        tuned,
        {"class_name":"Sink","short_description":"Sink","long_description":"Sink","kind":"sink","handler_id":"test.sink",
            "parameters":[{"name":"label","datatype":{"kind":"string"},"editor":{"kind":"string"}}],
            "input_ports":[{"name":"in","kind":"input","token_type":"text","mode":"stream","phase":"execution"}]},
    ])
}

fn definitions(catalogue: Value) -> HashMap<String, FlowNodeDefinition> {
    serde_json::from_value::<Vec<FlowNodeDefinition>>(catalogue)
        .unwrap()
        .into_iter()
        .map(|definition| (definition.class_name.clone(), definition))
        .collect()
}

fn node(id: &str, definition: &str, parameter_values: Value) -> Value {
    json!({"id":id,"definition_name":definition,"instance_name":format!("Label for {id}"),"parameter_values":parameter_values})
}

/// `subject` fans out to both inputs of `model`, and `tuner` automates the model's temperature.
/// `model` streams to `sink` and to `audit`. `spare` is connected to nothing.
fn flow() -> Value {
    json!({"version":FLOW_DOCUMENT_VERSION,"flow_key":"recipe-fixture","title":"Recipe fixture",
        "output_encoding":"xml","plain_fragment_delimiter":"blank_line","whitespace_mode":"trim",
        "execution":{"source_order":["subject","tuner","spare"],"limits":FlowExecutionLimits::default()},
        "nodes":[
            node("subject","Text",json!({"text":"the authored subject"})),
            node("tuner","Text",json!({"text":"3"})),
            node("spare","Text",json!({})),
            node("model","Model",json!({"temperature":2,"retain":128})),
            node("sink","Sink",json!({})),
            node("audit","Sink",json!({})),
        ],
        "edges":[
            {"id":"context","source_node_id":"subject","source_port":"out","target_node_id":"model","target_port":"context","order":0},
            {"id":"prompt","source_node_id":"subject","source_port":"out","target_node_id":"model","target_port":"prompt","order":0},
            {"id":"tune","source_node_id":"tuner","source_port":"out","target_node_id":"model","target_port":"set_temperature","order":0},
            {"id":"answer","source_node_id":"model","source_port":"out","target_node_id":"sink","target_port":"in","order":0,"queue":FlowQueueLimits::default()},
            {"id":"audit","source_node_id":"model","source_port":"out","target_node_id":"audit","target_port":"in","order":1,"queue":FlowQueueLimits::default()},
        ],
        "layout":{"editor":{"positions":{"model":[13,27]}}}
    })
}

fn node_mut<'a>(flow: &'a mut Value, id: &str) -> &'a mut Value {
    flow["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["id"] == id)
        .unwrap()
}

fn edge_mut<'a>(flow: &'a mut Value, id: &str) -> &'a mut Value {
    flow["edges"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|edge| edge["id"] == id)
        .unwrap()
}

fn digest_of(flow: Value, catalogue: Value, node_id: &str) -> String {
    let flow: FlowDocument = serde_json::from_value(flow).unwrap();
    digest(&flow, &definitions(catalogue), node_id).unwrap()
}

/// The digest of `node_id` after `edit` has changed the fixture flow.
fn edited(node_id: &str, edit: impl FnOnce(&mut Value)) -> String {
    let mut flow = flow();
    edit(&mut flow);
    digest_of(flow, catalogue(), node_id)
}

fn baseline(node_id: &str) -> String {
    digest_of(flow(), catalogue(), node_id)
}

#[test]
fn the_digest_is_a_lowercase_hexadecimal_sha_256_that_differs_between_nodes() {
    let sink = baseline("sink");
    assert_eq!(sink.len(), 64);
    assert!(sink
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(sink, baseline("sink"));
    let digests = ["subject", "tuner", "spare", "model", "sink", "audit"].map(baseline);
    for (index, digest) in digests.iter().enumerate() {
        assert!(!digests[..index].contains(digest));
    }
}

#[test]
fn presentation_capacity_and_failure_policy_edits_leave_the_digest_unchanged() {
    let unchanged: Edits = vec![
        (
            "permuted node array",
            Box::new(|flow| flow["nodes"].as_array_mut().unwrap().reverse()),
        ),
        (
            "permuted edge array",
            Box::new(|flow| flow["edges"].as_array_mut().unwrap().reverse()),
        ),
        (
            "renamed node title",
            Box::new(|flow| node_mut(flow, "model")["instance_name"] = json!("Another title")),
        ),
        (
            "renamed port title",
            Box::new(|flow| {
                node_mut(flow, "model")["port_names"] = json!({"input":{"prompt":"Question"}})
            }),
        ),
        (
            "renamed flow",
            Box::new(|flow| {
                flow["title"] = json!("Another title");
                flow["description"] = json!("Another description");
                flow["flow_key"] = json!("another-key");
            }),
        ),
        (
            "moved node",
            Box::new(|flow| flow["layout"] = json!({"editor":{"positions":{"model":[640,480]}}})),
        ),
        (
            "metadata",
            Box::new(|flow| flow["metadata"] = json!({"extension":{"keep":true}})),
        ),
        (
            "stream capacity",
            Box::new(|flow| {
                edge_mut(flow, "answer")["queue"] =
                    json!({"items":7,"bytes":4096,"max_event_bytes":512,"policy":"backpressure"})
            }),
        ),
        (
            "activation limits",
            Box::new(|flow| flow["execution"]["limits"]["pending_events"] = json!(64)),
        ),
        (
            "capacity parameter",
            Box::new(|flow| node_mut(flow, "model")["parameter_values"]["retain"] = json!(4096)),
        ),
        (
            "failure policy",
            Box::new(|flow| node_mut(flow, "model")["failure_policy"] = json!("skip")),
        ),
    ];
    let baseline = baseline("sink");
    for (name, edit) in unchanged {
        assert_eq!(edited("sink", edit), baseline, "{name}");
    }
}

#[test]
fn output_shaping_edits_change_the_digest() {
    let changed: Edits = vec![
        (
            "source text",
            Box::new(|flow| {
                node_mut(flow, "subject")["parameter_values"]["text"] = json!("another subject")
            }),
        ),
        (
            "model-facing parameter",
            Box::new(|flow| {
                node_mut(flow, "model")["parameter_values"]["system"] = json!("Be thorough.")
            }),
        ),
        (
            "port parameter",
            Box::new(|flow| {
                node_mut(flow, "model")["port_parameter_values"] =
                    json!({"input":{"prompt":{"role":"system"}}})
            }),
        ),
        (
            "node class",
            Box::new(|flow| node_mut(flow, "model")["definition_name"] = json!("Tuned")),
        ),
        (
            "port order",
            Box::new(|flow| {
                node_mut(flow, "model")["port_order"] = json!({"input":["context","prompt"]})
            }),
        ),
        (
            "edge source",
            Box::new(|flow| edge_mut(flow, "prompt")["source_node_id"] = json!("spare")),
        ),
        (
            "edge target",
            Box::new(|flow| {
                edge_mut(flow, "prompt")["target_port"] = json!("context");
                edge_mut(flow, "context")["target_port"] = json!("prompt");
            }),
        ),
        (
            "edge order",
            Box::new(|flow| edge_mut(flow, "prompt")["order"] = json!(5)),
        ),
        (
            "edge kind",
            Box::new(|flow| edge_mut(flow, "prompt")["kind"] = json!("signal")),
        ),
        (
            "removed edge",
            Box::new(|flow| {
                flow["edges"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|edge| edge["id"] != "context")
            }),
        ),
        (
            "queue policy",
            Box::new(|flow| edge_mut(flow, "answer")["queue"]["policy"] = json!("drop_oldest")),
        ),
        (
            "source order",
            Box::new(|flow| {
                flow["execution"]["source_order"] = json!(["tuner", "subject", "spare"])
            }),
        ),
        (
            "flow encoding",
            Box::new(|flow| flow["output_encoding"] = json!("plain")),
        ),
        (
            "flow whitespace",
            Box::new(|flow| flow["whitespace_mode"] = json!("preserve")),
        ),
    ];
    let baseline = baseline("sink");
    for (name, edit) in changed {
        assert_ne!(edited("sink", edit), baseline, "{name}");
    }
}

#[test]
fn template_text_changes_the_digest() {
    let mut catalogue = catalogue();
    let template = &mut catalogue[0]["output_ports"][0]["formatter"]["default"]["template"];
    assert_eq!(template["text"], TEMPLATE);
    template["text"] = json!("Explain {{text}}.");
    assert_ne!(digest_of(flow(), catalogue, "sink"), baseline("sink"));
}

#[test]
fn an_edit_that_does_not_reach_the_node_leaves_the_digest_unchanged() {
    let off_path: Edits = vec![
        (
            "unconnected node",
            Box::new(|flow| {
                node_mut(flow, "spare")["parameter_values"]["text"] = json!("another subject")
            }),
        ),
        (
            "sibling sink",
            Box::new(|flow| node_mut(flow, "audit")["parameter_values"]["label"] = json!("kept")),
        ),
        (
            "sibling edge",
            Box::new(|flow| edge_mut(flow, "audit")["order"] = json!(9)),
        ),
        (
            "removed sibling",
            Box::new(|flow| {
                flow["nodes"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|node| node["id"] != "audit");
                flow["edges"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|edge| edge["id"] != "audit");
            }),
        ),
        (
            "added branch",
            Box::new(|flow| {
                flow["nodes"].as_array_mut().unwrap().push(node(
                    "archive",
                    "Unregistered",
                    json!({}),
                ));
                flow["edges"].as_array_mut().unwrap().push(json!({"id":"archive","source_node_id":"model","source_port":"out","target_node_id":"archive","target_port":"in","order":2}));
            }),
        ),
    ];
    let baseline = baseline("sink");
    for (name, edit) in off_path {
        assert_eq!(edited("sink", edit), baseline, "{name}");
    }
}

#[test]
fn a_downstream_edit_changes_the_digest_of_the_consumer_and_not_of_the_producer() {
    let edit =
        |flow: &mut Value| node_mut(flow, "sink")["parameter_values"]["label"] = json!("kept");
    assert_eq!(edited("model", edit), baseline("model"));
    assert_ne!(edited("sink", edit), baseline("sink"));
}

#[test]
fn a_parameter_is_digested_at_its_effective_value() {
    let authored_default = |flow: &mut Value| {
        node_mut(flow, "model")["parameter_values"]["system"] = json!("Be brief.")
    };
    assert_eq!(edited("sink", authored_default), baseline("sink"));

    let with_default = |parameter: usize, value: Value| {
        let mut catalogue = catalogue();
        catalogue[1]["parameters"][parameter]["editor"]["default_value"] = value;
        digest_of(flow(), catalogue, "sink")
    };
    assert_ne!(with_default(0, json!("Be thorough.")), baseline("sink"));
    let mut authored = flow();
    node_mut(&mut authored, "model")["parameter_values"]["system"] = json!("Be exact.");
    let mut redefined = catalogue();
    redefined[1]["parameters"][0]["editor"]["default_value"] = json!("Be thorough.");
    assert_eq!(
        digest_of(authored.clone(), redefined, "sink"),
        digest_of(authored, catalogue(), "sink")
    );
}

#[test]
fn an_automated_parameter_is_digested_by_its_edge_and_not_its_stored_value() {
    let write =
        |flow: &mut Value| node_mut(flow, "model")["parameter_values"]["temperature"] = json!(9);
    assert_eq!(edited("sink", write), baseline("sink"));

    let disconnect = |flow: &mut Value| {
        flow["edges"]
            .as_array_mut()
            .unwrap()
            .retain(|edge| edge["id"] != "tune")
    };
    let disconnected = edited("sink", disconnect);
    assert_ne!(disconnected, baseline("sink"));
    assert_ne!(
        edited("sink", |flow| {
            disconnect(flow);
            write(flow);
        }),
        disconnected
    );
}

#[test]
fn fan_out_is_digested_in_delivery_order_without_edge_identity() {
    let rename = |context: &'static str, prompt: &'static str| {
        edited("sink", move |flow| {
            edge_mut(flow, "context")["id"] = json!(context);
            edge_mut(flow, "prompt")["id"] = json!(prompt);
        })
    };
    assert_eq!(rename("first", "second"), baseline("sink"));
    assert_ne!(rename("second", "first"), baseline("sink"));
}

#[test]
fn a_recipe_that_cannot_be_resolved_is_refused() {
    let definitions = definitions(catalogue());
    let refused = |node_id: &str, edit: &dyn Fn(&mut Value)| {
        let mut flow = flow();
        edit(&mut flow);
        digest(
            &serde_json::from_value(flow).unwrap(),
            &definitions,
            node_id,
        )
        .unwrap_err()
    };
    assert!(refused("absent", &|_| {}).contains("absent"));
    assert!(refused("sink", &|flow| {
        node_mut(flow, "tuner")["definition_name"] = json!("Unregistered")
    })
    .contains("Unregistered"));
    assert!(refused("sink", &|flow| {
        edge_mut(flow, "tune")["source_node_id"] = json!("absent")
    })
    .contains("tune"));
}
