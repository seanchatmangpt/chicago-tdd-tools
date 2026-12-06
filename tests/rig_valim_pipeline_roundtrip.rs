//! State-based Chicago TDD round-trip verification of full `ctdd-rig` pipelines.
//!
//! Exercises real collaborators (`RigManifest`, `RigPipelineBuilder`,
//! `FlightControlKernel`, `ReactorTripKernel`, `WasmGuestSutKernel`,
//! `GraphLawMonitor`, `replay_cassette`, `VerifiedCourtReceipt`, `ML-DSA-65`
//! (`FIPS 204`) and `ML-DSA-87` (`CNSA 2.0`) sealing, `NatoCourtReceiptRecord`,
//! canonical `TOML` bundle round-tripping, and `verify_sovereign_bundle`) with
//! zero mocks for both healthy kernels and positive-control defect mutants.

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
use std::error::Error;

use chicago_tdd_tools::ledger::dossier::{court_id_of, CourtLedgerBuilder, DossierBuilder};
use chicago_tdd_tools::ledger::receipt::{
    ChainedCourtReceipt, CourtOutcome, CourtReceiptV1, ReceiptMetrics, ThermalClass,
    VerifiedCourtReceipt, CHAIN_HASH_LEN, COURT_RECEIPT_V1_LEN, COURT_RECORD_LEN, MAGIC,
};
use chicago_tdd_tools::ledger::signing::sealer::{
    decode as decode_sealed_wire, verify_sealed, SealVerdict, WIRE_LEN,
};
use chicago_tdd_tools::ledger::signing::signer::{Signer, PUBLIC_KEY_LEN, SEED_LEN, SIGNATURE_LEN};
use chicago_tdd_tools::ledger::LedgerError;
use chicago_tdd_tools::nato::court::{run_court, CandidateRef, CourtId, Verdict as NatoVerdict};
use chicago_tdd_tools::nato::disclosure::ScopingRecord;
use chicago_tdd_tools::nato::dossier_court::{dossier_admits, DossierCourt};
use chicago_tdd_tools::nato::registry::COURT_REGISTRY;
use chicago_tdd_tools::rig_compiler::adversarial::replay_cassette;
use chicago_tdd_tools::rig_compiler::digital_twin::{
    FlightControlKernel, FlightDefect, ReactorDefect, ReactorTripKernel,
};
use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml,
};
use chicago_tdd_tools::rig_compiler::{
    aerospace_reference_wasm, naval_reference_wasm, verify_sovereign_bundle, AdmittedManifest,
    ExecutionSubjectMode, ExternalSutKernel, GallStanding, GraphLawMonitor, KeyCustody,
    NatoCourtReceiptRecord, RigError, RigManifest, RigPipelineBuilder, RigVerdict, SealSuite,
    SovereignDossierBundle, WasmGuestSutKernel, CNSA2_PK_LEN, CNSA2_SIG_LEN, CNSA2_WIRE_LEN,
    REQUIRED_CTRT_BYTES,
};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, MlDsa87, Signature as MlDsaSignature,
    VerifyingKey as MlDsaVerifyingKey,
};
use sha2::{Digest as _, Sha512};

const WASM_TEST_FUEL_BUDGET: u64 = 100_000;

fn decode_and_verify_ctrt_records(bundle: &SovereignDossierBundle) -> Result<(), Box<dyn Error>> {
    assert!(bundle.ctrt_record_count > 0, "expected non-zero CTRT record count");
    assert_eq!(
        bundle.ctrt_record_count,
        bundle.ctrt_records_hex.len(),
        "declared ctrt_record_count must match ctrt_records_hex length"
    );

    for (idx, record_hex) in bundle.ctrt_records_hex.iter().enumerate() {
        let bytes = hex::decode(record_hex)?;
        assert_eq!(
            bytes.len(),
            COURT_RECORD_LEN,
            "CTRT record {idx} wire length must equal {COURT_RECORD_LEN} bytes"
        );
        assert_eq!(bytes.len(), 352, "CTRT record {idx} must be 352 bytes");

        let verified = VerifiedCourtReceipt::from_bytes_verified(&bytes)?;
        assert_eq!(
            verified.as_bytes().len(),
            352,
            "verified CTRT record {idx} must encode to 352 bytes"
        );
    }

    Ok(())
}

fn verify_mldsa65_seal_roundtrip(
    wire_bytes: &[u8],
    pk_bytes: &[u8],
    root_bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    assert_eq!(wire_bytes.len(), WIRE_LEN, "sealed dossier wire must be {WIRE_LEN} bytes");
    let sealed = decode_sealed_wire(wire_bytes)?;

    let public_key: [u8; PUBLIC_KEY_LEN] = pk_bytes.try_into().map_err(|_err| {
        format!("expected {PUBLIC_KEY_LEN}-byte ML-DSA-65 public key, got {}", pk_bytes.len())
    })?;

    assert_eq!(
        sealed.root.as_slice(),
        root_bytes,
        "sealed dossier root must match bundle.dossier_merkle_root_hex"
    );
    assert_eq!(
        verify_sealed(&sealed, &public_key),
        SealVerdict::Valid,
        "ML-DSA-65 signature verification must return Valid"
    );

    Ok(())
}

fn verify_cnsa2_seal_roundtrip(
    wire_bytes: &[u8],
    pk_bytes: &[u8],
    root_bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    assert_eq!(
        wire_bytes.len(),
        CNSA2_WIRE_LEN,
        "CNSA 2.0 sealed dossier wire must be {CNSA2_WIRE_LEN} bytes"
    );
    assert_eq!(pk_bytes.len(), CNSA2_PK_LEN, "ML-DSA-87 public key must be {CNSA2_PK_LEN} bytes");

    let root_slice = wire_bytes.get(0..32).ok_or("missing root slice")?;
    let key_id_slice = wire_bytes.get(32..40).ok_or("missing key_id slice")?;
    let alg_marker_slice = wire_bytes.get(40..56).ok_or("missing alg_marker slice")?;
    let subject_slice = wire_bytes.get(56..120).ok_or("missing subject slice")?;
    let version_slice = wire_bytes.get(120..122).ok_or("missing format_version slice")?;
    let sig_slice = wire_bytes.get(122..CNSA2_WIRE_LEN).ok_or("missing signature slice")?;

    assert_eq!(root_slice, root_bytes, "CNSA 2.0 wire root must match dossier_merkle_root_hex");

    let expected_key_id = blake3::hash(pk_bytes);
    let expected_key_id_prefix = expected_key_id
        .as_bytes()
        .get(..8)
        .ok_or("blake3 digest shorter than 8 bytes")?;
    assert_eq!(key_id_slice, expected_key_id_prefix, "CNSA 2.0 key_id mismatch");

    let expected_marker = b"ML-DSA-87\0\0\0\0\0\0\0";
    assert_eq!(alg_marker_slice, expected_marker, "CNSA 2.0 algorithm marker mismatch");

    let mut hasher = Sha512::new();
    hasher.update(b"ctdd-cnsa2-subject-v1");
    hasher.update(root_bytes);
    let expected_subject = hasher.finalize();
    assert_eq!(subject_slice, expected_subject.as_slice(), "CNSA 2.0 SHA-512 subject mismatch");

    let version_bytes: [u8; 2] = version_slice.try_into()?;
    assert_eq!(u16::from_le_bytes(version_bytes), 1, "CNSA 2.0 format version must be 1");
    assert_eq!(sig_slice.len(), CNSA2_SIG_LEN, "ML-DSA-87 signature length mismatch");

    let pk_enc = EncodedVerifyingKey::<MlDsa87>::try_from(pk_bytes)
        .map_err(|_| "invalid ML-DSA-87 public key encoding")?;
    let vk = MlDsaVerifyingKey::<MlDsa87>::decode(&pk_enc);
    let sig_enc = EncodedSignature::<MlDsa87>::try_from(sig_slice)
        .map_err(|_| "invalid ML-DSA-87 signature encoding")?;
    let sig =
        MlDsaSignature::<MlDsa87>::decode(&sig_enc).ok_or("malformed ML-DSA-87 signature bytes")?;

    assert!(
        vk.verify_with_context(subject_slice, b"chicago-cnsa2-dossier-v1", &sig),
        "ML-DSA-87 signature verification must return true"
    );

    Ok(())
}

fn verify_seal_roundtrip(bundle: &SovereignDossierBundle) -> Result<(), Box<dyn Error>> {
    assert!(bundle.seal_verified, "bundle.seal_verified must be true");

    let wire_bytes = hex::decode(&bundle.sealed_dossier_wire_hex)?;
    let pk_bytes = hex::decode(&bundle.sealing_public_key_hex)?;
    let root_bytes = hex::decode(&bundle.dossier_merkle_root_hex)?;

    match bundle.seal_suite {
        SealSuite::Fips204MlDsa65 => {
            verify_mldsa65_seal_roundtrip(&wire_bytes, &pk_bytes, &root_bytes)
        }
        SealSuite::Cnsa2MlDsa87 => verify_cnsa2_seal_roundtrip(&wire_bytes, &pk_bytes, &root_bytes),
    }
}

fn assert_nato_receipts_well_formed(
    admitted: &AdmittedManifest,
    receipts: &[NatoCourtReceiptRecord],
) {
    assert_eq!(receipts.len(), admitted.nato_court_ids().len());
    for receipt in receipts {
        assert!(!receipt.receipt_id.is_empty());
        assert!(!receipt.digest.is_empty());
        assert!(!receipt.subject_sha.is_empty());
    }
}

fn assert_toml_bundle_roundtrip(bundle: &SovereignDossierBundle) -> Result<(), Box<dyn Error>> {
    let toml_text = bundle.to_toml_string()?;
    let reparsed = SovereignDossierBundle::from_toml_str(&toml_text)?;
    assert_eq!(&reparsed, bundle);
    verify_sovereign_bundle(&reparsed)?;
    Ok(())
}

fn assert_cassettes_reproduce(
    admitted: &AdmittedManifest,
    bundle: &SovereignDossierBundle,
    replay_kernel: &mut dyn ExternalSutKernel,
) -> Result<(), Box<dyn Error>> {
    assert!(
        !bundle.adversarial_report.cassettes.is_empty(),
        "expected at least one exploit cassette"
    );
    assert_eq!(
        bundle.adversarial_report.replay_outcomes.len(),
        bundle.adversarial_report.cassettes.len(),
        "every minted cassette must have a replay outcome"
    );

    for outcome in &bundle.adversarial_report.replay_outcomes {
        assert!(
            outcome.reproduced,
            "expected cassette '{}' to reproduce, got: {}",
            outcome.cassette_id, outcome.violation_summary
        );
    }

    let monitor = GraphLawMonitor::compile(admitted);
    for cassette in &bundle.adversarial_report.cassettes {
        assert!(cassette.verify_digest(), "cassette '{}' digest must verify", cassette.cassette_id);
        let replayed = replay_cassette(cassette, replay_kernel, &monitor)?;
        assert!(
            replayed.reproduced,
            "independent replay of cassette '{}' must reproduce: {}",
            cassette.cassette_id, replayed.violation_summary
        );
    }

    Ok(())
}

// ─── V2: CTRT wire-law offsets (little-endian, absolute in the 352-byte record) ───

/// `subject_hash` body field: absolute bytes `[24..56]`.
const CTRT_SUBJECT_ABS: usize = 24;
/// `parent_receipt_hash` body field: absolute bytes `[56..88]`.
const CTRT_PARENT_ABS: usize = 56;
/// `run_id` body field: absolute bytes `[96..104]`.
const CTRT_RUN_ID_ABS: usize = 96;
/// `name` body field: absolute bytes `[220..304]`.
const CTRT_NAME_ABS: usize = 220;
/// BLAKE3 chain hash: absolute bytes `[320..352]`.
const CTRT_CHAIN_ABS: usize = COURT_RECEIPT_V1_LEN;
/// The exact `nato_courts` line of the built-in naval reference manifest.
const NAVAL_COURTS_LINE: &str = r#"nato_courts = ["N01", "N03", "N04", "N08", "N09", "N11", "N12", "N13", "N14", "N15", "N16", "N20"]"#;
/// A manifest line selecting every court `N01`..`N20`.
const ALL_COURTS_LINE: &str = r#"nato_courts = ["N01", "N02", "N03", "N04", "N05", "N06", "N07", "N08", "N09", "N10", "N11", "N12", "N13", "N14", "N15", "N16", "N17", "N18", "N19", "N20"]"#;

/// Flips one bit in `bytes[offset]` and returns the mutated vector.
fn flip_bit(bytes: &[u8], offset: usize) -> Vec<u8> {
    let mut out = bytes.to_vec();
    out[offset] ^= 0x01;
    out
}

/// Decodes, verifies, and re-chains one 352-byte `CTRT` wire record, proving
/// the decode path is the exact inverse of the encode path.
fn verified_chained(
    record_hex: &str,
    idx: usize,
) -> Result<(ChainedCourtReceipt, [u8; COURT_RECORD_LEN]), Box<dyn Error>> {
    let bytes: [u8; COURT_RECORD_LEN] = hex::decode(record_hex)?
        .try_into()
        .map_err(|_| format!("CTRT record {idx} is not {COURT_RECORD_LEN} bytes"))?;
    let verified = VerifiedCourtReceipt::from_bytes_verified(&bytes)
        .map_err(|err| format!("CTRT record {idx} failed strict verification: {err}"))?;
    let chained = ChainedCourtReceipt::from_receipt(&verified.receipt())
        .map_err(|err| format!("CTRT record {idx} re-chain failed: {err}"))?;
    assert_eq!(
        chained.encode(),
        bytes,
        "CTRT record {idx} encode/decode must roundtrip byte-identically"
    );
    Ok((chained, bytes))
}

/// Verifies the wire law of one 352-byte record: magic, 320 + 32 = 352 split,
/// and `chain_hash == BLAKE3(parent || record[0..304])`.
fn assert_chain_hash_law(bytes: &[u8; COURT_RECORD_LEN], idx: usize) {
    assert_eq!(&bytes[0..4], &MAGIC, "CTRT record {idx} magic must be CTRT");
    assert_eq!(
        CTRT_CHAIN_ABS + CHAIN_HASH_LEN,
        COURT_RECORD_LEN,
        "320-byte CTRT v1 body + 32-byte chain hash must equal 352"
    );
    let mut hasher = blake3::Hasher::new();
    hasher.update(&bytes[CTRT_PARENT_ABS..CTRT_PARENT_ABS + CHAIN_HASH_LEN]);
    hasher.update(&bytes[16..304]);
    let recomputed: [u8; 32] = hasher.finalize().into();
    assert_eq!(
        &bytes[CTRT_CHAIN_ABS..CTRT_CHAIN_ABS + CHAIN_HASH_LEN],
        &recomputed,
        "CTRT record {idx} chain hash must equal BLAKE3(parent || body[0..304])"
    );
}

#[test]
fn healthy_aerospace_flight_control_pipeline_roundtrip() -> Result<(), Box<dyn Error>> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::new();

    let bundle = RigPipelineBuilder::new(admitted.clone()).execute(&mut kernel)?;

    verify_sovereign_bundle(&bundle)?;
    assert_eq!(bundle.seal_suite, SealSuite::Fips204MlDsa65);
    assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(bundle.verdict, RigVerdict::Pass);
    assert_eq!(bundle.standing, GallStanding::Alive);
    assert!(bundle.seal_verified);
    assert!(bundle.ctrt_record_count > 0);
    assert!(bundle.sabotage_control.is_some());
    assert_eq!(bundle.bird_report.verdict, RigVerdict::Pass);
    assert_eq!(bundle.adversarial_report.verdict, RigVerdict::Pass);
    assert!(bundle.adversarial_report.cassettes.is_empty());

    assert_nato_receipts_well_formed(&admitted, &bundle.nato_receipts);
    decode_and_verify_ctrt_records(&bundle)?;
    verify_seal_roundtrip(&bundle)?;
    assert_toml_bundle_roundtrip(&bundle)?;

    Ok(())
}

#[test]
fn healthy_naval_reactor_trip_pipeline_roundtrip() -> Result<(), Box<dyn Error>> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::new();

    let bundle = RigPipelineBuilder::new(admitted.clone()).execute(&mut kernel)?;

    verify_sovereign_bundle(&bundle)?;
    assert_eq!(bundle.seal_suite, SealSuite::Cnsa2MlDsa87);
    assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(bundle.verdict, RigVerdict::Pass);
    assert_eq!(bundle.standing, GallStanding::Alive);
    assert!(bundle.seal_verified);
    assert!(bundle.ctrt_record_count > 0);
    assert!(bundle.sabotage_control.is_some());
    assert_eq!(bundle.bird_report.verdict, RigVerdict::Pass);
    assert_eq!(bundle.adversarial_report.verdict, RigVerdict::Pass);
    assert!(bundle.adversarial_report.cassettes.is_empty());

    assert_nato_receipts_well_formed(&admitted, &bundle.nato_receipts);
    decode_and_verify_ctrt_records(&bundle)?;
    verify_seal_roundtrip(&bundle)?;
    assert_toml_bundle_roundtrip(&bundle)?;

    Ok(())
}

#[test]
fn healthy_wasm_guest_sut_kernels_pipeline_roundtrip() -> Result<(), Box<dyn Error>> {
    let aero_admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let aero_wasm = aerospace_reference_wasm();
    let mut aero_guest = WasmGuestSutKernel::from_wasm_bytes(
        "aerospace-reference-wasm",
        aero_admitted.inner().rig.profile,
        aero_wasm.clone(),
        WASM_TEST_FUEL_BUDGET,
    )?;

    let aero_bundle = RigPipelineBuilder::new(aero_admitted.clone())
        .with_wasm_bytes(aero_wasm)
        .execute(&mut aero_guest)?;
    verify_sovereign_bundle(&aero_bundle)?;
    assert_eq!(aero_bundle.seal_suite, SealSuite::Fips204MlDsa65);
    assert_eq!(aero_bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(aero_bundle.standing, GallStanding::Alive);
    assert!(matches!(
        aero_bundle.execution_subject_mode,
        ExecutionSubjectMode::WasmReferenceGuest { .. }
    ));
    assert_nato_receipts_well_formed(&aero_admitted, &aero_bundle.nato_receipts);
    decode_and_verify_ctrt_records(&aero_bundle)?;
    verify_seal_roundtrip(&aero_bundle)?;
    assert_toml_bundle_roundtrip(&aero_bundle)?;

    let naval_admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let naval_wasm = naval_reference_wasm();
    let mut naval_guest = WasmGuestSutKernel::from_wasm_bytes(
        "naval-reference-wasm",
        naval_admitted.inner().rig.profile,
        naval_wasm.clone(),
        WASM_TEST_FUEL_BUDGET,
    )?;

    let naval_bundle = RigPipelineBuilder::new(naval_admitted.clone())
        .with_wasm_bytes(naval_wasm)
        .execute(&mut naval_guest)?;
    verify_sovereign_bundle(&naval_bundle)?;
    assert_eq!(naval_bundle.seal_suite, SealSuite::Cnsa2MlDsa87);
    assert_eq!(naval_bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(naval_bundle.standing, GallStanding::Alive);
    assert!(matches!(
        naval_bundle.execution_subject_mode,
        ExecutionSubjectMode::WasmReferenceGuest { .. }
    ));
    assert_nato_receipts_well_formed(&naval_admitted, &naval_bundle.nato_receipts);
    decode_and_verify_ctrt_records(&naval_bundle)?;
    verify_seal_roundtrip(&naval_bundle)?;
    assert_toml_bundle_roundtrip(&naval_bundle)?;

    Ok(())
}

#[test]
fn mutant_aerospace_alpha_floor_bypass_produces_sealed_failure_proof() -> Result<(), Box<dyn Error>>
{
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);

    let bundle = RigPipelineBuilder::new(admitted.clone()).execute(&mut kernel)?;

    assert_eq!(bundle.seal_suite, SealSuite::Fips204MlDsa65);
    assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(bundle.verdict, RigVerdict::Fail);
    assert_ne!(bundle.standing, GallStanding::Alive);

    let mut replay_kernel = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);
    assert_cassettes_reproduce(&admitted, &bundle, &mut replay_kernel)?;

    verify_sovereign_bundle(&bundle)?;
    decode_and_verify_ctrt_records(&bundle)?;
    verify_seal_roundtrip(&bundle)?;
    assert_toml_bundle_roundtrip(&bundle)?;

    Ok(())
}

#[test]
fn mutant_naval_suppressed_scram_interlock_produces_sealed_failure_proof(
) -> Result<(), Box<dyn Error>> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::with_defect(ReactorDefect::SuppressedScramInterlock);

    let bundle = RigPipelineBuilder::new(admitted.clone()).execute(&mut kernel)?;

    assert_eq!(bundle.seal_suite, SealSuite::Cnsa2MlDsa87);
    assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(bundle.verdict, RigVerdict::Fail);
    assert_ne!(bundle.standing, GallStanding::Alive);

    let mut replay_kernel = ReactorTripKernel::with_defect(ReactorDefect::SuppressedScramInterlock);
    assert_cassettes_reproduce(&admitted, &bundle, &mut replay_kernel)?;

    verify_sovereign_bundle(&bundle)?;
    decode_and_verify_ctrt_records(&bundle)?;
    verify_seal_roundtrip(&bundle)?;
    assert_toml_bundle_roundtrip(&bundle)?;

    Ok(())
}

/// Wire law V2: every 352-byte `CTRT` record is a 320-byte `CTRT` v1 body
/// plus a 32-byte BLAKE3 chain hash; encode/decode roundtrips byte-identically;
/// parent hashes thread the per-court fold head; and an independent replay of
/// the records through [`CourtLedgerBuilder`] / [`DossierBuilder`] reconstructs
/// the exact `DossierRoot` recorded in the bundle.
#[test]
fn chained_ctrt_wire_law_roundtrip_parent_chain_and_independent_dossier_replay(
) -> Result<(), Box<dyn Error>> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::new();
    let bundle = RigPipelineBuilder::new(admitted)
        .with_deterministic_test_seed([0x11_u8; SEED_LEN])
        .execute(&mut kernel)?;
    verify_sovereign_bundle(&bundle)?;

    // Size law: 320-byte CTRT v1 body + 32-byte chain hash = 352 bytes.
    assert_eq!(COURT_RECEIPT_V1_LEN, 320);
    assert_eq!(CHAIN_HASH_LEN, 32);
    assert_eq!(COURT_RECORD_LEN, REQUIRED_CTRT_BYTES);
    assert_eq!(COURT_RECORD_LEN, 352);
    assert_eq!(std::mem::size_of_val(&[0_u8; COURT_RECORD_LEN]), 352);

    let census_root = hex::decode(&bundle.cartography.census.merkle_root_hex)?;
    let mut fold_heads: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    let mut builders: BTreeMap<String, CourtLedgerBuilder> = BTreeMap::new();

    for (idx, record_hex) in bundle.ctrt_records_hex.iter().enumerate() {
        let (chained, bytes) = verified_chained(record_hex, idx)?;
        assert_chain_hash_law(&bytes, idx);

        // Honest subject binding: every non-rig-plan record commits the
        // SUT census Merkle root as its subject hash.
        let court = court_id_of(&chained);
        if court != "rig-plan" {
            assert_eq!(
                &bytes[CTRT_SUBJECT_ABS..CTRT_SUBJECT_ABS + 32],
                census_root.as_slice(),
                "CTRT record {idx} ({court}) must bind the census Merkle root"
            );
        }

        // Parent-chain threading: the parent hash must equal the court's
        // fold head (BLAKE3 fold over prior chain hashes, zeroed genesis).
        let parent: [u8; 32] = bytes[CTRT_PARENT_ABS..CTRT_PARENT_ABS + 32]
            .try_into()
            .map_err(|_| "parent slice is not 32 bytes")?;
        let expected_fold = fold_heads.get(&court).copied().unwrap_or([0_u8; 32]);
        assert_eq!(
            parent, expected_fold,
            "CTRT record {idx} ({court}) parent must thread the court fold head"
        );
        let chain: [u8; 32] = bytes[CTRT_CHAIN_ABS..CTRT_CHAIN_ABS + 32]
            .try_into()
            .map_err(|_| "chain slice is not 32 bytes")?;
        let mut fold = blake3::Hasher::new();
        fold.update(&expected_fold);
        fold.update(&chain);
        fold_heads.insert(court.clone(), fold.finalize().into());

        let builder = builders
            .entry(court.clone())
            .or_insert_with_key(|key| CourtLedgerBuilder::new(key));
        builder
            .append(chained)
            .map_err(|err| format!("CTRT record {idx} ledger append failed: {err}"))?;
    }

    // Independent Merkle reconstruction over per-court heads.
    let mut dossier = DossierBuilder::new();
    for (court, builder) in &builders {
        dossier
            .add_court(court.clone(), builder.head())
            .map_err(|err| format!("replay add_court '{court}' failed: {err}"))?;
    }
    let replayed = dossier.seal().map_err(|err| format!("replay dossier seal failed: {err}"))?;
    assert_eq!(
        hex::encode(replayed.0),
        bundle.dossier_merkle_root_hex,
        "independent replay must reconstruct the exact Merkle dossier root"
    );

    // Parent threading is enforced: an on-head receipt is lawful, an
    // off-head receipt is refused with ChainDiscontinuity.
    let probe = |parent: [u8; 32]| {
        CourtReceiptV1::new(
            [7_u8; 32],
            parent,
            ReceiptMetrics {
                timestamp_ms: 0,
                run_id: 9_999,
                total_ticks: 1,
                wall_ms: 0,
                thermal: ThermalClass::Warm,
                outcome: CourtOutcome::Pass,
                budget_met: true,
            },
            [0_u8; 32],
            [0_u8; 32],
            [0_u8; 32],
            "N03",
        )
        .map(|mut receipt| {
            receipt.fail_closed = true;
            receipt
        })
    };
    let n03_builder = builders
        .get_mut("N03")
        .ok_or("expected an N03 court ledger in the naval dossier")?;
    let on_head = probe(n03_builder.head()).map_err(|err| format!("probe refused: {err}"))?;
    let chained_ok = ChainedCourtReceipt::from_receipt(&on_head)
        .map_err(|err| format!("probe chain failed: {err}"))?;
    assert!(n03_builder.append(chained_ok).is_ok(), "on-head threading must be lawful");
    let off_head = probe([9_u8; 32]).map_err(|err| format!("probe refused: {err}"))?;
    let chained_bad = ChainedCourtReceipt::from_receipt(&off_head)
        .map_err(|err| format!("probe chain failed: {err}"))?;
    assert!(matches!(n03_builder.append(chained_bad), Err(LedgerError::ChainDiscontinuity { .. })));

    Ok(())
}

/// Registry sweep V2: all 20 courts `N01`..`N20` execute live through
/// `run_court` and convert into `TOML`-native `NatoCourtReceiptRecord` values
/// with honest scoping bounds.
#[test]
fn all_twenty_registry_courts_produce_live_receipt_records() -> Result<(), Box<dyn Error>> {
    let candidate = CandidateRef("v2-registry-sweep-subject".to_owned());
    let subject = "v2-registry-sweep-subject";
    assert_eq!(COURT_REGISTRY.len(), 20);

    let receipts: Vec<_> = COURT_REGISTRY
        .iter()
        .map(|entry| run_court((entry.ctor)().as_ref(), &candidate, subject))
        .collect();

    let records: Vec<NatoCourtReceiptRecord> =
        receipts.iter().map(NatoCourtReceiptRecord::from_court_receipt).collect();
    for (slot, record) in records.iter().enumerate() {
        let court_number = slot + 1;
        assert_eq!(
            usize::from(record.court_id.id_number()),
            court_number,
            "registry slot {slot} must hold court N{court_number:02}"
        );
        assert!(!record.receipt_id.is_empty(), "court N{court_number:02} receipt id empty");
        assert!(!record.digest.is_empty(), "court N{court_number:02} digest empty");
        assert_eq!(record.subject_sha, subject);
        record
            .scoping
            .validate()
            .map_err(|err| format!("court N{court_number:02} scoping invalid: {err:?}"))?;
    }
    assert_eq!(records[19].court_id, CourtId::N20);

    Ok(())
}

/// N20 law V2: the dossier aggregator refuses (never `Pass`) when a sub-court
/// receipt is missing or failed, and its admission predicate is exactly
/// "20 receipts, all Pass, all MutantCaught".
#[test]
fn n20_dossier_aggregator_refuses_missing_or_failed_sub_court() -> Result<(), Box<dyn Error>> {
    let candidate = CandidateRef("v2-n20-aggregator-subject".to_owned());
    let subject = "v2-n20-aggregator-subject";

    let receipts: Vec<_> = COURT_REGISTRY
        .iter()
        .map(|entry| run_court((entry.ctor)().as_ref(), &candidate, subject))
        .collect();
    assert_eq!(receipts.len(), 20);

    // Missing sub-court: 19 receipts never admit, and N20 refuses.
    let missing_one = &receipts[..19];
    assert!(!dossier_admits(missing_one), "19 receipts must not admit");
    let missing_out =
        run_court(&DossierCourt::new(missing_one.to_vec(), subject), &candidate, subject);
    assert_ne!(
        missing_out.verdict,
        NatoVerdict::Pass,
        "N20 must refuse a dossier with a missing sub-court receipt"
    );

    // Failed sub-court: one flipped verdict never admits.
    let mut failed = receipts.clone();
    failed[3].verdict = NatoVerdict::Fail;
    assert!(!dossier_admits(&failed), "a failed sub-court must not admit");
    let failed_out = run_court(&DossierCourt::new(failed, subject), &candidate, subject);
    assert_eq!(failed_out.verdict, NatoVerdict::Fail);

    // Admission predicate is exactly: 20 receipts, all Pass, all MutantCaught.
    let all_admitted = receipts.iter().all(|receipt| {
        receipt.verdict == NatoVerdict::Pass
            && matches!(
                receipt.positive_control,
                chicago_tdd_tools::nato::receipt::ControlResult::MutantCaught { .. }
            )
    });
    assert_eq!(dossier_admits(&receipts), all_admitted);

    Ok(())
}

/// Full-court pipeline V2: a manifest selecting all 20 courts records 20
/// distinct live receipts, and any non-Pass sub-court keeps the bundle below
/// `Alive` (never a silent skip, never a forged `Alive`).
#[test]
fn full_twenty_court_manifest_pipeline_records_every_court() -> Result<(), Box<dyn Error>> {
    let toml_text = naval_reactor_trip_toml().replace(NAVAL_COURTS_LINE, ALL_COURTS_LINE);
    assert!(
        toml_text.contains(r#""N05""#) && toml_text.contains(r#""N19""#),
        "manifest rewrite must have selected the expanded court set"
    );
    let admitted = RigManifest::from_toml_str(&toml_text)?;
    assert_eq!(admitted.nato_court_ids().len(), 20);

    let mut kernel = ReactorTripKernel::new();
    let bundle = RigPipelineBuilder::new(admitted.clone()).execute(&mut kernel)?;
    verify_sovereign_bundle(&bundle)?;

    assert_eq!(bundle.nato_receipts.len(), 20, "all 20 courts must emit receipts");
    for (slot, record) in bundle.nato_receipts.iter().enumerate() {
        let court_number = slot + 1;
        assert_eq!(usize::from(record.court_id.id_number()), court_number);
        record
            .scoping
            .validate()
            .map_err(|err| format!("court N{court_number:02} scoping invalid: {err:?}"))?;
    }

    let any_not_pass =
        bundle.nato_receipts.iter().any(|record| record.verdict != NatoVerdict::Pass);
    if any_not_pass {
        assert_ne!(
            bundle.standing,
            GallStanding::Alive,
            "a failed or refused sub-court must keep the bundle below Alive"
        );
        assert_eq!(bundle.verdict, RigVerdict::Fail);
    }

    assert_nato_receipts_well_formed(&admitted, &bundle.nato_receipts);
    decode_and_verify_ctrt_records(&bundle)?;
    verify_seal_roundtrip(&bundle)?;
    assert_toml_bundle_roundtrip(&bundle)?;

    Ok(())
}

/// CNSA 2.0 / FIPS 204 wire-law V2: exact post-quantum lengths for both seal
/// suites, proven against the constants and a real `ML-DSA-65` keygen+sign.
#[test]
fn cnsa2_and_fips204_wire_lengths_are_exact() -> Result<(), Box<dyn Error>> {
    assert_eq!(CNSA2_SIG_LEN, 4627, "ML-DSA-87 signature must be 4627 bytes");
    assert_eq!(CNSA2_PK_LEN, 2592, "ML-DSA-87 public key must be 2592 bytes");
    assert_eq!(
        CNSA2_WIRE_LEN,
        32 + 8 + 16 + 64 + 2 + CNSA2_SIG_LEN,
        "CNSA 2.0 envelope layout law"
    );
    assert_eq!(CNSA2_WIRE_LEN, 4749);

    assert_eq!(SIGNATURE_LEN, 3309, "ML-DSA-65 signature must be 3309 bytes");
    assert_eq!(PUBLIC_KEY_LEN, 1952, "ML-DSA-65 public key must be 1952 bytes");
    assert_eq!(WIRE_LEN, 32 + 8 + 16 + 32 + 2 + SIGNATURE_LEN);
    assert_eq!(WIRE_LEN, 3399);

    // Real ML-DSA-65 key material honours the lengths (length KAT only; no
    // standing claim, so a deterministic probe seed is lawful here).
    let signer = Signer::from_seed([0x33_u8; SEED_LEN])
        .map_err(|err| format!("signer refused probe seed: {err}"))?;
    assert_eq!(signer.public_key().len(), 1952);
    assert_eq!(signer.sign(&[0x33_u8; 32]).len(), 3309);

    Ok(())
}

/// Tamper evidence V2: `verify_sovereign_bundle` rejects a single-bit flip in
/// the CNSA 2.0 signature, the public key, the dossier Merkle root, a `CTRT`
/// chain hash, and any `CTRT` body field (magic, subject, run id, name).
#[test]
fn verify_rejects_single_bit_flips_in_signature_pk_root_chain_hash_and_ctrt_fields(
) -> Result<(), Box<dyn Error>> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::new();
    let bundle = RigPipelineBuilder::new(admitted)
        .with_deterministic_test_seed([0x22_u8; SEED_LEN])
        .execute(&mut kernel)?;
    verify_sovereign_bundle(&bundle)?;
    assert_eq!(bundle.sealing_public_key_hex.len(), CNSA2_PK_LEN * 2);
    assert_eq!(bundle.sealed_dossier_wire_hex.len(), CNSA2_WIRE_LEN * 2);

    // Signature single-bit flip.
    let mut wire = hex::decode(&bundle.sealed_dossier_wire_hex)?;
    wire[CNSA2_WIRE_LEN - 1] ^= 0x01;
    let mut forged = bundle.clone();
    forged.sealed_dossier_wire_hex = hex::encode(&wire);
    assert!(matches!(verify_sovereign_bundle(&forged), Err(RigError::SealFailure(_))));

    // Public key single-bit flip.
    let mut pk = hex::decode(&bundle.sealing_public_key_hex)?;
    pk[0] ^= 0x80;
    let mut forged = bundle.clone();
    forged.sealing_public_key_hex = hex::encode(&pk);
    assert!(matches!(verify_sovereign_bundle(&forged), Err(RigError::SealFailure(_))));

    // Merkle root single-bit flip.
    let mut root = hex::decode(&bundle.dossier_merkle_root_hex)?;
    root[0] ^= 0x01;
    let mut forged = bundle.clone();
    forged.dossier_merkle_root_hex = hex::encode(&root);
    assert!(matches!(
        verify_sovereign_bundle(&forged),
        Err(RigError::VerificationFailed(_) | RigError::SealFailure(_))
    ));

    // Single-bit flips in CTRT fields: chain hash, magic, subject, run id,
    // and name region must each be refused by strict record verification.
    let last = bundle.ctrt_records_hex.len() - 1;
    for (label, offset) in [
        ("chain hash", CTRT_CHAIN_ABS + 5),
        ("magic", 0),
        ("subject", CTRT_SUBJECT_ABS),
        ("run id", CTRT_RUN_ID_ABS),
        ("name", CTRT_NAME_ABS + 10),
    ] {
        let mut records = bundle.ctrt_records_hex.clone();
        let raw = hex::decode(&records[last])?;
        records[last] = hex::encode(flip_bit(&raw, offset));
        let mut forged = bundle.clone();
        forged.ctrt_records_hex = records;
        assert!(
            matches!(verify_sovereign_bundle(&forged), Err(RigError::LedgerFailure(_))),
            "single-bit flip in CTRT {label} must be refused"
        );
    }

    Ok(())
}

/// Honest scoping V2: every court receipt states its mandate and its
/// delivered evidence, partial-scale disclosures name their bound, the
/// refusal disclosure validates, and the bundle's `ExecutionSubjectMode`
/// states what actually executed.
#[test]
fn scoping_records_state_what_was_and_was_not_executed() -> Result<(), Box<dyn Error>> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::new();
    let bundle = RigPipelineBuilder::new(admitted)
        .with_deterministic_test_seed([0x22_u8; SEED_LEN])
        .execute(&mut kernel)?;
    verify_sovereign_bundle(&bundle)?;

    for record in &bundle.nato_receipts {
        let scoping: &ScopingRecord = &record.scoping;
        let court = record.court_id.canonical();
        assert!(!scoping.spec_mandate.is_empty(), "court {court} must name its mandate");
        assert!(
            !scoping.delivered_evidence.is_empty(),
            "court {court} must name its delivered evidence"
        );
        if !scoping.is_full_spec_scale {
            assert!(!scoping.bound.is_empty(), "partial-scale court {court} must name its bound");
        }
        record
            .scoping
            .validate()
            .map_err(|err| format!("court {court} scoping invalid: {err:?}"))?;
    }

    ScopingRecord::refused_scope()
        .validate()
        .map_err(|err| format!("refusal disclosure must itself validate: {err:?}"))?;

    // Subject honesty: the default run executed the synthetic reference
    // kernel and must say so, not claim a compiled external SUT.
    assert!(matches!(
        bundle.execution_subject_mode,
        ExecutionSubjectMode::SyntheticReferenceKernel { .. }
    ));

    Ok(())
}

/// Cassette law V2 (DoD 6): a sealed `ExploitCassette` reproduces its exact
/// violation on a fresh defective kernel, a single tampered frame breaks the
/// BLAKE3 seal into `CassetteReplayMismatch`, and the same cassette returns
/// `reproduced = false` against a healthy kernel instead of a fake pass.
#[test]
fn cassette_replay_mismatch_on_tamper_and_reproduced_false_on_healthy_kernel(
) -> Result<(), Box<dyn Error>> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);
    let bundle = RigPipelineBuilder::new(admitted.clone()).execute(&mut kernel)?;
    assert!(!bundle.adversarial_report.cassettes.is_empty());
    verify_sovereign_bundle(&bundle)?;

    let monitor = GraphLawMonitor::compile(&admitted);
    let cassette = bundle
        .adversarial_report
        .cassettes
        .first()
        .ok_or("expected at least one sealed cassette")?
        .clone();
    assert!(cassette.verify_digest());

    // Cold replay against a fresh defective kernel reproduces.
    let mut defective = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);
    let reproduced = replay_cassette(&cassette, &mut defective, &monitor)?;
    assert!(
        reproduced.reproduced,
        "defective replay must reproduce: {}",
        reproduced.violation_summary
    );

    // One flipped frame value breaks the seal: typed mismatch, never a pass.
    let mut tampered = cassette.clone();
    let frame = tampered.frames.first_mut().ok_or("cassette must carry replay frames")?;
    frame.primary_sensor += 1.0;
    assert!(!tampered.verify_digest(), "tampered frames must break the BLAKE3 seal");
    let mut fresh = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);
    assert!(matches!(
        replay_cassette(&tampered, &mut fresh, &monitor),
        Err(RigError::CassetteReplayMismatch { .. })
    ));

    // Healthy kernel: the same frames do not reproduce the violation.
    let mut healthy = FlightControlKernel::new();
    let miss = replay_cassette(&cassette, &mut healthy, &monitor)?;
    assert!(
        !miss.reproduced,
        "healthy replay must return reproduced=false, got: {}",
        miss.violation_summary
    );

    Ok(())
}

/// Determinism V2: identical manifest + identical deterministic seed on two
/// fresh kernels produce a byte-identical dossier (equal bundles, equal TOML,
/// equal sealed wire), with the seed capped below `Alive` and zero JSON in
/// the canonical serialization.
#[test]
fn deterministic_seed_yields_byte_identical_dossiers_with_zero_json() -> Result<(), Box<dyn Error>>
{
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let seed = [0x5A_u8; SEED_LEN];

    let mut kernel_a = ReactorTripKernel::new();
    let run_a = RigPipelineBuilder::new(admitted.clone())
        .with_deterministic_test_seed(seed)
        .execute(&mut kernel_a)?;
    let mut kernel_b = ReactorTripKernel::new();
    let run_b = RigPipelineBuilder::new(admitted)
        .with_deterministic_test_seed(seed)
        .execute(&mut kernel_b)?;

    verify_sovereign_bundle(&run_a)?;
    verify_sovereign_bundle(&run_b)?;
    assert_eq!(run_a, run_b, "same inputs must yield a byte-identical bundle");
    assert_eq!(run_a.dossier_merkle_root_hex, run_b.dossier_merkle_root_hex);
    assert_eq!(run_a.sealed_dossier_wire_hex, run_b.sealed_dossier_wire_hex);
    assert_eq!(run_a.ctrt_records_hex, run_b.ctrt_records_hex);
    assert_eq!(
        run_a.standing,
        GallStanding::PartialAlive,
        "deterministic test seed must cap standing below Alive"
    );

    let toml_a = run_a.to_toml_string()?;
    let toml_b = run_b.to_toml_string()?;
    assert_eq!(toml_a, toml_b, "canonical TOML must be byte-identical");
    let lowered = toml_a.to_lowercase();
    assert!(!lowered.contains("json"), "dossier plane must not reference json");
    assert!(!toml_a.contains('{'), "brace is a JSON object marker; canonical TOML has none");
    assert!(!toml_a.contains('}'), "brace is a JSON object marker; canonical TOML has none");

    Ok(())
}
