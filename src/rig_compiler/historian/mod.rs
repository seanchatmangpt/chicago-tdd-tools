#![cfg(feature = "rig-compiler")]
//! Bounded-memory streaming historian for per-tick rig telemetry.
//!
//! Stream discipline: the source length never changes the consumer's
//! memory. Every structure in this module is fixed-capacity at
//! construction, so a `10^10`-tick campaign costs the same resident bytes
//! as a ten-tick probe:
//! - [`ColumnarRingBatch`] retains per-tick frames (fuel, pages, signal
//!   values, verdicts) in fixed-capacity columnar ring batches, sealing
//!   per-chunk `BLAKE3` digests chained into a summary digest.
//! - [`WelfordAccumulator`] maintains exact single-pass mean and sample
//!   variance; [`PatrolWatermarks`] tracks fuel and RSS watermarks;
//!   [`DriftSentinel`] pairs an `EWMA` with a `CUSUM` accumulator under a
//!   deterministic trip threshold.
//! - [`TwoClassTimingTest`] evaluates Welch's t-statistic across two
//!   timing classes against a configurable constant-time bound.
//!
//! The zero-copy `avec` BEAM-to-Arrow memory turnstile is not manufactured
//! here: `avec` and Arrow are absent from `Cargo.lock`, so this plane is
//! the pure-Rust bounded-memory equivalent and the turnstile is recorded
//! as `UNSUPPORTED(dependency_not_in_lockfile)`.

pub mod ring;
pub mod stats;
pub mod welch;

pub use ring::{ColumnarRingBatch, TickFrame, MAX_RING_CAPACITY};
pub use stats::{DriftSentinel, DriftStatus, PatrolWatermarks, WelfordAccumulator};
pub use welch::{TimingClassAccumulator, TwoClassTimingTest, DEFAULT_WELCH_T_BOUND};
