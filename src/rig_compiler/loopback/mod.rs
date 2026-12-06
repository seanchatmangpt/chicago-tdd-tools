//! Zero-mock protocol-exact Sovereign Loopback replicas (spec `smalt` plane).
//!
//! In-process, in-memory replicas of the external collaborators a rig run
//! talks to over a wire boundary: an HSM signing enclave, a tactical data
//! link, and a sovereign telemetry sink. Every replica speaks a fixed-width
//! binary frame protocol with total parsing (any byte sequence decodes to a
//! typed result, never a panic), honors a quota/backpressure contract, and
//! returns a receipt per accepted frame. No sockets, threads, or wall clock;
//! the replicas never fabricate success at the boundary — the SUT is always
//! the real subject and these are collaborators, not stand-ins.

/// HSM signing enclave loopback replica with custody-law enforcement.
pub mod hsm;
/// Tactical data link loopback replica with sequence validation and link-fault injection.
pub mod tdl;
/// Sovereign telemetry sink loopback replica with fixed-width framing and hard quota.
pub mod telemetry_sink;

pub use hsm::{
    EnclaveOpcode, EnclaveRequest, EnclaveResponse, EnclaveStatus, SigningEnclave,
    StandingAttestation, HSM_KEY_ID_LEN, HSM_OPCODE_ATTEST, HSM_OPCODE_SIGN, HSM_OPCODE_VERIFY,
    HSM_REQUEST_MAGIC, HSM_RESPONSE_MAGIC, HSM_SIGNATURE_LEN, HSM_STATUS_MALFORMED, HSM_STATUS_OK,
    HSM_STATUS_REFUSED,
};
pub use tdl::{
    DataLink, Emission, LinkFault, LinkFrame, SeqCheck, SeqValidator, TransmitReport, TDL_FCS_LEN,
    TDL_FRAME_MAGIC, TDL_SEQ_WINDOW,
};
pub use telemetry_sink::{
    SinkReceipt, SinkRefusal, SinkSample, TelemetrySink, SINK_FRAME_BYTES, SINK_FRAME_MAGIC,
};

use blake3::Hasher;

/// Truncated 4-byte BLAKE3 frame check sequence over `bytes`.
///
/// Deterministic, dependency-free wire integrity tag shared by the loopback
/// frame protocols; any single flipped byte changes the tag.
#[must_use]
pub(crate) fn fcs4(bytes: &[u8]) -> [u8; 4] {
    let full = Hasher::new().update(bytes).finalize();
    let bytes32 = *full.as_bytes();
    [bytes32[0], bytes32[1], bytes32[2], bytes32[3]]
}

/// Fail-closed structural frame parse refusal (`CTDD-RIG-019` taxonomy).
///
/// Shared constructor so every loopback decoder refuses truncation, bad
/// magic, length lies, and corrupted check sequences with the same typed
/// serialization error instead of failing open.
pub(crate) fn malformed(detail: &str) -> crate::rig_compiler::RigError {
    crate::rig_compiler::RigError::SerializationFailure(format!("loopback frame refused: {detail}"))
}
