//! The recipe digest of a node: a digest of the part of a flow that decides the tokens the node
//! receives and produces.
use crate::{
    catalog::node_definition, document::CanonicalValue, ports::expand_ports, FlowDocument,
    FlowEdge, FlowNode, FlowNodeDefinition, FlowParameterDefinition,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The lowercase hexadecimal SHA-256 of the recipe of `node_id`.
///
/// The recipe covers `node_id`, every node with a path of edges to it, and the edges that arrive
/// at those nodes. It holds each node's class, the effective values of its output-shaping
/// parameters, its port formatters and its authored port order; each edge's endpoints, kind,
/// order and queue policy; the declared order of the sources among those nodes; and the flow's
/// encoding settings. The recipe digest clause of `contracts/execution.md` lists what the recipe
/// excludes.
///
/// Fails when the flow has no node `node_id`, when an edge of the recipe names an unknown source
/// node, or when a node of the recipe names an unknown definition or has ports that do not
/// expand.
pub fn digest(
    flow: &FlowDocument,
    definitions: &HashMap<String, FlowNodeDefinition>,
    node_id: &str,
) -> Result<String, String> {
    let nodes: BTreeMap<&str, &FlowNode> = flow
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let (&target, _) = nodes
        .get_key_value(node_id)
        .ok_or_else(|| format!("Flow has no node {node_id:?}."))?;

    let mut upstream = BTreeSet::from([target]);
    let mut pending = vec![target];
    while let Some(id) = pending.pop() {
        for edge in flow.edges.iter().filter(|edge| edge.target_node_id == id) {
            let (&source, _) = nodes
                .get_key_value(edge.source_node_id.as_str())
                .ok_or_else(|| format!("Edge {:?} has an unknown source.", edge.id))?;
            if upstream.insert(source) {
                pending.push(source);
            }
        }
    }

    // The driver delivers the edges of one output in `(order, edge id)` order. Sorting by that
    // key records the delivery order in the sequence, so the recipe needs no edge identity.
    let mut edges: Vec<&FlowEdge> = flow
        .edges
        .iter()
        .filter(|edge| upstream.contains(edge.target_node_id.as_str()))
        .collect();
    edges.sort_by_key(|&edge| {
        (
            edge.source_node_id.as_str(),
            edge.source_port.as_str(),
            edge.order,
            edge.id.as_str(),
        )
    });

    let recipe_nodes = upstream
        .iter()
        .map(|id| node_recipe(nodes[id], definitions, &edges))
        .collect::<Result<Vec<_>, String>>()?;
    let recipe_edges: Vec<Value> = edges
        .iter()
        .map(|edge| {
            json!({
                "kind": edge.kind,
                "source": [edge.source_node_id, edge.source_port],
                "target": [edge.target_node_id, edge.target_port],
                "order": edge.order,
                "queue_policy": edge.queue.as_ref().map(|queue| queue.policy),
            })
        })
        .collect();
    let source_order: Vec<&String> = flow
        .execution
        .source_order
        .iter()
        .filter(|id| upstream.contains(id.as_str()))
        .collect();
    let recipe = json!({
        "node": target,
        "encoding": {
            "output_encoding": flow.output_encoding,
            "plain_fragment_delimiter": flow.plain_fragment_delimiter,
            "whitespace_mode": flow.whitespace_mode,
        },
        "source_order": source_order,
        "nodes": recipe_nodes,
        "edges": recipe_edges,
    });
    let canonical =
        serde_json::to_vec(&CanonicalValue::from(recipe)).expect("a JSON value serialises");
    Ok(base16ct::lower::encode_string(&Sha256::digest(canonical)))
}

fn node_recipe(
    node: &FlowNode,
    definitions: &HashMap<String, FlowNodeDefinition>,
    edges: &[&FlowEdge],
) -> Result<Value, String> {
    let definition = node_definition(definitions, node).ok_or_else(|| {
        format!(
            "Flow node {:?} references unknown definition {:?}.",
            node.id, node.definition_name
        )
    })?;
    // A connected automation port rewrites its parameter as the flow runs. The edge and its
    // source are in the recipe; the stored value is state.
    let automated: BTreeSet<&str> = edges
        .iter()
        .filter(|edge| edge.target_node_id == node.id)
        .filter_map(|edge| {
            definition
                .automation_ports
                .iter()
                .find(|port| port.name == edge.target_port)
        })
        .map(|port| port.parameter_name.as_str())
        .collect();
    let parameters = shaping_values(
        definition
            .parameters
            .iter()
            .filter(|parameter| !automated.contains(parameter.name.as_str())),
        |name| node.parameter_values.get(name),
    );
    Ok(json!({
        "id": node.id,
        "class": definition.class_name,
        "parameters": parameters,
        "ports": {
            "input": port_recipes(node, definition, true)?,
            "output": port_recipes(node, definition, false)?,
        },
        "port_order": node.port_order.clone().unwrap_or_default(),
    }))
}

/// The recipe of each expanded port that has a formatter or an output-shaping parameter with a
/// value, keyed by port name.
fn port_recipes(
    node: &FlowNode,
    definition: &FlowNodeDefinition,
    input: bool,
) -> Result<Map<String, Value>, String> {
    let authored =
        node.port_parameter_values
            .as_ref()
            .map(|values| if input { &values.input } else { &values.output });
    Ok(expand_ports(node, definition, input)?
        .into_iter()
        .filter_map(|port| {
            let values = authored.and_then(|ports| ports.get(&port.name));
            let parameters = shaping_values(port.parameters.iter(), |name| {
                values.and_then(|values| values.get(name))
            });
            (port.formatter.is_some() || !parameters.is_empty()).then(|| {
                (
                    port.name,
                    json!({"parameters": parameters, "formatter": port.formatter}),
                )
            })
        })
        .collect())
}

/// The effective value of each output-shaping parameter: the authored value, else the catalogue
/// default. A parameter with neither has no entry.
fn shaping_values<'a>(
    parameters: impl Iterator<Item = &'a FlowParameterDefinition>,
    authored: impl Fn(&str) -> Option<&'a Value>,
) -> Map<String, Value> {
    parameters
        .filter(|parameter| parameter.shapes_output)
        .filter_map(|parameter| {
            authored(&parameter.name)
                .or(parameter.editor.default_value.as_ref())
                .map(|value| (parameter.name.clone(), value.clone()))
        })
        .collect()
}
