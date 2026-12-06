//! Cohesive public API-surface verification for `chicago_tdd_tools::RigError`
//! and `chicago_tdd_tools::rig_compiler::*`.
//!
//! Run: `cargo test --test rig_valim_api_surface --features rig-compiler`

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
#![allow(
    clippy::multiple_crate_versions,
    reason = "Transitive dev-dependencies trigger cargo::multiple_crate_versions on test targets"
)]

use std::collections::BTreeMap;

use chicago_tdd_tools::rig_compiler::adversarial::AdvisoryEntry;
use chicago_tdd_tools::rig_compiler::cartographer::{cartograph_snapshot, SutSnapshot};
use chicago_tdd_tools::rig_compiler::graphlaw::{
    compile_rig_plan, verify_deterministic_lithography,
};
use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml, AssuranceStandard, BusProtocol,
    FailClosedAction, KeyCustody, SealSuite, TargetProfile, REQUIRED_CNSA2_SEAL_ALG,
    REQUIRED_CTRT_BYTES, REQUIRED_SEAL_ALG, SIG_AOA_DEG, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C,
    SIG_LOAD_FACTOR_G, SIG_NEUTRON_FLUX_PCT, SIG_PITCH_CMD_DEG,
};
use chicago_tdd_tools::rig_compiler::{
    aerospace_reference_wasm, verify_sovereign_bundle, AdmittedManifest, FlightControlKernel,
    GallStanding, NatoCourtReceiptRecord, ReactorTripKernel, RigError as CompilerRigError,
    RigManifest, RigPipelineBuilder, RigPlan, RigVerdict, SovereignDossierBundle,
    WasmGuestSutKernel, CNSA2_PK_LEN, CNSA2_WIRE_LEN,
};
use chicago_tdd_tools::RigError;

/// Deterministic non-degenerate 32-byte test seed for aerospace `ML-DSA-65` sealing.
const AEROSPACE_SIGNING_SEED: [u8; 32] = [0x42; 32];

/// Alternate deterministic 32-byte test seed verifying key-identity separation.
const ALTERNATE_SIGNING_SEED: [u8; 32] = [0x5A; 32];

/// Deterministic non-degenerate 32-byte test seed for naval `ML-DSA-87` sealing.
const NAVAL_SIGNING_SEED: [u8; 32] = [0x24; 32];

/// Degenerate all-zero seed that must be refused fail-closed by key-custody checks.
const DEGENERATE_ZERO_SEED: [u8; 32] = [0x00; 32];

/// Fuel budget for in-process `WASM` guest execution.
const WASM_TEST_FUEL_BUDGET: u64 = 100_000;

/// Construct a deterministic unreachable security advisory for pipeline tests.
fn clean_unreachable_advisory() -> AdvisoryEntry {
    AdvisoryEntry::new(
        "CVE-2026-9999",
        "nonexistent_third_party_crate",
        "nonexistent_vulnerable_entry",
        "high",
    )
}

/// Construct a clean, custom in-memory `SutSnapshot` with zero hazard markers.
fn clean_custom_snapshot() -> SutSnapshot {
    let mut entries = BTreeMap::new();
    entries.insert(
        String::from("Cargo.toml"),
        b"[package]\nname = \"clean-sut\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".to_vec(),
    );
    entries.insert(
        String::from("src/lib.rs"),
        b"pub const fn vote_safe(a: bool, b: bool) -> bool { a && b }\n".to_vec(),
    );
    SutSnapshot::from_entries(entries)
}

/// Assert that `AdmittedManifest` round-trips through canonical `TOML` with an
/// identical `BLAKE3` manifest digest and identical inner/court state.
fn assert_canonical_toml_roundtrip(raw_toml: &str) -> Result<AdmittedManifest, RigError> {
    let admitted = RigManifest::from_toml_str(raw_toml)?;
    let canonical = admitted.to_canonical_toml()?;
    let readmitted = RigManifest::from_toml_str(&canonical)?;

    assert_eq!(admitted.manifest_digest(), readmitted.manifest_digest());
    assert_eq!(admitted.inner(), readmitted.inner());
    assert_eq!(admitted.nato_court_ids(), readmitted.nato_court_ids());
    assert_eq!(admitted.seal_suite(), readmitted.seal_suite());
    assert_eq!(readmitted.to_canonical_toml()?, canonical);

    Ok(admitted)
}

/// Assert that `compile_rig_plan` and `verify_deterministic_lithography`
/// yield byte-identical `TOML` `RigPlan` projections and identical `plan_digest`s.
fn assert_lithography_determinism(
    admitted: &AdmittedManifest,
    snapshot: &SutSnapshot,
) -> Result<RigPlan, RigError> {
    let cartography = cartograph_snapshot(snapshot);

    let compiled_first = compile_rig_plan(admitted, &cartography)?;
    let compiled_second = compile_rig_plan(admitted, &cartography)?;
    let litho_first = verify_deterministic_lithography(admitted, &cartography)?;
    let litho_second = verify_deterministic_lithography(admitted, &cartography)?;

    assert_eq!(compiled_first.plan_digest, compiled_second.plan_digest);
    assert_eq!(compiled_first.plan_digest, litho_first.plan_digest);
    assert_eq!(litho_first.plan_digest, litho_second.plan_digest);
    assert_eq!(compiled_first.plan_digest_hex, litho_second.plan_digest_hex);
    assert_eq!(compiled_first, litho_first);
    assert_eq!(litho_first, litho_second);

    let first_toml = toml::to_string(&compiled_first)
        .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
    let second_toml = toml::to_string(&litho_second)
        .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
    assert_eq!(first_toml, second_toml);

    Ok(litho_first)
}

/// Assert core structural, `TOML` round-trip, and cryptographic invariants on a sealed bundle.
fn assert_bundle_passing_invariants(
    bundle: &SovereignDossierBundle,
    admitted: &AdmittedManifest,
    expected_advisory_count: usize,
    expected_custody: KeyCustody,
    expected_standing: GallStanding,
) -> Result<(), RigError> {
    verify_sovereign_bundle(bundle)?;

    assert!(bundle.seal_verified);
    assert_eq!(bundle.seal_suite, admitted.seal_suite());
    assert_eq!(bundle.key_custody, expected_custody);
    assert_eq!(bundle.verdict, RigVerdict::Pass);
    assert_eq!(bundle.standing, expected_standing);
    assert_eq!(bundle.ctrt_record_count, bundle.ctrt_records_hex.len());
    assert!(!bundle.ctrt_records_hex.is_empty());

    let expected_hex_len = REQUIRED_CTRT_BYTES.saturating_mul(2);
    for record_hex in &bundle.ctrt_records_hex {
        assert_eq!(record_hex.len(), expected_hex_len);
    }

    assert_eq!(bundle.nato_receipts.len(), admitted.nato_court_ids().len());
    let receipts: &[NatoCourtReceiptRecord] = &bundle.nato_receipts;
    for receipt in receipts {
        assert!(!receipt.receipt_id.is_empty());
        assert!(!receipt.digest.is_empty());
    }
    assert_eq!(bundle.adversarial_report.advisory_verdicts.len(), expected_advisory_count);

    let encoded = bundle.to_toml_string()?;
    let decoded = SovereignDossierBundle::from_toml_str(&encoded)?;
    assert_eq!(&decoded, bundle);
    verify_sovereign_bundle(&decoded)?;

    Ok(())
}

/// Verify crate-root `RigError` alias identity, error codes, and fail-closed
/// admission refusals including `v26.11.30` `CTDD-RIG-020..=024`.
#[test]
fn crate_root_rig_error_and_fail_closed_admission_surface() -> Result<(), RigError> {
    let root_err: RigError = CompilerRigError::SutModificationForbidden;
    assert_eq!(root_err.code(), "CTDD-RIG-003");
    assert_eq!(root_err.broken_term(), "admission_vacuous");
    assert_eq!(GallStanding::Alive.as_str(), "ALIVE");
    assert_eq!(RigVerdict::Pass.as_str(), "PASS");
    assert_eq!(REQUIRED_SEAL_ALG, "ML-DSA-65");
    assert_eq!(REQUIRED_CNSA2_SEAL_ALG, "ML-DSA-87");
    assert_eq!(SealSuite::Fips204MlDsa65.as_str(), "ML-DSA-65");
    assert_eq!(SealSuite::Cnsa2MlDsa87.as_str(), "ML-DSA-87");

    assert_eq!(RigError::WasmBinaryInvalid("bad".to_owned()).code(), "CTDD-RIG-020");
    assert_eq!(RigError::WasmExecutionFault("trap".to_owned()).code(), "CTDD-RIG-021");
    assert_eq!(RigError::WasmCompileFailed("build".to_owned()).code(), "CTDD-RIG-022");
    assert_eq!(
        RigError::PositiveControlMutantSurvived { mutant_id: "m1".to_owned() }.code(),
        "CTDD-RIG-023"
    );
    assert_eq!(RigError::KeyCustodyViolation("custody".to_owned()).code(), "CTDD-RIG-024");

    let mut bad_schema =
        RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
    bad_schema.rig.schema_version = String::from("ctdd.rig.v0");
    match bad_schema.admit() {
        Err(err @ RigError::UnsupportedSchemaVersion { .. }) => {
            assert_eq!(err.code(), "CTDD-RIG-002");
            assert_eq!(err.broken_term(), "mu_on_O");
        }
        other => {
            return Err(RigError::VerificationFailed(format!(
                "expected UnsupportedSchemaVersion, got {other:?}"
            )));
        }
    }

    let mut empty_envelopes =
        RigManifest::from_toml_str(naval_reactor_trip_toml())?.inner().clone();
    empty_envelopes.envelopes.clear();
    match empty_envelopes.admit() {
        Err(err @ RigError::EmptyEnvelopes) => {
            assert_eq!(err.code(), "CTDD-RIG-004");
            assert_eq!(err.broken_term(), "admission_vacuous");
        }
        other => {
            return Err(RigError::VerificationFailed(format!(
                "expected EmptyEnvelopes, got {other:?}"
            )));
        }
    }

    Ok(())
}

/// Requirement 1: both built-in reference manifests admit via
/// `RigManifest::from_toml_str` and round-trip through `to_canonical_toml()`
/// with identical `manifest_digest()`, expected `SealSuite`, and `SIG_*` keys.
#[test]
fn reference_manifests_admit_and_roundtrip_with_identical_digest() -> Result<(), RigError> {
    let aerospace = assert_canonical_toml_roundtrip(aerospace_flight_control_toml())?;
    assert_eq!(aerospace.inner().rig.profile, TargetProfile::AerospaceFlightControl);
    assert_eq!(aerospace.inner().rig.standard, AssuranceStandard::Do178cLevelA);
    assert_eq!(aerospace.inner().contracts.bus_protocol, BusProtocol::Arinc653);
    assert_eq!(aerospace.seal_suite(), SealSuite::Fips204MlDsa65);
    assert_eq!(aerospace.inner().sealing.seal_suite()?, SealSuite::Fips204MlDsa65);
    assert_eq!(aerospace.inner().envelopes.len(), 3);
    let aero_signals: Vec<&str> =
        aerospace.inner().envelopes.iter().map(|env| env.signal.as_str()).collect();
    assert_eq!(aero_signals, vec![SIG_AOA_DEG, SIG_LOAD_FACTOR_G, SIG_PITCH_CMD_DEG]);
    assert!(aerospace
        .inner()
        .envelopes
        .iter()
        .all(|env| env.fail_closed_action == FailClosedAction::RevertToAlternateLaw));
    assert_eq!(aerospace.nato_court_ids().len(), 12);

    let naval = assert_canonical_toml_roundtrip(naval_reactor_trip_toml())?;
    assert_eq!(naval.inner().rig.profile, TargetProfile::NavalNuclearPropulsion);
    assert_eq!(naval.inner().rig.standard, AssuranceStandard::Subsafe);
    assert_eq!(naval.inner().contracts.bus_protocol, BusProtocol::ReactorTripBus);
    assert_eq!(naval.seal_suite(), SealSuite::Cnsa2MlDsa87);
    assert_eq!(naval.inner().sealing.seal_suite()?, SealSuite::Cnsa2MlDsa87);
    assert_eq!(naval.inner().envelopes.len(), 3);
    let naval_signals: Vec<&str> =
        naval.inner().envelopes.iter().map(|env| env.signal.as_str()).collect();
    assert_eq!(
        naval_signals,
        vec![SIG_NEUTRON_FLUX_PCT, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C]
    );
    assert!(naval
        .inner()
        .envelopes
        .iter()
        .all(|env| env.fail_closed_action == FailClosedAction::Scram));
    assert_eq!(naval.nato_court_ids().len(), 12);

    assert_ne!(aerospace.manifest_digest(), naval.manifest_digest());
    Ok(())
}

/// Requirement 2: `compile_rig_plan` and `verify_deterministic_lithography`
/// produce byte-identical `plan_digest` across repeated calls.
#[test]
fn compile_rig_plan_and_lithography_produce_byte_identical_digests() -> Result<(), RigError> {
    let aerospace = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let aero_snapshot = SutSnapshot::synthetic_reference(TargetProfile::AerospaceFlightControl);
    let aero_plan = assert_lithography_determinism(&aerospace, &aero_snapshot)?;
    assert_eq!(aero_plan.enabled_birds.len(), 4);
    assert_eq!(aero_plan.selected_nato_courts.len(), 12);

    let naval = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let naval_snapshot = SutSnapshot::synthetic_reference(TargetProfile::NavalNuclearPropulsion);
    let naval_plan = assert_lithography_determinism(&naval, &naval_snapshot)?;
    assert_eq!(naval_plan.enabled_birds.len(), 4);
    assert_eq!(naval_plan.selected_nato_courts.len(), 12);

    let custom_snapshot = clean_custom_snapshot();
    let custom_plan = assert_lithography_determinism(&aerospace, &custom_snapshot)?;
    assert_ne!(aero_plan.plan_digest, custom_plan.plan_digest);
    assert_ne!(aero_plan.plan_digest, naval_plan.plan_digest);

    Ok(())
}

/// Requirement 3a: fluent `RigPipelineBuilder` chain with explicit snapshot,
/// advisories, and deterministic test seed seals identically and enforces
/// `KeyCustody::DeterministicTestOnly` (`PartialAlive`), while default `CSPRNG`
/// with `WasmGuestSutKernel` achieves `GallStanding::Alive`.
#[test]
fn builder_chain_aerospace_with_custom_seed_seals_and_replays() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let snapshot = SutSnapshot::synthetic_reference(TargetProfile::AerospaceFlightControl);
    let advisories = vec![clean_unreachable_advisory()];

    let mut kernel_a = FlightControlKernel::new();
    let bundle_a = RigPipelineBuilder::new(admitted.clone())
        .with_snapshot(snapshot.clone())
        .with_advisories(advisories.clone())
        .with_deterministic_test_seed(AEROSPACE_SIGNING_SEED)
        .execute(&mut kernel_a)?;
    assert_bundle_passing_invariants(
        &bundle_a,
        &admitted,
        1,
        KeyCustody::DeterministicTestOnly,
        GallStanding::PartialAlive,
    )?;

    let mut kernel_b = FlightControlKernel::new();
    let bundle_b = RigPipelineBuilder::new(admitted.clone())
        .with_snapshot(snapshot.clone())
        .with_advisories(advisories.clone())
        .with_deterministic_test_seed(AEROSPACE_SIGNING_SEED)
        .execute(&mut kernel_b)?;
    assert_bundle_passing_invariants(
        &bundle_b,
        &admitted,
        1,
        KeyCustody::DeterministicTestOnly,
        GallStanding::PartialAlive,
    )?;

    // Identical test seed + identical inputs produce byte-identical cryptographic outputs.
    assert_eq!(bundle_a.rig_plan.plan_digest, bundle_b.rig_plan.plan_digest);
    assert_eq!(bundle_a.dossier_merkle_root_hex, bundle_b.dossier_merkle_root_hex);
    assert_eq!(bundle_a.sealing_public_key_hex, bundle_b.sealing_public_key_hex);
    assert_eq!(bundle_a.sealed_dossier_wire_hex, bundle_b.sealed_dossier_wire_hex);

    // A distinct test seed derives a distinct ML-DSA-65 keypair over the same dossier root.
    let mut kernel_alt = FlightControlKernel::new();
    let bundle_alt = RigPipelineBuilder::new(admitted.clone())
        .with_snapshot(snapshot.clone())
        .with_advisories(advisories.clone())
        .with_deterministic_test_seed(ALTERNATE_SIGNING_SEED)
        .execute(&mut kernel_alt)?;
    assert_bundle_passing_invariants(
        &bundle_alt,
        &admitted,
        1,
        KeyCustody::DeterministicTestOnly,
        GallStanding::PartialAlive,
    )?;
    assert_eq!(bundle_a.dossier_merkle_root_hex, bundle_alt.dossier_merkle_root_hex);
    assert_ne!(bundle_a.sealing_public_key_hex, bundle_alt.sealing_public_key_hex);
    assert_ne!(bundle_a.sealed_dossier_wire_hex, bundle_alt.sealed_dossier_wire_hex);

    // Ephemeral CSPRNG custody + WASM guest kernel achieves GallStanding::Alive.
    let wasm = aerospace_reference_wasm();
    let mut wasm_kernel = WasmGuestSutKernel::from_wasm_bytes(
        "aero-wasm-api-surface",
        TargetProfile::AerospaceFlightControl,
        wasm.clone(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    let bundle_live = RigPipelineBuilder::new(admitted.clone())
        .with_snapshot(snapshot)
        .with_advisories(advisories)
        .with_wasm_bytes(wasm)
        .execute(&mut wasm_kernel)?;
    assert_bundle_passing_invariants(
        &bundle_live,
        &admitted,
        1,
        KeyCustody::EphemeralCsprng,
        GallStanding::Alive,
    )?;

    Ok(())
}

/// Requirement 3b: fluent `RigPipelineBuilder` chain executes seamlessly for
/// `naval_reactor_trip_toml()` (`ML-DSA-87` / `CNSA 2.0`) + `ReactorTripKernel`
/// with custom snapshot and deterministic test seed.
#[test]
fn builder_chain_naval_with_custom_snapshot_and_seed_verifies() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let snapshot = clean_custom_snapshot();
    let advisories = vec![clean_unreachable_advisory()];

    let mut kernel = ReactorTripKernel::new();
    let bundle = RigPipelineBuilder::new(admitted.clone())
        .with_snapshot(snapshot)
        .with_advisories(advisories)
        .with_deterministic_test_seed(NAVAL_SIGNING_SEED)
        .execute(&mut kernel)?;

    assert_bundle_passing_invariants(
        &bundle,
        &admitted,
        1,
        KeyCustody::DeterministicTestOnly,
        GallStanding::PartialAlive,
    )?;
    assert_eq!(bundle.seal_suite, SealSuite::Cnsa2MlDsa87);
    assert_eq!(bundle.sealing_public_key_hex.len(), CNSA2_PK_LEN.saturating_mul(2));
    assert_eq!(bundle.sealed_dossier_wire_hex.len(), CNSA2_WIRE_LEN.saturating_mul(2));
    assert_eq!(bundle.rig_plan.bus_protocol, BusProtocol::ReactorTripBus);
    assert_eq!(bundle.rig_plan.profile, TargetProfile::NavalNuclearPropulsion);

    Ok(())
}

/// Negative boundary verification: degenerate deterministic seeds and forged
/// `DeterministicTestOnly` + `Alive` standing fail closed with `KeyCustodyViolation`,
/// and tampered dossier roots fail `verify_sovereign_bundle`.
#[test]
fn degenerate_seed_and_tampered_bundle_fail_closed() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let snapshot = SutSnapshot::synthetic_reference(TargetProfile::AerospaceFlightControl);

    let mut kernel_bad_seed = FlightControlKernel::new();
    let bad_seed_result = RigPipelineBuilder::new(admitted.clone())
        .with_snapshot(snapshot.clone())
        .with_advisories(Vec::new())
        .with_deterministic_test_seed(DEGENERATE_ZERO_SEED)
        .execute(&mut kernel_bad_seed);

    match bad_seed_result {
        Err(err @ RigError::KeyCustodyViolation(_)) => {
            assert_eq!(err.code(), "CTDD-RIG-024");
            assert_eq!(err.broken_term(), "R_missing_authority");
        }
        other => {
            return Err(RigError::VerificationFailed(format!(
                "expected KeyCustodyViolation on degenerate seed, got {other:?}"
            )));
        }
    }

    let mut kernel_good = FlightControlKernel::new();
    let mut bundle = RigPipelineBuilder::new(admitted)
        .with_snapshot(snapshot)
        .with_advisories(Vec::new())
        .with_deterministic_test_seed(AEROSPACE_SIGNING_SEED)
        .execute(&mut kernel_good)?;
    verify_sovereign_bundle(&bundle)?;

    let mut forged_custody = bundle.clone();
    forged_custody.standing = GallStanding::Alive;
    match verify_sovereign_bundle(&forged_custody) {
        Err(err @ RigError::KeyCustodyViolation(_)) => {
            assert_eq!(err.code(), "CTDD-RIG-024");
            assert_eq!(err.broken_term(), "R_missing_authority");
        }
        other => {
            return Err(RigError::VerificationFailed(format!(
                "expected KeyCustodyViolation on forged Alive standing, got {other:?}"
            )));
        }
    }

    bundle.dossier_merkle_root_hex = String::from("00").repeat(32);
    match verify_sovereign_bundle(&bundle) {
        Err(err @ RigError::VerificationFailed(_)) => {
            assert_eq!(err.code(), "CTDD-RIG-018");
            assert_eq!(err.broken_term(), "R_missing_standing");
        }
        other => {
            return Err(RigError::VerificationFailed(format!(
                "expected VerificationFailed on tampered root, got {other:?}"
            )));
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// v26.11.30 lane V1 additions: spec-named fail-closed outcomes (spec L91,
// L151, L165, L178, L191, L217), the dual-rail codebook law (spec L78-82),
// and compile tethers over the complete root re-export surface.
// ---------------------------------------------------------------------------

/// Every spec-named outcome is constructible through the root re-export
/// surface with a stable `CTDD-RIG-NNN` code and `Refused(<reason>)` labels.
#[test]
fn spec_named_outcomes_reachable_from_root_api() {
    use chicago_tdd_tools::rig_compiler::{DualRailVerdict, RigRefusalReason};

    let modified = CompilerRigError::SutModifiedDuringRun {
        before: String::from("aa"),
        after: String::from("bb"),
    };
    assert_eq!(modified.code(), "CTDD-RIG-013");
    assert_eq!(modified.broken_term(), "mu_unlawful");

    let nondeterministic = CompilerRigError::NonDeterministicRigPlan {
        first: String::from("11"),
        second: String::from("22"),
    };
    assert_eq!(nondeterministic.code(), "CTDD-RIG-014");
    assert_eq!(nondeterministic.broken_term(), "mu_unlawful");

    let replay = CompilerRigError::CassetteReplayMismatch {
        cassette_id: String::from("cas-01"),
        detail: String::from("diverged"),
    };
    assert_eq!(replay.code(), "CTDD-RIG-015");
    assert_eq!(replay.broken_term(), "R_missing_replay");

    // `Refused(positive_control)` and `Refused(dissimilar_voter_divergence)`
    // collapse to the backward-compatible unit `RigVerdict::Refused` variant.
    for (reason, label) in [
        (RigRefusalReason::PositiveControl, "positive_control"),
        (RigRefusalReason::DissimilarVoterDivergence, "dissimilar_voter_divergence"),
    ] {
        assert_eq!(reason.as_str(), label);
        assert_eq!(reason.to_string(), label);
        assert_eq!(RigVerdict::refused(reason), RigVerdict::Refused);
        assert_eq!(RigVerdict::Refused.as_str(), "REFUSED");
    }

    // `SCRAM_TOMBSTONED` is nameable at the root and decodes fail-closed.
    let scram = DualRailVerdict::scram_tombstoned();
    assert_eq!(scram.rail_pos ^ scram.rail_neg, u64::MAX);
    assert!(matches!(scram.decode(), Err(CompilerRigError::VerificationFailed(_))));
}

/// Dual-rail codebook law (spec L78-82): 64-bit words, pairwise Hamming
/// distance >= 16 across the whole codebook, `W ^ !W == u64::MAX` for every
/// rail pair, and any non-codebook word tombstones fail-closed.
#[test]
fn dual_rail_codebook_satisfies_spec_law() {
    use chicago_tdd_tools::rig_compiler::{
        DualRailVerdict, VERDICT_FAIL_CODEWORD, VERDICT_PASS_CODEWORD, VERDICT_REFUSED_CODEWORD,
        VERDICT_SCRAM_TOMBSTONED_CODEWORD,
    };

    let codebook = [
        VERDICT_PASS_CODEWORD,
        VERDICT_FAIL_CODEWORD,
        VERDICT_REFUSED_CODEWORD,
        VERDICT_SCRAM_TOMBSTONED_CODEWORD,
    ];
    for (i, &word) in codebook.iter().enumerate() {
        for &other in codebook.iter().skip(i + 1) {
            let distance = (word ^ other).count_ones();
            assert!(
                distance >= 16,
                "pairwise Hamming distance {distance} < 16 for {word:#x}/{other:#x}"
            );
        }
    }

    for verdict in [RigVerdict::Pass, RigVerdict::Fail, RigVerdict::Refused] {
        let dual = DualRailVerdict::encode(verdict);
        assert_eq!(dual.rail_pos ^ dual.rail_neg, u64::MAX);
        assert_eq!(dual.decode(), Ok(verdict));
    }

    // A single-bit flip in one rail breaks complement parity fail-closed.
    let mut corrupted = DualRailVerdict::encode(RigVerdict::Pass);
    corrupted.rail_pos ^= 1_u64;
    assert!(matches!(corrupted.decode(), Err(CompilerRigError::VerificationFailed(_))));

    // A non-codebook word with valid dual-rail parity still tombstones.
    let off_book_pos = 0x0000_0000_0000_FFFF_u64;
    let off_book = DualRailVerdict { rail_pos: off_book_pos, rail_neg: !off_book_pos };
    assert!(matches!(off_book.decode(), Err(CompilerRigError::VerificationFailed(_))));
}

/// `LawViolation` and `TelemetryFrame` (spec L178 fail-closed channel law)
/// are reachable through the root re-export surface.
#[test]
fn law_violation_types_reachable_from_root_api() {
    use chicago_tdd_tools::rig_compiler::{LawViolation, TelemetryFrame};

    let frame = TelemetryFrame {
        tick: 7,
        rss_bytes: 1_024,
        execution_us: 50,
        active_action: Some(FailClosedAction::Scram),
        signals: BTreeMap::new(),
    };
    let violation = LawViolation {
        tick: frame.tick,
        envelope_id: String::from("neutron_flux_pct"),
        signal: String::from("neutron_flux_pct"),
        observed: 121.5,
        min_bound: 0.0,
        max_bound: 120.0,
        required_action: FailClosedAction::Scram,
        reason: String::from("envelope breach"),
        observed_action: Some(FailClosedAction::Scram),
    };
    assert_eq!(violation.tick, frame.tick);
    assert!(violation.observed > violation.max_bound);
    assert_eq!(frame.active_action, Some(FailClosedAction::Scram));
}

/// Root re-exported free functions resolve at the rig_compiler root.
#[test]
fn reexported_free_functions_resolve() {
    use chicago_tdd_tools::rig_compiler::{
        compile_sut_dir_readonly, mutate_wasm_opcodes, naval_reference_wasm,
    };

    fn sink<F>(_function: F) {}
    sink(aerospace_reference_wasm);
    sink(naval_reference_wasm);
    sink(compile_sut_dir_readonly);
    sink(mutate_wasm_opcodes);
    sink(verify_sovereign_bundle);
}

/// Compile-time tether over the complete root re-export surface: every public
/// type the rig-compiler modules expose is re-exported at `rig_compiler::`
/// and named in a signature here, so dropping any single re-export fails this
/// file's compilation.
#[allow(
    dead_code,
    reason = "Tethers exist to fail compilation when a root re-export is dropped; never called"
)]
mod reexport_type_tethers {
    use chicago_tdd_tools::rig_compiler::{
        ActuatorOutput, AdmittedManifest, AdversarialReport, AdversarialSpec, AdvisoryEntry,
        AmbientAuthoritySite, AssuranceStandard, AsyncAwaitPoint, BirdExecutionReport, BirdsSpec,
        BusFault, BusFrame, BusProtocol, ContractsSpec, DqvQualitySection, DualRailVerdict,
        EarlAssertionRecord, EarlOutcome, ExecutionSubjectMode, ExploitCassette, ExternalSutKernel,
        FailClosedAction, FaultClass, FiboLiabilitySection, FileDigest, FlightControlKernel,
        FlightDefect, GallStanding, GraphLawMonitor, KeyCustody, LawViolation, LockedPackage,
        MultikeyDid, NamedInfoUri, NatoCourtReceiptRecord, NatoMetricRecord, OcelEvent,
        PPlanSection, PanicKind, PanicSurface, PublicOntologyProjection, QudtUnit,
        ReachabilityVerdict, ReactorDefect, ReactorTripKernel, ReplayOutcome, RigError, RigHeader,
        RigManifest, RigPipelineBuilder, RigPlan, RigRefusalReason, RigVerdict,
        SabotageControlReport, SafetyEnvelope, SealSuite, SealingSpec,
        SecDataIntegrityProofSection, SovereignDossierBundle, SpdxSbomSection, SpdxVexRecord,
        SsnOperatingRangeRecord, SutArtifactKind, SutCartography, SutCensus, SutSnapshot, SutSpec,
        TargetProfile, TelemetryFrame, TelemetryHistorian, TelemetrySummary, TrojanFinding,
        TrojanKind, UnsafeKind, UnsafeSite, ValType, WasmGuestSutKernel, WasmModule, WasmMutant,
        WasmValue, CNSA2_PK_LEN, CNSA2_SIG_LEN, CNSA2_WIRE_LEN, REQUIRED_CNSA2_SEAL_ALG,
        REQUIRED_CTRT_BYTES, REQUIRED_SEAL_ALG, VERDICT_FAIL_CODEWORD, VERDICT_PASS_CODEWORD,
        VERDICT_REFUSED_CODEWORD, VERDICT_SCRAM_TOMBSTONED_CODEWORD,
    };

    fn adversarial(
        _: FaultClass,
        _: ExploitCassette,
        _: ReplayOutcome,
        _: AdvisoryEntry,
        _: SabotageControlReport,
        _: ReachabilityVerdict,
        _: AdversarialReport,
    ) {
    }

    fn cartographer_census(_: FileDigest, _: SutCensus, _: SutSnapshot, _: LockedPackage) {}

    fn cartographer_hazards(
        _: UnsafeKind,
        _: UnsafeSite,
        _: PanicKind,
        _: PanicSurface,
        _: AsyncAwaitPoint,
        _: TrojanKind,
        _: TrojanFinding,
    ) {
    }

    fn cartographer_flight(_: AmbientAuthoritySite, _: SutCartography) {}

    fn digital_twin_signals(_: BusFault, _: BusFrame, _: ActuatorOutput, _: FlightDefect) {}

    fn digital_twin_kernels<T: ExternalSutKernel>(
        _: FlightControlKernel,
        _: ReactorDefect,
        _: ReactorTripKernel,
        _: BirdExecutionReport,
        _: &T,
    ) {
    }

    fn error_surface(
        _: DualRailVerdict,
        _: GallStanding,
        _: RigError,
        _: RigVerdict,
        _: RigRefusalReason,
    ) {
    }

    fn graphlaw(_: TelemetryFrame, _: LawViolation, _: GraphLawMonitor, _: RigPlan) {}

    fn manifest_schema(
        _: SealSuite,
        _: KeyCustody,
        _: TargetProfile,
        _: AssuranceStandard,
        _: SutArtifactKind,
        _: BusProtocol,
        _: FailClosedAction,
    ) {
    }

    fn manifest_sections(
        _: RigHeader,
        _: SutSpec,
        _: ContractsSpec,
        _: SafetyEnvelope,
        _: BirdsSpec,
        _: AdversarialSpec,
    ) {
    }

    fn manifest_admission(_: SealingSpec, _: RigManifest, _: AdmittedManifest) {}

    fn pipeline_tether(
        _: ExecutionSubjectMode,
        _: NatoMetricRecord,
        _: NatoCourtReceiptRecord,
        _: SovereignDossierBundle,
        _: RigPipelineBuilder,
    ) {
    }

    fn public_ontology_core(_: NamedInfoUri, _: MultikeyDid, _: QudtUnit, _: EarlOutcome) {}

    fn public_ontology_records(
        _: SpdxSbomSection,
        _: SpdxVexRecord,
        _: PPlanSection,
        _: SsnOperatingRangeRecord,
        _: EarlAssertionRecord,
        _: DqvQualitySection,
    ) {
    }

    fn public_ontology_projection(
        _: SecDataIntegrityProofSection,
        _: FiboLiabilitySection,
        _: PublicOntologyProjection,
    ) {
    }

    fn telemetry_tether(_: OcelEvent, _: TelemetrySummary, _: TelemetryHistorian) {}

    fn wasm_surface(_: ValType, _: WasmValue, _: WasmModule, _: WasmGuestSutKernel, _: WasmMutant) {
    }

    const CONST_TETHER: () = {
        let _ = REQUIRED_SEAL_ALG;
        let _ = REQUIRED_CNSA2_SEAL_ALG;
        let _ = REQUIRED_CTRT_BYTES;
        let _ = CNSA2_PK_LEN;
        let _ = CNSA2_SIG_LEN;
        let _ = CNSA2_WIRE_LEN;
        let _ = VERDICT_PASS_CODEWORD;
        let _ = VERDICT_FAIL_CODEWORD;
        let _ = VERDICT_REFUSED_CODEWORD;
        let _ = VERDICT_SCRAM_TOMBSTONED_CODEWORD;
    };
}
