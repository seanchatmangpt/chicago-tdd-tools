//! Process-level courts for the `run_court` CLI (canonical-TOML-out court
//! runner over the NATO registry).
//!
//! Real binary runs: no mocks, real subprocess per case, asserts on real
//! state — exit codes, canonical TOML receipts, typed refusals on unknown
//! court, pre-baked-receipt injection, and malformed argv.
//!
//! Run: `cargo test --test run_court_cli_tests --features nato`

#![cfg(feature = "nato")]
#![deny(
    warnings,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::cargo,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented
)]

use std::process::Command;

use chicago_tdd_tools::nato::court::{CourtId, Verdict};
use chicago_tdd_tools::nato::receipt::{canonical_digest, CourtReceipt};
use serde::Deserialize;

/// Path to the real binary (cargo sets this for same-package bins).
const BIN: &str = env!("CARGO_BIN_EXE_run_court");

/// Canonical TOML document shape emitted by `run_court`.
#[derive(Deserialize)]
struct ReceiptsToml {
    /// One live receipt per selected court.
    receipts: Vec<CourtReceipt>,
}

/// Run the real binary with args, capture exit code + stdout + stderr.
fn run_bin(args: &[&str]) -> Result<(i32, String, String), Box<dyn std::error::Error>> {
    let out = Command::new(BIN).args(args).output()?;
    Ok((
        out.status.code().ok_or("run_court terminated by signal")?,
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

/// Parses canonical TOML receipts emitted by `run_court`.
fn parse_receipts(toml_text: &str) -> Result<ReceiptsToml, Box<dyn std::error::Error>> {
    Ok(toml::from_str(toml_text)?)
}

/// Asserts a receipt is a live, self-consistent mint: digest recomputes from
/// its claimed content, receipt id derives from the digest, and scoping is
/// present (honest bounds).
fn assert_receipt_live(receipt: &CourtReceipt) {
    let court = CourtId::canonical(receipt.court_id);
    let expected = canonical_digest(court, &receipt.subject_sha, receipt.verdict, &receipt.metrics);
    assert_eq!(expected, receipt.digest, "digest must bind receipt content for {court}");
    assert_eq!(
        format!("cr-{court}-{}", &receipt.digest[..16]),
        receipt.receipt_id,
        "receipt id must derive from digest for {court}"
    );
    assert!(receipt.digest.len() == 64, "digest must be 64 hex chars");
    assert!(!receipt.name.is_empty(), "court name recorded");
}

/// `N01 <candidate> <subject>` runs the real court live: exit 0, one
/// canonical-TOML receipt, `Pass` verdict, self-consistent digest.
#[test]
fn n01_run_emits_valid_toml_receipt_exit_zero_on_pass() -> Result<(), Box<dyn std::error::Error>> {
    let (code, stdout, stderr) =
        run_bin(&["N01", "--candidate", "cand-a", "--subject", "deadbeef"])?;
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(code, 0, "N01 on a plain candidate should pass");
    let doc = parse_receipts(stdout.trim())?;
    assert_eq!(doc.receipts.len(), 1);
    let receipt = &doc.receipts[0];
    assert_eq!(CourtId::canonical(receipt.court_id), "N01");
    assert_eq!(receipt.verdict, Verdict::Pass);
    assert_eq!(receipt.subject_sha, "deadbeef");
    assert!(receipt.receipt_id.starts_with("cr-N01-"));
    assert_receipt_live(receipt);
    Ok(())
}

/// Same court, different subject: the minted digest changes, proving the
/// receipt is computed live from this run, not pre-baked.
#[test]
fn different_subject_mints_different_digest_live() -> Result<(), Box<dyn std::error::Error>> {
    let a = run_bin(&["N01", "--subject", "subject-alpha"])?;
    let b = run_bin(&["N01", "--subject", "subject-beta"])?;
    assert_eq!(a.0, 0);
    assert_eq!(b.0, 0);
    let da = parse_receipts(a.1.trim())?.receipts.remove(0).digest;
    let db = parse_receipts(b.1.trim())?.receipts.remove(0).digest;
    assert_ne!(da, db, "subject must feed the live receipt digest");
    Ok(())
}

/// Unknown court id is a typed refusal: exit 2, no stdout, code on stderr.
#[test]
fn unknown_court_name_refused_typed_error_exit_two() -> Result<(), Box<dyn std::error::Error>> {
    let (code, stdout, stderr) = run_bin(&["N99"])?;
    assert_eq!(code, 2, "typed refusal exit code");
    assert!(stdout.is_empty(), "no stdout on refusal");
    assert!(stderr.contains("REFUSED:unknown-court"), "typed refusal on stderr: {stderr}");
    Ok(())
}

/// `--toml-out <path>` writes canonical TOML to the file, leaving stdout empty.
#[test]
fn toml_out_writes_receipt_file() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("run-court-n01-{}.toml", std::process::id()));
    let (code, stdout, stderr) =
        run_bin(&["N01", "--toml-out", path.to_str().ok_or("non-utf8 path")?])?;
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert!(stdout.is_empty(), "receipt goes to the file, not stdout");
    let body = std::fs::read_to_string(&path)?;
    let doc = parse_receipts(body.trim())?;
    assert_eq!(doc.receipts.len(), 1);
    assert_eq!(CourtId::canonical(doc.receipts[0].court_id), "N01");
    std::fs::remove_file(&path)?;
    Ok(())
}

/// `all` executes all 20 registered courts live and every receipt's digest
/// recomputes from its own content (no pre-baked receipt in the set).
#[test]
fn all_run_emits_20_live_receipts_toml() -> Result<(), Box<dyn std::error::Error>> {
    let (code, stdout, stderr) = run_bin(&["all"])?;
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let doc = parse_receipts(stdout.trim())?;
    assert_eq!(doc.receipts.len(), 20, "all courts N01..N20");
    for (receipt, expected_id) in doc.receipts.iter().zip(COURT_ORDER) {
        assert_eq!(CourtId::canonical(receipt.court_id), expected_id);
        assert_receipt_live(receipt);
    }
    assert!(code == 0 || code == 1, "expected verdict exit code, got {code}");
    Ok(())
}

/// Registry order N01..N20 (mirrors `COURT_NAMES`; verified via receipts).
const COURT_ORDER: [&str; 20] = [
    "N01", "N02", "N03", "N04", "N05", "N06", "N07", "N08", "N09", "N10", "N11", "N12", "N13",
    "N14", "N15", "N16", "N17", "N18", "N19", "N20",
];

/// `--help` exits 0 and documents every flag and the exit-code contract.
#[test]
fn help_documents_every_flag() -> Result<(), Box<dyn std::error::Error>> {
    let (code, stdout, stderr) = run_bin(&["--help"])?;
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "stderr: {stderr}");
    for expected in ["--candidate", "--subject", "--toml-out", "--help", "N01", "N20", "EXIT CODES"]
    {
        assert!(stdout.contains(expected), "help must document {expected}");
    }
    Ok(())
}

/// Receipt-injection flags are refused as abolished pre-baked receipts.
#[test]
fn prebaked_receipt_injection_flag_refused() -> Result<(), Box<dyn std::error::Error>> {
    let (code, stdout, stderr) = run_bin(&["N01", "--receipts-from", "/tmp/prebaked.toml"])?;
    assert_eq!(code, 2, "pre-baked receipt injection must refuse");
    assert!(stdout.is_empty(), "no stdout on refusal");
    assert!(stderr.contains("REFUSED:prebaked-receipts"), "stderr: {stderr}");
    Ok(())
}

/// Malformed argv is a typed refusal, never a panic: each case exits 2 with
/// `REFUSED:` on stderr and empty stdout.
#[test]
fn malformed_argv_refused_not_panic() -> Result<(), Box<dyn std::error::Error>> {
    for args in [
        vec!["--candidate"],           // missing value
        vec!["--subject"],             // missing value
        vec!["N01", "--unknown-flag"], // unknown flag
        vec![],                        // no selector
        vec!["N01", "N02"],            // multiple selectors
        vec!["--toml-out"],            // missing path value
    ] {
        let (code, stdout, stderr) = run_bin(&args)?;
        assert_eq!(code, 2, "args {args:?} must refuse with exit 2, stderr: {stderr}");
        assert!(stdout.is_empty(), "args {args:?} must emit no stdout on refusal");
        assert!(stderr.contains("REFUSED:"), "args {args:?} must carry a typed refusal");
    }
    Ok(())
}
