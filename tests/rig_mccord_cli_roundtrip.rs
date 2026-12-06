//! End-to-end process-boundary verification for `ctdd_rig_compile` (`v26.11.30`).
//!
//! Invokes the real compiled `ctdd_rig_compile` binary via `std::process::Command`
//! across nominal, `--sabotage` WASM-mutation, `--cnsa2` (`ML-DSA-87`),
//! real temporary-crate (`--sut-dir`), `--toml-out`, `--ctrt-out`, and
//! invalid-flag refusal paths, verifying canonical TOML deserialization into
//! `SovereignDossierBundle`, independent `verify_sovereign_bundle` replay,
//! 352-byte `VerifiedCourtReceipt` framing, process exit codes, and
//! byte-for-byte SUT immutability on disk.

#![cfg(feature = "rig-compiler")]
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

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chicago_tdd_tools::ledger::receipt::{VerifiedCourtReceipt, COURT_RECORD_LEN};
use chicago_tdd_tools::rig_compiler::manifest::aerospace_flight_control_toml;
use chicago_tdd_tools::rig_compiler::{
    verify_sovereign_bundle, GallStanding, KeyCustody, RigVerdict, SealSuite,
    SovereignDossierBundle, REQUIRED_CTRT_BYTES,
};
use tempfile::TempDir;

/// Path to the real compiled `ctdd_rig_compile` binary under test.
const BIN: &str = env!("CARGO_BIN_EXE_ctdd_rig_compile");

const _: () = assert!(COURT_RECORD_LEN == 352);
const _: () = assert!(REQUIRED_CTRT_BYTES == COURT_RECORD_LEN);

/// Spawns `ctdd_rig_compile` with `args` and captures exit code, stdout, and stderr.
fn run_cli<I, S>(args: I) -> Result<Output, Box<dyn Error>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new(BIN).args(args).output()?;
    Ok(output)
}

/// Deserializes a canonical TOML payload emitted by `ctdd_rig_compile` into
/// `SovereignDossierBundle`.
fn parse_bundle(bytes: &[u8]) -> Result<SovereignDossierBundle, Box<dyn Error>> {
    let raw = std::str::from_utf8(bytes)?;
    let bundle = SovereignDossierBundle::from_toml_str(raw)?;
    Ok(bundle)
}

/// Creates a clean, multi-file Rust crate in `root` and returns the exact
/// relative-path-to-bytes map written to disk.
fn write_temp_rust_crate(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, Box<dyn Error>> {
    let src_dir = root.join("src");
    fs::create_dir_all(&src_dir)?;

    let files: [(&str, &[u8]); 3] = [
        (
            "Cargo.toml",
            concat!(
                "[package]\n",
                "name = \"mccord-temp-sut\"\n",
                "version = \"0.1.0\"\n",
                "edition = \"2021\"\n",
                "\n",
                "[lib]\n",
                "path = \"src/lib.rs\"\n",
            )
            .as_bytes(),
        ),
        (
            "src/lib.rs",
            concat!(
                "#![no_std]\n",
                "#![forbid(unsafe_code)]\n",
                "\n",
                "pub mod voter;\n",
                "\n",
                "pub fn limit_pitch_deg(pitch_deg: f64) -> f64 {\n",
                "    if !pitch_deg.is_finite() {\n",
                "        return 0.0;\n",
                "    }\n",
                "    pitch_deg.clamp(-15.0, 25.0)\n",
                "}\n",
            )
            .as_bytes(),
        ),
        (
            "src/voter.rs",
            concat!(
                "#![forbid(unsafe_code)]\n",
                "\n",
                "pub fn triplex_median(a: f64, b: f64, c: f64) -> Option<f64> {\n",
                "    if !a.is_finite() || !b.is_finite() || !c.is_finite() {\n",
                "        return None;\n",
                "    }\n",
                "    let low = a.min(b);\n",
                "    let high = a.max(b);\n",
                "    Some(c.clamp(low, high))\n",
                "}\n",
            )
            .as_bytes(),
        ),
    ];

    let mut expected = BTreeMap::new();
    for (rel_path, content) in files {
        let abs_path = root.join(rel_path);
        fs::write(&abs_path, content)?;
        expected.insert(PathBuf::from(rel_path), content.to_vec());
    }

    Ok(expected)
}

/// Recursively reads every file under `root` into a sorted relative-path-to-bytes map.
fn collect_disk_tree(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, Box<dyn Error>> {
    let mut tree = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        for entry_res in fs::read_dir(&dir)? {
            let entry = entry_res?;
            let path = entry.path();
            let file_type = fs::symlink_metadata(&path)?.file_type();
            if file_type.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root)?.to_path_buf();
                let bytes = fs::read(&path)?;
                tree.insert(rel, bytes);
            }
        }
    }

    Ok(tree)
}

/// `--profile aerospace --verify-replay` exits 0 with valid TOML deserializing
/// into `SovereignDossierBundle`, `ML-DSA-65`, `KeyCustody::EphemeralCsprng`,
/// `standing == Alive`, and passing `verify_sovereign_bundle`.
#[test]
fn aerospace_nominal_verify_replay_exits_zero_and_verifies() -> Result<(), Box<dyn Error>> {
    let output = run_cli(["--profile", "aerospace", "--verify-replay"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.is_empty(), "expected empty stderr, got: {stderr}");

    let bundle = parse_bundle(&output.stdout)?;
    verify_sovereign_bundle(&bundle)?;

    assert_eq!(bundle.verdict, RigVerdict::Pass);
    assert_eq!(bundle.seal_suite, SealSuite::Fips204MlDsa65);
    assert_eq!(bundle.seal_suite.as_str(), "ML-DSA-65");
    assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert!(bundle.seal_verified);
    assert_eq!(bundle.standing, GallStanding::Alive);
    Ok(())
}

/// `--profile aerospace --sabotage --verify-replay` exits 1 with valid TOML
/// `SovereignDossierBundle`, `verdict == Fail`, non-empty `cassettes`, and
/// passes `verify_sovereign_bundle`.
#[test]
fn aerospace_sabotage_verify_replay_exits_one_with_cassettes() -> Result<(), Box<dyn Error>> {
    let output = run_cli(["--profile", "aerospace", "--sabotage", "--verify-replay"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.is_empty(), "expected empty stderr, got: {stderr}");

    let bundle = parse_bundle(&output.stdout)?;
    assert_eq!(bundle.verdict, RigVerdict::Fail);
    assert!(!bundle.adversarial_report.cassettes.is_empty());
    verify_sovereign_bundle(&bundle)?;
    Ok(())
}

/// `--profile naval --cnsa2 --verify-replay` exits 0 with `ML-DSA-87`,
/// `standing == Alive`, and `seal_verified == true`.
#[test]
fn naval_cnsa2_verify_replay_exits_zero_and_seal_verified() -> Result<(), Box<dyn Error>> {
    let output = run_cli(["--profile", "naval", "--cnsa2", "--verify-replay"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.is_empty(), "expected empty stderr, got: {stderr}");

    let bundle = parse_bundle(&output.stdout)?;
    verify_sovereign_bundle(&bundle)?;

    assert_eq!(bundle.verdict, RigVerdict::Pass);
    assert_eq!(bundle.seal_suite, SealSuite::Cnsa2MlDsa87);
    assert_eq!(bundle.seal_suite.as_str(), "ML-DSA-87");
    assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert!(bundle.seal_verified);
    assert_eq!(bundle.standing, GallStanding::Alive);
    Ok(())
}

/// `--profile naval --sabotage --verify-replay` exits 1 with `verdict == Fail`
/// and non-empty `cassettes`.
#[test]
fn naval_sabotage_verify_replay_exits_one_with_cassettes() -> Result<(), Box<dyn Error>> {
    let output = run_cli(["--profile", "naval", "--sabotage", "--verify-replay"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.is_empty(), "expected empty stderr, got: {stderr}");

    let bundle = parse_bundle(&output.stdout)?;
    assert_eq!(bundle.verdict, RigVerdict::Fail);
    assert!(!bundle.adversarial_report.cassettes.is_empty());
    verify_sovereign_bundle(&bundle)?;
    Ok(())
}

/// `--sut-dir <tempdir> --toml-out <toml_path> --ctrt-out <ctrt_path> --verify-replay`
/// exits 0, sets `standing == PartialAlive`, writes valid TOML and raw
/// 352-byte `CTRT` records passing `VerifiedCourtReceipt::from_bytes_verified`,
/// and leaves `<tempdir>` on disk byte-for-byte untouched.
#[test]
fn sut_dir_temp_crate_toml_and_ctrt_out_verifies_and_leaves_sut_untouched(
) -> Result<(), Box<dyn Error>> {
    let sut_dir = TempDir::new()?;
    let out_dir = TempDir::new()?;
    let expected_tree = write_temp_rust_crate(sut_dir.path())?;
    let toml_out_path = out_dir.path().join("sovereign_bundle.toml");
    let ctrt_out_path = out_dir.path().join("court_records.ctrt");

    let output = run_cli([
        OsStr::new("--sut-dir"),
        sut_dir.path().as_os_str(),
        OsStr::new("--toml-out"),
        toml_out_path.as_os_str(),
        OsStr::new("--ctrt-out"),
        ctrt_out_path.as_os_str(),
        OsStr::new("--verify-replay"),
    ])?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    assert!(output.stdout.is_empty(), "expected empty stdout when --toml-out is set");
    assert!(stderr.is_empty(), "expected empty stderr, got: {stderr}");
    assert!(toml_out_path.is_file(), "expected --toml-out file to exist");
    assert!(ctrt_out_path.is_file(), "expected --ctrt-out file to exist");

    let toml_bytes = fs::read(&toml_out_path)?;
    let bundle = parse_bundle(&toml_bytes)?;
    verify_sovereign_bundle(&bundle)?;
    assert_eq!(bundle.verdict, RigVerdict::Pass);
    assert!(bundle.seal_verified);
    assert!(bundle.external_sut_dir_scanned);
    assert_eq!(bundle.standing, GallStanding::PartialAlive);
    assert_eq!(bundle.cartography.census.file_count, expected_tree.len());

    let ctrt_bytes = fs::read(&ctrt_out_path)?;
    assert!(!ctrt_bytes.is_empty(), "expected non-empty --ctrt-out file");
    assert_eq!(
        ctrt_bytes.len() % COURT_RECORD_LEN,
        0,
        "expected raw .ctrt length to be an exact multiple of {COURT_RECORD_LEN} bytes"
    );
    assert_eq!(
        ctrt_bytes.len() / COURT_RECORD_LEN,
        bundle.ctrt_record_count,
        "expected raw .ctrt record count to match bundle.ctrt_record_count"
    );

    let chunks = ctrt_bytes.chunks_exact(COURT_RECORD_LEN);
    assert!(chunks.remainder().is_empty());
    for slice in chunks {
        let verified = VerifiedCourtReceipt::from_bytes_verified(slice)?;
        assert_eq!(verified.as_bytes().as_slice(), slice);
    }

    let after_tree = collect_disk_tree(sut_dir.path())?;
    assert_eq!(
        after_tree, expected_tree,
        "SUT directory contents must remain byte-for-byte untouched"
    );
    Ok(())
}

/// Invalid `--profile unknown` exits 2 with empty stdout and `REFUSED:` on stderr.
#[test]
fn unknown_profile_flag_refused_with_exit_two_and_empty_stdout() -> Result<(), Box<dyn Error>> {
    let output = run_cli(["--profile", "unknown"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(output.stdout.is_empty(), "expected empty stdout on refusal");
    assert!(stderr.contains("REFUSED:"), "expected 'REFUSED:' on stderr, got: {stderr}");
    Ok(())
}

/// `--help` exits 0 and documents every flag plus the exit-code contract.
#[test]
fn help_documents_every_flag_and_exit_codes() -> Result<(), Box<dyn Error>> {
    let output = run_cli(["--help"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();

    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.is_empty(), "expected empty stderr, got: {stderr}");
    for flag in [
        "--profile",
        "--manifest",
        "--wasm",
        "--sut-dir",
        "--sabotage",
        "--cnsa2",
        "--verify-replay",
        "--toml-out",
        "--ctrt-out",
        "--help",
    ] {
        assert!(stdout.contains(flag), "--help must document {flag}");
    }
    assert!(stdout.contains("EXIT CODES"), "--help must document the exit-code contract");
    Ok(())
}

/// A manifest whose admission gate refuses a budget field surfaces the typed
/// code and the offending field path verbatim on stderr, exit 2, no panic;
/// an unsupported `schema_version` surfaces the typed code and the offending
/// version verbatim.
#[test]
fn malformed_manifest_refusals_surface_field_path_verbatim() -> Result<(), Box<dyn Error>> {
    let dir = TempDir::new()?;

    let budget_case = dir.path().join("bad_budget.toml");
    fs::write(
        &budget_case,
        aerospace_flight_control_toml().replace("wcet_budget_us = 4500", "wcet_budget_us = 0"),
    )?;
    let output = run_cli(["--manifest", budget_case.to_str().ok_or("non-utf8 path")?])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "admission refusal must exit 2: {stderr}");
    assert!(output.stdout.is_empty(), "no stdout on refusal");
    assert!(
        stderr.contains("REFUSED:CTDD-RIG-007") && stderr.contains("wcet_budget_us"),
        "field path `wcet_budget_us` must surface verbatim: {stderr}"
    );

    let schema_case = dir.path().join("bad_schema.toml");
    fs::write(
        &schema_case,
        aerospace_flight_control_toml()
            .replace("schema_version = \"ctdd.rig.v1\"", "schema_version = \"ctdd.rig.v9\""),
    )?;
    let output = run_cli(["--manifest", schema_case.to_str().ok_or("non-utf8 path")?])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "schema refusal must exit 2: {stderr}");
    assert!(
        stderr.contains("REFUSED:CTDD-RIG-002") && stderr.contains("ctdd.rig.v9"),
        "unsupported schema version must surface verbatim: {stderr}"
    );
    Ok(())
}

/// Two identical runs produce byte-identical raw `CTRT` chains and identical
/// deterministic bundle planes; both bundles pass independent
/// `verify_sovereign_bundle` replay. (The `ML-DSA` signature/`pubkey` fields
/// differ by design: `EphemeralCsprng` custody draws fresh keys per run.)
#[test]
fn second_run_ctrt_chain_and_deterministic_planes_are_byte_identical() -> Result<(), Box<dyn Error>>
{
    let dir = TempDir::new()?;
    let toml_a = dir.path().join("a.toml");
    let ctrt_a = dir.path().join("a.ctrt");
    let toml_b = dir.path().join("b.toml");
    let ctrt_b = dir.path().join("b.ctrt");

    let args = [OsStr::new("--profile"), OsStr::new("aerospace"), OsStr::new("--verify-replay")];
    let mut args_a = args.to_vec();
    args_a.extend([
        OsStr::new("--toml-out"),
        toml_a.as_os_str(),
        OsStr::new("--ctrt-out"),
        ctrt_a.as_os_str(),
    ]);
    let mut args_b = args.to_vec();
    args_b.extend([
        OsStr::new("--toml-out"),
        toml_b.as_os_str(),
        OsStr::new("--ctrt-out"),
        ctrt_b.as_os_str(),
    ]);

    let out_a = run_cli(args_a)?;
    let out_b = run_cli(args_b)?;
    let stderr_a = String::from_utf8_lossy(&out_a.stderr);
    let stderr_b = String::from_utf8_lossy(&out_b.stderr);
    assert_eq!(out_a.status.code(), Some(0), "run A stderr: {stderr_a}");
    assert_eq!(out_b.status.code(), Some(0), "run B stderr: {stderr_b}");

    // Raw binary CTRT chains are byte-identical across runs.
    let ctrt_a_bytes = fs::read(&ctrt_a)?;
    let ctrt_b_bytes = fs::read(&ctrt_b)?;
    assert!(!ctrt_a_bytes.is_empty());
    assert_eq!(ctrt_a_bytes, ctrt_b_bytes, "raw CTRT chain must be byte-identical on a second run");

    // Deterministic bundle planes match; both verify independently.
    let bundle_a = parse_bundle(&fs::read(&toml_a)?)?;
    let bundle_b = parse_bundle(&fs::read(&toml_b)?)?;
    verify_sovereign_bundle(&bundle_a)?;
    verify_sovereign_bundle(&bundle_b)?;
    assert_eq!(bundle_a.verdict, bundle_b.verdict);
    assert_eq!(bundle_a.standing, bundle_b.standing);
    assert_eq!(bundle_a.ctrt_record_count, bundle_b.ctrt_record_count);
    assert_eq!(bundle_a.ctrt_records_hex, bundle_b.ctrt_records_hex);
    assert_eq!(bundle_a.seal_suite, bundle_b.seal_suite);
    Ok(())
}

/// Malformed argv is a typed refusal, never a panic: every case exits 2 with
/// `REFUSED:` on stderr and empty stdout.
#[test]
fn malformed_argv_refused_not_panic() -> Result<(), Box<dyn Error>> {
    let cases = [
        vec!["--manifest"],                                   // missing value
        vec!["--toml-out"],                                   // missing value
        vec!["--profile"],                                    // missing value
        vec!["--wasm"],                                       // missing value
        vec!["--unknown-flag"],                               // unknown flag
        vec!["stray-positional"],                             // positional argument
        vec!["--profile", "aerospace", "--profile", "naval"], // duplicate flag
    ];
    for args in &cases {
        let output = run_cli(args.clone())?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "args {args:?} must exit 2, stderr: {stderr}");
        assert!(output.stdout.is_empty(), "args {args:?} must emit no stdout on refusal");
        assert!(stderr.contains("REFUSED:"), "args {args:?} must carry a typed refusal");
    }
    Ok(())
}
