//! Sovereign Loopback (`smalt`) protocol-exact replica tests: HSM signing
//! enclave custody law and frame totality, tactical data link faults and
//! sequence law, and sovereign telemetry sink quota, backpressure, and
//! receipt integrity. Every replica is an external-collaborator channel
//! with a contract; none is a mock standing in for the SUT.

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

use chicago_tdd_tools::rig_compiler::error::{GallStanding, RigError};
use chicago_tdd_tools::rig_compiler::loopback::hsm::{
    EnclaveOpcode, EnclaveRequest, EnclaveResponse, EnclaveStatus, SigningEnclave,
    StandingAttestation, HSM_KEY_ID_LEN, HSM_SIGNATURE_LEN, HSM_STATUS_OK, HSM_STATUS_REFUSED,
};
use chicago_tdd_tools::rig_compiler::loopback::tdl::{
    DataLink, Emission, LinkFault, LinkFrame, SeqCheck, SeqValidator,
};
use chicago_tdd_tools::rig_compiler::loopback::telemetry_sink::{
    SinkReceipt, SinkRefusal, SinkSample, TelemetrySink, SINK_FRAME_BYTES,
};
use chicago_tdd_tools::rig_compiler::manifest::KeyCustody;

const KEY_AFFI: [u8; HSM_KEY_ID_LEN] = [0x21; 8];
const KEY_TEST: [u8; HSM_KEY_ID_LEN] = [0x5E; 8];
const KEY_MISSING: [u8; HSM_KEY_ID_LEN] = [0xFF; 8];
const AFFI_SECRET: [u8; 32] = [0x3C; 32];
const TEST_SECRET: [u8; 32] = [0x77; 32];
const CHANNEL: [u8; 12] = [0x05; 12];

fn refusal(detail: &'static str) -> RigError {
    RigError::VerificationFailed(detail.to_owned())
}

fn hsm_with_keys() -> Result<SigningEnclave, RigError> {
    let mut enclave = SigningEnclave::new();
    enclave.install_key(KEY_AFFI, AFFI_SECRET, KeyCustody::ExternalAffi)?;
    enclave.install_key(KEY_TEST, TEST_SECRET, KeyCustody::DeterministicTestOnly)?;
    Ok(enclave)
}

fn sign_request(key_id: [u8; HSM_KEY_ID_LEN], message: &[u8]) -> Result<EnclaveRequest, RigError> {
    Ok(EnclaveRequest { opcode: EnclaveOpcode::Sign, key_id, payload: message.to_vec() })
}

fn verify_request(
    key_id: [u8; HSM_KEY_ID_LEN],
    signature: &[u8; HSM_SIGNATURE_LEN],
    message: &[u8],
) -> Result<EnclaveRequest, RigError> {
    let mut payload = Vec::with_capacity(HSM_SIGNATURE_LEN + message.len());
    payload.extend_from_slice(signature);
    payload.extend_from_slice(message);
    Ok(EnclaveRequest { opcode: EnclaveOpcode::Verify, key_id, payload })
}

fn attest_request(
    key_id: [u8; HSM_KEY_ID_LEN],
    standing_byte: u8,
) -> Result<EnclaveRequest, RigError> {
    Ok(EnclaveRequest {
        opcode: EnclaveOpcode::AttestStanding,
        key_id,
        payload: vec![standing_byte],
    })
}

fn require_custody_violation(result: Result<(), RigError>) -> Result<String, RigError> {
    match result {
        Ok(()) => Err(refusal("expected KeyCustodyViolation, got Ok")),
        Err(RigError::KeyCustodyViolation(detail)) => Ok(detail),
        Err(_) => Err(refusal("expected KeyCustodyViolation, got other refusal")),
    }
}

fn require_attest_violation(
    result: Result<StandingAttestation, RigError>,
) -> Result<String, RigError> {
    match result {
        Err(RigError::KeyCustodyViolation(detail)) => Ok(detail),
        Ok(_) => Err(refusal("expected Alive attestation refusal, got attestation")),
        Err(_) => Err(refusal("expected Alive attestation refusal, got other refusal")),
    }
}

fn require_backpressure(
    result: Result<SinkReceipt, SinkRefusal>,
) -> Result<(usize, usize), RigError> {
    match result {
        Err(SinkRefusal::Backpressure { quota, accepted }) => Ok((quota, accepted)),
        Err(_) => Err(refusal("expected Backpressure, got other refusal")),
        Ok(_) => Err(refusal("expected Backpressure, got receipt")),
    }
}

fn require_non_finite(
    result: Result<SinkReceipt, SinkRefusal>,
) -> Result<([u8; 12], u64), RigError> {
    match result {
        Err(SinkRefusal::NonFiniteSignal { channel, value_bits }) => Ok((channel, value_bits)),
        Err(_) => Err(refusal("expected NonFiniteSignal, got other refusal")),
        Ok(_) => Err(refusal("expected NonFiniteSignal, got receipt")),
    }
}

fn link_frame(seq: u32, byte: u8) -> LinkFrame {
    LinkFrame { seq, payload: vec![byte, byte, byte] }
}

#[test]
fn hsm_sign_verify_roundtrip_and_tamper_refusal() -> Result<(), RigError> {
    let enclave = hsm_with_keys()?;
    let message = b"sovereign-frame-body";
    let signed = enclave.handle(&sign_request(KEY_AFFI, message)?);
    assert_eq!(signed.opcode, EnclaveOpcode::Sign);
    assert_eq!(signed.status, EnclaveStatus::Ok);
    let verified = enclave.handle(&verify_request(KEY_AFFI, &signed.signature, message)?);
    assert_eq!(verified.status, EnclaveStatus::Ok);

    let mut tampered = signed.signature;
    tampered[7] ^= 0x80;
    let rejected = enclave.handle(&verify_request(KEY_AFFI, &tampered, message)?);
    assert_eq!(rejected.status, EnclaveStatus::Refused);

    let cross_verified =
        enclave.handle(&verify_request(KEY_AFFI, &signed.signature, b"sovereign-frame-bodY")?);
    assert_eq!(cross_verified.status, EnclaveStatus::Refused);

    let unknown_key = enclave.handle(&sign_request(KEY_MISSING, message)?);
    assert_eq!(unknown_key.status, EnclaveStatus::Refused);
    assert_eq!(unknown_key.signature, [0u8; HSM_SIGNATURE_LEN]);
    Ok(())
}

#[test]
fn hsm_duplicate_key_install_is_a_custody_violation() -> Result<(), RigError> {
    let mut enclave = SigningEnclave::new();
    enclave.install_key(KEY_AFFI, AFFI_SECRET, KeyCustody::ExternalAffi)?;
    let duplicate = enclave.install_key(KEY_AFFI, TEST_SECRET, KeyCustody::EphemeralCsprng);
    let detail = require_custody_violation(duplicate)?;
    assert!(detail.contains("duplicate key install"), "detail: {detail}");
    Ok(())
}

#[test]
fn hsm_custody_law_blocks_test_keys_from_alive() -> Result<(), RigError> {
    let enclave = hsm_with_keys()?;
    assert_eq!(SigningEnclave::standing_ceiling(KeyCustody::ExternalAffi), GallStanding::Alive);
    assert_eq!(
        SigningEnclave::standing_ceiling(KeyCustody::DeterministicTestOnly),
        GallStanding::PartialAlive
    );

    let external = enclave.attest(KEY_AFFI, GallStanding::Alive)?;
    assert_eq!(external.granted, GallStanding::Alive);
    assert_eq!(external.custody, KeyCustody::ExternalAffi);

    let refused = enclave.attest(KEY_TEST, GallStanding::Alive);
    let detail = require_attest_violation(refused)?;
    assert!(detail.contains("DeterministicTestOnly"), "detail: {detail}");

    let capped = enclave.attest(KEY_TEST, GallStanding::PartialAlive)?;
    assert_eq!(capped.granted, GallStanding::PartialAlive);

    let wire_alive = enclave.handle(&attest_request(KEY_TEST, 0)?);
    assert_eq!(wire_alive.status, EnclaveStatus::Refused);
    assert_eq!(wire_alive.status.to_u8(), HSM_STATUS_REFUSED);
    let wire_capped = enclave.handle(&attest_request(KEY_TEST, 1)?);
    assert_eq!(wire_capped.status, EnclaveStatus::Ok);
    assert_eq!(wire_capped.status.to_u8(), HSM_STATUS_OK);
    assert_eq!(wire_capped.signature, capped.signature);
    Ok(())
}

#[test]
fn hsm_frame_parsing_is_total_and_fail_closed() -> Result<(), RigError> {
    let enclave = hsm_with_keys()?;
    let request = sign_request(KEY_AFFI, b"wire")?;
    let wire = request.encode()?;
    let decoded = EnclaveRequest::decode(&wire)?;
    assert_eq!(decoded, request);
    let response = enclave.handle(&decoded);
    let response_wire = response.encode();
    assert_eq!(EnclaveResponse::decode(&response_wire)?, response);

    assert!(EnclaveRequest::decode(&wire[..wire.len() - 1]).is_err());
    assert!(EnclaveRequest::decode(&wire[..3]).is_err());
    assert!(EnclaveRequest::decode(&[]).is_err());

    let mut bad_magic = wire.clone();
    bad_magic[0] = 0x00;
    assert!(EnclaveRequest::decode(&bad_magic).is_err());

    let mut bad_opcode = wire.clone();
    bad_opcode[4] = 0x7F;
    assert!(EnclaveRequest::decode(&bad_opcode).is_err());

    let mut dirty_reserved = wire.clone();
    dirty_reserved[6] = 0x01;
    assert!(EnclaveRequest::decode(&dirty_reserved).is_err());

    let mut length_lie = wire.clone();
    // The declared payload_len field lives at bytes 16..18 (u16 LE); a
    // length lie mutates that header field, not the opaque payload bytes.
    length_lie[16] = length_lie[16].wrapping_add(1);
    assert!(EnclaveRequest::decode(&length_lie).is_err());

    assert!(EnclaveResponse::decode(&response_wire[..40]).is_err());
    let mut bad_status = response_wire.clone();
    bad_status[8] = 0x09;
    assert!(EnclaveResponse::decode(&bad_status).is_err());
    let mut bad_response_magic = response_wire;
    bad_response_magic[1] = 0x00;
    assert!(EnclaveResponse::decode(&bad_response_magic).is_err());

    let malformed_body =
        EnclaveRequest { opcode: EnclaveOpcode::Verify, key_id: KEY_AFFI, payload: vec![0x01; 3] };
    assert_eq!(enclave.handle(&malformed_body).status, EnclaveStatus::Malformed);
    Ok(())
}

#[test]
fn tdl_roundtrip_is_exact_and_fcs_rejects_single_bit_flips() -> Result<(), RigError> {
    let frame = link_frame(7, 0xA1);
    let wire = frame.encode()?;
    assert_eq!(LinkFrame::decode(&wire)?, frame);

    let mut flipped_payload = wire.clone();
    flipped_payload[10] ^= 0x01;
    assert!(LinkFrame::decode(&flipped_payload).is_err());

    let mut flipped_seq = wire.clone();
    flipped_seq[4] ^= 0x01;
    assert!(LinkFrame::decode(&flipped_seq).is_err());

    let mut flipped_fcs = wire.clone();
    let fcs_index = flipped_fcs.len() - 1;
    flipped_fcs[fcs_index] ^= 0x01;
    assert!(LinkFrame::decode(&flipped_fcs).is_err());

    assert!(LinkFrame::decode(&wire[..wire.len() - 1]).is_err());
    let mut bad_magic = wire;
    bad_magic[3] = 0x00;
    assert!(LinkFrame::decode(&bad_magic).is_err());
    Ok(())
}

#[test]
fn tdl_faults_are_typed_outcomes() -> Result<(), RigError> {
    let mut link = DataLink::new();
    let lost = link.transmit(link_frame(1, 0x11), LinkFault::Loss);
    assert_eq!(lost.emissions, vec![Emission::Lost { seq: 1 }]);
    assert_eq!(lost.held_seq, None);

    let duplicated = link.transmit(link_frame(2, 0x22), LinkFault::Duplication);
    assert_eq!(duplicated.emissions, vec![Emission::Duplicated(link_frame(2, 0x22))]);

    let held = link.transmit(link_frame(3, 0x33), LinkFault::Reorder);
    assert_eq!(held.emissions, vec![Emission::Held { seq: 3 }]);
    assert_eq!(held.held_seq, Some(3));

    let released = link.transmit(link_frame(4, 0x44), LinkFault::Clear);
    assert_eq!(
        released.emissions,
        vec![Emission::Released(link_frame(3, 0x33)), Emission::Delivered(link_frame(4, 0x44)),]
    );
    assert_eq!(released.held_seq, None);

    let first_hold = link.transmit(link_frame(5, 0x55), LinkFault::Reorder);
    assert_eq!(first_hold.held_seq, Some(5));
    let second_hold = link.transmit(link_frame(6, 0x66), LinkFault::Reorder);
    assert_eq!(
        second_hold.emissions,
        vec![Emission::Released(link_frame(5, 0x55)), Emission::Held { seq: 6 },]
    );
    Ok(())
}

#[test]
fn tdl_wire_sequence_gap_is_detected_at_the_receiver() -> Result<(), RigError> {
    let mut link = DataLink::new();
    let mut wire_frames = Vec::new();
    for seq in 1u32..=4 {
        let fault = if seq == 3 { LinkFault::Loss } else { LinkFault::Clear };
        let byte = u8::try_from(seq).map_err(|_| refusal("seq exceeds u8 payload tag"))?;
        for emission in link.transmit(link_frame(seq, byte), fault).emissions {
            if let Emission::Delivered(frame) | Emission::Released(frame) = emission {
                wire_frames.push(frame.encode()?);
            }
        }
    }
    let mut validator = SeqValidator::new(1);
    let mut observed = Vec::new();
    for wire in &wire_frames {
        let frame = LinkFrame::decode(wire)?;
        observed.push(validator.observe(frame.seq));
    }
    assert_eq!(
        observed,
        vec![
            SeqCheck::InOrder { seq: 1 },
            SeqCheck::InOrder { seq: 2 },
            SeqCheck::GapDetected { expected: 3, received: 4 },
        ]
    );
    assert_eq!(validator.observe(4), SeqCheck::Duplicate { seq: 4 });
    Ok(())
}

#[test]
fn sink_accepts_under_quota_with_verifiable_receipts() -> Result<(), RigError> {
    let mut sink = TelemetrySink::new(3)?;
    assert_eq!(sink.quota(), 3);
    let sample = SinkSample { tick: 42, channel: CHANNEL, value: 1.5 };
    let frame = sample.encode()?;
    assert_eq!(frame.len(), SINK_FRAME_BYTES);

    let mut receipts = Vec::new();
    for fill in 1..=3usize {
        let receipt = sink
            .accept(&sample)
            .map_err(|_| refusal("sink refused a lawful frame under quota"))?;
        let no = u64::try_from(fill).map_err(|_| refusal("receipt_no overflow"))?;
        assert_eq!(receipt.receipt_no, no);
        assert_eq!(receipt.fill, fill);
        assert_eq!(receipt.quota, 3);
        assert_eq!(sink.accepted(), fill);
        receipts.push(receipt);
    }
    assert_eq!(sink.remaining(), 0);
    let expected_digests: Vec<[u8; 32]> = receipts.iter().map(|r| r.frame_digest).collect();
    assert_eq!(sink.digests(), expected_digests.as_slice());

    let (quota, accepted) = require_backpressure(sink.accept(&sample))?;
    assert_eq!(quota, 3);
    assert_eq!(accepted, 3);
    assert_eq!(sink.accepted(), 3);

    let receipt = &receipts[0];
    assert_eq!(*blake3::hash(&frame).as_bytes(), receipt.frame_digest);
    let mut tampered = frame.clone();
    tampered[24] ^= 0x01;
    assert_ne!(*blake3::hash(&tampered).as_bytes(), receipt.frame_digest);
    Ok(())
}

#[test]
fn sink_refuses_non_finite_signals_fail_closed() -> Result<(), RigError> {
    let mut sink = TelemetrySink::new(2)?;
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let sample = SinkSample { tick: 1, channel: CHANNEL, value };
        assert!(sample.encode().is_err());
        let (channel, value_bits) = require_non_finite(sink.accept(&sample))?;
        assert_eq!(channel, CHANNEL);
        assert_eq!(value_bits, value.to_bits());
    }
    assert_eq!(sink.accepted(), 0);
    assert_eq!(sink.remaining(), 2);
    Ok(())
}

#[test]
fn sink_refuses_zero_quota_at_construction() {
    assert!(matches!(TelemetrySink::new(0), Err(RigError::SerializationFailure(_))));
}

#[test]
fn loopback_frames_are_mutually_incompatible() -> Result<(), RigError> {
    let sample = SinkSample { tick: 1, channel: CHANNEL, value: 2.0 };
    let sink_wire = sample.encode()?;
    assert!(LinkFrame::decode(&sink_wire).is_err());
    let frame = link_frame(1, 0x01);
    let link_wire = frame.encode()?;
    assert!(SinkSample::decode(&link_wire).is_err());
    let enclave = hsm_with_keys()?;
    let request = sign_request(KEY_AFFI, b"x")?;
    let request_wire = request.encode()?;
    assert!(LinkFrame::decode(&request_wire).is_err());
    assert!(SinkSample::decode(&request_wire).is_err());
    assert!(EnclaveRequest::decode(&link_wire).is_err());
    let signed = enclave.handle(&request).encode();
    assert!(EnclaveRequest::decode(&signed).is_err());
    Ok(())
}
