#![cfg(feature = "rig-compiler")]
//! Typed domain errors, verdicts, and Gall standing states for the Rig Compiler.
//!
//! Every refusal and failure in `crate::rig_compiler` maps to a deterministic
//! [`RigError`] variant with a stable `CTDD-RIG-NNN` diagnostic code and the
//! corresponding Chatman equation `broken_term`.

use core::fmt;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Gall operational standing state for a rig-compiler evaluation.
///
/// Only observed execution may establish [`GallStanding::Alive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GallStanding {
    /// Observed execution satisfied all admitted invariants.
    Alive,
    /// Partial execution observed; full closure is not yet established.
    PartialAlive,
    /// Execution could not proceed due to an upstream dependency or prerequisite.
    Blocked,
    /// Subject failed to compile or link under its pinned toolchain.
    BuildBroken,
    /// Standing has not been established through an admitted observation.
    Unknown,
    /// Requested capability or profile is outside the supported surface.
    Unsupported,
}

impl GallStanding {
    /// Returns the canonical uppercase Gall standing label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alive => "ALIVE",
            Self::PartialAlive => "PARTIAL_ALIVE",
            Self::Blocked => "BLOCKED",
            Self::BuildBroken => "BUILD_BROKEN",
            Self::Unknown => "UNKNOWN",
            Self::Unsupported => "UNSUPPORTED",
        }
    }
}

impl fmt::Display for GallStanding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Fail-closed verdict emitted by rig campaigns and dossier verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RigVerdict {
    /// All executed invariants and positive controls passed.
    Pass,
    /// One or more safety envelopes, invariants, or controls were violated.
    Fail,
    /// Execution was refused before evaluation (for example, broken precondition).
    Refused,
}

impl RigVerdict {
    /// Returns the canonical uppercase verdict label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Refused => "REFUSED",
        }
    }

    /// Constructs [`RigVerdict::Refused`] from a typed [`RigRefusalReason`]
    /// (`Refused(positive_control)`, `Refused(dissimilar_voter_divergence)`).
    ///
    /// The verdict stays the unit `Refused` variant so every exhaustive match
    /// in the tree keeps compiling; the reason is explicit data that callers
    /// record in receipts and telemetry alongside the verdict.
    #[must_use]
    pub const fn refused(reason: RigRefusalReason) -> Self {
        match reason {
            RigRefusalReason::PositiveControl | RigRefusalReason::DissimilarVoterDivergence => {
                Self::Refused
            }
        }
    }
}

impl fmt::Display for RigVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Typed reason a rig campaign or court was refused before/during evaluation.
///
/// Spec-mandated refusal reasons stay nameable so receipts, match sites, and
/// dossier consumers can discriminate without parsing strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RigRefusalReason {
    /// Positive-control saboteur gate failed: a bytecode mutant survived
    /// undetected, so the rig itself is declared vacuous.
    PositiveControl,
    /// `PN64` and `bcinr` dissimilar shadow voters diverged bitwise on a
    /// transition, so the execution trace is untrusted.
    DissimilarVoterDivergence,
}

impl RigRefusalReason {
    /// Returns the canonical `snake_case` refusal-reason label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PositiveControl => "positive_control",
            Self::DissimilarVoterDivergence => "dissimilar_voter_divergence",
        }
    }
}

impl fmt::Display for RigRefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Dual-rail Hamming-spaced 64-bit codeword for [`RigVerdict::Pass`].
pub const VERDICT_PASS_CODEWORD: u64 = 0x5555_5555_5555_5555;
/// Dual-rail Hamming-spaced 64-bit codeword for [`RigVerdict::Fail`].
pub const VERDICT_FAIL_CODEWORD: u64 = 0x3333_3333_3333_3333;
/// Dual-rail Hamming-spaced 64-bit codeword for [`RigVerdict::Refused`].
pub const VERDICT_REFUSED_CODEWORD: u64 = 0x0F0F_0F0F_0F0F_0F0F;
/// Absorbing-zero Weaklink exclusion codeword (`SCRAM_TOMBSTONED`).
pub const VERDICT_SCRAM_TOMBSTONED_CODEWORD: u64 = 0x00FF_00FF_00FF_00FF;

const _: () = {
    const fn hamming(a: u64, b: u64) -> u32 {
        (a ^ b).count_ones()
    }
    assert!(hamming(VERDICT_PASS_CODEWORD, VERDICT_FAIL_CODEWORD) >= 16);
    assert!(hamming(VERDICT_PASS_CODEWORD, VERDICT_REFUSED_CODEWORD) >= 16);
    assert!(hamming(VERDICT_PASS_CODEWORD, VERDICT_SCRAM_TOMBSTONED_CODEWORD) >= 16);
    assert!(hamming(VERDICT_FAIL_CODEWORD, VERDICT_REFUSED_CODEWORD) >= 16);
    assert!(hamming(VERDICT_FAIL_CODEWORD, VERDICT_SCRAM_TOMBSTONED_CODEWORD) >= 16);
    assert!(hamming(VERDICT_REFUSED_CODEWORD, VERDICT_SCRAM_TOMBSTONED_CODEWORD) >= 16);
};

/// Sandia Stronglink/Weaklink dual-rail Hamming-spaced verdict representation.
///
/// Every codeword is separated from all other valid codewords by Hamming
/// distance `d_H >= 32` (`>= 16` required) and accompanied by its bitwise
/// complement `rail_neg = !rail_pos`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DualRailVerdict {
    /// Positive-rail 64-bit codeword.
    pub rail_pos: u64,
    /// Complement-rail 64-bit parity word (`!rail_pos`).
    pub rail_neg: u64,
}

impl DualRailVerdict {
    /// Encode a [`RigVerdict`] into its dual-rail Hamming-spaced codeword.
    #[must_use]
    pub const fn encode(verdict: RigVerdict) -> Self {
        let rail_pos = match verdict {
            RigVerdict::Pass => VERDICT_PASS_CODEWORD,
            RigVerdict::Fail => VERDICT_FAIL_CODEWORD,
            RigVerdict::Refused => VERDICT_REFUSED_CODEWORD,
        };
        Self { rail_pos, rail_neg: !rail_pos }
    }

    /// Construct the absorbing-zero Weaklink exclusion codeword (`SCRAM_TOMBSTONED`).
    #[must_use]
    pub const fn scram_tombstoned() -> Self {
        Self {
            rail_pos: VERDICT_SCRAM_TOMBSTONED_CODEWORD,
            rail_neg: !VERDICT_SCRAM_TOMBSTONED_CODEWORD,
        }
    }

    /// Combine Weaklink environmental/cryptographic health (`weaklink_ok`) with
    /// Stronglink operational discrimination (`stronglink`) via absorbing zero.
    #[must_use]
    pub const fn strong_weak_combine(weaklink_ok: bool, stronglink: Self) -> Self {
        if weaklink_ok {
            stronglink
        } else {
            Self::scram_tombstoned()
        }
    }

    /// Decode and verify complement parity plus exact codeword membership.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] if `rail_pos ^ rail_neg != u64::MAX`,
    /// the codeword is outside the codebook, or it is `SCRAM_TOMBSTONED`.
    pub fn decode(self) -> Result<RigVerdict, RigError> {
        if self.rail_pos ^ self.rail_neg != u64::MAX {
            return Err(RigError::VerificationFailed(
                "SCRAM_TOMBSTONED: dual-rail Hamming parity fault".to_owned(),
            ));
        }
        match self.rail_pos {
            VERDICT_PASS_CODEWORD => Ok(RigVerdict::Pass),
            VERDICT_FAIL_CODEWORD => Ok(RigVerdict::Fail),
            VERDICT_REFUSED_CODEWORD => Ok(RigVerdict::Refused),
            VERDICT_SCRAM_TOMBSTONED_CODEWORD => Err(RigError::VerificationFailed(
                "SCRAM_TOMBSTONED: Weaklink exclusion fuse tripped".to_owned(),
            )),
            _ => Err(RigError::VerificationFailed(
                "SCRAM_TOMBSTONED: codeword outside Hamming verdict codebook".to_owned(),
            )),
        }
    }
}

/// Typed fail-closed error surface for the Rig Compiler.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum RigError {
    /// Raw manifest text could not be parsed as valid TOML or schema fields.
    #[error("manifest parse failure: {0}")]
    ManifestParse(String),

    /// Manifest declared a schema version not equal to `RIG_SCHEMA_VERSION`.
    #[error("unsupported schema version: expected `{expected}`, actual `{actual}`")]
    UnsupportedSchemaVersion {
        /// Expected schema version string.
        expected: String,
        /// Actual schema version found in the manifest.
        actual: String,
    },

    /// Manifest attempted to disable the zero-modification SUT invariant.
    #[error("SUT modification is forbidden; non-interference requires zero modification")]
    SutModificationForbidden,

    /// Manifest declared zero safety envelopes.
    #[error("manifest must declare at least one safety envelope")]
    EmptyEnvelopes,

    /// Two or more safety envelopes shared the same identifier.
    #[error("duplicate safety envelope id: `{0}`")]
    DuplicateEnvelopeId(String),

    /// A safety envelope declared non-finite or inverted bounds (`min >= max`).
    #[error("invalid envelope bounds for `{id}`: min={min}, max={max}")]
    InvalidEnvelopeBounds {
        /// Identifier of the offending safety envelope.
        id: String,
        /// Declared minimum bound.
        min: f64,
        /// Declared maximum bound.
        max: f64,
    },

    /// A timing, stack, or patrol cycle budget violated admission constraints.
    #[error("invalid budget for `{field}`: {detail}")]
    InvalidBudget {
        /// Name of the budget field that failed validation.
        field: &'static str,
        /// Reason the budget value was refused.
        detail: String,
    },

    /// Requested combinatorial `t`-way strength is outside the admitted range.
    #[error("invalid combinatorial strength: {0}")]
    InvalidCombinatorialStrength(u8),

    /// Sealing specification violated required algorithm, CTRT size, or census rules.
    #[error("invalid sealing contract: {0}")]
    InvalidSealingContract(String),

    /// Manifest referenced a NATO court identifier outside the 20-court registry.
    #[error("unknown NATO court id: `{0}`")]
    UnknownNatoCourt(String),

    /// Manifest selected zero NATO courts.
    #[error("manifest must select at least one NATO court")]
    EmptyNatoCourts,

    /// Filesystem read, walk, or metadata operation failed.
    #[error("I/O failure at `{path}`: {detail}")]
    IoFailure {
        /// Path involved in the failed I/O operation.
        path: String,
        /// Underlying operating system error detail.
        detail: String,
    },

    /// SUT workspace Merkle root changed between pre-run and post-run census.
    #[error("SUT modified during run: before `{before}`, after `{after}`")]
    SutModifiedDuringRun {
        /// SUT Merkle root hex digest before execution.
        before: String,
        /// SUT Merkle root hex digest after execution.
        after: String,
    },

    /// Compiling the same admitted manifest and cartography produced divergent plans.
    #[error("non-deterministic rig plan: first `{first}`, second `{second}`")]
    NonDeterministicRigPlan {
        /// Plan digest hex from the first compilation.
        first: String,
        /// Plan digest hex from the second compilation.
        second: String,
    },

    /// Replaying a sealed exploit cassette failed to reproduce its recorded violation.
    #[error("cassette replay mismatch for `{cassette_id}`: {detail}")]
    CassetteReplayMismatch {
        /// Identifier of the exploit cassette being replayed.
        cassette_id: String,
        /// Reason the replay diverged from the recorded outcome.
        detail: String,
    },

    /// CTRT record or `BLAKE3` ledger chaining operation failed.
    #[error("ledger failure: {0}")]
    LedgerFailure(String),

    /// `ML-DSA-65` / `ML-DSA-87` dossier sealing or signature verification failed.
    #[error("seal failure: {0}")]
    SealFailure(String),

    /// Independent verification of a telemetry summary or sovereign bundle failed.
    #[error("verification failed: {0}")]
    VerificationFailed(String),

    /// Canonical TOML or wire-format serialization failed.
    #[error("serialization failure: {0}")]
    SerializationFailure(String),

    /// Guest WebAssembly binary failed magic, section, or bytecode validation.
    #[error("invalid WASM binary: {0}")]
    WasmBinaryInvalid(String),

    /// Guest WebAssembly execution trapped, exhausted fuel, or faulted.
    #[error("WASM execution fault: {0}")]
    WasmExecutionFault(String),

    /// Compiling an external SUT directory to WebAssembly failed.
    #[error("WASM compilation failed: {0}")]
    WasmCompileFailed(String),

    /// Positive-control mutation testing failed because a bytecode mutant survived.
    #[error("positive control mutant survived: `{mutant_id}`")]
    PositiveControlMutantSurvived {
        /// Identifier of the surviving positive-control mutant.
        mutant_id: String,
    },

    /// Signing key custody violated admission or standing constraints.
    #[error("key custody violation: {0}")]
    KeyCustodyViolation(String),
}

impl RigError {
    /// Returns the stable `CTDD-RIG-NNN` error code for this refusal.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::ManifestParse(_) => "CTDD-RIG-001",
            Self::UnsupportedSchemaVersion { .. } => "CTDD-RIG-002",
            Self::SutModificationForbidden => "CTDD-RIG-003",
            Self::EmptyEnvelopes => "CTDD-RIG-004",
            Self::DuplicateEnvelopeId(_) => "CTDD-RIG-005",
            Self::InvalidEnvelopeBounds { .. } => "CTDD-RIG-006",
            Self::InvalidBudget { .. } => "CTDD-RIG-007",
            Self::InvalidCombinatorialStrength(_) => "CTDD-RIG-008",
            Self::InvalidSealingContract(_) => "CTDD-RIG-009",
            Self::UnknownNatoCourt(_) => "CTDD-RIG-010",
            Self::EmptyNatoCourts => "CTDD-RIG-011",
            Self::IoFailure { .. } => "CTDD-RIG-012",
            Self::SutModifiedDuringRun { .. } => "CTDD-RIG-013",
            Self::NonDeterministicRigPlan { .. } => "CTDD-RIG-014",
            Self::CassetteReplayMismatch { .. } => "CTDD-RIG-015",
            Self::LedgerFailure(_) => "CTDD-RIG-016",
            Self::SealFailure(_) => "CTDD-RIG-017",
            Self::VerificationFailed(_) => "CTDD-RIG-018",
            Self::SerializationFailure(_) => "CTDD-RIG-019",
            Self::WasmBinaryInvalid(_) => "CTDD-RIG-020",
            Self::WasmExecutionFault(_) => "CTDD-RIG-021",
            Self::WasmCompileFailed(_) => "CTDD-RIG-022",
            Self::PositiveControlMutantSurvived { .. } => "CTDD-RIG-023",
            Self::KeyCustodyViolation(_) => "CTDD-RIG-024",
        }
    }

    /// Returns the Chatman equation failure taxonomy term broken by this error.
    #[must_use]
    pub const fn broken_term(&self) -> &'static str {
        match self {
            Self::ManifestParse(_)
            | Self::UnsupportedSchemaVersion { .. }
            | Self::DuplicateEnvelopeId(_)
            | Self::InvalidEnvelopeBounds { .. }
            | Self::InvalidBudget { .. }
            | Self::InvalidCombinatorialStrength(_)
            | Self::UnknownNatoCourt(_)
            | Self::IoFailure { .. }
            | Self::WasmBinaryInvalid(_)
            | Self::WasmCompileFailed(_) => "mu_on_O",
            Self::SutModificationForbidden
            | Self::EmptyEnvelopes
            | Self::InvalidSealingContract(_)
            | Self::EmptyNatoCourts
            | Self::PositiveControlMutantSurvived { .. } => "admission_vacuous",
            Self::SutModifiedDuringRun { .. }
            | Self::NonDeterministicRigPlan { .. }
            | Self::WasmExecutionFault(_) => "mu_unlawful",
            Self::LedgerFailure(_) | Self::SerializationFailure(_) => "R_missing_consequence",
            Self::CassetteReplayMismatch { .. } => "R_missing_replay",
            Self::SealFailure(_) | Self::VerificationFailed(_) => "R_missing_standing",
            Self::KeyCustodyViolation(_) => "R_missing_authority",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DualRailVerdict, GallStanding, RigError, RigRefusalReason, RigVerdict,
        VERDICT_FAIL_CODEWORD, VERDICT_PASS_CODEWORD, VERDICT_REFUSED_CODEWORD,
        VERDICT_SCRAM_TOMBSTONED_CODEWORD,
    };
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeSet;

    const ALLOWED_TERMS: [&str; 7] = [
        "mu_on_O",
        "admission_vacuous",
        "mu_unlawful",
        "R_missing_consequence",
        "R_missing_replay",
        "R_missing_standing",
        "R_missing_authority",
    ];

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct TomlWrapper<T> {
        value: T,
    }

    fn all_error_samples() -> Vec<(RigError, &'static str, &'static str)> {
        vec![
            (RigError::ManifestParse("bad toml".to_owned()), "CTDD-RIG-001", "mu_on_O"),
            (
                RigError::UnsupportedSchemaVersion {
                    expected: "ctdd.rig.v1".to_owned(),
                    actual: "ctdd.rig.v0".to_owned(),
                },
                "CTDD-RIG-002",
                "mu_on_O",
            ),
            (RigError::SutModificationForbidden, "CTDD-RIG-003", "admission_vacuous"),
            (RigError::EmptyEnvelopes, "CTDD-RIG-004", "admission_vacuous"),
            (RigError::DuplicateEnvelopeId("alpha_limit".to_owned()), "CTDD-RIG-005", "mu_on_O"),
            (
                RigError::InvalidEnvelopeBounds {
                    id: "alpha_limit".to_owned(),
                    min: 10.0,
                    max: 5.0,
                },
                "CTDD-RIG-006",
                "mu_on_O",
            ),
            (
                RigError::InvalidBudget {
                    field: "wcet_budget_us",
                    detail: "must be <= tick_budget_us".to_owned(),
                },
                "CTDD-RIG-007",
                "mu_on_O",
            ),
            (RigError::InvalidCombinatorialStrength(9), "CTDD-RIG-008", "mu_on_O"),
            (
                RigError::InvalidSealingContract("expected ML-DSA-65 or ML-DSA-87".to_owned()),
                "CTDD-RIG-009",
                "admission_vacuous",
            ),
            (RigError::UnknownNatoCourt("N99".to_owned()), "CTDD-RIG-010", "mu_on_O"),
            (RigError::EmptyNatoCourts, "CTDD-RIG-011", "admission_vacuous"),
            (
                RigError::IoFailure {
                    path: "/nonexistent".to_owned(),
                    detail: "not found".to_owned(),
                },
                "CTDD-RIG-012",
                "mu_on_O",
            ),
            (
                RigError::SutModifiedDuringRun {
                    before: "aaa".to_owned(),
                    after: "bbb".to_owned(),
                },
                "CTDD-RIG-013",
                "mu_unlawful",
            ),
            (
                RigError::NonDeterministicRigPlan {
                    first: "111".to_owned(),
                    second: "222".to_owned(),
                },
                "CTDD-RIG-014",
                "mu_unlawful",
            ),
            (
                RigError::CassetteReplayMismatch {
                    cassette_id: "cas-01".to_owned(),
                    detail: "no fault observed".to_owned(),
                },
                "CTDD-RIG-015",
                "R_missing_replay",
            ),
            (
                RigError::LedgerFailure("chain break".to_owned()),
                "CTDD-RIG-016",
                "R_missing_consequence",
            ),
            (
                RigError::SealFailure("bad signature".to_owned()),
                "CTDD-RIG-017",
                "R_missing_standing",
            ),
            (
                RigError::VerificationFailed("digest mismatch".to_owned()),
                "CTDD-RIG-018",
                "R_missing_standing",
            ),
            (
                RigError::SerializationFailure("toml error".to_owned()),
                "CTDD-RIG-019",
                "R_missing_consequence",
            ),
            (RigError::WasmBinaryInvalid("bad magic".to_owned()), "CTDD-RIG-020", "mu_on_O"),
            (
                RigError::WasmExecutionFault("fuel exhausted".to_owned()),
                "CTDD-RIG-021",
                "mu_unlawful",
            ),
            (RigError::WasmCompileFailed("exit 1".to_owned()), "CTDD-RIG-022", "mu_on_O"),
            (
                RigError::PositiveControlMutantSurvived { mutant_id: "mut-001".to_owned() },
                "CTDD-RIG-023",
                "admission_vacuous",
            ),
            (
                RigError::KeyCustodyViolation("deterministic seed cannot claim Alive".to_owned()),
                "CTDD-RIG-024",
                "R_missing_authority",
            ),
        ]
    }

    #[test]
    fn all_error_variants_have_unique_codes_valid_terms_and_display() {
        let samples = all_error_samples();
        assert_eq!(samples.len(), 24);

        let mut seen_codes = BTreeSet::new();
        let mut seen_terms = BTreeSet::new();

        for (err, expected_code, expected_term) in samples {
            let code = err.code();
            let term = err.broken_term();
            let display = err.to_string();

            assert_eq!(code, expected_code);
            assert_eq!(term, expected_term);
            assert!(ALLOWED_TERMS.contains(&term), "unexpected broken_term: {term}");
            assert!(!display.trim().is_empty(), "empty Display string for {code}");
            assert!(seen_codes.insert(code), "duplicate error code: {code}");
            let _ = seen_terms.insert(term);
        }

        assert_eq!(seen_codes.len(), 24);
        assert_eq!(seen_terms.len(), ALLOWED_TERMS.len());
    }

    #[test]
    fn gall_standing_labels_and_serde_roundtrip() {
        let cases = [
            (GallStanding::Alive, "ALIVE"),
            (GallStanding::PartialAlive, "PARTIAL_ALIVE"),
            (GallStanding::Blocked, "BLOCKED"),
            (GallStanding::BuildBroken, "BUILD_BROKEN"),
            (GallStanding::Unknown, "UNKNOWN"),
            (GallStanding::Unsupported, "UNSUPPORTED"),
        ];

        for (standing, expected_label) in cases {
            assert_eq!(standing.as_str(), expected_label);
            assert_eq!(standing.to_string(), expected_label);

            let encoded = toml::to_string(&TomlWrapper { value: standing });
            assert!(encoded.is_ok());
            if let Ok(raw_toml) = encoded {
                let decoded = toml::from_str::<TomlWrapper<GallStanding>>(&raw_toml);
                assert!(matches!(decoded, Ok(val) if val.value == standing));
            }
        }
    }

    #[test]
    fn rig_verdict_labels_and_serde_roundtrip() {
        let cases = [
            (RigVerdict::Pass, "PASS"),
            (RigVerdict::Fail, "FAIL"),
            (RigVerdict::Refused, "REFUSED"),
        ];

        for (verdict, expected_label) in cases {
            assert_eq!(verdict.as_str(), expected_label);
            assert_eq!(verdict.to_string(), expected_label);

            let encoded = toml::to_string(&TomlWrapper { value: verdict });
            assert!(encoded.is_ok());
            if let Ok(raw_toml) = encoded {
                let decoded = toml::from_str::<TomlWrapper<RigVerdict>>(&raw_toml);
                assert!(matches!(decoded, Ok(val) if val.value == verdict));
            }
        }
    }

    #[test]
    fn dual_rail_verdict_enforces_hamming_codebook_and_weaklink_absorbing_zero() {
        for verdict in [RigVerdict::Pass, RigVerdict::Fail, RigVerdict::Refused] {
            let dual = DualRailVerdict::encode(verdict);
            assert_eq!(dual.rail_pos ^ dual.rail_neg, u64::MAX);
            assert_eq!(dual.decode(), Ok(verdict));

            let combined_ok = DualRailVerdict::strong_weak_combine(true, dual);
            assert_eq!(combined_ok.decode(), Ok(verdict));

            let combined_tripped = DualRailVerdict::strong_weak_combine(false, dual);
            assert_eq!(combined_tripped, DualRailVerdict::scram_tombstoned());
            assert!(matches!(combined_tripped.decode(), Err(RigError::VerificationFailed(_))));

            for bit in [0_u32, 17, 63] {
                let mut flipped_pos = dual;
                flipped_pos.rail_pos ^= 1_u64 << bit;
                assert!(matches!(flipped_pos.decode(), Err(RigError::VerificationFailed(_))));

                let mut flipped_both = dual;
                flipped_both.rail_pos ^= 1_u64 << bit;
                flipped_both.rail_neg ^= 1_u64 << bit;
                assert!(matches!(flipped_both.decode(), Err(RigError::VerificationFailed(_))));
            }
        }
    }

    #[test]
    fn refusal_reasons_are_stable_labels_and_collapse_to_refused() {
        assert_eq!(RigRefusalReason::PositiveControl.as_str(), "positive_control");
        assert_eq!(
            RigRefusalReason::DissimilarVoterDivergence.as_str(),
            "dissimilar_voter_divergence"
        );
        assert_eq!(RigRefusalReason::PositiveControl.to_string(), "positive_control");
        for reason in
            [RigRefusalReason::PositiveControl, RigRefusalReason::DissimilarVoterDivergence]
        {
            assert_eq!(RigVerdict::refused(reason), RigVerdict::Refused);
            assert_eq!(RigVerdict::refused(reason).as_str(), "REFUSED");
        }
    }

    #[test]
    fn verdict_codebook_pairwise_hamming_distance_is_at_least_16() {
        let words = [
            VERDICT_PASS_CODEWORD,
            VERDICT_FAIL_CODEWORD,
            VERDICT_REFUSED_CODEWORD,
            VERDICT_SCRAM_TOMBSTONED_CODEWORD,
        ];
        for (i, &word) in words.iter().enumerate() {
            for &other in words.iter().skip(i + 1) {
                let distance = (word ^ other).count_ones();
                assert!(
                    distance >= 16,
                    "codebook pair distance {distance} < 16: {word:#x}/{other:#x}"
                );
            }
            assert_eq!(word ^ !word, u64::MAX, "dual-rail complement parity violated");
        }
        assert_eq!(DualRailVerdict::encode(RigVerdict::Refused).rail_pos, VERDICT_REFUSED_CODEWORD);
        assert_eq!(DualRailVerdict::scram_tombstoned().rail_pos, VERDICT_SCRAM_TOMBSTONED_CODEWORD);
    }
}
