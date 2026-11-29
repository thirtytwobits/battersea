use battersea_flow::document::{
    canonicalize_document, inspect_document, load_document, serialize_canonical_document,
    DocumentInspection, FLOW_DOCUMENT_VERSION,
};
use serde_json::json;

#[test]
fn a_document_of_another_version_is_retained_without_interpreting_its_payload() {
    for version in [
        0,
        u64::from(FLOW_DOCUMENT_VERSION) - 1,
        u64::from(FLOW_DOCUMENT_VERSION) + 1,
        u64::MAX,
    ] {
        let (flow_key, title) = ("another", "Another graph");
        let source = json!({"version": version, "flow_key": flow_key, "title": title, "nodes": {"another_format": true}}).to_string();
        let before = source.clone();
        let inspected = inspect_document(&source).unwrap();
        assert_eq!((inspected.flow_key(), inspected.title()), (flow_key, title));
        assert!(inspected.supported().is_err(), "{version}");
        let DocumentInspection::Incompatible {
            version: reported,
            raw,
            ..
        } = inspected
        else {
            panic!("version {version} must be retained");
        };
        assert_eq!(reported, version);
        assert_eq!(
            raw,
            serde_json::from_str::<serde_json::Value>(&source).unwrap()
        );
        assert!(load_document(&source).is_err(), "{version}");
        assert_eq!(source, before);
    }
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
