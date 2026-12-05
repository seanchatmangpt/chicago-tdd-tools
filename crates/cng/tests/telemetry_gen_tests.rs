//! Behavior tests for the generated telemetry bindings.

use cng::telemetry_gen::{
    ActivityExecuted, ATTR_ACTIVITY_IRI, ATTR_OBJECT_ID, ATTR_OBJECT_TYPE, ATTR_OUTCOME,
    ATTR_WORKFLOW_ID, REGISTRY_GROUP_ID,
};

fn sample() -> ActivityExecuted {
    ActivityExecuted::new("wf-1", "obj-9", "Order", "urn:act:ship", "success")
}

fn value_of(kvs: &[(&'static str, String)], key: &str) -> Option<String> {
    kvs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
}

#[test]
fn as_key_values_emits_every_attr_with_constructed_values() {
    let kvs = sample().as_key_values();
    assert_eq!(kvs.len(), 5);
    assert_eq!(value_of(&kvs, ATTR_WORKFLOW_ID).as_deref(), Some("wf-1"));
    assert_eq!(value_of(&kvs, ATTR_OBJECT_ID).as_deref(), Some("obj-9"));
    assert_eq!(value_of(&kvs, ATTR_OBJECT_TYPE).as_deref(), Some("Order"));
    assert_eq!(value_of(&kvs, ATTR_ACTIVITY_IRI).as_deref(), Some("urn:act:ship"));
    assert_eq!(value_of(&kvs, ATTR_OUTCOME).as_deref(), Some("success"));
}

#[test]
fn missing_outcome_variant_emits_invalid_key_and_omits_valid_outcome() {
    let kvs = sample().as_key_values_missing_outcome();
    assert_eq!(kvs.len(), 5);
    assert_eq!(value_of(&kvs, "process.outcome.invalid").as_deref(), Some("success"));
    assert_eq!(value_of(&kvs, ATTR_OUTCOME), None);
    assert_eq!(value_of(&kvs, ATTR_WORKFLOW_ID).as_deref(), Some("wf-1"));
}

#[test]
fn registry_group_id_is_non_empty() {
    assert!(!REGISTRY_GROUP_ID.is_empty());
}
