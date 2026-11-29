use battersea_flow::document::{
    canonicalize_document, inspect_document, load_document, serialize_canonical_document,
    DocumentInspection, Upgrades,
};
use serde_json::json;

#[test]
fn unknown_versions_are_inspected_without_interpreting_or_upgrading_their_payload() {
    let future = json!({"version": 72, "flow_key": "future", "title": "Future graph", "nodes": {"new_format": true}}).to_string();
    let before = future.clone();
    let DocumentInspection::Incompatible { raw, .. } = inspect_document(&future).unwrap() else {
        panic!("unknown version must be retained");
    };
    assert_eq!(
        raw,
        serde_json::from_str::<serde_json::Value>(&future).unwrap()
    );
    assert!(load_document(&future).is_err());
    assert!(Upgrades::default().to_supported_version(&future).is_err());
    assert_eq!(future, before);
}

#[test]
fn canonical_round_trip_preserves_authored_policy_and_opaque_editor_values() {
    let source = json!({"version": 3, "execution": battersea_flow::FlowExecutionPolicy { source_order: vec![], limits: battersea_flow::FlowExecutionLimits::default() }, "flow_key": "test", "title": "Example", "whitespace_mode": "preserve", "output_encoding": "plain", "plain_fragment_delimiter": "space", "layout": {"editor_a": {"view": [1, 2, 3]}, "editor_b": {"future": {"x": true}}}, "metadata": {"extension": ["first", "second"]}}).to_string();
    let flow = load_document(&source).unwrap();
    let round_trip = load_document(&serialize_canonical_document(&flow).unwrap()).unwrap();
    assert_eq!(round_trip, canonicalize_document(&flow));
    assert_eq!(canonicalize_document(&round_trip), round_trip);
    assert_eq!(
        serialize_canonical_document(&round_trip).unwrap(),
        serialize_canonical_document(&flow).unwrap()
    );
}

/// A document that holds every required field.
fn document() -> serde_json::Value {
    json!({"version": 3, "execution": battersea_flow::FlowExecutionPolicy { source_order: vec![], limits: battersea_flow::FlowExecutionLimits::default() }, "flow_key": "test", "title": "Example", "output_encoding": "xml", "plain_fragment_delimiter": "blank_line", "whitespace_mode": "trim"})
}

const FLOW_WIDE_RENDERING_FIELDS: [&str; 3] = [
    "output_encoding",
    "plain_fragment_delimiter",
    "whitespace_mode",
];

#[test]
fn a_document_that_omits_a_flow_wide_rendering_field_is_refused() {
    load_document(&document().to_string()).unwrap();
    for field in FLOW_WIDE_RENDERING_FIELDS {
        let mut incomplete = document();
        incomplete.as_object_mut().unwrap().remove(field);
        assert!(load_document(&incomplete.to_string()).is_err(), "{field}");
    }
}

#[test]
fn a_flow_wide_rendering_field_outside_its_enumeration_is_refused() {
    for field in FLOW_WIDE_RENDERING_FIELDS {
        let mut unknown = document();
        unknown[field] = json!("no-such-value");
        assert!(load_document(&unknown.to_string()).is_err(), "{field}");
    }
}

#[test]
fn only_explicit_upgrade_invocation_runs_a_registered_transformation() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let called = Arc::new(AtomicBool::new(false));
    let flag = called.clone();
    let mut upgrades = Upgrades::default();
    upgrades
        .register(0, 3, move |mut value| {
            flag.store(true, Ordering::SeqCst);
            let current = document();
            for field in ["version", "execution"]
                .into_iter()
                .chain(FLOW_WIDE_RENDERING_FIELDS)
            {
                value[field] = current[field].clone();
            }
            Ok(value)
        })
        .unwrap();
    let source = json!({"version": 0, "flow_key": "old", "title": "Old graph"}).to_string();
    assert!(matches!(
        inspect_document(&source).unwrap(),
        DocumentInspection::Incompatible { .. }
    ));
    assert!(!called.load(Ordering::SeqCst));
    let upgraded = upgrades.to_supported_version(&source).unwrap();
    assert!(called.load(Ordering::SeqCst));
    assert!(load_document(&upgraded).is_ok());
}
