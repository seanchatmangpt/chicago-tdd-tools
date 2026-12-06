//! Submarine patrol endurance plane.
//!
//! Models brownout power cuts, torn-write persistence, epoch rollover, and
//! time-compressed `10^10`-cycle burn-in.
//!
//! # Deterministic endurance model
//!
//! Every quantity in this plane is measured in deterministic guest units, not
//! host wall-clock: guest *instructions* (the exact interpreter instruction
//! fuel reported per [`crate::rig_compiler::digital_twin::ExternalSutKernel`]
//! step) and guest *ticks* (bus frames delivered). The spec's `"< 10 ms"`
//! brownout-recovery claim is recorded as a wall-clock measurement in
//! [`brownout::ColdIronController`] and echoed in reports; it is never encoded
//! as a coded assertion.
//!
//! # Time compression (burn-in)
//!
//! A `10^10`-cycle patrol soak is delivered by closed-form acceleration of the
//! deterministic loop, not by waiting. The model and its assumptions:
//!
//! 1. **State-class constancy.** A guest stepped on nominal patrol frames has
//!    a per-cycle transition that is fully determined by its input class
//!    (nominal vs. latched) and carries no hidden per-cycle state beyond the
//!    sticky scram latch. This is *verified*, not assumed: a calibration
//!    window executes real cycles and requires uniform per-cycle instruction
//!    fuel and a uniform fail-closed-action fingerprint; every compressed span
//!    is followed by a real sample window whose fuel and fingerprint must
//!    match the calibration baseline exactly
//!    ([`EnduranceError::NonUniformCycleFuel`],
//!    [`EnduranceError::ModelFingerprintDrift`]).
//! 2. **Closed-form advance.** Under the verified invariant, advancing `k`
//!    compressed cycles is observationally equivalent to executing `k` real
//!    cycles: cycle, tick, and instruction counters advance by `k`,
//!    `k`, and `k * fuel_per_cycle` respectively. The executed/compressed
//!    split is reported honestly in [`burn_in::SoakReport`].
//! 3. **Refusal storm.** A `99.999%` refusal storm is modeled as one real
//!    latch-tripping frame followed by compressed refusal-grade cycles;
//!    sampled windows after the storm must still observe the mandated scram
//!    action, proving the latch policy survives the storm.
//! 4. **Zero post-boot allocation and `delta RSS = 0 B`.** The guest's page
//!    watermark and RSS are sampled before and after the soak and must be
//!    identical ([`EnduranceError::PageWatermarkGrowth`],
//!    [`EnduranceError::RssDriftDetected`]). The host-side controllers are
//!    fixed-capacity by construction: every field is a fixed-width integer,
//!    duration, or enum; no heap allocation occurs after construction, and
//!    allocation only ever happens on typed refusal (error string) paths.
//!
//! # Irreversible scram latch
//!
//! [`latch::ScramLatch`] implements the `SUBSAFE` / `IEEE 603` irreversible
//! trip: clearing requires a Two-Person Integrity reset with two *distinct*
//! non-zero authorized tokens ([`latch::ResetToken`]); every refused attempt
//! is counted in the audit trail.

/// Power Bird cold-iron brownout controller with instruction-granular power cuts.
pub mod brownout;
/// Time-compressed patrol burn-in runner and epoch rollover clock.
pub mod burn_in;
/// Irreversible `SUBSAFE` scram latch with Two-Person Integrity reset authority.
pub mod latch;
/// Shadow-page atomic `NVMe` torn-write persistence model and naive negative control.
pub mod torn_write;

pub use brownout::{ColdIronController, CutTickReport};
pub use burn_in::{PatrolClock, SoakReport, SoakRunner, StormSummary, SPEC_PATROL_BURN_IN_CYCLES};
pub use latch::{ResetToken, ScramLatch, ScramReason};
pub use torn_write::{
    NaiveInPlaceBlock, NvmeTornWriteBlock, TornWriteOutcome, BLOCK_BYTES, BLOCK_WORDS,
};

use crate::rig_compiler::manifest::FailClosedAction;

/// Typed refusal for every fail-closed transition in the patrol endurance
/// plane.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnduranceError {
    /// Brownout stride was zero (a cut cannot land on a zero-width boundary).
    #[error("brownout stride must be at least one guest instruction")]
    ZeroBrownoutStride,

    /// Two-Person Integrity reset refused because the latch is not tripped.
    #[error("two-person reset refused: scram latch is not tripped")]
    ResetNotLatched,

    /// Two-Person Integrity reset refused because a token is all-zero.
    #[error("two-person reset refused: all-zero reset token is never issued")]
    ResetTokenEmpty,

    /// Two-Person Integrity reset refused because both tokens are identical.
    #[error("two-person reset refused: identical tokens violate two-person integrity")]
    ResetTokensIdentical,

    /// Patrol telemetry ledger diverged from the monotonic cycle accounting.
    #[error("telemetry drift of {drift_cycles} cycles at guest tick {tick}")]
    TelemetryDrift {
        /// Absolute cycle-count divergence observed.
        drift_cycles: u128,
        /// Guest-visible (wrapping) tick at which the drift was detected.
        tick: u64,
    },

    /// Calibration window observed non-uniform per-cycle instruction fuel.
    #[error("non-uniform cycle fuel at cycle {cycle}: expected {expected}, observed {observed}")]
    NonUniformCycleFuel {
        /// Cycle index (within the current window) where the divergence occurred.
        cycle: u64,
        /// Baseline instruction fuel established by the first cycle.
        expected: u64,
        /// Diverging instruction fuel observed.
        observed: u64,
    },

    /// A compressed-span sample window diverged from the calibration
    /// fingerprint, refuting the time-compression model.
    #[error(
        "compression model violated at cycle {cycle}: expected action {expected:?}, observed {observed:?}"
    )]
    ModelFingerprintDrift {
        /// Absolute cycle index where the fingerprint diverged.
        cycle: u64,
        /// Calibration-baseline fail-closed action.
        expected: Option<FailClosedAction>,
        /// Observed fail-closed action in the sample window.
        observed: Option<FailClosedAction>,
    },

    /// Guest linear-memory page watermark grew after boot.
    #[error("post-boot allocation: page watermark grew from {before} to {after}")]
    PageWatermarkGrowth {
        /// Page watermark sampled at boot.
        before: u32,
        /// Page watermark sampled after the soak.
        after: u32,
    },

    /// Guest resident set size changed across the soak (`delta RSS != 0 B`).
    #[error("nonzero RSS delta: initial {initial_bytes} bytes, final {final_bytes} bytes")]
    RssDriftDetected {
        /// RSS sampled at boot in bytes.
        initial_bytes: u64,
        /// RSS sampled after the soak in bytes.
        final_bytes: u64,
    },

    /// Warm-restart replay diverged from the pre-cut guest action.
    #[error(
        "recovery replay mismatch at cut {cut_index}: pre-cut action {expected:?}, replayed {observed:?}"
    )]
    ReplayActionMismatch {
        /// Ordinal index of the brownout cut (1-based).
        cut_index: u64,
        /// Fail-closed action observed immediately before the cut.
        expected: Option<FailClosedAction>,
        /// Fail-closed action observed on the deterministic replay.
        observed: Option<FailClosedAction>,
    },

    /// Latch probe after a cold-iron cut lost the mandated fail-closed action.
    #[error("scram latch lost across power cut {cut_index} (stride {stride})")]
    LatchLostAcrossCut {
        /// Ordinal index of the brownout cut (1-based).
        cut_index: u64,
        /// Cut stride in guest instructions.
        stride: u64,
    },

    /// A torn write produced a hybrid block (neither the old nor the new
    /// committed content), which the commit protocol must make unrepresentable.
    #[error("torn write produced a hybrid block: neither committed-old nor shadow-new")]
    TornWriteHybrid,

    /// Torn-write progress exceeded the fixed block word count.
    #[error("torn-write progress {progress} words exceeds {words}-word block")]
    TornWriteProgressInvalid {
        /// Declared words completed before the interruption.
        progress: usize,
        /// Fixed block capacity in words.
        words: usize,
    },

    /// A patrol-clock delta would overflow the monotonic ledger.
    #[error("patrol clock delta {delta} overflows the monotonic ledger")]
    LedgerOverflow {
        /// Refused delta in cycles.
        delta: u64,
    },
}
