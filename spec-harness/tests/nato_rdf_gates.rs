//! Differential: NATO court receipts -> RDF lift -> SPARQL gates.
//!
//! Covers:
//! 1. Synthesized all-Pass 20-TOML dossier (`N01`..`N19` as `earl:Assertion`,
//!    `N20` as `sacm:AssuranceCasePackage`), asserting `ok: true` and 20
//!    admitted receipts.
//! 2. Honest differential agreement between the real `docs/receipts/*.toml`
//!    files on disk (`12 Pass`, `N06`/`N17`/`N20` `Fail`, `N19` `Refused`) and
//!    the SPARQL gate report without faking `Pass`.
//! 3. Sabotage twin: flipping `N01.toml` (`Pass` -> `Fail`) adds `N01` as an
//!    `earl:failed` violation.
//! 4. Seal refusal: truncating `N01.toml`'s 64-hex digest refuses to lift.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use chatman_spec_harness::nato_rdf::{earl_outcome, lift_receipts_dir, parse_receipt};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Workspace root (spec-harness lives at `<root>/spec-harness`).
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("spec-harness has a parent")
        .to_path_buf()
}

fn receipts_dir() -> PathBuf {
    workspace_root().join("docs/receipts")
}

fn tmp_dir(tag: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("ctt-nato-gates-{tag}-{}-{seq}", std::process::id()));
    fs::create_dir_all(&d).expect("mkdir");
    d
}

fn run_gates_py(turtle: &Path) -> (i32, String) {
    let script = workspace_root().join("spec-harness/run_gates.py");
    let out = Command::new("python3")
        .arg(&script)
        .arg(turtle)
        .output()
        .expect("spawn python3 run_gates.py");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
}

fn copy_toml_receipts(src: &Path, dst: &Path) {
    for entry in fs::read_dir(src).expect("read receipts") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) == Some("toml") {
            fs::copy(&path, dst.join(entry.file_name())).expect("copy receipt");
        }
    }
}

fn synthesized_toml(court: &str, verdict: &str) -> String {
    let pillar = if court == "N20" { "Dossier" } else { "Security" };
    let digest = "a".repeat(64);
    format!(
        "receipt_id = \"cr-{court}-synth\"\n\
         court_id = \"{court}\"\n\
         pillar = \"{pillar}\"\n\
         name = \"{court} synth\"\n\
         subject_sha = \"9f2c1d\"\n\
         verdict = \"{verdict}\"\n\
         digest = \"{digest}\"\n\
         timestamp_ms = 0\n\
         [[metrics]]\n\
         name = \"k\"\n\
         kind = \"u64\"\n\
         value_u64 = 1\n\
         [positive_control.mutant_caught]\n\
         mutant_id = \"positive-control\"\n\
         detection_channel = \"probe\"\n\
         [scoping]\n\
         spec_mandate = \"mandate\"\n\
         delivered_evidence = \"evidence\"\n\
         is_full_spec_scale = true\n\
         bound = \"full\"\n"
    )
}

/// Synthesized 20-TOML all-Pass fixture lifts as 19 `earl:Assertion` + 1
/// `sacm:AssuranceCasePackage` and passes all SPARQL gates (`ok: true`, exit 0).
#[test]
fn gates_admit_synthesized_20_all_pass_courts() {
    let tmp = tmp_dir("all-pass-20");
    for n in 1..=20 {
        let court = format!("N{n:02}");
        fs::write(tmp.join(format!("{court}.toml")), synthesized_toml(&court, "Pass"))
            .expect("write synthesized receipt");
    }

    let turtle = lift_receipts_dir(&tmp).expect("lift synthesized 20-court set");
    assert_eq!(
        turtle.matches("a earl:Assertion").count(),
        19,
        "N01..N19 must lift as 19 earl:Assertion nodes"
    );
    assert_eq!(
        turtle.matches("a sacm:AssuranceCasePackage").count(),
        1,
        "N20 must lift as 1 sacm:AssuranceCasePackage node"
    );
    for n in 1..=19 {
        let court = format!("N{n:02}");
        assert!(
            turtle.contains(&format!("ct:{court} a earl:Assertion")),
            "court {court} missing earl:Assertion"
        );
    }
    assert!(turtle.contains("ct:N20 a sacm:AssuranceCasePackage"));

    let ttl = tmp.join("receipts.ttl");
    fs::write(&ttl, &turtle).expect("write turtle");

    let (code, stdout) = run_gates_py(&ttl);
    assert_eq!(code, 0, "all-Pass 20-court fixture must exit 0; report:\n{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON gate report");
    assert_eq!(report["total_receipts"], 20);
    assert_eq!(report["ok"], true);
    assert_eq!(report["gates"]["all-courts-pass"]["pass"], true);
    assert_eq!(report["gates"]["seal-presence"]["pass"], true);
    fs::remove_dir_all(&tmp).ok();
}

/// Differential: real `docs/receipts/*.toml` verdicts on disk (12 Pass,
/// N06/N17/N20 Fail, N19 Refused) must match SPARQL gate verdicts and
/// violations without faking Pass.
#[test]
fn differential_real_disk_receipts_match_sparql_gates() {
    let dir = receipts_dir();
    let mut disk_verdicts: BTreeMap<String, String> = BTreeMap::new();
    let mut pass_count = 0usize;
    let mut fail_courts: Vec<String> = Vec::new();
    let mut refused_courts: Vec<String> = Vec::new();

    let mut toml_paths: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read docs/receipts")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("toml"))
        .collect();
    toml_paths.sort();

    for path in &toml_paths {
        let raw = fs::read_to_string(path).expect("read receipt TOML");
        let val: toml::Value = toml::from_str(&raw).expect("parse receipt TOML");
        let parsed = parse_receipt(&val).expect("valid disk receipt");
        match parsed.verdict.as_str() {
            "Pass" => pass_count += 1,
            "Fail" => fail_courts.push(parsed.court_id.clone()),
            "Refused" => refused_courts.push(parsed.court_id.clone()),
            other => panic!("unexpected verdict {other}"),
        }
        let outcome = earl_outcome(&parsed.verdict).expect("known verdict");
        disk_verdicts.insert(parsed.court_id, outcome.to_string());
    }

    assert_eq!(disk_verdicts.len(), 16, "expected 16 disk TOMLs in docs/receipts");
    assert_eq!(pass_count, 12, "expected 12 Pass TOMLs on disk");
    assert_eq!(fail_courts, vec!["N06", "N17", "N20"]);
    assert_eq!(refused_courts, vec!["N19"]);

    let turtle = lift_receipts_dir(&dir).expect("lift real disk receipts");
    assert_eq!(turtle.matches("a earl:Assertion").count(), 15);
    assert_eq!(turtle.matches("a sacm:AssuranceCasePackage").count(), 1);

    let tmp = tmp_dir("real-diff");
    let ttl = tmp.join("receipts.ttl");
    fs::write(&ttl, &turtle).expect("write turtle");

    let (code, stdout) = run_gates_py(&ttl);
    assert_eq!(code, 1, "honest disk receipts include Fail/Refused and must exit 1:\n{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON gate report");
    assert_eq!(report["total_receipts"], 16);
    assert_eq!(report["ok"], false);
    assert_eq!(report["gates"]["seal-presence"]["pass"], true);
    assert_eq!(report["gates"]["all-courts-pass"]["pass"], false);

    let gate_verdicts =
        report["gates"]["refused-courts"]["verdicts"].as_object().expect("verdicts map");
    assert_eq!(gate_verdicts.len(), disk_verdicts.len());
    for (court, expected_outcome) in &disk_verdicts {
        assert_eq!(
            gate_verdicts.get(court).and_then(|v| v.as_str()),
            Some(expected_outcome.as_str()),
            "verdict mismatch for {court}"
        );
    }

    let expected_violations: Vec<(String, String)> = disk_verdicts
        .iter()
        .filter(|(_, outcome)| outcome.as_str() != "earl:passed")
        .map(|(court, outcome)| (court.clone(), outcome.clone()))
        .collect();
    let actual_violations: Vec<(String, String)> = report["gates"]["all-courts-pass"]["violations"]
        .as_array()
        .expect("violations array")
        .iter()
        .map(|pair| {
            let arr = pair.as_array().expect("violation pair");
            (
                arr[0].as_str().expect("court").to_string(),
                arr[1].as_str().expect("outcome").to_string(),
            )
        })
        .collect();
    assert_eq!(actual_violations, expected_violations);
    fs::remove_dir_all(&tmp).ok();
}

/// Sabotage twin: flipping one passing receipt (`N01.toml` Pass -> Fail) in a
/// tmp copy must surface `N01` as an `earl:failed` violation in the gate report.
#[test]
fn sabotage_flips_gate_report() {
    let src = receipts_dir();
    let tmp = tmp_dir("sabotage");
    copy_toml_receipts(&src, &tmp);

    let n01 = tmp.join("N01.toml");
    let toml_src = fs::read_to_string(&n01).expect("read N01.toml");
    let sabotaged = toml_src.replacen("verdict = \"Pass\"", "verdict = \"Fail\"", 1);
    assert_ne!(toml_src, sabotaged, "sabotage must change the receipt bytes");
    fs::write(&n01, sabotaged).expect("write sabotaged N01.toml");

    let turtle = lift_receipts_dir(&tmp).expect("lift sabotaged set");
    let ttl = tmp.join("receipts.ttl");
    fs::write(&ttl, &turtle).expect("write turtle");

    let (code, stdout) = run_gates_py(&ttl);
    assert_eq!(code, 1, "sabotaged set must fail the gates; report:\n{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON gate report");
    let violations = report["gates"]["all-courts-pass"]["violations"]
        .as_array()
        .expect("violations array");
    assert!(
        violations.iter().any(|v| {
            v.as_array().is_some_and(|pair| {
                pair.first().and_then(|x| x.as_str()) == Some("N01")
                    && pair.get(1).and_then(|x| x.as_str()) == Some("earl:failed")
            })
        }),
        "gate report must name [\"N01\", \"earl:failed\"]; report:\n{stdout}"
    );
    fs::remove_dir_all(&tmp).ok();
}

/// The lift refuses an unsealed receipt: a corrupted 32-hex digest in
/// `N01.toml` must be a typed refusal, never a lifted node.
#[test]
fn lift_refuses_short_digest() {
    let src = receipts_dir();
    let tmp = tmp_dir("digest");
    copy_toml_receipts(&src, &tmp);

    let n01 = tmp.join("N01.toml");
    let toml_src = fs::read_to_string(&n01).expect("read N01.toml");
    let digests: Vec<String> = toml_src
        .split('"')
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_string)
        .collect();
    assert!(!digests.is_empty(), "N01.toml must contain a 64-hex digest");
    let sabotaged = toml_src.replacen(&digests[0], &digests[0][..32], 1);
    assert_ne!(toml_src, sabotaged);
    fs::write(&n01, sabotaged).expect("write truncated-digest N01.toml");

    let err = lift_receipts_dir(&tmp).expect_err("must refuse unsealed receipt");
    assert!(err.contains("64 hex chars"), "refusal must name the seal law, got {err}");
    fs::remove_dir_all(&tmp).ok();
}
