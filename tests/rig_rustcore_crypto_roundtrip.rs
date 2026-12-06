//! Rust Core cryptographic wire invariants (`ML-DSA-65` and `CNSA 2.0`
//! `ML-DSA-87`), key-custody standing enforcement, bit-flip tamper refusal,
//! and deterministic replay integration tests for [`SovereignDossierBundle`].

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

use std::error::Error;

use chicago_tdd_tools::ledger::receipt::{VerifiedCourtReceipt, COURT_RECORD_LEN};
use chicago_tdd_tools::ledger::signing::sealer::{
    alg_marker_ml_dsa_65, decode as decode_sealed_wire, verify_sealed, SealVerdict, FORMAT_VERSION,
    WIRE_LEN, WIRE_SIGNATURE_OFFSET,
};
use chicago_tdd_tools::ledger::signing::signer::{PUBLIC_KEY_LEN, SEED_LEN, SIGNATURE_LEN};
use chicago_tdd_tools::ledger::signing::subject::dossier_subject;
use chicago_tdd_tools::rig_compiler::digital_twin::{FlightControlKernel, ReactorTripKernel};
use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml,
};
use chicago_tdd_tools::rig_compiler::{
    verify_sovereign_bundle, ExternalSutKernel, GallStanding, KeyCustody, RigError, RigManifest,
    RigPipelineBuilder, RigVerdict, SealSuite, SovereignDossierBundle, CNSA2_PK_LEN, CNSA2_SIG_LEN,
    CNSA2_WIRE_LEN,
};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, MlDsa87, Signature as MlDsaSignature,
    VerifyingKey as MlDsaVerifyingKey,
};
use sha2::{Digest as _, Sha512};

const _: () = assert!(COURT_RECORD_LEN == 352);
const _: () = assert!(WIRE_LEN == 3399);
const _: () = assert!(WIRE_SIGNATURE_OFFSET + SIGNATURE_LEN == WIRE_LEN);
const _: () = assert!(PUBLIC_KEY_LEN == 1952);
const _: () = assert!(CNSA2_PK_LEN == 2592);
const _: () = assert!(CNSA2_SIG_LEN == 4627);
const _: () = assert!(CNSA2_WIRE_LEN == 4749);

const CNSA2_FORMAT_VERSION: u16 = 1;
const CNSA2_SUBJECT_DOMAIN: &[u8] = b"ctdd-cnsa2-subject-v1";
const CNSA2_SIGN_CONTEXT: &[u8] = b"chicago-cnsa2-dossier-v1";
const CNSA2_WIRE_SUBJECT_OFFSET: usize = 56;
const CNSA2_WIRE_VERSION_OFFSET: usize = 120;
const CNSA2_WIRE_SIG_OFFSET: usize = 122;

/// Executes a reference manifest and kernel into a sealed [`SovereignDossierBundle`].
fn build_bundle(
    manifest_toml: &str,
    kernel: &mut dyn ExternalSutKernel,
    deterministic_test_seed: Option<[u8; SEED_LEN]>,
) -> Result<SovereignDossierBundle, Box<dyn Error>> {
    let admitted = RigManifest::from_toml_str(manifest_toml)?;
    let builder = match deterministic_test_seed {
        Some(seed) => RigPipelineBuilder::new(admitted).with_deterministic_test_seed(seed),
        None => RigPipelineBuilder::new(admitted),
    };
    Ok(builder.execute(kernel)?)
}

/// Decodes a hex string, flips `mask` at `byte_idx`, and re-encodes as lowercase hex.
fn flip_hex_byte(hex_str: &str, byte_idx: usize, mask: u8) -> Result<String, Box<dyn Error>> {
    let mut bytes = hex::decode(hex_str)?;
    let len = bytes.len();
    let byte = bytes
        .get_mut(byte_idx)
        .ok_or_else(|| format!("byte index {byte_idx} out of bounds for buffer of {len} bytes"))?;
    *byte ^= mask;
    Ok(hex::encode(bytes))
}

/// Decodes and verifies every 352-byte `CTRT` record in `bundle`.
fn assert_ctrt_records_valid(bundle: &SovereignDossierBundle) -> Result<(), Box<dyn Error>> {
    assert_eq!(
        bundle.ctrt_record_count,
        bundle.ctrt_records_hex.len(),
        "declared ctrt_record_count must match ctrt_records_hex length"
    );
    assert!(!bundle.ctrt_records_hex.is_empty(), "bundle must contain at least one CTRT record");

    for (idx, record_hex) in bundle.ctrt_records_hex.iter().enumerate() {
        let bytes = hex::decode(record_hex)?;
        assert_eq!(bytes.len(), 352, "CTRT record {idx} must decode to exactly 352 bytes");
        assert_eq!(
            bytes.len(),
            COURT_RECORD_LEN,
            "CTRT record {idx} length must equal COURT_RECORD_LEN ({COURT_RECORD_LEN})"
        );
        let verified = VerifiedCourtReceipt::from_bytes_verified(&bytes)?;
        assert_eq!(
            verified.as_bytes().len(),
            COURT_RECORD_LEN,
            "verified CTRT record {idx} must re-encode to {COURT_RECORD_LEN} bytes"
        );
        assert_eq!(
            verified.as_bytes().as_slice(),
            bytes.as_slice(),
            "verified CTRT record {idx} bytes must round-trip identically"
        );
    }

    Ok(())
}

/// Verifies the 32-byte Merkle root, 3399-byte sealed envelope, and 1952-byte `ML-DSA-65` key.
fn assert_fips204_envelope_valid(
    bundle: &SovereignDossierBundle,
    root_arr: [u8; 32],
) -> Result<(), Box<dyn Error>> {
    assert_eq!(bundle.seal_suite, SealSuite::Fips204MlDsa65);

    let sealed_bytes = hex::decode(&bundle.sealed_dossier_wire_hex)?;
    assert_eq!(sealed_bytes.len(), 3399, "ML-DSA-65 wire must decode to exactly 3399 bytes");
    assert_eq!(sealed_bytes.len(), WIRE_LEN, "wire length must equal WIRE_LEN ({WIRE_LEN})");

    let sealed = decode_sealed_wire(&sealed_bytes).map_err(|err| {
        format!("decode_sealed_wire failed: expected {}, got {}", err.expected, err.actual)
    })?;
    assert_eq!(sealed.root, root_arr, "sealed envelope root must match dossier_merkle_root_hex");
    assert_eq!(
        sealed.envelope.format_version, FORMAT_VERSION,
        "sealed envelope format_version must equal FORMAT_VERSION"
    );
    assert_eq!(
        sealed.envelope.alg_marker,
        alg_marker_ml_dsa_65(),
        "sealed envelope alg_marker must identify ML-DSA-65"
    );
    assert_eq!(
        sealed.envelope.subject,
        dossier_subject(&sealed.root),
        "sealed envelope subject must match domain-separated dossier_subject(root)"
    );

    let pk_bytes = hex::decode(&bundle.sealing_public_key_hex)?;
    assert_eq!(pk_bytes.len(), 1952, "ML-DSA-65 public key must decode to exactly 1952 bytes");
    assert_eq!(pk_bytes.len(), PUBLIC_KEY_LEN);
    let pk_arr: [u8; PUBLIC_KEY_LEN] = pk_bytes
        .try_into()
        .map_err(|_| "failed converting 1952-byte ML-DSA-65 public key slice")?;

    assert_eq!(
        verify_sealed(&sealed, &pk_arr),
        SealVerdict::Valid,
        "verify_sealed must accept authentic ML-DSA-65 sealed dossier and public key"
    );
    Ok(())
}

/// Verifies the 32-byte Merkle root, 4749-byte `CNSA 2.0` envelope, and 2592-byte `ML-DSA-87` key.
fn assert_cnsa2_envelope_valid(
    bundle: &SovereignDossierBundle,
    root_arr: [u8; 32],
) -> Result<(), Box<dyn Error>> {
    assert_eq!(bundle.seal_suite, SealSuite::Cnsa2MlDsa87);

    let sealed_bytes = hex::decode(&bundle.sealed_dossier_wire_hex)?;
    assert_eq!(sealed_bytes.len(), 4749, "ML-DSA-87 wire must decode to exactly 4749 bytes");
    assert_eq!(sealed_bytes.len(), CNSA2_WIRE_LEN);

    let pk_bytes = hex::decode(&bundle.sealing_public_key_hex)?;
    assert_eq!(pk_bytes.len(), 2592, "ML-DSA-87 public key must decode to exactly 2592 bytes");
    assert_eq!(pk_bytes.len(), CNSA2_PK_LEN);

    let wire_root = sealed_bytes.get(0..32).ok_or("missing CNSA2 root")?;
    let wire_key_id = sealed_bytes.get(32..40).ok_or("missing CNSA2 key_id")?;
    let wire_alg = sealed_bytes.get(40..CNSA2_WIRE_SUBJECT_OFFSET).ok_or("missing CNSA2 alg")?;
    let wire_subject = sealed_bytes
        .get(CNSA2_WIRE_SUBJECT_OFFSET..CNSA2_WIRE_VERSION_OFFSET)
        .ok_or("missing CNSA2 subject")?;
    let ver_bytes = sealed_bytes
        .get(CNSA2_WIRE_VERSION_OFFSET..CNSA2_WIRE_SIG_OFFSET)
        .ok_or("missing CNSA2 version")?;
    let sig_slice = sealed_bytes
        .get(CNSA2_WIRE_SIG_OFFSET..CNSA2_WIRE_LEN)
        .ok_or("missing CNSA2 signature")?;

    assert_eq!(wire_root, root_arr.as_slice());
    let expected_key_id = blake3::hash(&pk_bytes);
    assert_eq!(wire_key_id, expected_key_id.as_bytes().get(..8).ok_or("missing key_id slice")?);
    assert_eq!(wire_alg, b"ML-DSA-87\0\0\0\0\0\0\0");

    let mut sha512 = Sha512::new();
    sha512.update(CNSA2_SUBJECT_DOMAIN);
    sha512.update(root_arr);
    let expected_subject = sha512.finalize();
    assert_eq!(wire_subject, expected_subject.as_slice());

    let version = u16::from_le_bytes(ver_bytes.try_into()?);
    assert_eq!(version, CNSA2_FORMAT_VERSION);

    let pk_enc = EncodedVerifyingKey::<MlDsa87>::try_from(pk_bytes.as_slice())
        .map_err(|_| "invalid ML-DSA-87 verifying key length")?;
    let vk = MlDsaVerifyingKey::<MlDsa87>::decode(&pk_enc);
    let sig_enc = EncodedSignature::<MlDsa87>::try_from(sig_slice)
        .map_err(|_| "invalid ML-DSA-87 signature length")?;
    let sig =
        MlDsaSignature::<MlDsa87>::decode(&sig_enc).ok_or("malformed ML-DSA-87 signature bytes")?;
    assert!(
        vk.verify_with_context(wire_subject, CNSA2_SIGN_CONTEXT, &sig),
        "ML-DSA-87 verify_with_context must accept authentic CNSA 2.0 signature"
    );

    Ok(())
}

/// Verifies every `CTRT` record, Merkle root, sealed wire envelope, and public key
/// in `bundle` against both `ML-DSA-65` and `CNSA 2.0` (`ML-DSA-87`) wire invariants.
fn assert_bundle_wire_invariants(bundle: &SovereignDossierBundle) -> Result<(), Box<dyn Error>> {
    assert_ctrt_records_valid(bundle)?;
    assert!(bundle.seal_verified, "bundle must report seal_verified == true");

    let root_bytes = hex::decode(&bundle.dossier_merkle_root_hex)?;
    assert_eq!(root_bytes.len(), 32, "dossier_merkle_root_hex must decode to exactly 32 bytes");
    let root_arr: [u8; 32] = root_bytes
        .try_into()
        .map_err(|_| "failed converting 32-byte dossier root slice")?;

    match bundle.seal_suite {
        SealSuite::Fips204MlDsa65 => assert_fips204_envelope_valid(bundle, root_arr)?,
        SealSuite::Cnsa2MlDsa87 => assert_cnsa2_envelope_valid(bundle, root_arr)?,
    }
    verify_sovereign_bundle(bundle)?;
    Ok(())
}

#[test]
fn ml_dsa_65_and_cnsa2_ml_dsa_87_roundtrip_and_toml_verify() -> Result<(), Box<dyn Error>> {
    let mut flight_kernel = FlightControlKernel::new();
    let flight_bundle = build_bundle(aerospace_flight_control_toml(), &mut flight_kernel, None)?;
    assert_eq!(flight_bundle.seal_suite, SealSuite::Fips204MlDsa65);
    assert_eq!(flight_bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(flight_bundle.verdict, RigVerdict::Pass);
    assert_eq!(flight_bundle.standing, GallStanding::Alive);
    assert_bundle_wire_invariants(&flight_bundle)?;

    let flight_toml = flight_bundle.to_toml_string()?;
    let reparsed_flight = SovereignDossierBundle::from_toml_str(&flight_toml)?;
    assert_eq!(reparsed_flight, flight_bundle);
    verify_sovereign_bundle(&reparsed_flight)?;

    let mut reactor_kernel = ReactorTripKernel::new();
    let reactor_bundle = build_bundle(naval_reactor_trip_toml(), &mut reactor_kernel, None)?;
    assert_eq!(reactor_bundle.seal_suite, SealSuite::Cnsa2MlDsa87);
    assert_eq!(reactor_bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(reactor_bundle.verdict, RigVerdict::Pass);
    assert_eq!(reactor_bundle.standing, GallStanding::Alive);
    assert_bundle_wire_invariants(&reactor_bundle)?;

    let reactor_toml = reactor_bundle.to_toml_string()?;
    let reparsed_reactor = SovereignDossierBundle::from_toml_str(&reactor_toml)?;
    assert_eq!(reparsed_reactor, reactor_bundle);
    verify_sovereign_bundle(&reparsed_reactor)?;

    Ok(())
}

#[test]
fn ephemeral_csprng_runs_produce_distinct_keys_and_alive_standing() -> Result<(), Box<dyn Error>> {
    let mut flight_a = FlightControlKernel::new();
    let bundle_a = build_bundle(aerospace_flight_control_toml(), &mut flight_a, None)?;
    let mut flight_b = FlightControlKernel::new();
    let bundle_b = build_bundle(aerospace_flight_control_toml(), &mut flight_b, None)?;

    assert_eq!(bundle_a.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(bundle_b.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(bundle_a.standing, GallStanding::Alive);
    assert_eq!(bundle_b.standing, GallStanding::Alive);
    assert_eq!(bundle_a.dossier_merkle_root_hex, bundle_b.dossier_merkle_root_hex);
    assert_ne!(bundle_a.sealing_public_key_hex, bundle_b.sealing_public_key_hex);
    assert_ne!(bundle_a.sealed_dossier_wire_hex, bundle_b.sealed_dossier_wire_hex);

    let mut naval_a = ReactorTripKernel::new();
    let naval_bundle_a = build_bundle(naval_reactor_trip_toml(), &mut naval_a, None)?;
    let mut naval_b = ReactorTripKernel::new();
    let naval_bundle_b = build_bundle(naval_reactor_trip_toml(), &mut naval_b, None)?;

    assert_eq!(naval_bundle_a.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(naval_bundle_b.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(naval_bundle_a.standing, GallStanding::Alive);
    assert_eq!(naval_bundle_b.standing, GallStanding::Alive);
    assert_eq!(naval_bundle_a.dossier_merkle_root_hex, naval_bundle_b.dossier_merkle_root_hex);
    assert_ne!(naval_bundle_a.sealing_public_key_hex, naval_bundle_b.sealing_public_key_hex);
    assert_ne!(naval_bundle_a.sealed_dossier_wire_hex, naval_bundle_b.sealed_dossier_wire_hex);

    Ok(())
}

#[test]
fn deterministic_test_seed_caps_standing_and_refuses_forged_alive() -> Result<(), Box<dyn Error>> {
    let seed = [0x42_u8; SEED_LEN];

    let mut flight_kernel = FlightControlKernel::new();
    let flight_bundle =
        build_bundle(aerospace_flight_control_toml(), &mut flight_kernel, Some(seed))?;
    assert_eq!(flight_bundle.key_custody, KeyCustody::DeterministicTestOnly);
    assert_eq!(flight_bundle.standing, GallStanding::PartialAlive);
    verify_sovereign_bundle(&flight_bundle)?;

    let mut forged_flight = flight_bundle;
    forged_flight.standing = GallStanding::Alive;
    assert!(
        matches!(verify_sovereign_bundle(&forged_flight), Err(RigError::KeyCustodyViolation(_))),
        "DeterministicTestOnly ML-DSA-65 bundle claiming Alive must be refused"
    );

    let mut naval_kernel = ReactorTripKernel::new();
    let naval_bundle = build_bundle(naval_reactor_trip_toml(), &mut naval_kernel, Some(seed))?;
    assert_eq!(naval_bundle.key_custody, KeyCustody::DeterministicTestOnly);
    assert_eq!(naval_bundle.standing, GallStanding::PartialAlive);
    verify_sovereign_bundle(&naval_bundle)?;

    let mut forged_naval = naval_bundle;
    forged_naval.standing = GallStanding::Alive;
    assert!(
        matches!(verify_sovereign_bundle(&forged_naval), Err(RigError::KeyCustodyViolation(_))),
        "DeterministicTestOnly ML-DSA-87 bundle claiming Alive must be refused"
    );

    for bad_seed in [[0x00_u8; SEED_LEN], [0xFF_u8; SEED_LEN]] {
        let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let mut kernel = FlightControlKernel::new();
        let res = RigPipelineBuilder::new(admitted)
            .with_deterministic_test_seed(bad_seed)
            .execute(&mut kernel);
        assert!(
            matches!(res, Err(RigError::KeyCustodyViolation(_))),
            "degenerate deterministic test seed must fail with KeyCustodyViolation"
        );
    }

    Ok(())
}

#[test]
fn bit_flip_any_byte_in_ctrt_record_fails_closed() -> Result<(), Box<dyn Error>> {
    let mut kernel = FlightControlKernel::new();
    let bundle = build_bundle(aerospace_flight_control_toml(), &mut kernel, None)?;
    verify_sovereign_bundle(&bundle)?;

    let last_idx = bundle
        .ctrt_records_hex
        .len()
        .checked_sub(1)
        .ok_or("bundle must have at least one CTRT record")?;

    for record_idx in [0_usize, last_idx] {
        let original_hex = bundle
            .ctrt_records_hex
            .get(record_idx)
            .ok_or("CTRT record index out of bounds")?;

        for byte_idx in 0..COURT_RECORD_LEN {
            let mut tampered = bundle.clone();
            let slot = tampered
                .ctrt_records_hex
                .get_mut(record_idx)
                .ok_or("tampered CTRT record index out of bounds")?;
            *slot = flip_hex_byte(original_hex, byte_idx, 0x01)?;

            let result = verify_sovereign_bundle(&tampered);
            assert!(
                result.is_err(),
                "bit-flip in CTRT record {record_idx} at byte {byte_idx} must fail closed"
            );
        }
    }

    let mut truncated_record = bundle.clone();
    if let Some(first) = truncated_record.ctrt_records_hex.first_mut() {
        let mut bytes = hex::decode(first.as_str())?;
        bytes.pop();
        *first = hex::encode(bytes);
    }
    assert!(
        matches!(verify_sovereign_bundle(&truncated_record), Err(RigError::LedgerFailure(_))),
        "351-byte CTRT record must fail closed with LedgerFailure"
    );

    let mut bad_hex_record = bundle;
    if let Some(first) = bad_hex_record.ctrt_records_hex.first_mut() {
        *first = String::from("zzzz");
    }
    assert!(
        matches!(verify_sovereign_bundle(&bad_hex_record), Err(RigError::LedgerFailure(_))),
        "non-hex CTRT record must fail closed with LedgerFailure"
    );

    Ok(())
}

/// Asserts that flipping any byte of `dossier_merkle_root_hex` fails closed.
fn assert_merkle_root_bit_flips_fail_closed(
    manifest_toml: &str,
    kernel: &mut dyn ExternalSutKernel,
) -> Result<(), Box<dyn Error>> {
    let bundle = build_bundle(manifest_toml, kernel, None)?;
    verify_sovereign_bundle(&bundle)?;

    let root_len = hex::decode(&bundle.dossier_merkle_root_hex)?.len();
    assert_eq!(root_len, 32, "dossier Merkle root must be 32 bytes");

    for byte_idx in 0..root_len {
        let mut tampered = bundle.clone();
        tampered.dossier_merkle_root_hex =
            flip_hex_byte(&bundle.dossier_merkle_root_hex, byte_idx, 0x01)?;

        let result = verify_sovereign_bundle(&tampered);
        assert!(
            matches!(result, Err(RigError::VerificationFailed(_))),
            "bit-flip in dossier_merkle_root_hex at byte {byte_idx} must fail closed with VerificationFailed"
        );
    }

    Ok(())
}

#[test]
fn bit_flip_any_byte_in_dossier_merkle_root_fails_closed() -> Result<(), Box<dyn Error>> {
    let mut flight_kernel = FlightControlKernel::new();
    assert_merkle_root_bit_flips_fail_closed(aerospace_flight_control_toml(), &mut flight_kernel)?;

    let mut reactor_kernel = ReactorTripKernel::new();
    assert_merkle_root_bit_flips_fail_closed(naval_reactor_trip_toml(), &mut reactor_kernel)?;

    Ok(())
}

#[test]
fn bit_flip_any_byte_in_mldsa65_wire_and_public_key_fails_closed() -> Result<(), Box<dyn Error>> {
    let mut kernel = FlightControlKernel::new();
    let bundle = build_bundle(aerospace_flight_control_toml(), &mut kernel, None)?;
    verify_sovereign_bundle(&bundle)?;

    for byte_idx in 0..WIRE_LEN {
        let mut tampered = bundle.clone();
        tampered.sealed_dossier_wire_hex =
            flip_hex_byte(&bundle.sealed_dossier_wire_hex, byte_idx, 0x01)?;

        let region = if byte_idx < WIRE_SIGNATURE_OFFSET { "envelope" } else { "signature" };
        assert!(
            verify_sovereign_bundle(&tampered).is_err(),
            "bit-flip in ML-DSA-65 wire {region} at byte {byte_idx} must fail closed"
        );
    }

    for byte_idx in 0..PUBLIC_KEY_LEN {
        let mut tampered = bundle.clone();
        tampered.sealing_public_key_hex =
            flip_hex_byte(&bundle.sealing_public_key_hex, byte_idx, 0x01)?;

        assert!(
            matches!(verify_sovereign_bundle(&tampered), Err(RigError::SealFailure(_))),
            "bit-flip in ML-DSA-65 public key at byte {byte_idx} must fail closed with SealFailure"
        );
    }

    let raw_wire = hex::decode(&bundle.sealed_dossier_wire_hex)?;
    let mut short_wire = raw_wire.clone();
    short_wire.pop();
    let mut tampered_short_wire = bundle.clone();
    tampered_short_wire.sealed_dossier_wire_hex = hex::encode(short_wire);
    assert!(matches!(verify_sovereign_bundle(&tampered_short_wire), Err(RigError::SealFailure(_))));

    let mut long_wire = raw_wire;
    long_wire.push(0x00);
    let mut tampered_long_wire = bundle.clone();
    tampered_long_wire.sealed_dossier_wire_hex = hex::encode(long_wire);
    assert!(matches!(verify_sovereign_bundle(&tampered_long_wire), Err(RigError::SealFailure(_))));

    let raw_pk = hex::decode(&bundle.sealing_public_key_hex)?;
    let mut short_pk = raw_pk.clone();
    short_pk.pop();
    let mut tampered_short_pk = bundle.clone();
    tampered_short_pk.sealing_public_key_hex = hex::encode(short_pk);
    assert!(matches!(verify_sovereign_bundle(&tampered_short_pk), Err(RigError::SealFailure(_))));

    let mut long_pk = raw_pk;
    long_pk.push(0x00);
    let mut tampered_long_pk = bundle;
    tampered_long_pk.sealing_public_key_hex = hex::encode(long_pk);
    assert!(matches!(verify_sovereign_bundle(&tampered_long_pk), Err(RigError::SealFailure(_))));

    Ok(())
}

#[test]
fn bit_flip_any_byte_in_cnsa2_mldsa87_wire_and_public_key_fails_closed(
) -> Result<(), Box<dyn Error>> {
    let mut kernel = ReactorTripKernel::new();
    let bundle = build_bundle(naval_reactor_trip_toml(), &mut kernel, None)?;
    verify_sovereign_bundle(&bundle)?;

    for byte_idx in 0..CNSA2_WIRE_LEN {
        let mut tampered = bundle.clone();
        tampered.sealed_dossier_wire_hex =
            flip_hex_byte(&bundle.sealed_dossier_wire_hex, byte_idx, 0x01)?;

        let region = if byte_idx < CNSA2_WIRE_SIG_OFFSET { "envelope" } else { "signature" };
        assert!(
            verify_sovereign_bundle(&tampered).is_err(),
            "bit-flip in CNSA 2.0 ML-DSA-87 wire {region} at byte {byte_idx} must fail closed"
        );
    }

    for byte_idx in 0..CNSA2_PK_LEN {
        let mut tampered = bundle.clone();
        tampered.sealing_public_key_hex =
            flip_hex_byte(&bundle.sealing_public_key_hex, byte_idx, 0x01)?;

        assert!(
            matches!(verify_sovereign_bundle(&tampered), Err(RigError::SealFailure(_))),
            "bit-flip in ML-DSA-87 public key at byte {byte_idx} must fail closed with SealFailure"
        );
    }

    let raw_wire = hex::decode(&bundle.sealed_dossier_wire_hex)?;
    let mut short_wire = raw_wire.clone();
    short_wire.pop();
    let mut tampered_short_wire = bundle.clone();
    tampered_short_wire.sealed_dossier_wire_hex = hex::encode(short_wire);
    assert!(matches!(verify_sovereign_bundle(&tampered_short_wire), Err(RigError::SealFailure(_))));

    let mut long_wire = raw_wire;
    long_wire.push(0x00);
    let mut tampered_long_wire = bundle.clone();
    tampered_long_wire.sealed_dossier_wire_hex = hex::encode(long_wire);
    assert!(matches!(verify_sovereign_bundle(&tampered_long_wire), Err(RigError::SealFailure(_))));

    let raw_pk = hex::decode(&bundle.sealing_public_key_hex)?;
    let mut short_pk = raw_pk.clone();
    short_pk.pop();
    let mut tampered_short_pk = bundle.clone();
    tampered_short_pk.sealing_public_key_hex = hex::encode(short_pk);
    assert!(matches!(verify_sovereign_bundle(&tampered_short_pk), Err(RigError::SealFailure(_))));

    let mut long_pk = raw_pk;
    long_pk.push(0x00);
    let mut tampered_long_pk = bundle.clone();
    tampered_long_pk.sealing_public_key_hex = hex::encode(long_pk);
    assert!(matches!(verify_sovereign_bundle(&tampered_long_pk), Err(RigError::SealFailure(_))));

    let mut downgraded_suite = bundle;
    downgraded_suite.seal_suite = SealSuite::Fips204MlDsa65;
    assert!(matches!(verify_sovereign_bundle(&downgraded_suite), Err(RigError::SealFailure(_))));

    Ok(())
}

#[test]
fn truncating_ctrt_records_causes_merkle_root_mismatch_and_refusal() -> Result<(), Box<dyn Error>> {
    let mut kernel = ReactorTripKernel::new();
    let bundle = build_bundle(naval_reactor_trip_toml(), &mut kernel, None)?;
    verify_sovereign_bundle(&bundle)?;

    assert!(
        bundle.ctrt_records_hex.len() >= 2,
        "reference bundle must contain multiple CTRT records to test 1-record truncation"
    );

    let mut drop_tail_adjusted = bundle.clone();
    drop_tail_adjusted.ctrt_records_hex.pop();
    drop_tail_adjusted.ctrt_record_count = drop_tail_adjusted.ctrt_records_hex.len();
    match verify_sovereign_bundle(&drop_tail_adjusted) {
        Err(RigError::VerificationFailed(msg)) => {
            assert!(msg.contains("dossier Merkle root mismatch"), "got: {msg}");
        }
        other => {
            return Err(format!("expected VerificationFailed(Merkle root), got: {other:?}").into());
        }
    }

    let mut drop_head_adjusted = bundle.clone();
    drop_head_adjusted.ctrt_records_hex.remove(0);
    drop_head_adjusted.ctrt_record_count = drop_head_adjusted.ctrt_records_hex.len();
    match verify_sovereign_bundle(&drop_head_adjusted) {
        Err(RigError::VerificationFailed(msg)) => {
            assert!(msg.contains("dossier Merkle root mismatch"), "got: {msg}");
        }
        other => {
            return Err(format!("expected VerificationFailed(Merkle root), got: {other:?}").into());
        }
    }

    let mut drop_unadjusted = bundle.clone();
    drop_unadjusted.ctrt_records_hex.pop();
    match verify_sovereign_bundle(&drop_unadjusted) {
        Err(RigError::VerificationFailed(msg)) => {
            assert!(msg.contains("ctrt_record_count mismatch"), "got: {msg}");
        }
        other => {
            return Err(
                format!("expected VerificationFailed(count mismatch), got: {other:?}").into()
            );
        }
    }

    let mut empty = bundle;
    empty.ctrt_records_hex.clear();
    empty.ctrt_record_count = 0;
    assert!(matches!(verify_sovereign_bundle(&empty), Err(RigError::LedgerFailure(_))));

    Ok(())
}

/// Verifies deterministic replay under `seed_a` and key separation against `seed_b`.
fn assert_deterministic_replay_and_key_separation(
    manifest_toml: &str,
    kernel_first: &mut dyn ExternalSutKernel,
    kernel_second: &mut dyn ExternalSutKernel,
    kernel_other: &mut dyn ExternalSutKernel,
) -> Result<(), Box<dyn Error>> {
    let seed_a = [0x42_u8; SEED_LEN];
    let seed_b = [0x99_u8; SEED_LEN];

    let bundle_first = build_bundle(manifest_toml, kernel_first, Some(seed_a))?;
    let bundle_second = build_bundle(manifest_toml, kernel_second, Some(seed_a))?;
    let bundle_other = build_bundle(manifest_toml, kernel_other, Some(seed_b))?;
    verify_sovereign_bundle(&bundle_other)?;

    assert_eq!(bundle_first.ctrt_records_hex, bundle_second.ctrt_records_hex);
    assert_eq!(bundle_first.dossier_merkle_root_hex, bundle_second.dossier_merkle_root_hex);
    assert_eq!(bundle_first.sealing_public_key_hex, bundle_second.sealing_public_key_hex);
    assert_eq!(bundle_first.sealed_dossier_wire_hex, bundle_second.sealed_dossier_wire_hex);

    assert_eq!(bundle_first.dossier_merkle_root_hex, bundle_other.dossier_merkle_root_hex);
    assert_ne!(bundle_first.sealing_public_key_hex, bundle_other.sealing_public_key_hex);
    assert_ne!(bundle_first.sealed_dossier_wire_hex, bundle_other.sealed_dossier_wire_hex);

    let mut swapped_pk = bundle_first;
    swapped_pk.sealing_public_key_hex = bundle_other.sealing_public_key_hex;
    assert!(matches!(verify_sovereign_bundle(&swapped_pk), Err(RigError::SealFailure(_))));

    Ok(())
}

#[test]
fn deterministic_replay_and_key_separation_across_seeds() -> Result<(), Box<dyn Error>> {
    let mut flight_first = FlightControlKernel::new();
    let mut flight_second = FlightControlKernel::new();
    let mut flight_other = FlightControlKernel::new();
    assert_deterministic_replay_and_key_separation(
        aerospace_flight_control_toml(),
        &mut flight_first,
        &mut flight_second,
        &mut flight_other,
    )?;

    let mut reactor_first = ReactorTripKernel::new();
    let mut reactor_second = ReactorTripKernel::new();
    let mut reactor_other = ReactorTripKernel::new();
    assert_deterministic_replay_and_key_separation(
        naval_reactor_trip_toml(),
        &mut reactor_first,
        &mut reactor_second,
        &mut reactor_other,
    )?;

    Ok(())
}

// ─── R3 rustcore-attestation: wire law, independent replay, KAT, codebook ────

use std::collections::BTreeMap;

use chicago_tdd_tools::ledger::receipt::{
    ChainedCourtReceipt, CHAIN_HASH_LEN, COURT_RECEIPT_V1_LEN,
};
use chicago_tdd_tools::rig_compiler::adversarial::{
    actuator_write_gate, verdict_codeword_min_distance, ActuatorVerdict, VerdictIntegrity,
    VerdictWord, MIN_VERDICT_HAMMING_DISTANCE,
};
use chicago_tdd_tools::rig_compiler::DualRailVerdict;

/// Absolute byte offsets within a 352-byte `CTRT` record (header is 16,
/// body fields start at `HEADER_LEN`).
const R_MAGIC: usize = 0;
const R_VERSION: usize = 4;
const R_FLAGS: usize = 6;
const R_RESERVED: usize = 7;
const R_BODY_LEN: usize = 8;
const R_PARENT: usize = 56;
const R_TIMESTAMP_MS: usize = 88;
const R_WALL_MS: usize = 112;
const R_NAME: usize = 220;
const R_NAME_END: usize = 304;
/// Chain-hash content end: the hash covers bytes [0..304] (header + body
/// fields incl. the name); the 16-byte zero trailer is excluded (see
/// `chain_hash_for` / `Blake3ReceiptEntry::content_bytes`).
const R_HASHED: usize = 304;
const R_CHAIN: usize = 320;

/// BLAKE3 over `parent || content` via the streaming `Hasher` API.
fn blake3_fold(parent: &[u8], content: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(parent);
    h.update(content);
    *h.finalize().as_bytes()
}

/// Domain-separated P13 Merkle leaf: `BLAKE3(0x00 ‖ "P13-LEAF" ‖ 0x00 ‖
/// u32::LE(len) ‖ court_id ‖ head)` (independent reimplementation of the
/// documented construction from `src/ledger/proof.rs`).
fn r3_leaf_hash(court_id: &str, head: &[u8; 32]) -> [u8; 32] {
    assert!(court_id.len() <= 84, "court id must fit NAME_MAX");
    let mut h = blake3::Hasher::new();
    h.update(&[0x00]);
    h.update(b"P13-LEAF");
    h.update(&[0x00]);
    h.update(&u32::try_from(court_id.len()).unwrap_or_default().to_le_bytes());
    h.update(court_id.as_bytes());
    h.update(head);
    *h.finalize().as_bytes()
}

/// Domain-separated P13 Merkle internal node.
fn r3_node_hash(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&[0x00]);
    h.update(b"P13-NODE");
    h.update(&[0x00]);
    h.update(left);
    h.update(right);
    *h.finalize().as_bytes()
}

/// Merkle root with odd last node PROMOTED unchanged to the next level.
fn r3_merkle_root(mut level: Vec<[u8; 32]>) -> [u8; 32] {
    assert!(!level.is_empty(), "merkle level must be non-empty");
    while level.len() > 1 {
        let promoted = (level.len() % 2 == 1).then(|| level[level.len() - 1]);
        let mut next = Vec::new();
        for chunk in level.chunks_exact(2) {
            next.push(r3_node_hash(&chunk[0], &chunk[1]));
        }
        if let Some(p) = promoted {
            next.push(p);
        }
        level = next;
    }
    level[0]
}

/// The court id carried in a `CTRT` record's NUL-terminated name field.
fn rt_court_id(rec: &[u8]) -> Result<String, Box<dyn Error>> {
    let field = rec.get(R_NAME..R_NAME_END).ok_or("name field out of range")?;
    let end = field
        .iter()
        .position(|&b| b == 0)
        .ok_or("court id name field is not NUL-terminated")?;
    String::from_utf8(field[..end].to_vec())
        .map_err(|err| format!("court id is not valid UTF-8: {err}").into())
}

/// Asserts the 352-byte record layout law: magic, version, flags, reserved,
/// body length, chain-hash suffix, and the 320 + 32 decomposition.
fn assert_ctrt_layout(bytes: &[u8], idx: usize) -> Result<(), Box<dyn Error>> {
    assert_eq!(bytes.len(), COURT_RECORD_LEN, "record {idx} must be 352 bytes");
    assert_eq!(bytes.get(R_MAGIC..R_MAGIC + 4).ok_or("magic out of range")?, b"CTRT");
    assert_eq!(
        u16::from_le_bytes(bytes.get(R_VERSION..R_VERSION + 2).ok_or("version oor")?.try_into()?),
        1_u16,
        "record {idx} version"
    );
    assert_eq!(
        bytes.get(R_FLAGS).copied().ok_or("flags oor")? & !0x03,
        0_u8,
        "record {idx} unknown flag bits"
    );
    assert_eq!(bytes.get(R_RESERVED).copied().ok_or("reserved oor")?, 0_u8);
    assert_eq!(
        u64::from_le_bytes(
            bytes.get(R_BODY_LEN..R_BODY_LEN + 8).ok_or("body_len oor")?.try_into()?
        ),
        304_u64,
        "record {idx} body length must be 304"
    );
    assert_eq!(
        COURT_RECEIPT_V1_LEN + CHAIN_HASH_LEN,
        COURT_RECORD_LEN,
        "wire law: 320-byte body + 32-byte chain == 352"
    );
    Ok(())
}

#[test]
fn ctrt_wire_layout_is_320_body_plus_32_chain_with_exact_type_sizes() -> Result<(), Box<dyn Error>>
{
    const _: () = assert!(COURT_RECORD_LEN == 352);
    const _: () = assert!(COURT_RECEIPT_V1_LEN == 320);
    const _: () = assert!(CHAIN_HASH_LEN == 32);
    // Wire record: 320 body + 32 chain. In-memory type: parent (32) +
    // content (320) + chain (32) = 384; both pinned so any layout drift is
    // a compile/run-visible event.
    const _: () = assert!(std::mem::size_of::<ChainedCourtReceipt>() == 32 + 320 + 32);

    let mut kernel = FlightControlKernel::new();
    let bundle = build_bundle(aerospace_flight_control_toml(), &mut kernel, None)?;
    for (idx, record_hex) in bundle.ctrt_records_hex.iter().enumerate() {
        let bytes = hex::decode(record_hex)?;
        assert_ctrt_layout(&bytes, idx)?;
    }
    Ok(())
}

#[test]
fn independent_replay_of_every_ctrt_reconstructs_exact_merkle_dossier_root(
) -> Result<(), Box<dyn Error>> {
    // PIPELINE-KAT discipline: this replay reimplements the documented
    // chain/fold/leaf/node constructions from raw public bytes with the
    // `blake3` crate only — no `ledger` types are called on the verify path.
    for (manifest, use_reactor) in
        [(aerospace_flight_control_toml(), false), (naval_reactor_trip_toml(), true)]
    {
        let bundle = if use_reactor {
            build_bundle(manifest, &mut ReactorTripKernel::new(), None)?
        } else {
            build_bundle(manifest, &mut FlightControlKernel::new(), None)?
        };
        let mut heads: BTreeMap<String, [u8; 32]> = BTreeMap::new();
        for (idx, record_hex) in bundle.ctrt_records_hex.iter().enumerate() {
            let rec = hex::decode(record_hex)?;
            assert_ctrt_layout(&rec, idx)?;
            let parent: [u8; 32] =
                rec.get(R_PARENT..R_PARENT + 32).ok_or("parent oor")?.try_into()?;
            let content = rec.get(..R_HASHED).ok_or("hashed content oor")?;
            let stored: [u8; 32] = rec.get(R_CHAIN..R_CHAIN + 32).ok_or("chain oor")?.try_into()?;
            // KAT: stored chain hash == BLAKE3(parent ‖ record[0..304]).
            let via_hasher = blake3_fold(&parent, content);
            let mut joined = Vec::with_capacity(32 + R_HASHED);
            joined.extend_from_slice(&parent);
            joined.extend_from_slice(content);
            let via_oneshot = *blake3::hash(&joined).as_bytes();
            assert_eq!(via_hasher, stored, "record {idx}: stored chain hash KAT");
            assert_eq!(via_oneshot, stored, "record {idx}: one-shot BLAKE3 agrees");
            // Fold: head <- BLAKE3(head ‖ stored), genesis parent all-zero.
            let head = heads.entry(rt_court_id(&rec)?).or_insert([0_u8; 32]);
            assert_eq!(
                parent, *head,
                "record {idx}: parent_receipt_hash must equal the court's current head"
            );
            *head = blake3_fold(head, &stored);
        }
        let mut leaves: Vec<(String, [u8; 32])> =
            heads.iter().map(|(id, head)| (id.clone(), r3_leaf_hash(id, head))).collect();
        leaves.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let root = r3_merkle_root(leaves.into_iter().map(|(_, leaf)| leaf).collect());
        assert_eq!(
            hex::encode(root),
            bundle.dossier_merkle_root_hex,
            "independent replay must reconstruct the exact dossier Merkle root"
        );
        let sealed = hex::decode(&bundle.sealed_dossier_wire_hex)?;
        assert_eq!(
            sealed.get(..32).ok_or("sealed root oor")?,
            root.as_slice(),
            "sealed wire root must bind the independently replayed dossier root"
        );
    }
    Ok(())
}

#[test]
fn ctrt_chain_hash_region_every_single_bit_flip_rejected() -> Result<(), Box<dyn Error>> {
    let mut kernel = FlightControlKernel::new();
    let bundle = build_bundle(aerospace_flight_control_toml(), &mut kernel, None)?;
    verify_sovereign_bundle(&bundle)?;
    let original_hex = bundle
        .ctrt_records_hex
        .first()
        .ok_or("bundle must contain a CTRT record")?
        .clone();
    let mut flips = 0_u64;
    for byte_idx in R_CHAIN..COURT_RECORD_LEN {
        for bit in 0..8_u8 {
            let mut tampered = bundle.clone();
            let slot = tampered.ctrt_records_hex.first_mut().ok_or("record slot oor")?;
            *slot = flip_hex_byte(&original_hex, byte_idx, 1_u8 << bit)?;
            assert!(
                verify_sovereign_bundle(&tampered).is_err(),
                "chain-hash bit flip byte {byte_idx} bit {bit} must be rejected"
            );
            flips += 1;
        }
    }
    assert_eq!(flips, 256, "every bit of the 32-byte chain hash must be exercised");
    Ok(())
}

#[test]
fn ctrt_record_zero_both_edge_bits_of_every_byte_rejected() -> Result<(), Box<dyn Error>> {
    let mut kernel = FlightControlKernel::new();
    let bundle = build_bundle(aerospace_flight_control_toml(), &mut kernel, None)?;
    verify_sovereign_bundle(&bundle)?;
    let original_hex = bundle
        .ctrt_records_hex
        .first()
        .ok_or("bundle must contain a CTRT record")?
        .clone();
    let mut flips = 0_u64;
    for byte_idx in 0..COURT_RECORD_LEN {
        for mask in [0x01_u8, 0x80_u8] {
            let mut tampered = bundle.clone();
            let slot = tampered.ctrt_records_hex.first_mut().ok_or("record slot oor")?;
            *slot = flip_hex_byte(&original_hex, byte_idx, mask)?;
            assert!(
                verify_sovereign_bundle(&tampered).is_err(),
                "CTRT edge-bit flip (mask {mask:#x}) at byte {byte_idx} must be rejected"
            );
            flips += 1;
        }
    }
    assert_eq!(flips, 704, "352 bytes x 2 edge bits must be exercised");
    Ok(())
}

#[test]
fn mldsa65_signature_and_public_key_high_edge_bit_flips_rejected() -> Result<(), Box<dyn Error>> {
    let mut kernel = FlightControlKernel::new();
    let bundle = build_bundle(aerospace_flight_control_toml(), &mut kernel, None)?;
    verify_sovereign_bundle(&bundle)?;
    for byte_idx in WIRE_SIGNATURE_OFFSET..WIRE_LEN {
        let mut tampered = bundle.clone();
        tampered.sealed_dossier_wire_hex =
            flip_hex_byte(&bundle.sealed_dossier_wire_hex, byte_idx, 0x80)?;
        assert!(
            verify_sovereign_bundle(&tampered).is_err(),
            "ML-DSA-65 signature high-edge bit flip at byte {byte_idx} must be rejected"
        );
    }
    for byte_idx in 0..PUBLIC_KEY_LEN {
        let mut tampered = bundle.clone();
        tampered.sealing_public_key_hex =
            flip_hex_byte(&bundle.sealing_public_key_hex, byte_idx, 0x80)?;
        assert!(
            matches!(verify_sovereign_bundle(&tampered), Err(RigError::SealFailure(_))),
            "ML-DSA-65 public key high-edge bit flip at byte {byte_idx} must be SealFailure"
        );
    }
    Ok(())
}

#[test]
fn deterministic_ctrt_replay_carries_no_wall_clock_and_verifies_clock_free(
) -> Result<(), Box<dyn Error>> {
    let seed = [0x5A_u8; SEED_LEN];
    let bundle_a =
        build_bundle(aerospace_flight_control_toml(), &mut FlightControlKernel::new(), Some(seed))?;
    let bundle_b =
        build_bundle(aerospace_flight_control_toml(), &mut FlightControlKernel::new(), Some(seed))?;
    assert_eq!(bundle_a.ctrt_records_hex, bundle_b.ctrt_records_hex);
    // Explicit byte-level pin: the timestamp_ms / wall_ms slots are part of
    // the byte-identical replay, so verification can never depend on when
    // the run executed (2077 air-gapped capsule law).
    for (idx, rec_hex) in bundle_a.ctrt_records_hex.iter().enumerate() {
        let rec_a = hex::decode(rec_hex)?;
        let rec_b = hex::decode(bundle_b.ctrt_records_hex.get(idx).ok_or("record oor")?)?;
        assert_eq!(
            rec_a.get(R_TIMESTAMP_MS..R_TIMESTAMP_MS + 8).ok_or("ts oor")?,
            rec_b.get(R_TIMESTAMP_MS..R_TIMESTAMP_MS + 8).ok_or("ts oor")?,
            "record {idx}: timestamp_ms slot must be deterministic (no wall-clock)"
        );
        assert_eq!(
            rec_a.get(R_WALL_MS..R_WALL_MS + 8).ok_or("wall oor")?,
            rec_b.get(R_WALL_MS..R_WALL_MS + 8).ok_or("wall oor")?,
            "record {idx}: wall_ms slot must be deterministic (no wall-clock)"
        );
    }
    // Verification itself is a pure function of the bundle: repeat runs and
    // a TOML round-trip all verify identically with no ambient state.
    verify_sovereign_bundle(&bundle_a)?;
    verify_sovereign_bundle(&bundle_a)?;
    let toml_str = bundle_a.to_toml_string()?;
    let reparsed = SovereignDossierBundle::from_toml_str(&toml_str)?;
    verify_sovereign_bundle(&reparsed)?;
    Ok(())
}

#[test]
fn dual_rail_verdict_codebook_pairwise_distance_and_complement_parity_law() {
    let codebook = [
        ("pass", DualRailVerdict::encode(RigVerdict::Pass)),
        ("fail", DualRailVerdict::encode(RigVerdict::Fail)),
        ("refused", DualRailVerdict::encode(RigVerdict::Refused)),
        ("scram", DualRailVerdict::scram_tombstoned()),
    ];
    // Complement parity law: W ⊕ !W == u64::MAX on every codeword.
    for (name, word) in &codebook {
        assert_eq!(
            word.rail_pos ^ word.rail_neg,
            u64::MAX,
            "{name}: dual-rail complement parity law"
        );
    }
    // Pairwise Hamming distance >= 16 across all 6 pairs (spec law §2.2.3).
    for (i, (ni, wi)) in codebook.iter().enumerate() {
        for (nj, wj) in codebook[(i + 1)..].iter() {
            let d = (wi.rail_pos ^ wj.rail_pos).count_ones();
            assert!(d >= 16, "{ni} vs {nj}: pairwise distance {d} must be >= 16");
        }
    }
    // Decode round-trips and fail-closed paths.
    assert_eq!(DualRailVerdict::encode(RigVerdict::Pass).decode(), Ok(RigVerdict::Pass));
    assert_eq!(DualRailVerdict::encode(RigVerdict::Fail).decode(), Ok(RigVerdict::Fail));
    assert_eq!(DualRailVerdict::encode(RigVerdict::Refused).decode(), Ok(RigVerdict::Refused));
    assert!(DualRailVerdict::scram_tombstoned().decode().is_err(), "SCRAM must not decode");
    let mut parity_fault = DualRailVerdict::encode(RigVerdict::Pass);
    parity_fault.rail_neg ^= 0x01;
    assert!(parity_fault.decode().is_err(), "parity fault must fail closed");
    let mut outside = DualRailVerdict::encode(RigVerdict::Pass);
    outside.rail_pos = outside.rail_pos.rotate_left(1);
    outside.rail_neg = !outside.rail_pos;
    assert!(outside.decode().is_err(), "non-codeword must fail closed even with parity");
}

#[test]
fn verdict_word_codebook_single_bit_flips_latch_fail_closed_scram() {
    // Codebook census: the two actuator codewords obey the >= 16 law and my
    // independent popcount agrees with the typed distance function.
    let d_typed = VerdictWord::hamming_distance(VerdictWord::SAFE_CONTINUE, VerdictWord::SCRAM_NOW);
    let d_mine = (VerdictWord::SAFE_CONTINUE.bits() ^ VerdictWord::SCRAM_NOW.bits()).count_ones();
    assert_eq!(d_typed, d_mine, "typed distance must equal independent popcount");
    assert!(d_typed >= MIN_VERDICT_HAMMING_DISTANCE, "codebook distance law");
    assert!(verdict_codeword_min_distance() >= MIN_VERDICT_HAMMING_DISTANCE);
    // Every single-bit flip of the safe codeword latches ScramNow as
    // CorruptedFailClosed — and the actuator write gate re-derives it.
    for bit in 0..64_u32 {
        let corrupted = VerdictWord::SAFE_CONTINUE.bits() ^ (1_u64 << bit);
        let decoded = VerdictWord::decode(corrupted);
        assert_eq!(decoded.verdict, ActuatorVerdict::ScramNow, "bit {bit} must scram");
        assert_eq!(decoded.integrity, VerdictIntegrity::CorruptedFailClosed);
        assert_eq!(actuator_write_gate(corrupted), ActuatorVerdict::ScramNow);
    }
    // The intact codeword passes both the decoder and the write gate.
    assert_eq!(
        VerdictWord::decode(VerdictWord::SAFE_CONTINUE.bits()).integrity,
        VerdictIntegrity::ExactCodeword
    );
    assert_eq!(
        actuator_write_gate(VerdictWord::SAFE_CONTINUE.bits()),
        ActuatorVerdict::SafeContinue
    );
}
