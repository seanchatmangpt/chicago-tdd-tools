//! Receipt persistence for NATO court receipts.
//!
//! Courts mint [`CourtReceipt`]s in memory; this module is the seam that
//! makes them durable artifacts: one canonical TOML file per receipt under a
//! directory (`N{NN}.toml`, keyed by court id number), plus a loader that
//! reads the directory back.
//!
//! Wire law (v26.11.30): JSON is prohibited in the dossier plane. The
//! legacy `N{NN}.json` cr-control receipts are abolished; [`load_dir`]
//! refuses any `.json` file it finds with a typed [`PersistError::JsonForbidden`]
//! so stub residue can never silently re-enter the dossier pipeline.
//!
//! No overwrite protection: the directory is a regen artifact — re-running
//! [`persist`] rewrites the same deterministic bytes for the same receipts.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::receipt::{CourtReceipt, ReceiptParseError};
use crate::nato::court::{CourtId, MetricValue, Pillar, Verdict};
use crate::nato::registry::court_id_from_canonical;

/// Typed failure of a persist/load round trip.
#[derive(Debug)]
pub enum PersistError {
    /// Filesystem write/read/create failed.
    Io {
        /// Path the failed operation targeted.
        path: PathBuf,
        /// Human-readable IO failure description.
        message: String,
    },
    /// A receipt failed to serialize or deserialize (including the digest
    /// wire-invariant check and unknown-court-id refusals).
    InvalidReceipt {
        /// Court id or file path of the receipt that failed (de)serialization.
        court_id: String,
        /// Underlying parse error.
        source: ReceiptParseError,
    },
    /// A `.json` file was found in the receipts directory. JSON is
    /// prohibited in the dossier plane; the legacy cr-control stub receipts
    /// are abolished, so JSON residue is a loud refusal, never a skip.
    JsonForbidden {
        /// Path of the offending JSON file.
        path: PathBuf,
    },
    /// A receipt failed canonical TOML (de)serialization (e.g. a non-finite
    /// f64 metric, which TOML cannot represent — fail closed).
    Toml {
        /// Court id or file path of the receipt that failed (de)serialization.
        court_id: String,
        /// Underlying toml error.
        message: String,
    },
}

impl std::fmt::Display for PersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PersistError::Io { path, message } => {
                write!(f, "io error at {}: {}", path.display(), message)
            }
            PersistError::InvalidReceipt { court_id, source } => {
                write!(f, "invalid receipt for {court_id}: {source}")
            }
            PersistError::JsonForbidden { path } => write!(
                f,
                "JSON is prohibited in the dossier plane: {} must be migrated \
                 to canonical TOML (N{{NN}}.toml)",
                path.display()
            ),
            PersistError::Toml { court_id, message } => {
                write!(f, "toml error for {court_id}: {message}")
            }
        }
    }
}

impl std::error::Error for PersistError {}

// ─── Canonical TOML wire mirror ──────────────────────────────────────────────
//
// `CourtReceipt` carries tuple-list metrics and externally-tagged enums the
// TOML format cannot represent directly (TOML arrays are homogeneous). The
// mirror below projects every field losslessly onto TOML-native shapes:
// metrics become `[[metrics]]` tables with an explicit `kind` tag, and
// enum payloads become nested tables keyed by variant name.

/// TOML mirror of a [`CourtReceipt`] (lossless, deterministic field order).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReceiptToml {
    /// Stable id: `cr-<court>-<digest16>`.
    receipt_id: String,
    /// Canonical court id (`N01`..`N20`); unknown ids are refused.
    court_id: String,
    /// Pillar variant name (`Security` | `Timing` | `Resilience` | `Proof` | `Dossier`).
    pillar: String,
    /// Canonical court name.
    name: String,
    /// SHA-256 of the audited subject.
    subject_sha: String,
    /// Verdict variant name (`Pass` | `Fail` | `Refused`).
    verdict: String,
    /// Typed metrics.
    metrics: Vec<MetricToml>,
    /// Positive-control result.
    positive_control: ControlToml,
    /// Scoping disclosure.
    scoping: ScopingToml,
    /// 64-hex SHA-256 over the canonical string.
    digest: String,
    /// Epoch-less ordering slot.
    timestamp_ms: u64,
}

/// TOML mirror of one typed metric.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MetricToml {
    /// Metric name.
    name: String,
    /// Metric kind tag (`u64` | `f64` | `bool` | `str`).
    kind: String,
    /// Value when `kind == "u64"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value_u64: Option<u64>,
    /// Value when `kind == "f64"` (must be finite; TOML has no NaN/Inf).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value_f64: Option<f64>,
    /// Value when `kind == "bool"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value_bool: Option<bool>,
    /// Value when `kind == "str"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value_str: Option<String>,
}

/// TOML mirror of a positive-control result; exactly one variant is present.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ControlToml {
    /// `ControlResult::MutantCaught` payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mutant_caught: Option<ControlPayloadToml>,
    /// `ControlResult::MutantSurvived` payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mutant_survived: Option<ControlMutantToml>,
    /// `ControlResult::GateRefused` payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate_refused: Option<ControlReasonToml>,
}

/// `MutantCaught` payload mirror.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ControlPayloadToml {
    /// Id of the caught mutant.
    mutant_id: String,
    /// Detection channel.
    detection_channel: String,
}

/// `MutantSurvived` payload mirror.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ControlMutantToml {
    /// Id of the surviving mutant.
    mutant_id: String,
}

/// `GateRefused` payload mirror.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ControlReasonToml {
    /// Refusal reason.
    reason: String,
}

/// TOML mirror of a [`ScopingRecord`](crate::nato::disclosure::ScopingRecord).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScopingToml {
    /// Spec mandate.
    spec_mandate: String,
    /// Delivered evidence.
    delivered_evidence: String,
    /// Whether the run claims full spec scale.
    is_full_spec_scale: bool,
    /// Named bound.
    bound: String,
}

fn pillar_label(pillar: Pillar) -> &'static str {
    match pillar {
        Pillar::Security => "Security",
        Pillar::Timing => "Timing",
        Pillar::Resilience => "Resilience",
        Pillar::Proof => "Proof",
        Pillar::Dossier => "Dossier",
    }
}

fn pillar_from_label(label: &str) -> Option<Pillar> {
    match label {
        "Security" => Some(Pillar::Security),
        "Timing" => Some(Pillar::Timing),
        "Resilience" => Some(Pillar::Resilience),
        "Proof" => Some(Pillar::Proof),
        "Dossier" => Some(Pillar::Dossier),
        _ => None,
    }
}

fn verdict_label(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Pass => "Pass",
        Verdict::Fail => "Fail",
        Verdict::Refused => "Refused",
    }
}

fn verdict_from_label(label: &str) -> Option<Verdict> {
    match label {
        "Pass" => Some(Verdict::Pass),
        "Fail" => Some(Verdict::Fail),
        "Refused" => Some(Verdict::Refused),
        _ => None,
    }
}

fn metric_to_toml(name: &str, value: &MetricValue) -> MetricToml {
    match value {
        MetricValue::U64(v) => MetricToml {
            name: name.to_string(),
            kind: "u64".to_string(),
            value_u64: Some(*v),
            value_f64: None,
            value_bool: None,
            value_str: None,
        },
        MetricValue::F64(v) => MetricToml {
            name: name.to_string(),
            kind: "f64".to_string(),
            value_u64: None,
            value_f64: Some(*v),
            value_bool: None,
            value_str: None,
        },
        MetricValue::Bool(v) => MetricToml {
            name: name.to_string(),
            kind: "bool".to_string(),
            value_u64: None,
            value_f64: None,
            value_bool: Some(*v),
            value_str: None,
        },
        MetricValue::Str(v) => MetricToml {
            name: name.to_string(),
            kind: "str".to_string(),
            value_u64: None,
            value_f64: None,
            value_bool: None,
            value_str: Some(v.clone()),
        },
    }
}

fn metric_from_toml(m: MetricToml) -> Result<(String, MetricValue), String> {
    let value = match m.kind.as_str() {
        "u64" => MetricValue::U64(m.value_u64.ok_or("u64 metric missing value_u64")?),
        "f64" => {
            let x = m.value_f64.ok_or("f64 metric missing value_f64")?;
            // Fail closed: a wire-encoded NaN/Infinity is not a measurement.
            if !x.is_finite() {
                return Err(format!("non-finite f64 metric `{}` refused", m.name));
            }
            MetricValue::F64(x)
        }
        "bool" => MetricValue::Bool(m.value_bool.ok_or("bool metric missing value_bool")?),
        "str" => MetricValue::Str(m.value_str.ok_or("str metric missing value_str")?),
        other => return Err(format!("unknown metric kind `{other}`")),
    };
    Ok((m.name, value))
}

fn control_to_toml(control: &crate::nato::receipt::ControlResult) -> ControlToml {
    use crate::nato::receipt::ControlResult;
    match control {
        ControlResult::MutantCaught { mutant_id, detection_channel } => ControlToml {
            mutant_caught: Some(ControlPayloadToml {
                mutant_id: mutant_id.clone(),
                detection_channel: detection_channel.clone(),
            }),
            mutant_survived: None,
            gate_refused: None,
        },
        ControlResult::MutantSurvived { mutant_id } => ControlToml {
            mutant_caught: None,
            mutant_survived: Some(ControlMutantToml { mutant_id: mutant_id.clone() }),
            gate_refused: None,
        },
        ControlResult::GateRefused { reason } => ControlToml {
            mutant_caught: None,
            mutant_survived: None,
            gate_refused: Some(ControlReasonToml { reason: reason.clone() }),
        },
    }
}

fn control_from_toml(c: ControlToml) -> Result<crate::nato::receipt::ControlResult, String> {
    use crate::nato::receipt::ControlResult;
    // Zero expect/panic: each variant maps independently, and multiplicity is
    // checked before any variant is produced (fail closed, typed refusal).
    let variants: [Option<ControlResult>; 3] = [
        c.mutant_caught.map(|p| ControlResult::MutantCaught {
            mutant_id: p.mutant_id,
            detection_channel: p.detection_channel,
        }),
        c.mutant_survived
            .map(|p| ControlResult::MutantSurvived { mutant_id: p.mutant_id }),
        c.gate_refused.map(|p| ControlResult::GateRefused { reason: p.reason }),
    ];
    let mut present = 0usize;
    let mut out: Option<ControlResult> = None;
    for variant in variants.into_iter().flatten() {
        present += 1;
        if out.is_none() {
            out = Some(variant);
        }
    }
    if present != 1 {
        return Err(format!("positive_control must carry exactly one variant, got {present}"));
    }
    out.ok_or_else(|| "positive_control carried no variant".to_string())
}

/// Serialize one receipt to its canonical TOML string.
///
/// The mirror is lossless: a `to_toml_string` / `receipt_from_toml` round
/// trip preserves every field, including metric types. Non-finite `f64`
/// metrics are refused (TOML cannot represent them; fail closed).
///
/// # Errors
///
/// [`PersistError::Toml`] when the receipt cannot be represented in
/// canonical TOML (e.g. a NaN/Infinity f64 metric).
pub fn receipt_to_toml_string(receipt: &CourtReceipt) -> Result<String, PersistError> {
    let court = CourtId::canonical(receipt.court_id);
    // Fail closed on non-finite signals: TOML 1.0 can literally represent
    // `nan`/`inf`, so serialization would succeed and smuggle a non-finite
    // metric into the dossier. Refuse before building the mirror.
    if let Some((name, _)) = receipt
        .metrics
        .iter()
        .find(|(_, v)| matches!(v, MetricValue::F64(x) if !x.is_finite()))
    {
        return Err(PersistError::Toml {
            court_id: court.to_string(),
            message: format!(
                "non-finite f64 metric `{name}` cannot be represented in canonical TOML"
            ),
        });
    }
    let mirror = ReceiptToml {
        receipt_id: receipt.receipt_id.clone(),
        court_id: court.to_string(),
        pillar: pillar_label(receipt.pillar).to_string(),
        name: receipt.name.clone(),
        subject_sha: receipt.subject_sha.clone(),
        verdict: verdict_label(receipt.verdict).to_string(),
        metrics: receipt.metrics.iter().map(|(k, v)| metric_to_toml(k, v)).collect(),
        positive_control: control_to_toml(&receipt.positive_control),
        scoping: ScopingToml {
            spec_mandate: receipt.scoping.spec_mandate.clone(),
            delivered_evidence: receipt.scoping.delivered_evidence.clone(),
            is_full_spec_scale: receipt.scoping.is_full_spec_scale,
            bound: receipt.scoping.bound.clone(),
        },
        digest: receipt.digest.clone(),
        timestamp_ms: receipt.timestamp_ms,
    };
    toml::to_string_pretty(&mirror)
        .map_err(|e| PersistError::Toml { court_id: court.to_string(), message: e.to_string() })
}

/// Deserialize one receipt from its canonical TOML string, validating the
/// wire invariants: unknown court ids are refused, the digest must be a
/// 64-hex SHA-256 string, and every enum label must be exact.
///
/// # Errors
///
/// [`PersistError::Toml`] on malformed TOML or an unknown enum label;
/// [`PersistError::InvalidReceipt`] on a digest/court-id wire violation.
pub fn receipt_from_toml(s: &str) -> Result<CourtReceipt, PersistError> {
    let mirror: ReceiptToml = toml::from_str(s).map_err(|e| PersistError::Toml {
        court_id: "<file>".to_string(),
        message: e.to_string(),
    })?;
    let court_label = mirror.court_id.as_str();
    let court_id =
        court_id_from_canonical(court_label).ok_or_else(|| PersistError::InvalidReceipt {
            court_id: court_label.to_string(),
            source: ReceiptParseError::InvalidDigest {
                court_id: court_label.to_string(),
                reason: format!("unknown court id `{court_label}` (must be N01..N20)"),
            },
        })?;
    let pillar = pillar_from_label(&mirror.pillar).ok_or_else(|| PersistError::Toml {
        court_id: court_label.to_string(),
        message: format!("unknown pillar label `{}`", mirror.pillar),
    })?;
    let verdict = verdict_from_label(&mirror.verdict).ok_or_else(|| PersistError::Toml {
        court_id: court_label.to_string(),
        message: format!("unknown verdict label `{}`", mirror.verdict),
    })?;
    let mut metrics = Vec::with_capacity(mirror.metrics.len());
    for m in mirror.metrics {
        let pair = metric_from_toml(m).map_err(|reason| PersistError::Toml {
            court_id: court_label.to_string(),
            message: reason,
        })?;
        metrics.push(pair);
    }
    let positive_control = control_from_toml(mirror.positive_control)
        .map_err(|message| PersistError::Toml { court_id: court_label.to_string(), message })?;
    if !is_valid_digest(&mirror.digest) {
        return Err(PersistError::InvalidReceipt {
            court_id: court_label.to_string(),
            source: ReceiptParseError::InvalidDigest {
                court_id: court_label.to_string(),
                reason: format!(
                    "digest must be 64 hex chars, got {} chars {:?}",
                    mirror.digest.len(),
                    mirror.digest
                ),
            },
        });
    }
    Ok(CourtReceipt {
        receipt_id: mirror.receipt_id,
        court_id,
        pillar,
        name: mirror.name,
        subject_sha: mirror.subject_sha,
        verdict,
        metrics,
        positive_control,
        scoping: crate::nato::disclosure::ScopingRecord {
            spec_mandate: mirror.scoping.spec_mandate,
            delivered_evidence: mirror.scoping.delivered_evidence,
            is_full_spec_scale: mirror.scoping.is_full_spec_scale,
            bound: mirror.scoping.bound,
        },
        digest: mirror.digest,
        timestamp_ms: mirror.timestamp_ms,
    })
}

/// Whether `s` is exactly 64 hex chars (either case), i.e. a SHA-256 hex
/// digest as minted by `canonical_digest`.
fn is_valid_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Serialize each receipt to `dir/N{NN}.toml` keyed by the court id's numeric
/// value, creating `dir` if needed.
///
/// The directory is a regen artifact: files are overwritten without
/// protection on re-runs. Returns the written paths in input order.
///
/// # Errors
///
/// [`PersistError::Io`] on filesystem failure; [`PersistError::Toml`] when a
/// receipt cannot be represented in canonical TOML.
pub fn persist(
    dir: impl AsRef<Path>,
    receipts: &[CourtReceipt],
) -> Result<Vec<PathBuf>, PersistError> {
    let dir = dir.as_ref();
    fs::create_dir_all(dir)
        .map_err(|e| PersistError::Io { path: dir.to_path_buf(), message: e.to_string() })?;

    let mut written = Vec::with_capacity(receipts.len());
    for receipt in receipts {
        let toml_str = receipt_to_toml_string(receipt)?;
        let path = dir.join(format!("N{:02}.toml", receipt.court_id.id_number()));
        fs::write(&path, toml_str)
            .map_err(|e| PersistError::Io { path: path.clone(), message: e.to_string() })?;
        written.push(path);
    }
    Ok(written)
}

/// Load every `*.toml` file in `dir` back into receipts, sorted by path.
/// Non-`.toml` files are skipped, EXCEPT `.json` files: JSON is prohibited
/// in the dossier plane, so a `.json` file is a typed
/// [`PersistError::JsonForbidden`] refusal (stub residue cannot hide), and a
/// `.toml` file that fails to parse is a typed error, not a silent skip.
///
/// # Errors
///
/// [`PersistError::Io`] on filesystem failure (including a directory named
/// `*.toml`, which fails loud); [`PersistError::JsonForbidden`] when any
/// `.json` file is present; [`PersistError::Toml`] /
/// [`PersistError::InvalidReceipt`] for malformed receipts.
pub fn load_dir(dir: impl AsRef<Path>) -> Result<Vec<CourtReceipt>, PersistError> {
    let dir = dir.as_ref();
    let entries = fs::read_dir(dir)
        .map_err(|e| PersistError::Io { path: dir.to_path_buf(), message: e.to_string() })?;

    let mut paths: Vec<PathBuf> =
        entries.filter_map(std::result::Result::ok).map(|e| e.path()).collect();
    paths.sort();

    let mut receipts = Vec::new();
    for path in paths {
        let ext = path.extension().and_then(|x| x.to_str());
        match ext {
            Some("json") => return Err(PersistError::JsonForbidden { path }),
            Some("toml") => {
                let s = fs::read_to_string(&path)
                    .map_err(|e| PersistError::Io { path: path.clone(), message: e.to_string() })?;
                let receipt = receipt_from_toml(&s).map_err(|e| match e {
                    // Re-label file-level errors with the offending path.
                    PersistError::Toml { court_id, message } => PersistError::Toml {
                        court_id,
                        message: format!("{}: {message}", path.display()),
                    },
                    other => other,
                })?;
                receipts.push(receipt);
            }
            _ => {}
        }
    }
    Ok(receipts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nato::receipt::ControlResult;

    fn fixture_receipts() -> Vec<CourtReceipt> {
        crate::nato::dossier_court::admission_predicate_fixture()
    }

    #[test]
    fn roundtrip_preserves_receipts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receipts = fixture_receipts();
        let paths = persist(tmp.path(), &receipts).expect("persist");
        assert_eq!(paths.len(), receipts.len());

        let loaded = load_dir(tmp.path()).expect("load_dir");
        assert_eq!(loaded, receipts);
    }

    #[test]
    fn filenames_are_nnn_toml_sorted_by_court_number() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receipts = fixture_receipts();
        let paths = persist(tmp.path(), &receipts).expect("persist");
        for (path, receipt) in paths.iter().zip(&receipts) {
            let expected = format!("N{:02}.toml", receipt.court_id.id_number());
            assert_eq!(path.file_name().and_then(|n| n.to_str()), Some(expected.as_str()));
        }
    }

    /// Wire law: the canonical receipt bytes contain no JSON document. The
    /// file must parse as the TOML mirror and carry TOML-native tables.
    #[test]
    fn persisted_bytes_are_canonical_toml_not_json() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receipts = fixture_receipts();
        persist(tmp.path(), &receipts).expect("persist");
        let raw = std::fs::read_to_string(tmp.path().join("N01.toml")).expect("read N01");
        assert!(!raw.trim_start().starts_with('{'), "JSON object form is prohibited");
        assert!(raw.contains("receipt_id"), "canonical TOML carries receipt fields");
        assert!(raw.contains("[[metrics]]") || raw.contains("metrics"), "metrics section present");
        let parsed: ReceiptToml = toml::from_str(&raw).expect("mirror must parse");
        assert_eq!(parsed.court_id, "N01");
    }

    /// Wire law: a `.json` file anywhere in the receipts dir is a typed
    /// `JsonForbidden` refusal, never a silent skip (cr-control stubs are
    /// abolished; residue must fail loud).
    #[test]
    fn load_dir_refuses_json_residue() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receipts = fixture_receipts();
        persist(tmp.path(), &receipts).expect("persist");
        std::fs::write(tmp.path().join("N21.json"), "{\"receipt_id\":\"cr-control-0\"}")
            .expect("write stub residue");
        match load_dir(tmp.path()) {
            Err(PersistError::JsonForbidden { path }) => {
                assert!(path.ends_with("N21.json"), "must name the JSON file, got {path:?}");
            }
            other => panic!("expected JsonForbidden, got {other:?}"),
        }
    }

    #[test]
    fn load_dir_skips_non_receipt_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receipts = fixture_receipts();
        persist(tmp.path(), &receipts).expect("persist");
        std::fs::write(tmp.path().join("README.md"), "not a receipt").expect("write decoy");
        std::fs::write(tmp.path().join("stray.txt"), "nope").expect("write decoy");

        let loaded = load_dir(tmp.path()).expect("load_dir");
        assert_eq!(loaded.len(), receipts.len());
    }

    #[test]
    fn load_dir_refuses_short_digest_and_names_the_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut receipts = fixture_receipts();
        receipts[3].digest = "abc123".to_string();
        persist(tmp.path(), &receipts).expect("persist");
        match load_dir(tmp.path()) {
            Err(PersistError::InvalidReceipt { court_id, source }) => {
                assert!(court_id.ends_with("N04"), "must name the court, got {court_id}");
                assert!(
                    source.to_string().contains("64 hex chars"),
                    "typed digest reason, got {source}"
                );
            }
            other => panic!("expected InvalidReceipt, got {other:?}"),
        }
    }

    #[test]
    fn load_dir_refuses_non_hex_digest() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut receipts = fixture_receipts();
        receipts[7].digest = "z".repeat(64);
        persist(tmp.path(), &receipts).expect("persist");
        match load_dir(tmp.path()) {
            Err(PersistError::InvalidReceipt { court_id, source }) => {
                assert!(court_id.ends_with("N08"), "must name the court, got {court_id}");
                assert!(source.to_string().contains("64 hex chars"));
            }
            other => panic!("expected InvalidReceipt, got {other:?}"),
        }
    }

    /// Unknown court ids are refused at load: a receipt claiming `N21` (or
    /// any id outside N01..N20) cannot enter the dossier pipeline.
    #[test]
    fn load_refuses_unknown_court_id() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receipts = fixture_receipts();
        persist(tmp.path(), &receipts).expect("persist");
        let mut raw = std::fs::read_to_string(tmp.path().join("N01.toml")).expect("read N01");
        raw = raw.replace("court_id = \"N01\"", "court_id = \"N21\"");
        std::fs::write(tmp.path().join("N21.toml"), &raw).expect("write forged");
        let err = load_dir(tmp.path()).expect_err("unknown court id must refuse");
        assert!(err.to_string().contains("unknown court id"), "typed unknown-id reason, got {err}");
    }

    /// A metric that loses its type tag on the wire must be refused, never
    /// silently coerced (u64 1 is not str "1").
    #[test]
    fn load_refuses_unknown_metric_kind() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receipts = fixture_receipts();
        persist(tmp.path(), &receipts).expect("persist");
        let raw = std::fs::read_to_string(tmp.path().join("N01.toml")).expect("read N01");
        let forged = raw.replace("kind = \"u64\"", "kind = \"u32\"");
        std::fs::write(tmp.path().join("N01.toml"), forged).expect("rewrite");
        let err = load_dir(tmp.path()).expect_err("unknown metric kind must refuse");
        assert!(err.to_string().contains("unknown metric kind"), "got {err}");
    }

    #[test]
    fn load_dir_missing_dir_is_io_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("no-such-dir");
        match load_dir(&missing) {
            Err(PersistError::Io { path, .. }) => assert_eq!(path, missing),
            other => panic!("expected Io error, got {other:?}"),
        }
    }

    /// The module doc claims deterministic bytes: persisting the same
    /// receipts twice must leave the files byte-identical.
    #[test]
    fn persist_is_deterministic_across_double_write() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receipts = fixture_receipts();
        persist(tmp.path(), &receipts).expect("first persist");
        let first = std::fs::read(tmp.path().join("N01.toml")).expect("read first");
        persist(tmp.path(), &receipts).expect("second persist");
        let second = std::fs::read(tmp.path().join("N01.toml")).expect("read second");
        assert_eq!(first, second, "double persist must be byte-identical");
    }

    /// A directory named `*.toml` inside the receipts dir must fail loud
    /// with a typed Io error, never be skipped silently.
    #[test]
    fn load_dir_fails_loud_on_toml_named_subdirectory() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(tmp.path().join("N99.toml")).expect("create subdir");
        let err = load_dir(tmp.path()).expect_err("subdir must fail loud");
        assert!(matches!(err, PersistError::Io { .. }), "got {err:?}");
    }

    /// Non-finite f64 metrics cannot be serialized to canonical TOML: the
    /// failure is typed, not a panic (fail closed on non-finite signals).
    #[test]
    fn persist_refuses_non_finite_f64_metric() {
        let mut receipts = fixture_receipts();
        receipts[2].metrics.push(("nan_metric".to_string(), MetricValue::F64(f64::NAN)));
        let err = persist(tempfile::tempdir().expect("tempdir").path(), &receipts)
            .expect_err("NaN metric must refuse persist");
        assert!(matches!(err, PersistError::Toml { .. }), "got {err:?}");
    }
}
