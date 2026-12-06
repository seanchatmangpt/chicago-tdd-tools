#![cfg(feature = "rig-compiler")]
//! `O(1)`-state online statistics for `10^10`-event patrol campaigns.
//!
//! Every accumulator in this module holds a fixed number of machine words
//! regardless of how many events it observes: Welford mean/variance,
//! fuel and RSS watermarks, and an `EWMA` + `CUSUM` drift sentinel with a
//! deterministic trip threshold.

use crate::rig_compiler::error::RigError;

/// Default `EWMA` smoothing factor, matching the `PIRANHA` telemetry
/// profile (`alpha = 0.2`).
pub const DEFAULT_EWMA_ALPHA: f64 = 0.2;
/// Default `CUSUM` drift allowance in observed units: increments below
/// this slack never accumulate toward a trip.
pub const DEFAULT_DRIFT_ALLOWANCE: f64 = 5.0;
/// Default deterministic `CUSUM` trip threshold in observed units.
///
/// Calibrated so a sustained `+30`-unit level shift against the
/// [`DEFAULT_DRIFT_ALLOWANCE`] slack trips within two ticks while a
/// stationary stream never accumulates: the transition excess of a
/// `+30` shift under `alpha = 0.2` peaks near `57` units, and the
/// stationary amplitude is zero.
pub const DEFAULT_DRIFT_TRIP_THRESHOLD: f64 = 40.0;

/// Exact single-pass mean and sample variance (Welford's recurrence).
///
/// Holds three machine words plus a count: constant state across any
/// number of observations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WelfordAccumulator {
    count: u64,
    mean: f64,
    m2: f64,
}

impl WelfordAccumulator {
    /// Construct an empty accumulator.
    #[must_use]
    pub const fn new() -> Self {
        Self { count: 0, mean: 0.0, m2: 0.0 }
    }

    /// Observe one finite sample, updating the online mean and `M2` moment.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] when `sample` is `NaN` or
    /// infinite; the accumulator is left untouched (fail closed).
    pub fn observe(&mut self, sample: f64) -> Result<(), RigError> {
        if !sample.is_finite() {
            return Err(RigError::VerificationFailed(
                "historian refused non-finite Welford sample".to_owned(),
            ));
        }
        let next_count = self.count.saturating_add(1);
        let n = u64_to_f64(next_count);
        let delta = sample - self.mean;
        self.mean += delta / n;
        let delta2 = sample - self.mean;
        self.m2 = delta.mul_add(delta2, self.m2);
        self.count = next_count;
        Ok(())
    }

    /// Number of observations absorbed so far.
    #[must_use]
    pub const fn count(&self) -> u64 {
        self.count
    }

    /// Online arithmetic mean (`0.0` before any observation).
    #[must_use]
    pub const fn mean(&self) -> f64 {
        self.mean
    }

    /// Online sample variance (`m2 / (n - 1)` when `n > 1`, else `0.0`).
    #[must_use]
    pub fn sample_variance(&self) -> f64 {
        if self.count > 1 {
            self.m2 / u64_to_f64(self.count - 1)
        } else {
            0.0
        }
    }
}

impl Default for WelfordAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

/// `O(1)` fuel and resident-memory watermarks across a patrol campaign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatrolWatermarks {
    total_ticks: u64,
    max_fuel: u64,
    initial_rss: Option<u64>,
    peak_residency: u64,
    final_rss: u64,
}

impl PatrolWatermarks {
    /// Construct an empty watermark set.
    #[must_use]
    pub const fn new() -> Self {
        Self { total_ticks: 0, max_fuel: 0, initial_rss: None, peak_residency: 0, final_rss: 0 }
    }

    /// Record one tick's instruction fuel and resident-page count.
    ///
    /// Updates the maximum `WCET` fuel watermark, the initial/peak/final
    /// residency watermarks, and the tick count in `O(1)`.
    pub fn record(&mut self, fuel_used: u64, rss_pages: u64) {
        self.total_ticks = self.total_ticks.saturating_add(1);
        self.max_fuel = self.max_fuel.max(fuel_used);
        if self.initial_rss.is_none() {
            self.initial_rss = Some(rss_pages);
        }
        self.peak_residency = self.peak_residency.max(rss_pages);
        self.final_rss = rss_pages;
    }

    /// Ticks recorded so far.
    #[must_use]
    pub const fn total_ticks(&self) -> u64 {
        self.total_ticks
    }

    /// Maximum instruction fuel observed on any single tick.
    #[must_use]
    pub const fn max_fuel(&self) -> u64 {
        self.max_fuel
    }

    /// Resident pages on the first recorded tick.
    #[must_use]
    pub const fn initial_rss(&self) -> Option<u64> {
        self.initial_rss
    }

    /// Maximum resident pages observed across all ticks.
    #[must_use]
    pub const fn peak_residency(&self) -> u64 {
        self.peak_residency
    }

    /// Resident pages on the most recent recorded tick.
    #[must_use]
    pub const fn final_rss(&self) -> u64 {
        self.final_rss
    }

    /// Signed residency change `final - initial` in pages, saturating.
    #[must_use]
    pub fn delta_rss(&self) -> i64 {
        let Some(initial) = self.initial_rss else {
            return 0;
        };
        if self.final_rss >= initial {
            i64::try_from(self.final_rss - initial).unwrap_or(i64::MAX)
        } else {
            -i64::try_from(initial - self.final_rss).unwrap_or(i64::MAX)
        }
    }
}

impl Default for PatrolWatermarks {
    fn default() -> Self {
        Self::new()
    }
}

/// Snapshot of [`DriftSentinel`] state after one observation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriftStatus {
    /// Current `EWMA` estimate in observed units.
    pub ewma: f64,
    /// Current positive `CUSUM` drift accumulator in observed units.
    pub cusum: f64,
    /// Whether the deterministic trip threshold has been crossed (latched).
    pub tripped: bool,
}

/// `EWMA` + `CUSUM` drift sentinel with a deterministic trip threshold.
///
/// Increments of the observed statistic above `allowance` accumulate into
/// the `CUSUM`; the sentinel latches `tripped` when the accumulator
/// crosses `trip_threshold`. The recurrence is fully deterministic: the
/// same observation sequence always produces the same trip decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriftSentinel {
    alpha: f64,
    allowance: f64,
    trip_threshold: f64,
    ewma: f64,
    cusum: f64,
    primed: bool,
    tripped: bool,
}

impl DriftSentinel {
    /// Construct a sentinel with `alpha` `EWMA` smoothing, `allowance`
    /// drift slack, and `trip_threshold` deterministic trip bound.
    ///
    /// # Errors
    /// Returns [`RigError::InvalidBudget`] when `alpha` is outside
    /// `(0.0, 1.0]`, when `allowance` is negative or non-finite, or when
    /// `trip_threshold` is not a positive finite number.
    pub fn new(alpha: f64, allowance: f64, trip_threshold: f64) -> Result<Self, RigError> {
        if alpha <= 0.0 || alpha > 1.0 {
            return Err(RigError::InvalidBudget {
                field: "historian_drift_alpha",
                detail: format!("EWMA alpha {alpha} must lie in (0.0, 1.0]"),
            });
        }
        if !allowance.is_finite() || allowance < 0.0 {
            return Err(RigError::InvalidBudget {
                field: "historian_drift_allowance",
                detail: format!("drift allowance {allowance} must be finite and non-negative"),
            });
        }
        if !trip_threshold.is_finite() || trip_threshold <= 0.0 {
            return Err(RigError::InvalidBudget {
                field: "historian_drift_trip_threshold",
                detail: format!("trip threshold {trip_threshold} must be positive and finite"),
            });
        }
        Ok(Self {
            alpha,
            allowance,
            trip_threshold,
            ewma: 0.0,
            cusum: 0.0,
            primed: false,
            tripped: false,
        })
    }

    /// Construct a sentinel with the `PIRANHA` defaults ([`DEFAULT_EWMA_ALPHA`],
    /// [`DEFAULT_DRIFT_ALLOWANCE`], [`DEFAULT_DRIFT_TRIP_THRESHOLD`]).
    ///
    /// # Errors
    /// Same refusal rules as [`DriftSentinel::new`]; the defaults always
    /// satisfy them.
    pub fn piranha() -> Result<Self, RigError> {
        Self::new(DEFAULT_EWMA_ALPHA, DEFAULT_DRIFT_ALLOWANCE, DEFAULT_DRIFT_TRIP_THRESHOLD)
    }

    /// Observe one finite sample of the monitored statistic.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] when `sample` is `NaN` or
    /// infinite; the sentinel state is left untouched (fail closed).
    pub fn observe(&mut self, sample: f64) -> Result<DriftStatus, RigError> {
        if !sample.is_finite() {
            return Err(RigError::VerificationFailed(
                "historian refused non-finite drift sample".to_owned(),
            ));
        }
        if self.primed {
            let increment = sample - self.ewma - self.allowance;
            self.cusum = (self.cusum + increment).max(0.0);
            self.ewma = self.alpha.mul_add(sample, (1.0 - self.alpha) * self.ewma);
        } else {
            self.ewma = sample;
            self.primed = true;
        }
        if self.cusum > self.trip_threshold {
            self.tripped = true;
        }
        Ok(DriftStatus { ewma: self.ewma, cusum: self.cusum, tripped: self.tripped })
    }

    /// Whether the trip threshold has been crossed (latched once tripped).
    #[must_use]
    pub const fn tripped(&self) -> bool {
        self.tripped
    }

    /// Current positive `CUSUM` accumulator.
    #[must_use]
    pub const fn cusum(&self) -> f64 {
        self.cusum
    }

    /// Current `EWMA` estimate.
    #[must_use]
    pub const fn ewma(&self) -> f64 {
        self.ewma
    }
}

#[must_use]
fn u64_to_f64(value: u64) -> f64 {
    let high = u32::try_from(value >> 32).unwrap_or(u32::MAX);
    let low = u32::try_from(value & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    f64::from(high).mul_add(4_294_967_296.0, f64::from(low))
}
