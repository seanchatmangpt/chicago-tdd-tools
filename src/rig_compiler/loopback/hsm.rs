//! HSM signing enclave loopback replica.
//!
//! Protocol-exact, in-process replica of an external hardware security
//! module signing enclave: a request/response frame protocol for `Sign`,
//! `Verify`, and standing `Attest` operations over fixed-width binary
//! frames. Signature verification recomputes a keyed BLAKE3 digest and
//! compares it in constant time — a flipped bit in the message, the key
//! identifier, or the candidate signature is refused, never silently
//! accepted. Key material is injected by the caller; this library embeds
//! no key constants. The [`KeyCustody`] law is enforced at both the typed
//! and wire layers: a `DeterministicTestOnly` custody key can never attest
//! [`GallStanding::Alive`].
//!
//! [`KeyCustody`]: crate::rig_compiler::KeyCustody

use blake3::Hasher;
use core::fmt;
use std::collections::BTreeMap;

use crate::rig_compiler::error::{GallStanding, RigError};
use crate::rig_compiler::loopback::malformed;
use crate::rig_compiler::manifest::KeyCustody;

/// Request frame magic bytes (`"HSM1"`).
pub const HSM_REQUEST_MAGIC: [u8; 4] = [0x48, 0x53, 0x4D, 0x31];
/// Response frame magic bytes (`"HSR1"`).
pub const HSM_RESPONSE_MAGIC: [u8; 4] = [0x48, 0x53, 0x52, 0x31];
/// Fixed signature width in bytes (256-bit keyed BLAKE3 digest).
pub const HSM_SIGNATURE_LEN: usize = 32;
/// Fixed key identifier width in bytes.
pub const HSM_KEY_ID_LEN: usize = 8;
/// Wire opcode: sign a caller-supplied message under an installed key.
pub const HSM_OPCODE_SIGN: u8 = 1;
/// Wire opcode: verify a candidate signature against a message.
pub const HSM_OPCODE_VERIFY: u8 = 2;
/// Wire opcode: attest a requested Gall standing under key custody law.
pub const HSM_OPCODE_ATTEST: u8 = 3;
/// Wire status: operation completed and the response carries its consequence.
pub const HSM_STATUS_OK: u8 = 0;
/// Wire status: lawfully refused (unknown key, custody ceiling, bad signature).
pub const HSM_STATUS_REFUSED: u8 = 1;
/// Wire status: structurally malformed request body for the requested opcode.
pub const HSM_STATUS_MALFORMED: u8 = 2;

/// Request domain separator binding the key identifier and message bytes.
const SIGN_CONTEXT: &[u8] = b"ctdd-rig/loopback/hsm/sign/v1";
/// Attestation domain separator binding the key identifier and granted standing.
const ATTEST_CONTEXT: &[u8] = b"ctdd-rig/loopback/hsm/attest/v1";

/// Enclave wire operation code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnclaveOpcode {
    /// Sign a caller-supplied message under an installed key.
    Sign,
    /// Verify a candidate signature against a message.
    Verify,
    /// Attest a requested Gall standing under key custody law.
    AttestStanding,
}

impl EnclaveOpcode {
    /// Total wire decode; unknown bytes are refused, never coerced.
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            HSM_OPCODE_SIGN => Some(Self::Sign),
            HSM_OPCODE_VERIFY => Some(Self::Verify),
            HSM_OPCODE_ATTEST => Some(Self::AttestStanding),
            _ => None,
        }
    }

    /// Canonical wire byte for this opcode.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Sign => HSM_OPCODE_SIGN,
            Self::Verify => HSM_OPCODE_VERIFY,
            Self::AttestStanding => HSM_OPCODE_ATTEST,
        }
    }
}

impl fmt::Display for EnclaveOpcode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sign => "Sign",
            Self::Verify => "Verify",
            Self::AttestStanding => "AttestStanding",
        })
    }
}

/// Enclave response status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnclaveStatus {
    /// Operation completed; the response carries its consequence.
    Ok,
    /// Operation was lawfully refused.
    Refused,
    /// Request body was structurally malformed for the requested opcode.
    Malformed,
}

impl EnclaveStatus {
    /// Total wire decode; unknown bytes are refused, never coerced.
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            HSM_STATUS_OK => Some(Self::Ok),
            HSM_STATUS_REFUSED => Some(Self::Refused),
            HSM_STATUS_MALFORMED => Some(Self::Malformed),
            _ => None,
        }
    }

    /// Canonical wire byte for this status.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Ok => HSM_STATUS_OK,
            Self::Refused => HSM_STATUS_REFUSED,
            Self::Malformed => HSM_STATUS_MALFORMED,
        }
    }
}

/// Request frame: opcode, target key identifier, and opcode payload.
///
/// Frame layout (fixed-width header, little-endian lengths):
/// `magic[4] | opcode[1] | reserved[3] (zero) | key_id[8] | payload_len: u16 | payload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnclaveRequest {
    /// Requested enclave operation.
    pub opcode: EnclaveOpcode,
    /// Identifier of the key the operation applies to.
    pub key_id: [u8; HSM_KEY_ID_LEN],
    /// Opcode payload: the message to sign, the `candidate[32] || message`
    /// bytes to verify, or the one standing-request byte to attest.
    pub payload: Vec<u8>,
}

impl EnclaveRequest {
    /// Encode this request into its exact wire representation.
    ///
    /// # Errors
    ///
    /// Refuses payloads that exceed the 16-bit frame width with a typed
    /// serialization error; the wire is never silently truncated.
    pub fn encode(&self) -> Result<Vec<u8>, RigError> {
        let len = u16::try_from(self.payload.len()).map_err(|_| {
            RigError::SerializationFailure("HSM payload exceeds 65535 bytes".into())
        })?;
        let mut wire = Vec::with_capacity(18 + self.payload.len());
        wire.extend_from_slice(&HSM_REQUEST_MAGIC);
        wire.push(self.opcode.to_u8());
        wire.extend_from_slice(&[0u8; 3]);
        wire.extend_from_slice(&self.key_id);
        wire.extend_from_slice(&len.to_le_bytes());
        wire.extend_from_slice(&self.payload);
        Ok(wire)
    }

    /// Total wire decode: any truncated, mis-magicked, unknown-opcode,
    /// non-zero-reserved, or length-lying input is a typed refusal.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::SerializationFailure`] on every structural
    /// violation; parsing never fails open and never panics.
    pub fn decode(wire: &[u8]) -> Result<Self, RigError> {
        if wire.len() < 18 {
            return Err(malformed(&format!("truncated header: {} bytes", wire.len())));
        }
        if wire[0..4] != HSM_REQUEST_MAGIC {
            return Err(malformed("bad request magic"));
        }
        let Some(opcode) = EnclaveOpcode::from_u8(wire[4]) else {
            return Err(malformed(&format!("unknown opcode {}", wire[4])));
        };
        if wire[5..8] != [0u8; 3] {
            return Err(malformed("reserved bytes must be zero"));
        }
        let mut key_id = [0u8; HSM_KEY_ID_LEN];
        key_id.copy_from_slice(&wire[8..16]);
        let payload_len = u16::from_le_bytes([wire[16], wire[17]]);
        let declared = 18 + usize::from(payload_len);
        if wire.len() != declared {
            return Err(malformed(&format!(
                "payload length lie: declared {declared}, actual {}",
                wire.len()
            )));
        }
        Ok(Self { opcode, key_id, payload: wire[18..].to_vec() })
    }
}

/// Response frame: echoed opcode, status, and the 256-bit consequence word.
///
/// Frame layout: `magic[4] | opcode[1] | reserved[3] (zero) | status[1] |
/// signature[32]`. The signature word is all zeros whenever the status is
/// not [`EnclaveStatus::Ok`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnclaveResponse {
    /// Echo of the request opcode.
    pub opcode: EnclaveOpcode,
    /// Terminal status of the operation.
    pub status: EnclaveStatus,
    /// Signature or attestation consequence word; zeroed unless `Ok`.
    pub signature: [u8; HSM_SIGNATURE_LEN],
}

impl EnclaveResponse {
    /// Encode this response into its exact wire representation.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut wire = Vec::with_capacity(41);
        wire.extend_from_slice(&HSM_RESPONSE_MAGIC);
        wire.push(self.opcode.to_u8());
        wire.extend_from_slice(&[0u8; 3]);
        wire.push(self.status.to_u8());
        wire.extend_from_slice(&self.signature);
        wire
    }

    /// Total wire decode with the same fail-closed discipline as requests.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::SerializationFailure`] on truncation, bad magic,
    /// unknown opcode or status bytes, and non-zero reserved bytes.
    pub fn decode(wire: &[u8]) -> Result<Self, RigError> {
        if wire.len() != 41 {
            return Err(malformed(&format!("response must be 41 bytes, got {}", wire.len())));
        }
        if wire[0..4] != HSM_RESPONSE_MAGIC {
            return Err(malformed("bad response magic"));
        }
        let Some(opcode) = EnclaveOpcode::from_u8(wire[4]) else {
            return Err(malformed(&format!("unknown opcode {}", wire[4])));
        };
        if wire[5..8] != [0u8; 3] {
            return Err(malformed("reserved bytes must be zero"));
        }
        let Some(status) = EnclaveStatus::from_u8(wire[8]) else {
            return Err(malformed(&format!("unknown status {}", wire[8])));
        };
        let mut signature = [0u8; HSM_SIGNATURE_LEN];
        signature.copy_from_slice(&wire[9..41]);
        Ok(Self { opcode, status, signature })
    }
}

/// An installed enclave key: secret material plus its custody attestation.
#[derive(Debug, Clone)]
struct EnclaveKey {
    /// 256-bit keyed-BLAKE3 signing secret injected by the caller.
    secret: [u8; 32],
    /// Custody class governing the maximum attestable standing.
    custody: KeyCustody,
}

/// Standing attestation consequence minted by [`SigningEnclave::attest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingAttestation {
    /// Key identifier the attestation binds.
    pub key_id: [u8; HSM_KEY_ID_LEN],
    /// Custody class observed for the key.
    pub custody: KeyCustody,
    /// Standing actually granted (never exceeds the custody ceiling).
    pub granted: GallStanding,
    /// 256-bit keyed digest binding key, custody, and granted standing.
    pub signature: [u8; HSM_SIGNATURE_LEN],
}

/// Protocol-exact HSM signing enclave replica.
///
/// Holds only caller-injected keys. [`GallStanding::Alive`] is attestable
/// exclusively under [`KeyCustody::ExternalAffi`] or
/// [`KeyCustody::EphemeralCsprng`] custody; a
/// [`KeyCustody::DeterministicTestOnly`] key is hard-capped at
/// [`GallStanding::PartialAlive`] at both the typed and wire layers.
#[derive(Debug, Clone, Default)]
pub struct SigningEnclave {
    keys: BTreeMap<[u8; 8], EnclaveKey>,
}

impl SigningEnclave {
    /// Create an empty enclave with no installed keys.
    #[must_use]
    pub const fn new() -> Self {
        Self { keys: BTreeMap::new() }
    }

    /// Install caller-supplied key material under `key_id`.
    ///
    /// # Errors
    ///
    /// Refuses a duplicate `key_id` with [`RigError::KeyCustodyViolation`];
    /// silently replacing key material would be an unaudited custody break.
    pub fn install_key(
        &mut self,
        key_id: [u8; HSM_KEY_ID_LEN],
        secret: [u8; 32],
        custody: KeyCustody,
    ) -> Result<(), RigError> {
        if self.keys.contains_key(&key_id) {
            return Err(RigError::KeyCustodyViolation(format!(
                "duplicate key install for {}",
                hex::encode(key_id)
            )));
        }
        self.keys.insert(key_id, EnclaveKey { secret, custody });
        Ok(())
    }

    /// Maximum standing attestable under `custody`.
    ///
    /// Deterministic test custody can never reach [`GallStanding::Alive`];
    /// this ceiling is the release-law backstop (spec 1.5 hard rule).
    #[must_use]
    pub const fn standing_ceiling(custody: KeyCustody) -> GallStanding {
        match custody {
            KeyCustody::ExternalAffi | KeyCustody::EphemeralCsprng => GallStanding::Alive,
            KeyCustody::DeterministicTestOnly => GallStanding::PartialAlive,
        }
    }

    /// Attest `requested` standing for the key under `key_id`.
    ///
    /// # Errors
    ///
    /// Refuses unknown key identifiers and refuses [`GallStanding::Alive`]
    /// under [`KeyCustody::DeterministicTestOnly`] custody with
    /// [`RigError::KeyCustodyViolation`]; synthetic keys can never forge
    /// accredited sovereign standing.
    pub fn attest(
        &self,
        key_id: [u8; HSM_KEY_ID_LEN],
        requested: GallStanding,
    ) -> Result<StandingAttestation, RigError> {
        let Some(key) = self.keys.get(&key_id) else {
            return Err(RigError::KeyCustodyViolation(format!(
                "attest for unknown key {}",
                hex::encode(key_id)
            )));
        };
        if requested == GallStanding::Alive && key.custody == KeyCustody::DeterministicTestOnly {
            return Err(RigError::KeyCustodyViolation(format!(
                "DeterministicTestOnly custody cannot attest Alive (ceiling PartialAlive) for key {}",
                hex::encode(key_id)
            )));
        }
        let granted = if requested == GallStanding::Alive {
            Self::standing_ceiling(key.custody)
        } else {
            requested
        };
        let signature = attest_digest(&key.secret, key_id, granted);
        Ok(StandingAttestation { key_id, custody: key.custody, granted, signature })
    }

    /// Total request handler: maps any [`EnclaveRequest`] to a terminal
    /// [`EnclaveResponse`] without panicking, unwrapping, or fabricating
    /// success. Unknown keys, signature mismatches, and custody-law
    /// violations all yield [`EnclaveStatus::Refused`].
    #[must_use]
    pub fn handle(&self, request: &EnclaveRequest) -> EnclaveResponse {
        let refused = |opcode| EnclaveResponse {
            opcode,
            status: EnclaveStatus::Refused,
            signature: [0u8; HSM_SIGNATURE_LEN],
        };
        let malformed_body = |opcode| EnclaveResponse {
            opcode,
            status: EnclaveStatus::Malformed,
            signature: [0u8; HSM_SIGNATURE_LEN],
        };
        let Some(key) = self.keys.get(&request.key_id) else {
            return refused(request.opcode);
        };
        match request.opcode {
            EnclaveOpcode::Sign => {
                let signature = sign_digest(&key.secret, request.key_id, &request.payload);
                EnclaveResponse { opcode: request.opcode, status: EnclaveStatus::Ok, signature }
            }
            EnclaveOpcode::Verify => {
                if request.payload.len() < HSM_SIGNATURE_LEN {
                    return malformed_body(request.opcode);
                }
                let (candidate, message) = request.payload.split_at(HSM_SIGNATURE_LEN);
                let mut candidate_sig = [0u8; HSM_SIGNATURE_LEN];
                candidate_sig.copy_from_slice(candidate);
                let expected = sign_digest(&key.secret, request.key_id, message);
                if ct_eq(&candidate_sig, &expected) {
                    EnclaveResponse {
                        opcode: request.opcode,
                        status: EnclaveStatus::Ok,
                        signature: [0u8; HSM_SIGNATURE_LEN],
                    }
                } else {
                    refused(request.opcode)
                }
            }
            EnclaveOpcode::AttestStanding => {
                let Some(&standing_byte) = request.payload.first() else {
                    return malformed_body(request.opcode);
                };
                let requested = match standing_byte {
                    0 => GallStanding::Alive,
                    1 => GallStanding::PartialAlive,
                    _ => return malformed_body(request.opcode),
                };
                if requested == GallStanding::Alive
                    && key.custody == KeyCustody::DeterministicTestOnly
                {
                    return refused(request.opcode);
                }
                let granted = if requested == GallStanding::Alive {
                    Self::standing_ceiling(key.custody)
                } else {
                    requested
                };
                EnclaveResponse {
                    opcode: request.opcode,
                    status: EnclaveStatus::Ok,
                    signature: attest_digest(&key.secret, request.key_id, granted),
                }
            }
        }
    }
}

/// Constant-time byte-slice equality (no early exit on mismatch).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Keyed digest over the sign context, key identifier, and message bytes.
fn sign_digest(secret: &[u8; 32], key_id: [u8; HSM_KEY_ID_LEN], message: &[u8]) -> [u8; 32] {
    let mut hasher = Hasher::new_keyed(secret);
    hasher.update(SIGN_CONTEXT);
    hasher.update(&key_id);
    hasher.update(message);
    *hasher.finalize().as_bytes()
}

/// Keyed digest over the attest context, key identifier, and granted standing.
fn attest_digest(
    secret: &[u8; 32],
    key_id: [u8; HSM_KEY_ID_LEN],
    granted: GallStanding,
) -> [u8; 32] {
    let mut hasher = Hasher::new_keyed(secret);
    hasher.update(ATTEST_CONTEXT);
    hasher.update(&key_id);
    hasher.update(granted.as_str().as_bytes());
    *hasher.finalize().as_bytes()
}
