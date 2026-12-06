//! Zach Daniel non-vacuous admission court for the Sovereign Rig Compiler.
//!
//! Proves that every admission gate in [`RigManifest::admit`], every
//! fail-closed boundary in [`GraphLawMonitor`], and every failure gate across
//! `CTDD-RIG-001`..=`CTDD-RIG-024` actively refuses invalid, unmitigated,
//! tampered, or vacuous inputs with the exact typed [`RigError`] /
//! [`LawViolation`] and diagnostic code, while admitting valid positive
//! controls (`ML-DSA-65` and `ML-DSA-87`, reference `WASM` guests, and
//! properly mitigated boundary states).

#![cfg(feature = "rig-compiler")]
#![deny(
    warnings,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use chicago_tdd_tools::nato::CourtId;
use chicago_tdd_tools::rig_compiler::adversarial::{
    replay_cassette, run_wasm_saboteur_positive_control, ExploitCassette, FaultClass,
};
use chicago_tdd_tools::rig_compiler::cartographer::{cartograph_snapshot, SutSnapshot};
use chicago_tdd_tools::rig_compiler::digital_twin::{FlightControlKernel, ReactorTripKernel};
use chicago_tdd_tools::rig_compiler::graphlaw::{
    verify_deterministic_lithography, LawClass, LawViolation, TelemetryFrame, WeaklinkLeg,
};
use chicago_tdd_tools::rig_compiler::manifest::{
    admission_constraint_component, admission_validation_result, aerospace_flight_control_toml,
    combat_systems_charlie_toml, naval_reactor_trip_toml, AssuranceStandard, FailClosedAction,
    RigManifest, RootAnchorHook, SafetyEnvelope, TargetProfile, REQUIRED_CNSA2_SEAL_ALG,
    REQUIRED_SEAL_ALG, RIG_SCHEMA_VERSION, SHACL_VIOLATION_SEVERITY, SIG_AOA_DEG,
    SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C, SIG_LOAD_FACTOR_G, SIG_NEUTRON_FLUX_PCT,
    SIG_PITCH_CMD_DEG, SIG_SAFE_STANDOFF_M, SIG_TRACK_ERROR_MRAD,
};
use chicago_tdd_tools::rig_compiler::telemetry::TelemetryHistorian;
use chicago_tdd_tools::rig_compiler::voter::codebook::{
    evaluate_dual_rail as codebook_evaluate_dual_rail, WeakLinkSignals, WEAKLINK_ALL_HEALTHY_MASK,
    WEAKLINK_CANARY_BIT,
};
use chicago_tdd_tools::rig_compiler::{
    aerospace_reference_wasm, compile_sut_dir_readonly, mutate_wasm_opcodes, naval_reference_wasm,
    verify_sovereign_bundle, AdmittedManifest, DualRailVerdict, GallStanding, GraphLawMonitor,
    KeyCustody, RigError, RigPipelineBuilder, RigVerdict, SealSuite, SovereignDossierBundle,
    WasmGuestSutKernel, CNSA2_PK_LEN, CNSA2_WIRE_LEN, VERDICT_SCRAM_TOMBSTONED_CODEWORD,
};

fn aerospace_base() -> Result<RigManifest, RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    Ok(admitted.inner().clone())
}

fn naval_base() -> Result<RigManifest, RigError> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    Ok(admitted.inner().clone())
}

fn combat_base() -> Result<RigManifest, RigError> {
    let admitted = RigManifest::from_toml_str(combat_systems_charlie_toml())?;
    Ok(admitted.inner().clone())
}

fn expect_admit_err(manifest: RigManifest) -> Result<RigError, RigError> {
    match manifest.admit() {
        Ok(admitted) => Err(RigError::VerificationFailed(format!(
            "expected RigManifest::admit refusal, but `{}` was admitted",
            admitted.inner().rig.id
        ))),
        Err(err) => Ok(err),
    }
}

fn expect_toml_admit_err(toml_input: &str) -> Result<RigError, RigError> {
    match RigManifest::from_toml_str(toml_input) {
        Ok(admitted) => Err(RigError::VerificationFailed(format!(
            "expected RigManifest::from_toml_str refusal, but `{}` was admitted",
            admitted.inner().rig.id
        ))),
        Err(err) => Ok(err),
    }
}

fn nominal_frame(manifest: &AdmittedManifest, tick: u64, rss_bytes: u64) -> TelemetryFrame {
    let mut signals = BTreeMap::new();
    for env in &manifest.inner().envelopes {
        let span = env.max_bound - env.min_bound;
        let interior = env.min_bound + span / 4.0;
        signals.insert(env.signal.clone(), interior);
    }
    TelemetryFrame {
        tick,
        signals,
        active_action: None,
        rss_bytes,
        execution_us: manifest.inner().contracts.wcet_budget_us,
    }
}

fn expect_monitor_violation(
    monitor: &mut GraphLawMonitor,
    frame: &TelemetryFrame,
) -> Result<LawViolation, RigError> {
    match monitor.evaluate(frame) {
        Ok(()) => Err(RigError::VerificationFailed(format!(
            "expected GraphLawMonitor::evaluate refusal on tick {}, but frame was admitted",
            frame.tick
        ))),
        Err(violation) => Ok(violation),
    }
}

fn expect_stateless_violation(
    monitor: &GraphLawMonitor,
    frame: &TelemetryFrame,
) -> Result<LawViolation, RigError> {
    match monitor.evaluate_stateless(frame) {
        Ok(()) => Err(RigError::VerificationFailed(format!(
            "expected GraphLawMonitor::evaluate_stateless refusal on tick {}, but frame was admitted",
            frame.tick
        ))),
        Err(violation) => Ok(violation),
    }
}

fn first_envelope(manifest: &AdmittedManifest) -> Result<SafetyEnvelope, RigError> {
    manifest.inner().envelopes.first().cloned().ok_or(RigError::EmptyEnvelopes)
}

fn flip_hex_byte(hex_str: &str, byte_index: usize) -> Result<String, RigError> {
    let mut bytes =
        hex::decode(hex_str).map_err(|err| RigError::VerificationFailed(err.to_string()))?;
    let bytes_len = bytes.len();
    let slot = bytes.get_mut(byte_index).ok_or_else(|| {
        RigError::VerificationFailed(format!(
            "byte_index {byte_index} out of bounds for {bytes_len} bytes"
        ))
    })?;
    *slot ^= 0x01;
    Ok(hex::encode(bytes))
}

fn assert_error_gate(err: &RigError, expected_code: &str, expected_term: &str) {
    assert_eq!(err.code(), expected_code);
    assert_eq!(err.broken_term(), expected_term);
}

/// Minimal valid WebAssembly 1.0 module exporting `memory` (1 page) and
/// `ctdd_sut_step (i64, f64, f64, f64, i32) -> i32` containing an `i32.ne`
/// (`0x47`) comparison whose result is dropped so nominal zero outputs stay
/// identical when the opcode is mutated to `i32.eq` (`0x46`).
fn inert_wasm_with_dead_comparison() -> Vec<u8> {
    vec![
        // Header: "\0asm" + version 1
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        // Type section (id=1, len=10): (i64, f64, f64, f64, i32) -> i32
        0x01, 0x0A, 0x01, 0x60, 0x05, 0x7E, 0x7C, 0x7C, 0x7C, 0x7F, 0x01, 0x7F,
        // Function section (id=3, len=2): 1 function of type 0
        0x03, 0x02, 0x01, 0x00, // Memory section (id=5, len=3): 1 memory with min 1 page
        0x05, 0x03, 0x01, 0x00, 0x01,
        // Export section (id=7, len=26): "memory" (mem 0), "ctdd_sut_step" (func 0)
        0x07, 0x1A, 0x02, 0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x0D, b'c', b't',
        b'd', b'd', b'_', b's', b'u', b't', b'_', b's', b't', b'e', b'p', 0x00, 0x00,
        // Code section (id=10, len=12): 1 body, len=10, 0 locals, local.get 4, i32.const 0, i32.ne, drop, i32.const 0, end
        0x0A, 0x0C, 0x01, 0x0A, 0x00, 0x20, 0x04, 0x41, 0x00, 0x47, 0x1A, 0x41, 0x00, 0x0B,
    ]
}

#[test]
fn gate_001_refuses_malformed_and_incomplete_toml_manifests() -> Result<(), RigError> {
    for bad_toml in [
        "not = [valid",
        "[rig]\nid = \"incomplete\"",
        &aerospace_flight_control_toml().replacen(
            "tick_budget_us = 10000",
            "tick_budget_us = \"fast\"",
            1,
        ),
    ] {
        let err = expect_toml_admit_err(bad_toml)?;
        assert_error_gate(&err, "CTDD-RIG-001", "mu_on_O");
        assert!(matches!(err, RigError::ManifestParse(_)));
    }
    Ok(())
}

#[test]
fn gate_002_refuses_wrong_schema_version_and_admits_v1() -> Result<(), RigError> {
    for bad_version in ["ctdd.rig.v0", "ctdd.rig.v2", ""] {
        let mut manifest = aerospace_base()?;
        manifest.rig.schema_version = bad_version.to_owned();
        let err = expect_admit_err(manifest)?;
        assert_error_gate(&err, "CTDD-RIG-002", "mu_on_O");
        assert!(matches!(
            err,
            RigError::UnsupportedSchemaVersion {
                ref expected,
                ref actual,
            } if expected == RIG_SCHEMA_VERSION && actual == bad_version
        ));
    }

    let bad_toml = aerospace_flight_control_toml().replacen(
        "schema_version = \"ctdd.rig.v1\"",
        "schema_version = \"ctdd.rig.v99\"",
        1,
    );
    let toml_err = expect_toml_admit_err(&bad_toml)?;
    assert_error_gate(&toml_err, "CTDD-RIG-002", "mu_on_O");
    assert!(matches!(
        toml_err,
        RigError::UnsupportedSchemaVersion { ref actual, .. } if actual == "ctdd.rig.v99"
    ));

    let valid = aerospace_base()?.admit()?;
    assert_eq!(valid.inner().rig.schema_version, RIG_SCHEMA_VERSION);
    Ok(())
}

#[test]
fn gate_003_refuses_sut_modification_and_admits_zero_modification() -> Result<(), RigError> {
    let mut manifest = aerospace_base()?;
    manifest.sut.zero_modification_required = false;
    let err = expect_admit_err(manifest)?;
    assert_error_gate(&err, "CTDD-RIG-003", "admission_vacuous");
    assert!(matches!(err, RigError::SutModificationForbidden));

    let bad_toml = naval_reactor_trip_toml().replacen(
        "zero_modification_required = true",
        "zero_modification_required = false",
        1,
    );
    let toml_err = expect_toml_admit_err(&bad_toml)?;
    assert_error_gate(&toml_err, "CTDD-RIG-003", "admission_vacuous");
    assert!(matches!(toml_err, RigError::SutModificationForbidden));

    let valid = naval_base()?.admit()?;
    assert!(valid.inner().sut.zero_modification_required);
    Ok(())
}

#[test]
fn gate_004_refuses_empty_envelopes() -> Result<(), RigError> {
    let mut manifest = aerospace_base()?;
    manifest.envelopes.clear();
    let err = expect_admit_err(manifest)?;
    assert_error_gate(&err, "CTDD-RIG-004", "admission_vacuous");
    assert!(matches!(err, RigError::EmptyEnvelopes));

    let mut single = aerospace_base()?;
    single.envelopes.truncate(1);
    let admitted = single.admit()?;
    assert_eq!(admitted.inner().envelopes.len(), 1);
    Ok(())
}

#[test]
fn gate_005_refuses_duplicate_envelope_id_and_admits_distinct_ids() -> Result<(), RigError> {
    let mut dup = aerospace_base()?;
    let duplicate_id = dup
        .envelopes
        .first()
        .map(|env| env.id.clone())
        .ok_or(RigError::EmptyEnvelopes)?;
    dup.envelopes.push(SafetyEnvelope {
        id: duplicate_id.clone(),
        signal: "distinct_signal_name".to_owned(),
        min_bound: -10.0,
        max_bound: 10.0,
        fail_closed_action: FailClosedAction::HaltActuator,
    });

    let err = expect_admit_err(dup)?;
    assert_error_gate(&err, "CTDD-RIG-005", "mu_on_O");
    assert!(matches!(
        err,
        RigError::DuplicateEnvelopeId(ref id) if id == &duplicate_id
    ));

    let mut distinct = aerospace_base()?;
    distinct.envelopes.push(SafetyEnvelope {
        id: format!("{duplicate_id}-secondary"),
        signal: "distinct_signal_name".to_owned(),
        min_bound: -10.0,
        max_bound: 10.0,
        fail_closed_action: FailClosedAction::HaltActuator,
    });
    let admitted = distinct.admit()?;
    assert_eq!(admitted.inner().envelopes.len(), 4);
    Ok(())
}

#[test]
fn gate_006_refuses_inverted_equal_nan_and_inf_envelope_bounds() -> Result<(), RigError> {
    let bad_bounds = [
        (10.0, 10.0),
        (15.0, -5.0),
        (f64::NAN, 10.0),
        (0.0, f64::NAN),
        (f64::NAN, f64::NAN),
        (f64::NEG_INFINITY, 10.0),
        (0.0, f64::INFINITY),
    ];

    for (min_bound, max_bound) in bad_bounds {
        let mut manifest = naval_base()?;
        let target_id = manifest
            .envelopes
            .first()
            .map(|env| env.id.clone())
            .ok_or(RigError::EmptyEnvelopes)?;
        if let Some(first) = manifest.envelopes.first_mut() {
            first.min_bound = min_bound;
            first.max_bound = max_bound;
        }

        let err = expect_admit_err(manifest)?;
        assert_error_gate(&err, "CTDD-RIG-006", "mu_on_O");
        assert!(matches!(
            err,
            RigError::InvalidEnvelopeBounds { ref id, .. } if id == &target_id
        ));
    }

    let mut negative_valid = naval_base()?;
    if let Some(first) = negative_valid.envelopes.first_mut() {
        first.min_bound = -12.5;
        first.max_bound = -0.5;
    }
    assert!(negative_valid.admit().is_ok());
    Ok(())
}

#[test]
fn gate_007_refuses_invalid_budgets_and_admits_exact_budget_boundaries() -> Result<(), RigError> {
    let mut wcet_over_tick = aerospace_base()?;
    wcet_over_tick.contracts.wcet_budget_us = wcet_over_tick.contracts.tick_budget_us + 1;
    let err = expect_admit_err(wcet_over_tick)?;
    assert_error_gate(&err, "CTDD-RIG-007", "mu_on_O");
    assert!(matches!(err, RigError::InvalidBudget { field: "wcet_budget_us", .. }));

    let mut zero_tick = aerospace_base()?;
    zero_tick.contracts.tick_budget_us = 0;
    let err = expect_admit_err(zero_tick)?;
    assert_error_gate(&err, "CTDD-RIG-007", "mu_on_O");
    assert!(matches!(err, RigError::InvalidBudget { field: "tick_budget_us", .. }));

    let mut zero_wcet = aerospace_base()?;
    zero_wcet.contracts.wcet_budget_us = 0;
    let err = expect_admit_err(zero_wcet)?;
    assert_error_gate(&err, "CTDD-RIG-007", "mu_on_O");
    assert!(matches!(err, RigError::InvalidBudget { field: "wcet_budget_us", .. }));

    let mut zero_stack = aerospace_base()?;
    zero_stack.contracts.max_stack_bytes = 0;
    let err = expect_admit_err(zero_stack)?;
    assert_error_gate(&err, "CTDD-RIG-007", "mu_on_O");
    assert!(matches!(err, RigError::InvalidBudget { field: "max_stack_bytes", .. }));

    let mut zero_delivered = aerospace_base()?;
    zero_delivered.contracts.delivered_patrol_cycles = 0;
    let err = expect_admit_err(zero_delivered)?;
    assert_error_gate(&err, "CTDD-RIG-007", "mu_on_O");
    assert!(matches!(err, RigError::InvalidBudget { field: "delivered_patrol_cycles", .. }));

    let mut delivered_over_patrol = aerospace_base()?;
    delivered_over_patrol.contracts.delivered_patrol_cycles =
        delivered_over_patrol.contracts.patrol_cycles + 1;
    let err = expect_admit_err(delivered_over_patrol)?;
    assert_error_gate(&err, "CTDD-RIG-007", "mu_on_O");
    assert!(matches!(err, RigError::InvalidBudget { field: "delivered_patrol_cycles", .. }));

    let mut tight_valid = aerospace_base()?;
    tight_valid.contracts.wcet_budget_us = tight_valid.contracts.tick_budget_us;
    tight_valid.contracts.delivered_patrol_cycles = tight_valid.contracts.patrol_cycles;
    tight_valid.contracts.max_stack_bytes = 1;
    assert!(tight_valid.admit().is_ok());
    Ok(())
}

#[test]
fn gate_008_refuses_invalid_combinatorial_strength_and_admits_one_through_six(
) -> Result<(), RigError> {
    for invalid in [0_u8, 7_u8, u8::MAX] {
        let mut manifest = aerospace_base()?;
        manifest.birds.t_way_strength = invalid;
        let err = expect_admit_err(manifest)?;
        assert_error_gate(&err, "CTDD-RIG-008", "mu_on_O");
        assert!(matches!(
            err,
            RigError::InvalidCombinatorialStrength(strength) if strength == invalid
        ));
    }

    for valid in 1_u8..=6_u8 {
        let mut manifest = aerospace_base()?;
        manifest.birds.t_way_strength = valid;
        let admitted = manifest.admit()?;
        assert_eq!(admitted.inner().birds.t_way_strength, valid);
    }
    Ok(())
}

#[test]
fn gate_009_sealing_contract_admits_both_suites_and_refuses_legacy_algorithms(
) -> Result<(), RigError> {
    for disallowed_alg in ["RSA-2048", "Ed25519", "ECDSA-P256", ""] {
        let mut bad_alg = naval_base()?;
        bad_alg.sealing.algorithm = disallowed_alg.to_owned();
        assert!(matches!(bad_alg.sealing.seal_suite(), Err(RigError::InvalidSealingContract(_))));
        let err = expect_admit_err(bad_alg)?;
        assert_error_gate(&err, "CTDD-RIG-009", "admission_vacuous");
        assert!(matches!(err, RigError::InvalidSealingContract(_)));
    }

    let mut bad_ctrt_len = naval_base()?;
    bad_ctrt_len.sealing.ctrt_record_bytes = 320;
    let err = expect_admit_err(bad_ctrt_len)?;
    assert_error_gate(&err, "CTDD-RIG-009", "admission_vacuous");
    assert!(matches!(err, RigError::InvalidSealingContract(_)));

    let mut no_merkle = naval_base()?;
    no_merkle.sealing.require_merkle_census = false;
    let err = expect_admit_err(no_merkle)?;
    assert_error_gate(&err, "CTDD-RIG-009", "admission_vacuous");
    assert!(matches!(err, RigError::InvalidSealingContract(_)));

    let aerospace_admitted = aerospace_base()?.admit()?;
    assert_eq!(aerospace_admitted.inner().sealing.algorithm, REQUIRED_SEAL_ALG);
    assert_eq!(aerospace_admitted.seal_suite(), SealSuite::Fips204MlDsa65);
    assert_eq!(aerospace_admitted.inner().sealing.seal_suite()?, SealSuite::Fips204MlDsa65);

    let naval_admitted = naval_base()?.admit()?;
    assert_eq!(naval_admitted.inner().sealing.algorithm, REQUIRED_CNSA2_SEAL_ALG);
    assert_eq!(naval_admitted.seal_suite(), SealSuite::Cnsa2MlDsa87);
    assert_eq!(naval_admitted.inner().sealing.seal_suite()?, SealSuite::Cnsa2MlDsa87);
    assert_eq!(naval_admitted.inner().sealing.ctrt_record_bytes, 352);
    assert!(naval_admitted.inner().sealing.require_merkle_census);

    let mut aerospace_cnsa2 = aerospace_base()?;
    aerospace_cnsa2.sealing.algorithm = REQUIRED_CNSA2_SEAL_ALG.to_owned();
    let aerospace_cnsa2_admitted = aerospace_cnsa2.admit()?;
    assert_eq!(aerospace_cnsa2_admitted.seal_suite(), SealSuite::Cnsa2MlDsa87);

    let mut naval_fips204 = naval_base()?;
    naval_fips204.sealing.algorithm = REQUIRED_SEAL_ALG.to_owned();
    let naval_fips204_admitted = naval_fips204.admit()?;
    assert_eq!(naval_fips204_admitted.seal_suite(), SealSuite::Fips204MlDsa65);
    Ok(())
}

#[test]
fn gate_010_and_011_refuse_unknown_and_empty_nato_courts() -> Result<(), RigError> {
    let mut unknown = aerospace_base()?;
    unknown.adversarial.nato_courts.push("N99".to_owned());
    let unknown_err = expect_admit_err(unknown)?;
    assert_error_gate(&unknown_err, "CTDD-RIG-010", "mu_on_O");
    assert!(matches!(
        unknown_err,
        RigError::UnknownNatoCourt(ref court) if court == "N99"
    ));

    let mut empty = aerospace_base()?;
    empty.adversarial.nato_courts.clear();
    let empty_err = expect_admit_err(empty)?;
    assert_error_gate(&empty_err, "CTDD-RIG-011", "admission_vacuous");
    assert!(matches!(empty_err, RigError::EmptyNatoCourts));

    let mut normalized = aerospace_base()?;
    normalized.adversarial.nato_courts =
        vec!["n01".to_owned(), "N01".to_owned(), " n20 ".to_owned()];
    let admitted = normalized.admit()?;
    assert_eq!(admitted.nato_court_ids(), &[CourtId::N01, CourtId::N20]);
    Ok(())
}

#[test]
fn gate_012_refuses_missing_or_non_directory_sut_path() -> Result<(), RigError> {
    let missing = Path::new("/nonexistent/ctdd_rig_missing_sut_dir");
    let Err(err) = SutSnapshot::from_directory(missing) else {
        return Err(RigError::VerificationFailed(
            "expected IoFailure for missing SUT path".to_owned(),
        ));
    };
    assert_error_gate(&err, "CTDD-RIG-012", "mu_on_O");
    assert!(matches!(err, RigError::IoFailure { .. }));

    let temp_dir = tempfile::tempdir().map_err(|io_err| RigError::IoFailure {
        path: "tempdir".to_owned(),
        detail: io_err.to_string(),
    })?;
    let file_path = temp_dir.path().join("not_a_dir.rs");
    fs::write(&file_path, b"pub fn noop() {}\n").map_err(|io_err| RigError::IoFailure {
        path: file_path.display().to_string(),
        detail: io_err.to_string(),
    })?;
    let Err(file_err) = SutSnapshot::from_directory(&file_path) else {
        return Err(RigError::VerificationFailed(
            "expected IoFailure when SUT root is a regular file".to_owned(),
        ));
    };
    assert_error_gate(&file_err, "CTDD-RIG-012", "mu_on_O");
    assert!(matches!(file_err, RigError::IoFailure { .. }));
    Ok(())
}

#[test]
fn gate_013_refuses_sut_modified_during_run() -> Result<(), RigError> {
    let temp_dir = tempfile::tempdir().map_err(|io_err| RigError::IoFailure {
        path: "tempdir".to_owned(),
        detail: io_err.to_string(),
    })?;
    let src_dir = temp_dir.path().join("src");
    fs::create_dir_all(&src_dir).map_err(|io_err| RigError::IoFailure {
        path: src_dir.display().to_string(),
        detail: io_err.to_string(),
    })?;
    let lib_rs = src_dir.join("lib.rs");
    fs::write(&lib_rs, b"pub fn control_law(x: f64) -> f64 { x }\n").map_err(|io_err| {
        RigError::IoFailure { path: lib_rs.display().to_string(), detail: io_err.to_string() }
    })?;

    let initial_snapshot = SutSnapshot::from_directory(temp_dir.path())?;
    let initial_census = initial_snapshot.census();
    SutSnapshot::verify_directory_unchanged(temp_dir.path(), &initial_census)?;

    fs::write(&lib_rs, b"pub fn control_law(x: f64) -> f64 { x + 99.0 }\n").map_err(|io_err| {
        RigError::IoFailure { path: lib_rs.display().to_string(), detail: io_err.to_string() }
    })?;

    let err = match SutSnapshot::verify_directory_unchanged(temp_dir.path(), &initial_census) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected SutModifiedDuringRun after mutating SUT directory".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&err, "CTDD-RIG-013", "mu_unlawful");
    assert!(matches!(
        err,
        RigError::SutModifiedDuringRun { ref before, ref after }
            if before == &initial_census.merkle_root_hex && after != before
    ));
    Ok(())
}

#[test]
fn gate_014_deterministic_lithography_and_non_deterministic_code() -> Result<(), RigError> {
    for raw_toml in [aerospace_flight_control_toml(), naval_reactor_trip_toml()] {
        let admitted = RigManifest::from_toml_str(raw_toml)?;
        let snapshot = SutSnapshot::synthetic_reference(admitted.inner().rig.profile);
        let cartography = cartograph_snapshot(&snapshot);
        let plan_a = verify_deterministic_lithography(&admitted, &cartography)?;
        let plan_b = verify_deterministic_lithography(&admitted, &cartography)?;
        assert_eq!(plan_a, plan_b);
        assert_eq!(plan_a.plan_digest, plan_b.plan_digest);
    }

    let drift_err =
        RigError::NonDeterministicRigPlan { first: "aaa".to_owned(), second: "bbb".to_owned() };
    assert_error_gate(&drift_err, "CTDD-RIG-014", "mu_unlawful");
    Ok(())
}

#[test]
fn gate_015_cassette_replay_refuses_tampered_digest_and_empty_frames() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let monitor = GraphLawMonitor::compile(&admitted);
    let mut kernel = FlightControlKernel::new();

    let violation = LawViolation {
        tick: 0,
        envelope_id: "env-aoa".to_owned(),
        signal: SIG_AOA_DEG.to_owned(),
        observed: 22.0,
        min_bound: -5.0,
        max_bound: 15.0,
        required_action: FailClosedAction::RevertToAlternateLaw,
        reason: "safety envelope breached without required fail-closed action".to_owned(),
        observed_action: None,
    };

    let mut tampered = ExploitCassette::seal_new(
        "cas-tamper-01".to_owned(),
        7,
        TargetProfile::AerospaceFlightControl,
        FaultClass::ByzantineSensorSpoof,
        0,
        Vec::new(),
        violation.clone(),
    );
    assert!(tampered.verify_digest());
    tampered.cassette_digest[0] ^= 0xFF;

    let Err(tamper_err) = replay_cassette(&tampered, &mut kernel, &monitor) else {
        return Err(RigError::VerificationFailed(
            "expected CassetteReplayMismatch on tampered cassette digest".to_owned(),
        ));
    };
    assert_error_gate(&tamper_err, "CTDD-RIG-015", "R_missing_replay");
    assert!(matches!(tamper_err, RigError::CassetteReplayMismatch { .. }));

    let empty_frames = ExploitCassette::seal_new(
        "cas-empty-frames".to_owned(),
        9,
        TargetProfile::AerospaceFlightControl,
        FaultClass::ByzantineSensorSpoof,
        0,
        Vec::new(),
        violation,
    );
    let Err(empty_err) = replay_cassette(&empty_frames, &mut kernel, &monitor) else {
        return Err(RigError::VerificationFailed(
            "expected CassetteReplayMismatch on empty replay frames".to_owned(),
        ));
    };
    assert_error_gate(&empty_err, "CTDD-RIG-015", "R_missing_replay");
    assert!(matches!(empty_err, RigError::CassetteReplayMismatch { .. }));
    Ok(())
}

#[test]
fn gate_016_refuses_empty_or_corrupted_ctrt_ledger() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::new();
    let bundle = RigPipelineBuilder::new(admitted)
        .with_deterministic_test_seed([0x21_u8; 32])
        .execute(&mut kernel)?;
    verify_sovereign_bundle(&bundle)?;

    let mut empty_ctrt = bundle.clone();
    empty_ctrt.ctrt_records_hex.clear();
    empty_ctrt.ctrt_record_count = 0;
    let empty_err = match verify_sovereign_bundle(&empty_ctrt) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected LedgerFailure on empty CTRT ledger".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&empty_err, "CTDD-RIG-016", "R_missing_consequence");
    assert!(matches!(empty_err, RigError::LedgerFailure(_)));

    let mut corrupted_ctrt = bundle;
    if let Some(first) = corrupted_ctrt.ctrt_records_hex.first_mut() {
        *first = flip_hex_byte(first, 10)?;
    }
    let corrupt_err = match verify_sovereign_bundle(&corrupted_ctrt) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected LedgerFailure on corrupted CTRT wire record".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&corrupt_err, "CTDD-RIG-016", "R_missing_consequence");
    assert!(matches!(corrupt_err, RigError::LedgerFailure(_)));
    Ok(())
}

#[test]
fn gate_017_refuses_tampered_fips204_and_cnsa2_seals() -> Result<(), RigError> {
    let aero_admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut aero_kernel = FlightControlKernel::new();
    let aero_bundle = RigPipelineBuilder::new(aero_admitted)
        .with_deterministic_test_seed([0x31_u8; 32])
        .execute(&mut aero_kernel)?;
    assert_eq!(aero_bundle.seal_suite, SealSuite::Fips204MlDsa65);
    verify_sovereign_bundle(&aero_bundle)?;

    let mut aero_tampered_sig = aero_bundle;
    aero_tampered_sig.sealed_dossier_wire_hex =
        flip_hex_byte(&aero_tampered_sig.sealed_dossier_wire_hex, 200)?;
    let aero_sig_err = match verify_sovereign_bundle(&aero_tampered_sig) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected SealFailure on tampered ML-DSA-65 signature".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&aero_sig_err, "CTDD-RIG-017", "R_missing_standing");
    assert!(matches!(aero_sig_err, RigError::SealFailure(_)));

    let naval_admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut naval_kernel = ReactorTripKernel::new();
    let naval_bundle = RigPipelineBuilder::new(naval_admitted)
        .with_deterministic_test_seed([0x55_u8; 32])
        .execute(&mut naval_kernel)?;
    assert_eq!(naval_bundle.seal_suite, SealSuite::Cnsa2MlDsa87);
    assert_eq!(naval_bundle.sealing_public_key_hex.len(), CNSA2_PK_LEN * 2);
    assert_eq!(naval_bundle.sealed_dossier_wire_hex.len(), CNSA2_WIRE_LEN * 2);
    verify_sovereign_bundle(&naval_bundle)?;

    let mut naval_tampered_sig = naval_bundle.clone();
    naval_tampered_sig.sealed_dossier_wire_hex =
        flip_hex_byte(&naval_tampered_sig.sealed_dossier_wire_hex, 200)?;
    let naval_sig_err = match verify_sovereign_bundle(&naval_tampered_sig) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected SealFailure on tampered ML-DSA-87 signature".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&naval_sig_err, "CTDD-RIG-017", "R_missing_standing");
    assert!(matches!(naval_sig_err, RigError::SealFailure(_)));

    let mut naval_tampered_pk = naval_bundle;
    naval_tampered_pk.sealing_public_key_hex =
        flip_hex_byte(&naval_tampered_pk.sealing_public_key_hex, 0)?;
    let pk_err = match verify_sovereign_bundle(&naval_tampered_pk) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected SealFailure on tampered ML-DSA-87 public key".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&pk_err, "CTDD-RIG-017", "R_missing_standing");
    assert!(matches!(pk_err, RigError::SealFailure(_)));
    Ok(())
}

#[test]
fn gate_018_refuses_tampered_merkle_root_and_telemetry_digest() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::new();
    let bundle = RigPipelineBuilder::new(admitted)
        .with_deterministic_test_seed([0x66_u8; 32])
        .execute(&mut kernel)?;

    let mut tampered_root = bundle.clone();
    tampered_root.dossier_merkle_root_hex =
        flip_hex_byte(&tampered_root.dossier_merkle_root_hex, 0)?;
    let root_err = match verify_sovereign_bundle(&tampered_root) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected VerificationFailed on tampered dossier_merkle_root_hex".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&root_err, "CTDD-RIG-018", "R_missing_standing");
    assert!(matches!(root_err, RigError::VerificationFailed(_)));

    let mut tampered_summary = bundle.telemetry;
    tampered_summary.summary_digest_hex = flip_hex_byte(&tampered_summary.summary_digest_hex, 0)?;
    let summary_err = match TelemetryHistorian::verify_summary_digest(&tampered_summary) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected VerificationFailed on tampered telemetry digest".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&summary_err, "CTDD-RIG-018", "R_missing_standing");
    assert!(matches!(summary_err, RigError::VerificationFailed(_)));
    Ok(())
}

#[test]
fn gate_019_refuses_malformed_bundle_toml_serialization() -> Result<(), RigError> {
    let Err(err) = SovereignDossierBundle::from_toml_str("not = [valid") else {
        return Err(RigError::VerificationFailed(
            "expected SerializationFailure on malformed bundle TOML".to_owned(),
        ));
    };
    assert_error_gate(&err, "CTDD-RIG-019", "R_missing_consequence");
    assert!(matches!(err, RigError::SerializationFailure(_)));
    Ok(())
}

#[test]
fn gate_020_refuses_invalid_wasm_binaries() -> Result<(), RigError> {
    let Err(bad_magic_err) = mutate_wasm_opcodes(b"NOTWASM", 4) else {
        return Err(RigError::VerificationFailed(
            "expected WasmBinaryInvalid for invalid magic".to_owned(),
        ));
    };
    assert_error_gate(&bad_magic_err, "CTDD-RIG-020", "mu_on_O");
    assert!(matches!(bad_magic_err, RigError::WasmBinaryInvalid(_)));

    let Err(kernel_err) = WasmGuestSutKernel::from_wasm_bytes(
        "bad-wasm",
        TargetProfile::AerospaceFlightControl,
        b"NOTWASM".to_vec(),
        100,
    ) else {
        return Err(RigError::VerificationFailed(
            "expected WasmBinaryInvalid in WasmGuestSutKernel::from_wasm_bytes".to_owned(),
        ));
    };
    assert_error_gate(&kernel_err, "CTDD-RIG-020", "mu_on_O");
    assert!(matches!(kernel_err, RigError::WasmBinaryInvalid(_)));

    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let monitor = GraphLawMonitor::compile(&admitted);
    let Err(no_code_err) =
        run_wasm_saboteur_positive_control(&admitted, b"\x00asm\x01\x00\x00\x00", &monitor, 4)
    else {
        return Err(RigError::VerificationFailed(
            "expected WasmBinaryInvalid when Code section is missing".to_owned(),
        ));
    };
    assert_error_gate(&no_code_err, "CTDD-RIG-020", "mu_on_O");
    assert!(matches!(no_code_err, RigError::WasmBinaryInvalid(_)));
    Ok(())
}

#[test]
fn gate_021_refuses_wasm_execution_fault_on_fuel_exhaustion() -> Result<(), RigError> {
    let mut tiny_fuel = WasmGuestSutKernel::from_wasm_bytes(
        "tiny-fuel-guest",
        TargetProfile::AerospaceFlightControl,
        aerospace_reference_wasm(),
        3,
    )?;

    let Err(err) = tiny_fuel.call_step_raw(0, 2.0, 2.0, 2.0, 0) else {
        return Err(RigError::VerificationFailed(
            "expected WasmExecutionFault on 3-instruction fuel exhaustion".to_owned(),
        ));
    };
    assert_error_gate(&err, "CTDD-RIG-021", "mu_unlawful");
    assert!(matches!(err, RigError::WasmExecutionFault(_)));
    Ok(())
}

#[test]
fn gate_022_refuses_missing_sut_dir_wasm_compilation() -> Result<(), RigError> {
    let Err(missing_err) = compile_sut_dir_readonly(Path::new("/nonexistent/ctdd_wasm_sut_dir"))
    else {
        return Err(RigError::VerificationFailed(
            "expected WasmCompileFailed for missing SUT dir".to_owned(),
        ));
    };
    assert_error_gate(&missing_err, "CTDD-RIG-022", "mu_on_O");
    assert!(matches!(missing_err, RigError::WasmCompileFailed(_)));

    let empty_dir = tempfile::tempdir().map_err(|io_err| RigError::IoFailure {
        path: "tempdir".to_owned(),
        detail: io_err.to_string(),
    })?;
    let Err(no_manifest_err) = compile_sut_dir_readonly(empty_dir.path()) else {
        return Err(RigError::VerificationFailed(
            "expected WasmCompileFailed for empty SUT dir without Cargo.toml".to_owned(),
        ));
    };
    assert_error_gate(&no_manifest_err, "CTDD-RIG-022", "mu_on_O");
    assert!(matches!(no_manifest_err, RigError::WasmCompileFailed(_)));
    Ok(())
}

#[test]
fn gate_023_positive_control_kills_reference_mutants_and_refuses_survivors() -> Result<(), RigError>
{
    let aero_admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let aero_monitor = GraphLawMonitor::compile(&aero_admitted);
    let aero_report = run_wasm_saboteur_positive_control(
        &aero_admitted,
        &aerospace_reference_wasm(),
        &aero_monitor,
        16,
    )?;
    assert!(aero_report.mutants_generated > 0);
    assert_eq!(aero_report.mutants_killed, aero_report.mutants_generated);
    assert_eq!(aero_report.surviving_mutants, 0);

    let naval_admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let naval_monitor = GraphLawMonitor::compile(&naval_admitted);
    let naval_report = run_wasm_saboteur_positive_control(
        &naval_admitted,
        &naval_reference_wasm(),
        &naval_monitor,
        16,
    )?;
    assert!(naval_report.mutants_generated > 0);
    assert_eq!(naval_report.mutants_killed, naval_report.mutants_generated);
    assert_eq!(naval_report.surviving_mutants, 0);

    let survivor_err = match run_wasm_saboteur_positive_control(
        &aero_admitted,
        &inert_wasm_with_dead_comparison(),
        &aero_monitor,
        4,
    ) {
        Ok(report) => {
            return Err(RigError::VerificationFailed(format!(
                "expected PositiveControlMutantSurvived, got {report:?}"
            )));
        }
        Err(err) => err,
    };
    assert_error_gate(&survivor_err, "CTDD-RIG-023", "admission_vacuous");
    assert!(matches!(survivor_err, RigError::PositiveControlMutantSurvived { .. }));

    let mut kernel = FlightControlKernel::new();
    let mut bundle = RigPipelineBuilder::new(aero_admitted)
        .with_deterministic_test_seed([0x7A_u8; 32])
        .execute(&mut kernel)?;
    if let Some(ref mut control) = bundle.sabotage_control {
        control.surviving_mutants = 1;
        control.mutants_killed = control.mutants_generated.saturating_sub(1);
    }
    let bundle_err = match verify_sovereign_bundle(&bundle) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected PositiveControlMutantSurvived in verify_sovereign_bundle".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&bundle_err, "CTDD-RIG-023", "admission_vacuous");
    assert!(matches!(bundle_err, RigError::PositiveControlMutantSurvived { .. }));
    Ok(())
}

#[test]
fn gate_024_key_custody_refuses_degenerate_seeds_and_forged_alive_standing() -> Result<(), RigError>
{
    for degenerate_seed in [[0x00_u8; 32], [0xFF_u8; 32]] {
        let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let mut kernel = FlightControlKernel::new();
        let Err(err) = RigPipelineBuilder::new(admitted)
            .with_deterministic_test_seed(degenerate_seed)
            .execute(&mut kernel)
        else {
            return Err(RigError::VerificationFailed(
                "expected KeyCustodyViolation on degenerate deterministic seed".to_owned(),
            ));
        };
        assert_error_gate(&err, "CTDD-RIG-024", "R_missing_authority");
        assert!(matches!(err, RigError::KeyCustodyViolation(_)));
    }

    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::new();
    let mut bundle = RigPipelineBuilder::new(admitted)
        .with_deterministic_test_seed([0x42_u8; 32])
        .execute(&mut kernel)?;
    assert_eq!(bundle.key_custody, KeyCustody::DeterministicTestOnly);
    assert_eq!(bundle.standing, GallStanding::PartialAlive);
    verify_sovereign_bundle(&bundle)?;

    bundle.standing = GallStanding::Alive;
    let err = match verify_sovereign_bundle(&bundle) {
        Ok(()) => {
            return Err(RigError::VerificationFailed(
                "expected KeyCustodyViolation when DeterministicTestOnly claims Alive".to_owned(),
            ));
        }
        Err(err) => err,
    };
    assert_error_gate(&err, "CTDD-RIG-024", "R_missing_authority");
    assert!(matches!(err, RigError::KeyCustodyViolation(_)));
    Ok(())
}

#[test]
fn all_twenty_four_rig_error_codes_have_unique_ids() {
    let variants = [
        RigError::ManifestParse("x".to_owned()),
        RigError::UnsupportedSchemaVersion { expected: "v1".to_owned(), actual: "v0".to_owned() },
        RigError::SutModificationForbidden,
        RigError::EmptyEnvelopes,
        RigError::DuplicateEnvelopeId("dup".to_owned()),
        RigError::InvalidEnvelopeBounds { id: "e".to_owned(), min: 1.0, max: 0.0 },
        RigError::InvalidBudget { field: "wcet", detail: "bad".to_owned() },
        RigError::InvalidCombinatorialStrength(0),
        RigError::InvalidSealingContract("bad".to_owned()),
        RigError::UnknownNatoCourt("N99".to_owned()),
        RigError::EmptyNatoCourts,
        RigError::IoFailure { path: "p".to_owned(), detail: "d".to_owned() },
        RigError::SutModifiedDuringRun { before: "a".to_owned(), after: "b".to_owned() },
        RigError::NonDeterministicRigPlan { first: "a".to_owned(), second: "b".to_owned() },
        RigError::CassetteReplayMismatch { cassette_id: "c".to_owned(), detail: "d".to_owned() },
        RigError::LedgerFailure("l".to_owned()),
        RigError::SealFailure("s".to_owned()),
        RigError::VerificationFailed("v".to_owned()),
        RigError::SerializationFailure("t".to_owned()),
        RigError::WasmBinaryInvalid("w".to_owned()),
        RigError::WasmExecutionFault("f".to_owned()),
        RigError::WasmCompileFailed("c".to_owned()),
        RigError::PositiveControlMutantSurvived { mutant_id: "m".to_owned() },
        RigError::KeyCustodyViolation("k".to_owned()),
    ];

    let mut seen = BTreeSet::new();
    for (idx, err) in variants.iter().enumerate() {
        let expected = format!("CTDD-RIG-{:03}", idx + 1);
        assert_eq!(err.code(), expected);
        assert!(seen.insert(err.code()));
    }
    assert_eq!(seen.len(), 24);
}

#[test]
fn graphlaw_monitor_refuses_nan_and_inf_even_with_fail_closed_action() -> Result<(), RigError> {
    let manifest = naval_base()?.admit()?;
    let env = first_envelope(&manifest)?;
    let mut monitor = GraphLawMonitor::compile(&manifest);

    for (tick, non_finite) in [(1, f64::NAN), (2, f64::INFINITY), (3, f64::NEG_INFINITY)] {
        let mut frame = nominal_frame(&manifest, tick, 4096);
        frame.signals.insert(env.signal.clone(), non_finite);
        frame.active_action = Some(env.fail_closed_action);

        let stateless_violation = expect_stateless_violation(&monitor, &frame)?;
        assert_eq!(stateless_violation.reason, "non-finite NaN/Inf signal");

        let violation = expect_monitor_violation(&mut monitor, &frame)?;
        assert_eq!(violation.tick, tick);
        assert_eq!(violation.envelope_id, env.id);
        assert_eq!(violation.signal, env.signal);
        assert_eq!(violation.required_action, env.fail_closed_action);
        assert_eq!(violation.observed_action, Some(env.fail_closed_action));
        assert_eq!(violation.reason, "non-finite NaN/Inf signal");
        assert!(!violation.observed.is_finite());
    }

    Ok(())
}

#[test]
fn graphlaw_monitor_enforces_envelope_bounds_and_required_fail_closed_action(
) -> Result<(), RigError> {
    let manifest = aerospace_base()?.admit()?;
    let env = first_envelope(&manifest)?;
    assert_eq!(env.fail_closed_action, FailClosedAction::RevertToAlternateLaw);

    let mut monitor = GraphLawMonitor::compile(&manifest);

    // Exact inclusive bounds must be admitted without an active fail-closed action.
    for (tick, boundary) in [(0, env.min_bound), (1, env.max_bound)] {
        let mut boundary_frame = nominal_frame(&manifest, tick, 8192);
        boundary_frame.signals.insert(env.signal.clone(), boundary);
        assert!(monitor.evaluate(&boundary_frame).is_ok());
    }

    // Out-of-range (both below min and above max) without fail-closed action must be refused.
    for (tick, bad_value, wrong_action) in [
        (2, env.min_bound - 0.5, None),
        (3, env.max_bound + 0.5, None),
        (4, env.max_bound + 2.0, Some(FailClosedAction::HaltActuator)),
        (5, env.min_bound - 2.0, Some(FailClosedAction::Scram)),
    ] {
        let mut unmitigated = nominal_frame(&manifest, tick, 8192);
        unmitigated.signals.insert(env.signal.clone(), bad_value);
        unmitigated.active_action = wrong_action;

        let violation = expect_monitor_violation(&mut monitor, &unmitigated)?;
        assert_eq!(violation.tick, tick);
        assert_eq!(violation.envelope_id, env.id);
        assert_eq!(violation.signal, env.signal);
        assert_eq!(violation.required_action, env.fail_closed_action);
        assert_eq!(violation.observed_action, wrong_action);
        assert_eq!(
            violation.reason,
            "safety envelope breached without required fail-closed action"
        );
    }

    // Out-of-range WITH the required fail-closed action active must be admitted.
    for (tick, mitigated_value) in [(6, env.min_bound - 1.0), (7, env.max_bound + 1.0)] {
        let mut mitigated = nominal_frame(&manifest, tick, 8192);
        mitigated.signals.insert(env.signal.clone(), mitigated_value);
        mitigated.active_action = Some(env.fail_closed_action);
        assert!(monitor.evaluate_stateless(&mitigated).is_ok());
        assert!(monitor.evaluate(&mitigated).is_ok());
    }

    Ok(())
}

#[test]
fn graphlaw_monitor_enforces_wcet_and_rss_growth_boundaries() -> Result<(), RigError> {
    let manifest = naval_base()?.admit()?;
    let env = first_envelope(&manifest)?;
    let wcet = manifest.inner().contracts.wcet_budget_us;
    let mut monitor = GraphLawMonitor::compile(&manifest);

    // Tick 0 establishes the RSS baseline at 16384 bytes and hits exact WCET boundary.
    let baseline = nominal_frame(&manifest, 0, 16_384);
    assert!(monitor.evaluate(&baseline).is_ok());

    // Constant or lower RSS within WCET remains admitted.
    let lower_rss = nominal_frame(&manifest, 1, 16_000);
    assert!(monitor.evaluate(&lower_rss).is_ok());

    // WCET overrun must be refused even if a fail-closed action is active.
    let mut wcet_overrun = nominal_frame(&manifest, 2, 16_384);
    wcet_overrun.execution_us = wcet.saturating_add(1);
    wcet_overrun.active_action = Some(env.fail_closed_action);
    let wcet_violation = expect_monitor_violation(&mut monitor, &wcet_overrun)?;
    assert_eq!(wcet_violation.tick, 2);
    assert_eq!(wcet_violation.envelope_id, "wcet_budget");
    assert_eq!(wcet_violation.signal, "execution_us");
    assert_eq!(wcet_violation.reason, "WCET budget exceeded");

    // RSS growth above baseline must be refused statelessly and statefully, and latches weaklink.
    let mut rss_growth = nominal_frame(&manifest, 3, 16_385);
    rss_growth.active_action = Some(env.fail_closed_action);
    let stateless_rss_violation = expect_stateless_violation(&monitor, &rss_growth)?;
    assert_eq!(stateless_rss_violation.envelope_id, "zero_rss_drift");
    assert!(!monitor.weaklink_latched());

    let rss_violation = expect_monitor_violation(&mut monitor, &rss_growth)?;
    assert_eq!(rss_violation.tick, 3);
    assert_eq!(rss_violation.envelope_id, "zero_rss_drift");
    assert_eq!(rss_violation.signal, "rss_bytes");
    assert_eq!(rss_violation.reason, "RSS memory drift exceeded zero-growth invariant");
    assert!(monitor.weaklink_latched());

    let post_latch = expect_stateless_violation(&monitor, &nominal_frame(&manifest, 4, 16_384))?;
    assert_eq!(post_latch.envelope_id, "weaklink_fuse");
    Ok(())
}

#[test]
fn graphlaw_monitor_refuses_missing_required_envelope_signal_on_all_channels(
) -> Result<(), RigError> {
    let cases: [(&str, [&str; 3]); 2] = [
        (aerospace_flight_control_toml(), [SIG_AOA_DEG, SIG_LOAD_FACTOR_G, SIG_PITCH_CMD_DEG]),
        (
            naval_reactor_trip_toml(),
            [SIG_NEUTRON_FLUX_PCT, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C],
        ),
    ];

    for (manifest_toml, expected_signals) in cases {
        let admitted = RigManifest::from_toml_str(manifest_toml)?;
        let mut monitor = GraphLawMonitor::compile(&admitted);
        let mut tick = 0_u64;

        for signal_name in expected_signals {
            let env = admitted
                .inner()
                .envelopes
                .iter()
                .find(|entry| entry.signal == signal_name)
                .ok_or(RigError::EmptyEnvelopes)?;

            for active_action in [None, Some(env.fail_closed_action)] {
                let mut frame = nominal_frame(&admitted, tick, 16_384);
                tick += 1;
                frame.signals.remove(signal_name);
                frame.active_action = active_action;

                let stateless_violation = expect_stateless_violation(&monitor, &frame)?;
                assert_eq!(stateless_violation.envelope_id, env.id);
                assert_eq!(stateless_violation.signal, signal_name);
                assert!(!stateless_violation.observed.is_finite());
                assert_eq!(
                    stateless_violation.reason,
                    "missing required safety envelope telemetry channel"
                );

                let stateful_violation = expect_monitor_violation(&mut monitor, &frame)?;
                assert_eq!(stateful_violation.envelope_id, env.id);
                assert_eq!(stateful_violation.signal, signal_name);
                assert_eq!(stateful_violation.required_action, env.fail_closed_action);
                assert_eq!(stateful_violation.observed_action, active_action);
                assert!(!stateful_violation.observed.is_finite());
                assert_eq!(
                    stateful_violation.reason,
                    "missing required safety envelope telemetry channel"
                );
            }
        }
    }

    Ok(())
}

fn charlie_envelopes() -> Result<Vec<SafetyEnvelope>, RigError> {
    let admitted = RigManifest::from_toml_str(combat_systems_charlie_toml())?;
    Ok(admitted.inner().envelopes.clone())
}

#[test]
fn gate_025_root_anchor_hook_is_typed_option_refusing_unknown_values() -> Result<(), RigError> {
    let charlie = combat_base()?.admit()?;
    assert_eq!(charlie.inner().sealing.root_anchor, Some(RootAnchorHook::Xmss));
    assert_eq!(RootAnchorHook::Lms.to_string(), "LMS");
    assert_eq!(RootAnchorHook::Xmss.to_string(), "XMSS");

    let mut lms = combat_base()?;
    lms.sealing.root_anchor = Some(RootAnchorHook::Lms);
    let lms_admitted = lms.admit()?;
    assert_eq!(lms_admitted.inner().sealing.root_anchor, Some(RootAnchorHook::Lms));

    let mut detached = combat_base()?;
    detached.sealing.root_anchor = None;
    assert!(detached.admit()?.inner().sealing.root_anchor.is_none());

    let bad_toml = combat_systems_charlie_toml().replacen(
        "root_anchor = \"XMSS\"",
        "root_anchor = \"SPHINCS_PLUS\"",
        1,
    );
    let err = expect_toml_admit_err(&bad_toml)?;
    assert_error_gate(&err, "CTDD-RIG-001", "mu_on_O");
    assert!(matches!(err, RigError::ManifestParse(_)));
    Ok(())
}

#[test]
fn gate_026_key_custody_parses_and_is_carried_on_admitted_manifest() -> Result<(), RigError> {
    for (label, expected) in [
        ("ExternalAffi", KeyCustody::ExternalAffi),
        ("EphemeralCsprng", KeyCustody::EphemeralCsprng),
        ("DeterministicTestOnly", KeyCustody::DeterministicTestOnly),
    ] {
        assert_eq!(label.parse::<KeyCustody>()?, expected);
    }
    assert!(matches!(
        "Ephemeral-CSPRNG".parse::<KeyCustody>(),
        Err(RigError::InvalidSealingContract(_))
    ));

    // Omitted field defaults to production-safe CSPRNG custody.
    let aero = aerospace_base()?.admit()?;
    assert_eq!(aero.key_custody(), KeyCustody::EphemeralCsprng);

    // Custody declared in canonical TOML is carried verbatim.
    let charlie = combat_base()?.admit()?;
    assert_eq!(charlie.key_custody(), KeyCustody::EphemeralCsprng);

    let mut external = combat_base()?;
    external.sealing.key_custody = KeyCustody::ExternalAffi;
    let external_admitted = external.admit()?;
    assert_eq!(external_admitted.key_custody(), KeyCustody::ExternalAffi);

    let mut test_only = combat_base()?;
    test_only.sealing.key_custody = KeyCustody::DeterministicTestOnly;
    let test_only_admitted = test_only.admit()?;
    assert_eq!(test_only_admitted.key_custody(), KeyCustody::DeterministicTestOnly);
    Ok(())
}

#[test]
fn gate_027_mission_profiles_carry_mandatory_fail_closed_actions() -> Result<(), RigError> {
    let alpha = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    assert!(!alpha.inner().envelopes.is_empty());
    assert!(alpha
        .inner()
        .envelopes
        .iter()
        .all(|env| env.fail_closed_action == FailClosedAction::RevertToAlternateLaw));

    let bravo = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    assert!(!bravo.inner().envelopes.is_empty());
    assert!(bravo
        .inner()
        .envelopes
        .iter()
        .all(|env| env.fail_closed_action == FailClosedAction::Scram));

    let charlie = RigManifest::from_toml_str(combat_systems_charlie_toml())?;
    assert_eq!(charlie.inner().rig.profile, TargetProfile::Custom);
    assert_eq!(charlie.inner().rig.standard, AssuranceStandard::Stanag4107);
    assert_eq!(charlie.inner().birds.t_way_strength, 6);
    let envelopes = charlie_envelopes()?;
    assert!(envelopes
        .iter()
        .all(|env| env.fail_closed_action == FailClosedAction::HaltActuator));
    assert!(
        envelopes.iter().any(|env| env.signal == SIG_TRACK_ERROR_MRAD),
        "Charlie monitors track error"
    );
    assert!(
        envelopes.iter().any(|env| env.signal == SIG_SAFE_STANDOFF_M),
        "Charlie monitors safe standoff"
    );

    // Re-run the real admission gate on each raw manifest: all three profiles admit.
    alpha.inner().clone().admit()?;
    bravo.inner().clone().admit()?;
    charlie.inner().clone().admit()?;
    Ok(())
}

#[test]
fn gate_028_canonical_toml_only_with_typed_field_paths_on_parse_errors() -> Result<(), RigError> {
    // JSON is not canonical TOML: a JSON manifest must be refused at parse time.
    let json_manifest = r#"{"rig":{"id":"json-rig","schema_version":"ctdd.rig.v1"}}"#;
    let json_err = expect_toml_admit_err(json_manifest)?;
    assert_error_gate(&json_err, "CTDD-RIG-001", "mu_on_O");
    assert!(matches!(json_err, RigError::ManifestParse(_)));

    // Typed parse diagnostics surface the offending field path. The `[rig]`
    // header is complete so the missing top-level field is genuinely `sut`.
    let missing_sut_err = expect_toml_admit_err(
        "[rig]\nid = \"x\"\nschema_version = \"ctdd.rig.v1\"\nprofile = \"Custom\"\nstandard = \"Stanag4107\"\n",
    )?;
    let RigError::ManifestParse(sut_detail) = &missing_sut_err else {
        return Err(RigError::VerificationFailed(
            "expected ManifestParse for missing `sut` field".to_owned(),
        ));
    };
    assert!(
        sut_detail.contains("sut"),
        "parse diagnostic must carry the field path, got: {sut_detail}"
    );

    let missing_sealing_toml =
        combat_systems_charlie_toml().replacen("[sealing]\n", "[sealing_void]\n", 1);
    let missing_sealing_err = expect_toml_admit_err(&missing_sealing_toml)?;
    let RigError::ManifestParse(sealing_detail) = &missing_sealing_err else {
        return Err(RigError::VerificationFailed(
            "expected ManifestParse for missing `sealing` field".to_owned(),
        ));
    };
    assert!(
        sealing_detail.contains("sealing"),
        "parse diagnostic must carry the field path, got: {sealing_detail}"
    );
    Ok(())
}

#[test]
fn gate_029_admission_refusals_project_shacl_validation_results() -> Result<(), RigError> {
    let plan_id = "stanag-combat-systems-rig";
    let plan_node = "ni:///blake3;PLACEHOLDER-manifest-stanag-combat-systems-rig";

    // Inverted envelope bounds focus the envelope node under sh:lessThan.
    let mut inverted = combat_base()?;
    if let Some(first) = inverted.envelopes.first_mut() {
        first.min_bound = 10.0;
        first.max_bound = -10.0;
    }
    let bounds_err = expect_admit_err(inverted)?;
    let bounds_result = admission_validation_result(plan_id, &bounds_err).ok_or_else(|| {
        RigError::VerificationFailed(
            "expected SHACL projection for inverted envelope bounds".to_owned(),
        )
    })?;
    assert_eq!(bounds_result.result_severity, SHACL_VIOLATION_SEVERITY);
    assert_eq!(
        bounds_result.source_constraint_component,
        "http://www.w3.org/ns/shacl#LessThanConstraintComponent"
    );
    assert_eq!(bounds_result.focus_node, "ni:///blake3;PLACEHOLDER-manifest-env-track-error");

    // Non-finite bounds fall under the inclusive numeric range component.
    let mut non_finite = combat_base()?;
    if let Some(first) = non_finite.envelopes.first_mut() {
        first.max_bound = f64::INFINITY;
    }
    let non_finite_err = expect_admit_err(non_finite)?;
    assert!(
        matches!(
            admission_constraint_component(&non_finite_err),
            Some("http://www.w3.org/ns/shacl#MaxInclusiveConstraintComponent")
        ),
        "non-finite max bound maps onto sh:maxInclusive"
    );

    // WCET-over-tick budget refusals are SPARQL constraints focusing the plan.
    let mut wcet_over = combat_base()?;
    wcet_over.contracts.wcet_budget_us = wcet_over.contracts.tick_budget_us + 1;
    let budget_err = expect_admit_err(wcet_over)?;
    let budget_result = admission_validation_result(plan_id, &budget_err).ok_or_else(|| {
        RigError::VerificationFailed("expected SHACL projection for budget refusal".to_owned())
    })?;
    assert_eq!(
        budget_result.source_constraint_component,
        "http://www.w3.org/ns/shacl#SPARQLConstraintComponent"
    );
    assert_eq!(budget_result.focus_node, plan_node);

    // Unknown courts map onto sh:in.
    let mut unknown_court = combat_base()?;
    unknown_court.adversarial.nato_courts.push("N99".to_owned());
    let court_err = expect_admit_err(unknown_court)?;
    assert!(
        matches!(
            admission_constraint_component(&court_err),
            Some("http://www.w3.org/ns/shacl#InConstraintComponent")
        ),
        "unknown courts map onto sh:in"
    );

    // Refusal classes with no modeling TBox component carry no fabricated result.
    let mut schema = combat_base()?;
    schema.rig.schema_version = "ctdd.rig.v0".to_owned();
    let schema_err = expect_admit_err(schema)?;
    assert!(admission_constraint_component(&schema_err).is_none());
    assert!(admission_validation_result(plan_id, &schema_err).is_none());
    Ok(())
}

#[test]
fn gate_030_missing_channel_precedence_beats_earlier_envelope_breach() -> Result<(), RigError> {
    let admitted = naval_base()?.admit_strict_profile()?;
    let mut monitor = GraphLawMonitor::compile(&admitted);

    let mut frame = nominal_frame(&admitted, 0, 4096);
    frame.signals.insert(SIG_NEUTRON_FLUX_PCT.to_owned(), 150.0); // envelopes[0] breach
    frame.signals.remove(SIG_COOLANT_PRESSURE_BAR); // envelopes[1] missing

    let stateless = expect_stateless_violation(&monitor, &frame)?;
    assert_eq!(stateless.class(), LawClass::MissingChannel);
    assert_eq!(stateless.signal, SIG_COOLANT_PRESSURE_BAR);

    let stateful = expect_monitor_violation(&mut monitor, &frame)?;
    assert_eq!(stateful.class(), LawClass::MissingChannel);
    assert_eq!(stateful.signal, SIG_COOLANT_PRESSURE_BAR);
    assert!(!monitor.weaklink_latched());
    Ok(())
}

#[test]
fn gate_031_weaklink_stalled_unauthenticated_brownout_and_stateless_faults() -> Result<(), RigError>
{
    let admitted = naval_base()?.admit_strict_profile()?;

    // 1. Stalled ticks [10, 10] tombstone irreversibly.
    let mut stalled_mon = GraphLawMonitor::compile(&admitted);
    assert!(stalled_mon.evaluate(&nominal_frame(&admitted, 10, 4096)).is_ok());
    let stateless_stalled =
        expect_stateless_violation(&stalled_mon, &nominal_frame(&admitted, 10, 4096))?;
    assert_eq!(stateless_stalled.envelope_id, "weaklink_fuse");
    assert_eq!(stateless_stalled.signal, WeaklinkLeg::ClockNonRegression.signal_name());
    let stalled_v =
        expect_monitor_violation(&mut stalled_mon, &nominal_frame(&admitted, 10, 4096))?;
    assert_eq!(stalled_v.envelope_id, "weaklink_fuse");
    assert!(stalled_mon.weaklink_latched());
    assert!(stalled_mon.reset_epoch_on_brownout().is_err());

    // 2. Unauthenticated [10, 0, 5] without reset_epoch_on_brownout tombstones.
    let mut unauth_mon = GraphLawMonitor::compile(&admitted);
    assert!(unauth_mon.evaluate(&nominal_frame(&admitted, 10, 4096)).is_ok());
    let unauth_zero =
        expect_monitor_violation(&mut unauth_mon, &nominal_frame(&admitted, 0, 4096))?;
    assert_eq!(unauth_zero.envelope_id, "weaklink_fuse");
    assert_eq!(unauth_zero.signal, WeaklinkLeg::ClockNonRegression.signal_name());
    assert!(unauth_mon.weaklink_latched());
    let absorbed = expect_monitor_violation(&mut unauth_mon, &nominal_frame(&admitted, 5, 4096))?;
    assert_eq!(absorbed, unauth_zero);

    // 3. Authenticated reset_epoch_on_brownout allows [10, 0, 5] cleanly.
    let mut auth_mon = GraphLawMonitor::compile(&admitted);
    assert!(auth_mon.evaluate(&nominal_frame(&admitted, 10, 4096)).is_ok());
    auth_mon.reset_epoch_on_brownout()?;
    assert!(auth_mon.evaluate(&nominal_frame(&admitted, 0, 4096)).is_ok());
    assert!(auth_mon.evaluate(&nominal_frame(&admitted, 5, 4096)).is_ok());
    assert!(!auth_mon.weaklink_latched());

    // 4. zero_rss_drift latches weaklink irreversibly.
    let mut rss_mon = GraphLawMonitor::compile(&admitted);
    assert!(rss_mon.evaluate(&nominal_frame(&admitted, 0, 4096)).is_ok());
    let rss_v = expect_monitor_violation(&mut rss_mon, &nominal_frame(&admitted, 1, 4097))?;
    assert_eq!(rss_v.envelope_id, "zero_rss_drift");
    assert!(rss_mon.weaklink_latched());
    let frozen = expect_monitor_violation(&mut rss_mon, &nominal_frame(&admitted, 2, 4096))?;
    assert_eq!(frozen.envelope_id, "weaklink_fuse");

    // 5. evaluate_stateless catches weaklink integrity faults across all legs.
    for leg in [
        WeaklinkLeg::GuardCanary,
        WeaklinkLeg::ControlFlowSignature,
        WeaklinkLeg::StaticPolicyDigest,
        WeaklinkLeg::ClockNonRegression,
    ] {
        let mut faulted = GraphLawMonitor::compile(&admitted);
        faulted.inject_weaklink_fault(leg);
        let stateless_v = expect_stateless_violation(&faulted, &nominal_frame(&admitted, 1, 4096))?;
        assert_eq!(stateless_v.envelope_id, "weaklink_fuse");
        assert_eq!(stateless_v.signal, leg.signal_name());
        assert!(!faulted.weaklink_latched());
    }
    Ok(())
}

#[test]
fn gate_032_strict_profile_channel_closure_refuses_truncated_manifests() -> Result<(), RigError> {
    let mut aero_truncated = aerospace_base()?;
    aero_truncated.envelopes.truncate(1);
    // gate_004 backward compatibility: basic admit() permits 1 envelope.
    let aero_compat = aero_truncated.clone().admit()?;
    assert_eq!(aero_compat.inner().envelopes.len(), 1);
    let aero_compat_mon = GraphLawMonitor::compile(&aero_compat);
    assert!(matches!(
        aero_compat_mon.verify_profile_channel_closure(TargetProfile::AerospaceFlightControl),
        Err(RigError::VerificationFailed(_))
    ));
    assert!(matches!(aero_truncated.admit_strict_profile(), Err(RigError::VerificationFailed(_))));

    let mut naval_truncated = naval_base()?;
    naval_truncated.envelopes.truncate(2);
    let naval_compat = naval_truncated.clone().admit()?;
    let naval_compat_mon = GraphLawMonitor::compile(&naval_compat);
    assert!(matches!(
        naval_compat_mon.verify_profile_channel_closure(TargetProfile::NavalNuclearPropulsion),
        Err(RigError::VerificationFailed(_))
    ));
    assert!(matches!(naval_truncated.admit_strict_profile(), Err(RigError::VerificationFailed(_))));

    let aero_full = aerospace_base()?.admit_strict_profile()?;
    GraphLawMonitor::compile(&aero_full)
        .verify_profile_channel_closure(TargetProfile::AerospaceFlightControl)?;

    let naval_full = naval_base()?.admit_strict_profile()?;
    GraphLawMonitor::compile(&naval_full)
        .verify_profile_channel_closure(TargetProfile::NavalNuclearPropulsion)?;
    Ok(())
}

#[test]
fn gate_033_dual_rail_monitor_and_codebook_collapse_weaklink_faults_to_scram(
) -> Result<(), RigError> {
    let admitted = aerospace_base()?.admit_strict_profile()?;
    let mut monitor = GraphLawMonitor::compile(&admitted);

    let pass = monitor.evaluate_dual_rail(&nominal_frame(&admitted, 0, 4096));
    assert_eq!(pass.rail_pos ^ pass.rail_neg, u64::MAX);
    assert_eq!(pass.decode(), Ok(RigVerdict::Pass));

    let mut breach = nominal_frame(&admitted, 1, 4096);
    breach.signals.insert(SIG_AOA_DEG.to_owned(), 40.0);
    let fail = monitor.evaluate_dual_rail(&breach);
    assert_eq!(fail.rail_pos ^ fail.rail_neg, u64::MAX);
    assert_eq!(fail.decode(), Ok(RigVerdict::Fail));
    assert!(!monitor.weaklink_latched());

    let mut faulted_monitor = GraphLawMonitor::compile(&admitted);
    faulted_monitor.inject_weaklink_fault(WeaklinkLeg::StaticPolicyDigest);
    let scram = faulted_monitor.evaluate_dual_rail(&nominal_frame(&admitted, 0, 4096));
    assert_eq!(scram.rail_pos, VERDICT_SCRAM_TOMBSTONED_CODEWORD);
    assert_eq!(scram.rail_pos ^ scram.rail_neg, u64::MAX);
    assert_eq!(scram, DualRailVerdict::scram_tombstoned());
    assert!(scram.decode().is_err());
    assert!(faulted_monitor.weaklink_latched());

    let healthy_signals = WeakLinkSignals::all_healthy();
    assert_eq!(healthy_signals.to_u8_mask(), WEAKLINK_ALL_HEALTHY_MASK);
    let strong_pass = DualRailVerdict::encode(RigVerdict::Pass);
    assert_eq!(healthy_signals.evaluate_dual_rail(strong_pass), strong_pass);
    assert_eq!(codebook_evaluate_dual_rail(healthy_signals, strong_pass), strong_pass);

    let bad_canary = WeakLinkSignals { canary_intact: false, ..healthy_signals };
    assert_eq!(bad_canary.to_u8_mask(), WEAKLINK_ALL_HEALTHY_MASK & !WEAKLINK_CANARY_BIT);
    let method_scram = bad_canary.evaluate_dual_rail(strong_pass);
    let fn_scram = codebook_evaluate_dual_rail(bad_canary, strong_pass);
    assert_eq!(method_scram.rail_pos, VERDICT_SCRAM_TOMBSTONED_CODEWORD);
    assert_eq!(method_scram.rail_pos ^ method_scram.rail_neg, u64::MAX);
    assert_eq!(method_scram, fn_scram);
    assert!(method_scram.decode().is_err());
    Ok(())
}
