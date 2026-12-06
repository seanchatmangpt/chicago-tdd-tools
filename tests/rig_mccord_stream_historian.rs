//! Bounded-memory stream historian tests for [`ColumnarRingBatch`],
//! [`WelfordAccumulator`], [`DriftSentinel`], and [`TwoClassTimingTest`]:
//! constant consumer memory across long campaigns, fail-closed signal
//! admission, tamper-evident chunk-digest chaining, deterministic drift
//! trips, and the parameterized Welch constant-time bound.
//!
//! Unwrap/expect/panic are denied in this target, so fallible test bodies
//! return `Result<(), RigError>` and fail through the `?` channel.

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

use chicago_tdd_tools::rig_compiler::error::RigError;
use chicago_tdd_tools::rig_compiler::historian::{
    ColumnarRingBatch, DriftSentinel, PatrolWatermarks, TickFrame, TwoClassTimingTest,
    WelfordAccumulator, DEFAULT_WELCH_T_BOUND, MAX_RING_CAPACITY,
};

#[must_use]
fn frame(tick: u64, fuel: u64, pages: u64, signal: f64, verdict: u64) -> TickFrame {
    TickFrame {
        tick,
        fuel_used: fuel,
        rss_pages: pages,
        signal_value: signal,
        verdict_word: verdict,
    }
}

#[test]
fn ring_is_bounded_across_long_campaigns_with_constant_memory() -> Result<(), RigError> {
    let capacity = 128;
    let chunk_len = 8;
    let mut batch = ColumnarRingBatch::new(capacity, chunk_len)?;
    let fresh = ColumnarRingBatch::new(capacity, chunk_len)?;
    let baseline = std::mem::size_of_val(&fresh);

    let campaign: u64 = 100_000;
    let signals = [1.0, 1.25, 1.5, 1.75, 2.0];
    for tick in 0..campaign {
        let slot = usize::try_from(tick % 5).unwrap_or(0);
        let pushed = batch.push(frame(tick, 1_000 + tick % 7, 64 + tick % 3, signals[slot], 0))?;
        assert_eq!(pushed, tick + 1);
    }

    let capacity_u64 = u64::try_from(capacity).unwrap_or(0);
    assert_eq!(batch.capacity(), capacity);
    assert_eq!(batch.total_pushed(), campaign);
    assert_eq!(batch.retained(), capacity_u64);
    assert_eq!(batch.evicted_total(), campaign - capacity_u64);
    assert_eq!(batch.oldest_tick(), Some(campaign - capacity_u64));
    assert_eq!(batch.latest_tick(), Some(campaign - 1));
    assert_eq!(batch.fuel_column().len(), capacity);
    assert_eq!(batch.signal_column().len(), capacity);
    assert_eq!(std::mem::size_of_val(&batch), baseline);

    // Every chunk is sealed once the ring has cycled at least once.
    let chunk_count = capacity / chunk_len;
    for chunk_index in 0..chunk_count {
        assert!(batch.chunk_digest_hex(chunk_index).is_some());
    }
    // Two different chunks of real data must not share a digest.
    assert_ne!(batch.chunk_digest_hex(0), batch.chunk_digest_hex(1));
    Ok(())
}

#[test]
fn ring_refuses_non_finite_signal_fail_closed() -> Result<(), RigError> {
    let mut ring = ColumnarRingBatch::new(16, 4)?;
    ring.push(frame(0, 10, 4, 1.5, 0))?;
    let digest_before = ring.summary_digest_hex();
    let count_before = ring.total_pushed();

    assert!(ring.push(frame(1, 10, 4, f64::NAN, 0)).is_err());
    assert!(ring.push(frame(2, 10, 4, f64::INFINITY, 0)).is_err());
    assert!(ring.push(frame(3, 10, 4, f64::NEG_INFINITY, 0)).is_err());

    assert_eq!(ring.total_pushed(), count_before);
    assert_eq!(ring.summary_digest_hex(), digest_before);
    assert_eq!(ring.oldest_tick(), Some(0));
    Ok(())
}

#[test]
fn chunk_digests_chain_tamper_evidently_and_deterministically() -> Result<(), RigError> {
    let mut first = ColumnarRingBatch::new(16, 4)?;
    let mut second = ColumnarRingBatch::new(16, 4)?;
    for i in 0_u64..16 {
        let admitted = first.push(frame(i, 500 + i, 32, 2.5, 9))?;
        assert_eq!(admitted, i + 1);
        second.push(frame(i, 500 + i, 32, 2.5, 9))?;
    }
    assert_eq!(first.summary_digest_hex(), second.summary_digest_hex());
    assert_eq!(first.chunk_digest_hex(0), second.chunk_digest_hex(0));
    assert_eq!(first.chunk_digest_hex(2), second.chunk_digest_hex(2));

    // A single changed signal value must change the chain.
    let mut tampered = ColumnarRingBatch::new(16, 4)?;
    for i in 0_u64..16 {
        let signal = if i == 9 { 3.0 } else { 2.5 };
        tampered.push(frame(i, 500 + i, 32, signal, 9))?;
    }
    assert_ne!(first.summary_digest_hex(), tampered.summary_digest_hex());
    assert_ne!(first.chunk_digest_hex(2), tampered.chunk_digest_hex(2));
    // Chunks outside the tampered window still seal identically.
    assert_eq!(first.chunk_digest_hex(0), tampered.chunk_digest_hex(0));

    // A partially filled ring still yields a deterministic digest.
    let mut partial = ColumnarRingBatch::new(16, 4)?;
    for i in 0_u64..7 {
        partial.push(frame(i, 1, 1, 1.0, 1))?;
    }
    assert!(partial.chunk_digest_hex(1).is_none());
    assert!(partial.chunk_digest_hex(0).is_some());
    let partial_digest = partial.summary_digest_hex();
    let mut replay = ColumnarRingBatch::new(16, 4)?;
    for i in 0_u64..7 {
        replay.push(frame(i, 1, 1, 1.0, 1))?;
    }
    assert_eq!(partial_digest, replay.summary_digest_hex());
    Ok(())
}

#[test]
fn construction_refuses_inadmissible_ring_geometry() {
    assert!(matches!(ColumnarRingBatch::new(0, 1), Err(RigError::InvalidBudget { .. })));
    assert!(matches!(
        ColumnarRingBatch::new(MAX_RING_CAPACITY + 1, 1),
        Err(RigError::InvalidBudget { .. })
    ));
    assert!(matches!(ColumnarRingBatch::new(16, 0), Err(RigError::InvalidBudget { .. })));
    assert!(matches!(ColumnarRingBatch::new(15, 4), Err(RigError::InvalidBudget { .. })));
    assert!(ColumnarRingBatch::new(16, 4).is_ok());
}

#[test]
fn welford_matches_exact_statistics_and_refuses_non_finite() -> Result<(), RigError> {
    let mut welford = WelfordAccumulator::new();
    assert_eq!(welford.count(), 0);
    for sample in [4.0, 7.0, 13.0, 16.0] {
        welford.observe(sample)?;
    }
    assert_eq!(welford.count(), 4);
    assert!((welford.mean() - 10.0).abs() < 1e-9);
    assert!((welford.sample_variance() - 30.0).abs() < 1e-9);

    let count_before = welford.count();
    let mean_before = welford.mean();
    assert!(welford.observe(f64::NAN).is_err());
    assert!(welford.observe(f64::INFINITY).is_err());
    assert_eq!(welford.count(), count_before);
    assert!((welford.mean() - mean_before).abs() < 1e-12);
    Ok(())
}

#[test]
fn watermarks_track_fuel_and_residency_in_constant_state() {
    let mut watermarks = PatrolWatermarks::new();
    assert_eq!(watermarks.initial_rss(), None);
    assert_eq!(watermarks.delta_rss(), 0);

    watermarks.record(900, 100);
    watermarks.record(1_500, 130);
    watermarks.record(1_200, 120);
    watermarks.record(1_400, 160);
    watermarks.record(800, 155);

    assert_eq!(watermarks.total_ticks(), 5);
    assert_eq!(watermarks.max_fuel(), 1_500);
    assert_eq!(watermarks.initial_rss(), Some(100));
    assert_eq!(watermarks.peak_residency(), 160);
    assert_eq!(watermarks.final_rss(), 155);
    assert_eq!(watermarks.delta_rss(), 55);
}

#[test]
fn drift_sentinel_stays_calm_on_stationary_stream() -> Result<(), RigError> {
    let mut sentinel = DriftSentinel::piranha()?;
    for tick in 0..10_000 {
        let sample = if tick % 2 == 0 { 98.0 } else { 102.0 };
        let status = sentinel.observe(sample)?;
        assert!(!status.tripped);
        assert!(status.cusum.abs() < 1e-12);
    }
    assert!(!sentinel.tripped());
    assert!(sentinel.cusum().abs() < 1e-12);
    // Alternating +/-2 under alpha = 0.2 converges to a +/-0.4
    // steady-state oscillation around 100, not to exactly 100.
    assert!((sentinel.ewma() - 100.0).abs() < 1.0);
    Ok(())
}

#[test]
fn drift_sentinel_trips_on_injected_shift_and_stays_latched() -> Result<(), RigError> {
    let mut sentinel = DriftSentinel::piranha()?;
    for _ in 0..200 {
        sentinel.observe(100.0)?;
    }
    assert!(!sentinel.tripped());

    let mut tripped_at = None;
    for step in 0..30 {
        let status = sentinel.observe(130.0)?;
        if status.tripped {
            tripped_at = Some(step);
            break;
        }
    }
    // cusum: +25 on the first shifted tick (25 < 40), +19 more on the
    // second (44 > 40): the deterministic threshold trips at step 1.
    assert_eq!(tripped_at, Some(1));
    assert!(sentinel.tripped());

    // The trip latch is absorbing: a return to baseline cannot clear it.
    for _ in 0..50 {
        sentinel.observe(100.0)?;
    }
    assert!(sentinel.tripped());
    Ok(())
}

#[test]
fn welch_identical_distributions_pass_default_bound() -> Result<(), RigError> {
    let mut test = TwoClassTimingTest::new();
    for i in 0..200 {
        let timing: u64 = if i % 2 == 0 { 100 } else { 104 };
        test.observe_fixed(timing)?;
        test.observe_secret(timing)?;
    }
    let t = test.t_statistic()?;
    assert!(t.abs() < 1e-9);
    assert!(test.within_bound(DEFAULT_WELCH_T_BOUND)?);
    assert!(test.verify(DEFAULT_WELCH_T_BOUND).is_ok());
    Ok(())
}

#[test]
fn welch_refuses_shifted_timing_class() -> Result<(), RigError> {
    let mut test = TwoClassTimingTest::new();
    for i in 0..200 {
        let fixed: u64 = if i % 2 == 0 { 100 } else { 104 };
        let secret: u64 = if i % 2 == 0 { 158 } else { 162 };
        test.observe_fixed(fixed)?;
        test.observe_secret(secret)?;
    }
    let t = test.t_statistic()?;
    assert!(t.abs() >= 4.5);
    assert!(matches!(test.verify(DEFAULT_WELCH_T_BOUND), Err(RigError::VerificationFailed(_))));
    Ok(())
}

#[test]
fn welch_bound_parameter_resolves_the_spec_conflict() -> Result<(), RigError> {
    // Fixed class {100,104} alternating; secret class {99,102} alternating;
    // 25 pairs each: |t| = 1.5 / sqrt((8 + 4.5) / 98) = 4.2 exactly.
    let mut test = TwoClassTimingTest::new();
    for i in 0..50 {
        let fixed: u64 = if i % 2 == 0 { 100 } else { 104 };
        let secret: u64 = if i % 2 == 0 { 99 } else { 102 };
        test.observe_fixed(fixed)?;
        test.observe_secret(secret)?;
    }
    let t = test.t_statistic()?;
    assert!((t.abs() - 4.2).abs() < 1e-9);
    // Lenient formula reading (|t| < 4.5) passes; strict court-table
    // reading (|t| < 4) refuses the identical trace.
    assert!(test.within_bound(4.5)?);
    assert!(!test.within_bound(4.0)?);
    assert!(test.verify(4.5).is_ok());
    assert!(matches!(test.verify(4.0), Err(RigError::VerificationFailed(_))));
    Ok(())
}

#[test]
fn welch_fails_closed_on_short_or_degenerate_classes() -> Result<(), RigError> {
    let mut short = TwoClassTimingTest::new();
    short.observe_fixed(100)?;
    short.observe_secret(101)?;
    assert!(matches!(short.t_statistic(), Err(RigError::VerificationFailed(_))));

    let mut degenerate = TwoClassTimingTest::new();
    for _ in 0..10 {
        degenerate.observe_fixed(100)?;
        degenerate.observe_secret(200)?;
    }
    assert!(matches!(degenerate.t_statistic(), Err(RigError::VerificationFailed(_))));
    assert!(degenerate.within_bound(DEFAULT_WELCH_T_BOUND).is_err());

    let mut invalid_bound = TwoClassTimingTest::new();
    for i in 0..10 {
        let fixed: u64 = if i % 2 == 0 { 100 } else { 104 };
        let secret: u64 = if i % 2 == 0 { 99 } else { 102 };
        invalid_bound.observe_fixed(fixed)?;
        invalid_bound.observe_secret(secret)?;
    }
    assert!(matches!(invalid_bound.within_bound(0.0), Err(RigError::InvalidBudget { .. })));
    assert!(matches!(invalid_bound.within_bound(f64::NAN), Err(RigError::InvalidBudget { .. })));
    Ok(())
}
