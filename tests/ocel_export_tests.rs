//! OCEL 2.0 export round-trip: real collector -> seal -> export -> import.
#![cfg(feature = "ocel-ingest-json")]
#![allow(clippy::unwrap_used)] // JUSTIFICATION: test code only

use chicago_tdd_tools::core::governance::{
    Diagnostic, DiagnosticCategory, DiagnosticCode, DiagnosticSink, Severity,
};
use chicago_tdd_tools::observability::ocel::export::{to_ocel2_json, write_ocel2_json_file};
use chicago_tdd_tools::observability::ocel::import_json::import_ocel_json;
use chicago_tdd_tools::observability::ocel::wasm4pm::seal_run;
use chicago_tdd_tools::observability::ocel::{OcelCollector, OcelLog, TestObject, TestObjectType};
use std::collections::HashMap;

fn diag(elapsed_ns: u64, fixture: &str, msg: &str) -> Diagnostic {
    let mut context = HashMap::new();
    context.insert("fixture_id", serde_json::json!(fixture));
    context.insert("suite", serde_json::json!(msg));
    Diagnostic {
        code: DiagnosticCode::new("CTT", DiagnosticCategory::Admission, 1),
        category: DiagnosticCategory::Admission,
        run_id: "run-export".to_string(),
        agent_id: None,
        location: None,
        message: msg.to_string(),
        severity: Severity::Info,
        source_module: "ocel_export_tests",
        context,
        elapsed_ns,
    }
}

fn sealed_log() -> OcelLog {
    let collector = OcelCollector::new(None);
    collector.emit(diag(1_700_000_000_000_000_000, "fx-1", "core")).unwrap();
    collector.emit(diag(1_700_000_000_000_000_500, "fx-2", "extras")).unwrap();
    let (receipted, _digest) = seal_run(&collector, "run-export".to_string()).unwrap();
    let mut log = receipted.inner().clone();
    let mut attrs = HashMap::new();
    attrs.insert("name".to_string(), serde_json::json!("db"));
    log.objects.insert(
        "fx-1".to_string(),
        TestObject { object_type: TestObjectType::Fixture, attributes: attrs },
    );
    log.objects.insert(
        "fx-2".to_string(),
        TestObject { object_type: TestObjectType::Fixture, attributes: HashMap::new() },
    );
    log
}

fn assert_logs_equal(a: &OcelLog, b: &OcelLog) {
    assert_eq!(a.events.len(), b.events.len());
    assert_eq!(a.objects.len(), b.objects.len());
    for (id, ea) in &a.events {
        let eb = b.events.get(id).unwrap();
        assert_eq!(ea.case_id, eb.case_id);
        assert_eq!(ea.timestamp_ns, eb.timestamp_ns);
        assert_eq!(
            serde_json::to_value(&ea.activity).unwrap(),
            serde_json::to_value(&eb.activity).unwrap()
        );
        assert_eq!(ea.objects, eb.objects);
        assert_eq!(ea.attributes, eb.attributes);
    }
    for (id, oa) in &a.objects {
        let ob = b.objects.get(id).unwrap();
        assert_eq!(oa.object_type, ob.object_type);
        assert_eq!(oa.attributes, ob.attributes);
    }
}

#[test]
fn export_has_ocel2_spec_keys() {
    let log = sealed_log();
    let doc = to_ocel2_json(&log).unwrap();
    for key in ["objectTypes", "eventTypes", "objects", "events"] {
        assert!(doc.get(key).and_then(|v| v.as_array()).is_some(), "missing array {key}");
    }
    let ev = &doc["events"][0];
    for key in ["id", "type", "time", "attributes", "relationships"] {
        assert!(ev.get(key).is_some(), "event missing {key}");
    }
    assert_eq!(ev["type"], "DiagnosticEmitted");
    assert_eq!(ev["time"], "2023-11-14T22:13:20.000000000Z");
    assert_eq!(ev["relationships"][0]["objectId"], "fx-1");
    assert_eq!(doc["objects"].as_array().unwrap().len(), 2);
}

#[test]
fn export_then_import_roundtrips_objects_and_events() {
    let log = sealed_log();
    assert_eq!(log.events.len(), 2);
    let doc = to_ocel2_json(&log).unwrap();
    let reimported = import_ocel_json(&doc.to_string()).unwrap();
    assert_logs_equal(&log, &reimported);
}

#[test]
fn file_write_is_atomic_and_roundtrips() {
    let log = sealed_log();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.ocel.json");
    write_ocel2_json_file(&path, &log).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let reimported = import_ocel_json(&text).unwrap();
    assert_logs_equal(&log, &reimported);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, vec!["run.ocel.json".to_string()]);
}

#[test]
fn export_is_deterministic() {
    let log = sealed_log();
    assert_eq!(to_ocel2_json(&log).unwrap(), to_ocel2_json(&log).unwrap());
}
