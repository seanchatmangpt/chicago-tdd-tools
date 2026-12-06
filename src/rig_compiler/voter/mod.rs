#![cfg(feature = "rig-compiler")]
//! Armstrong dissimilar voter for the Sovereign Rig Compiler.
//!
//! Provides the N09 dual-rail Hamming verdict codebook and N14 dual-kernel
//! lockstep conformance.
//!
//! Joe Armstrong's discipline: two independently built components evaluate
//! the same inputs; agreement is required for a `Pass` codeword, and
//! disagreement is itself the fault signal
//! (`Refused(dissimilar_voter_divergence)`). A verdict is a Hamming-spaced
//! codeword, never a bare bit: any word outside the codebook collapses to
//! the `SCRAM_TOMBSTONED` absorbing zero.
//!
//! Composition, not reinvention: the verdict codewords and the Weaklink
//! absorbing-zero combine reuse the admitted [`crate::rig_compiler::error::DualRailVerdict`]
//! surface; the PN64 cooperative token-replay engine reuses the
//! [`crate::conformance::pn64`] field accessors and constant-time idioms.
//!
//! Submodules:
//! - [`codebook`]: dual-rail verdict codebook (N09) plus the
//!   Weaklink/Stronglink exclusion algebra.
//! - [`ocel64`]: packed OCEL64 event words (activity `[7:0]`, strictly
//!   sequential tick `[15:8]`) with typed out-of-order refusals.
//! - [`lockstep`]: PN64 token replay vs branchless bcinr partial-order
//!   kernel in lockstep over one packed stream (N14).

/// Typed refusals of the dissimilar voter plane.
///
/// Codes live in a dedicated `CTDD-VOTER-NNN` namespace so they can never
/// collide with the `CTDD-RIG-NNN` codes owned by
/// [`crate::rig_compiler::error::RigError`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VoterError {
    /// An OCEL64 event word violated the strictly sequential tick law
    /// `E_tau = E_{tau-1} + 1` (mod 256).
    #[error("out-of-order OCEL64 tick at event {index}: expected tick {expected}, found {found}")]
    TickOrderViolation {
        /// Index of the first offending event word.
        index: usize,
        /// The tick the sequential law demands (`previous + 1`).
        expected: u8,
        /// The tick actually carried by the event word.
        found: u8,
    },

    /// The PN64 cooperative token-replay engine and the branchless bcinr
    /// partial-order kernel disagreed on a transition of the same packed
    /// stream: `Refused(dissimilar_voter_divergence)`.
    #[error("dissimilar_voter_divergence at step {step}: pn64 committed={pn_committed} marking={pn_marking:#06x}, bcinr committed={bcinr_committed} marking={bcinr_marking:#06x}")]
    DissimilarVoterDivergence {
        /// Zero-based index of the first diverging transition.
        step: usize,
        /// PN64 engine commit decision.
        pn_committed: bool,
        /// PN64 engine marking after its step.
        pn_marking: u16,
        /// bcinr kernel commit decision.
        bcinr_committed: bool,
        /// bcinr kernel marking after its step.
        bcinr_marking: u16,
    },

    /// Transition table and event stream lengths differ; lockstep replay
    /// requires exactly one packed event per declared PN64 transition.
    #[error("stream length mismatch: {transitions} transitions vs {events} events")]
    StreamLengthMismatch {
        /// Number of PN64 transition words supplied.
        transitions: usize,
        /// Number of OCEL64 event words supplied.
        events: usize,
    },
}

impl VoterError {
    /// Stable diagnostic code for this refusal.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::TickOrderViolation { .. } => "CTDD-VOTER-001",
            Self::DissimilarVoterDivergence { .. } => "CTDD-VOTER-002",
            Self::StreamLengthMismatch { .. } => "CTDD-VOTER-003",
        }
    }

    /// Chatman-equation failure term broken by this refusal.
    #[must_use]
    pub const fn broken_term(&self) -> &'static str {
        match self {
            Self::TickOrderViolation { .. } | Self::StreamLengthMismatch { .. } => "mu_on_O",
            Self::DissimilarVoterDivergence { .. } => "mu_unlawful",
        }
    }
}

/// Dual-rail Hamming verdict codebook and Weaklink/Stronglink exclusion algebra (N09).
pub mod codebook;
/// PN64-vs-bcinr dual-kernel lockstep dissimilar voter (N14).
pub mod lockstep;
/// Packed OCEL64 event words with the strictly sequential tick law.
pub mod ocel64;

pub use codebook::{
    classify_codeword, exclude_total, is_codeword, min_pairwise_distance, WeakLinkSignals,
    ALL_VERDICT_CODEWORDS, MIN_PAIRWISE_DISTANCE,
};
pub use lockstep::{lockstep_replay, pn64_engine_step, BcinrKernel, LockstepOutcome, StepOutcome};
pub use ocel64::{
    activity, pack_word, payload, tick, validate_sequence, ACTIVITY_MASK, PAYLOAD_MASK,
    PAYLOAD_SHIFT, TICK_SHIFT,
};
