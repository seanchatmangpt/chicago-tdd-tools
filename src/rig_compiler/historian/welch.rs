#![cfg(feature = "rig-compiler")]
//! Welch's t-test constant-time audit across two timing classes.
//!
//! Mirrors the `dudect` two-class campaign: one accumulator absorbs
//! execution timings measured under fixed secret inputs, the other under
//! random secret inputs. The Welch t-statistic
//!
//! `t = (mean_fixed - mean_secret) / sqrt(var_fixed/n_fixed + var_secret/n_secret)`
//!
//! is evaluated against a configurable bound. Bound note: the release
//! formula section mandates `|t| < 4.5` while court row `N08` mandates
//! `|t| < 4`. The bound is therefore a parameter, and
//! [`DEFAULT_WELCH_T_BOUND`] resolves the conflict at `4.5`.

use crate::rig_compiler::error::RigError;
use crate::rig_compiler::historian::stats::WelfordAccumulator;

/// Default constant-time bound applied to `|t|`.
///
/// The release formula section (`dudect`) mandates `|t| < 4.5`; court
/// table row `N08` mandates `|t| < 4`. The bound is a parameter on
/// [`TwoClassTimingTest::within_bound`] and
/// [`TwoClassTimingTest::verify`], and this default records the lenient
/// reading (`4.5`). Callers enforcing the court-table reading pass `4.0`
/// explicitly.
pub const DEFAULT_WELCH_T_BOUND: f64 = 4.5;

/// Streaming timing accumulator for one `dudect` class.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimingClassAccumulator {
    timings: WelfordAccumulator,
}

impl TimingClassAccumulator {
    /// Construct an empty class accumulator.
    #[must_use]
    pub const fn new() -> Self {
        Self { timings: WelfordAccumulator::new() }
    }

    /// Observe one execution timing in microseconds.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] when the converted timing
    /// is non-finite (fail closed); the accumulator is untouched.
    pub fn observe(&mut self, timing_us: u64) -> Result<(), RigError> {
        self.timings.observe(u64_to_f64(timing_us))
    }

    /// Samples absorbed by this class.
    #[must_use]
    pub const fn count(&self) -> u64 {
        self.timings.count()
    }

    /// Mean timing of this class in microseconds.
    #[must_use]
    pub const fn mean_us(&self) -> f64 {
        self.timings.mean()
    }

    /// Sample variance of this class in squared microseconds.
    #[must_use]
    pub fn variance_us(&self) -> f64 {
        self.timings.sample_variance()
    }
}

impl Default for TimingClassAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

/// Two-class Welch t-test over fixed versus random secret timing traces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TwoClassTimingTest {
    fixed: TimingClassAccumulator,
    secret: TimingClassAccumulator,
}

impl TwoClassTimingTest {
    /// Construct an empty two-class test.
    #[must_use]
    pub const fn new() -> Self {
        Self { fixed: TimingClassAccumulator::new(), secret: TimingClassAccumulator::new() }
    }

    /// Observe one timing measured under a fixed secret input.
    ///
    /// # Errors
    /// Propagates [`TimingClassAccumulator::observe`] refusals.
    pub fn observe_fixed(&mut self, timing_us: u64) -> Result<(), RigError> {
        self.fixed.observe(timing_us)
    }

    /// Observe one timing measured under a random secret input.
    ///
    /// # Errors
    /// Propagates [`TimingClassAccumulator::observe`] refusals.
    pub fn observe_secret(&mut self, timing_us: u64) -> Result<(), RigError> {
        self.secret.observe(timing_us)
    }

    /// Accumulator for the fixed-input timing class.
    #[must_use]
    pub const fn fixed_class(&self) -> &TimingClassAccumulator {
        &self.fixed
    }

    /// Accumulator for the random-secret-input timing class.
    #[must_use]
    pub const fn secret_class(&self) -> &TimingClassAccumulator {
        &self.secret
    }

    /// Compute the Welch t-statistic across the two timing classes.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] when either class holds
    /// fewer than two samples or when both classes are degenerate
    /// (zero combined variance), because the statistic is then undefined
    /// and evaluation must fail closed instead of silently passing.
    pub fn t_statistic(&self) -> Result<f64, RigError> {
        let n_fixed = u64_to_f64(self.fixed.count());
        let n_secret = u64_to_f64(self.secret.count());
        if self.fixed.count() < 2 || self.secret.count() < 2 {
            return Err(RigError::VerificationFailed(format!(
                "Welch t-test needs >= 2 samples per class (fixed {}, secret {})",
                self.fixed.count(),
                self.secret.count(),
            )));
        }
        let variance_term =
            self.fixed.variance_us() / n_fixed + self.secret.variance_us() / n_secret;
        if variance_term <= 0.0 || !variance_term.is_finite() {
            return Err(RigError::VerificationFailed(
                "Welch t-test undefined for degenerate zero-variance timing classes".to_owned(),
            ));
        }
        let denominator = variance_term.sqrt();
        Ok((self.fixed.mean_us() - self.secret.mean_us()) / denominator)
    }

    /// Evaluate `|t| < bound` against this test's samples.
    ///
    /// # Errors
    /// Returns [`RigError::InvalidBudget`] when `bound` is non-finite or
    /// not positive, and propagates [`TwoClassTimingTest::t_statistic`]
    /// refusals.
    pub fn within_bound(&self, bound: f64) -> Result<bool, RigError> {
        Self::validate_bound(bound)?;
        let t = self.t_statistic()?;
        Ok(t.abs() < bound)
    }

    /// Verify constant-time non-interference: `|t|` must fall below
    /// `bound`, failing closed otherwise.
    ///
    /// # Errors
    /// Returns [`RigError::InvalidBudget`] when `bound` is non-finite or
    /// not positive, propagates [`TwoClassTimingTest::t_statistic`]
    /// refusals, and returns [`RigError::VerificationFailed`] when the
    /// measured `|t|` meets or exceeds `bound`.
    pub fn verify(&self, bound: f64) -> Result<(), RigError> {
        Self::validate_bound(bound)?;
        let t = self.t_statistic()?;
        if t.abs() >= bound {
            return Err(RigError::VerificationFailed(format!(
                "constant-time court refused: |t| = {} meets or exceeds bound {bound}",
                t.abs()
            )));
        }
        Ok(())
    }

    fn validate_bound(bound: f64) -> Result<(), RigError> {
        if !bound.is_finite() || bound <= 0.0 {
            return Err(RigError::InvalidBudget {
                field: "historian_welch_t_bound",
                detail: format!("Welch bound {bound} must be positive and finite"),
            });
        }
        Ok(())
    }
}

impl Default for TwoClassTimingTest {
    fn default() -> Self {
        Self::new()
    }
}

#[must_use]
fn u64_to_f64(value: u64) -> f64 {
    let high = u32::try_from(value >> 32).unwrap_or(u32::MAX);
    let low = u32::try_from(value & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    f64::from(high).mul_add(4_294_967_296.0, f64::from(low))
}
