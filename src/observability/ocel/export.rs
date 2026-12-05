//! OCEL 2.0 JSON export — serialize the in-crate [`OcelLog`] to spec-shaped JSON.
//!
//! The produced document carries two projections of the same log:
//!
//! * the OCEL 2.0 JSON spec arrays: `objectTypes`, `eventTypes`, `objects`,
//!   `events` (events with `id`/`type`/`time`/`attributes`/`relationships`);
//! * the keys [`super::import_json::import_ocel_json`] consumes
//!   (`ocel:version`, `ocel:events`, `ocel:objects`), so that
//!   `import_ocel_json(export)` reconstructs the log.
//!
//! Output is deterministic: events are ordered by `(time, id)`, attribute lists
//! by name, types by name.

#![cfg(feature = "ocel-ingest-json")]

use super::types::{OcelLog, TestActivity, TestObjectType};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use thiserror::Error;

/// Typed failure surface for OCEL export.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OcelExportError {
    /// A value could not be serialized to JSON.
    #[error("ocel export serialization error: {0}")]
    Serialize(String),
    /// Writing the output file failed.
    #[error("ocel export io error: {0}")]
    Io(String),
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, OcelExportError> {
    serde_json::to_value(v).map_err(|e| OcelExportError::Serialize(e.to_string()))
}

/// Name of an activity: the unit-variant string or the single struct-variant key.
fn activity_name(activity: &TestActivity) -> Result<String, OcelExportError> {
    match to_value(activity)? {
        Value::String(s) => Ok(s),
        Value::Object(m) if m.len() == 1 => Ok(m.keys().next().cloned().unwrap_or_default()),
        other => Err(OcelExportError::Serialize(format!("unexpected activity shape: {other}"))),
    }
}

fn object_type_name(t: TestObjectType) -> Result<String, OcelExportError> {
    match to_value(&t)? {
        Value::String(s) => Ok(s),
        other => Err(OcelExportError::Serialize(format!("unexpected object type shape: {other}"))),
    }
}

fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "integer",
        _ => "string",
    }
}

/// Record attribute names/types; a name seen with conflicting types widens to `string`.
fn note_attrs<'a>(
    schema: &mut BTreeMap<String, &'static str>,
    attrs: impl Iterator<Item = (&'a String, &'a Value)>,
) {
    for (k, v) in attrs {
        let t = value_type_name(v);
        schema
            .entry(k.clone())
            .and_modify(|cur| {
                if *cur != t {
                    *cur = "string";
                }
            })
            .or_insert(t);
    }
}

fn attr_list(attrs: &std::collections::HashMap<String, Value>) -> Vec<Value> {
    let sorted: BTreeMap<&String, &Value> = attrs.iter().collect();
    sorted.into_iter().map(|(k, v)| json!({"name": k, "value": v})).collect()
}

fn type_decls(types: BTreeMap<String, BTreeMap<String, &'static str>>) -> Vec<Value> {
    types
        .into_iter()
        .map(|(name, attrs)| {
            let attributes: Vec<Value> =
                attrs.into_iter().map(|(n, t)| json!({"name": n, "type": t})).collect();
            json!({"name": name, "attributes": attributes})
        })
        .collect()
}

/// Format nanoseconds since the Unix epoch as RFC 3339 UTC with 9 fractional digits.
fn rfc3339_ns(ns: u64) -> String {
    let secs = ns / 1_000_000_000;
    let frac = ns % 1_000_000_000;
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX / 2);
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{frac:09}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// Export an [`OcelLog`] as an OCEL 2.0 JSON document.
///
/// # Errors
/// Returns [`OcelExportError::Serialize`] if an activity or object type cannot
/// be serialized.
pub fn to_ocel2_json(log: &OcelLog) -> Result<Value, OcelExportError> {
    let mut object_types: BTreeMap<String, BTreeMap<String, &'static str>> = BTreeMap::new();
    let mut event_types: BTreeMap<String, BTreeMap<String, &'static str>> = BTreeMap::new();

    let mut objects_sorted: Vec<(&String, &super::types::TestObject)> =
        log.objects.iter().collect();
    objects_sorted.sort_by_key(|(id, _)| id.as_str());
    let mut spec_objects = Vec::with_capacity(objects_sorted.len());
    let mut ocel_objects = Map::new();
    for (id, obj) in objects_sorted {
        let tname = object_type_name(obj.object_type)?;
        note_attrs(object_types.entry(tname.clone()).or_default(), obj.attributes.iter());
        spec_objects.push(json!({
            "id": id,
            "type": tname,
            "attributes": attr_list(&obj.attributes),
        }));
        let ovmap: BTreeMap<&String, &Value> = obj.attributes.iter().collect();
        let _ = ocel_objects.insert(
            id.clone(),
            json!({"ocel:type": to_value(&obj.object_type)?, "ocel:ovmap": ovmap}),
        );
    }

    let mut events_sorted: Vec<(&String, &super::types::TestOcelEvent)> =
        log.events.iter().collect();
    events_sorted.sort_by(|a, b| (a.1.timestamp_ns, a.0).cmp(&(b.1.timestamp_ns, b.0)));
    let mut spec_events = Vec::with_capacity(events_sorted.len());
    let mut ocel_events = Map::new();
    for (id, ev) in events_sorted {
        let aname = activity_name(&ev.activity)?;
        // Object-type declarations must cover every relationship target type.
        for (_, oty) in &ev.objects {
            let _ = object_types.entry(object_type_name(*oty)?).or_default();
        }
        note_attrs(event_types.entry(aname.clone()).or_default(), ev.attributes.iter());
        let mut relationships = Vec::with_capacity(ev.objects.len());
        let mut object_refs = Vec::with_capacity(ev.objects.len());
        for (oid, oty) in &ev.objects {
            relationships.push(json!({"objectId": oid, "qualifier": object_type_name(*oty)?}));
            object_refs.push(json!({"id": oid, "type": to_value(oty)?}));
        }
        spec_events.push(json!({
            "id": id,
            "type": aname,
            "time": rfc3339_ns(ev.timestamp_ns),
            "attributes": attr_list(&ev.attributes),
            "relationships": relationships,
        }));
        let attrs: BTreeMap<&String, &Value> = ev.attributes.iter().collect();
        let _ = ocel_events.insert(
            id.clone(),
            json!({
                "ocel:activity": to_value(&ev.activity)?,
                "ocel:timestamp": ev.timestamp_ns,
                "ocel:caseId": ev.case_id,
                "ocel:objectTypes": object_refs,
                "ocel:attributes": attrs,
            }),
        );
    }

    Ok(json!({
        "ocel:version": "2.0",
        "objectTypes": type_decls(object_types),
        "eventTypes": type_decls(event_types),
        "objects": spec_objects,
        "events": spec_events,
        "ocel:objects": ocel_objects,
        "ocel:events": ocel_events,
    }))
}

/// Export `log` and write it atomically to `path` (temp file in the same
/// directory, fsync, then rename).
///
/// # Errors
/// Returns [`OcelExportError`] on serialization or filesystem failure; on
/// failure the temp file is removed and any existing `path` is untouched.
pub fn write_ocel2_json_file(path: &Path, log: &OcelLog) -> Result<(), OcelExportError> {
    let doc = to_ocel2_json(log)?;
    let bytes =
        serde_json::to_vec_pretty(&doc).map_err(|e| OcelExportError::Serialize(e.to_string()))?;

    let file_name = path
        .file_name()
        .ok_or_else(|| OcelExportError::Io(format!("path has no file name: {}", path.display())))?
        .to_string_lossy()
        .into_owned();
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));

    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        OcelExportError::Io(e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::rfc3339_ns;

    #[test]
    fn rfc3339_known_instants() {
        assert_eq!(rfc3339_ns(0), "1970-01-01T00:00:00.000000000Z");
        assert_eq!(rfc3339_ns(1_700_000_000_000_000_001), "2023-11-14T22:13:20.000000001Z");
    }
}
