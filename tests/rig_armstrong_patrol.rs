//! Joe Armstrong patrol-plane integration tests: cold-iron brownout cuts,
//! torn-write persistence, epoch rollover, time-compressed burn-in, and the
//! Two-Person Integrity scram latch.
//!
//! Kill-the-process discipline: every test cuts the guest at instruction
//! boundaries and requires the system to return to a known state — the naval
//! scram latch survives every cut point, deterministic replay reproduces the
//! pre-cut action exactly, torn writes expose old-or-new (never hybrid), wrap
//! boundaries leave telemetry drift-free, and an irreversible latch is cleared
//! only by two distinct reset tokens.
//!
//! Endurance is proven by time compression: the `10^10`-cycle soak runs by
//! closed-form acceleration of the deterministic guest loop with real
//! calibration and sample windows, reporting the executed/compressed split
//! honestly. Wall-clock recovery is recorded as a measurement and echoed in
//! the lane receipt; it is never a coded assertion.
//!
//! The real external-guest surface is the compiled naval reference `.wasm`
//! binary executed by the interpreter (`WasmGuestSutKernel`); the host-side
//! `LeakKernel` in this file is a named negative control used only to prove
//! the zero-RSS audit refuses, never as a stand-in for an external SUT.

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

use std::collections::BTreeMap;

use chicago_tdd_tools::rig_compiler::digital_twin::{
    ActuatorOutput, BusFault, BusFrame, ExternalSutKernel, ReactorDefect, ReactorTripKernel,
};
use chicago_tdd_tools::rig_compiler::error::RigError;
use chicago_tdd_tools::rig_compiler::manifest::{BusProtocol, FailClosedAction, TargetProfile};
use chicago_tdd_tools::rig_compiler::patrol::torn_write::verify_discrete_outcome;
use chicago_tdd_tools::rig_compiler::patrol::{
    ColdIronController, EnduranceError, NaiveInPlaceBlock, NvmeTornWriteBlock, PatrolClock,
    ResetToken, ScramLatch, ScramReason, SoakRunner, TornWriteOutcome, BLOCK_BYTES, BLOCK_WORDS,
    SPEC_PATROL_BURN_IN_CYCLES,
};
use chicago_tdd_tools::rig_compiler::{naval_reference_wasm, WasmGuestSutKernel};

const GUEST_FUEL_BUDGET: u64 = 1_000_000;
const GUARDED_TICKS: u64 = 192;
const TRIP_TICK: u64 = 0;

/// Local test failure wrapper unifying rig and patrol refusals.
#[derive(Debug)]
enum TestFailure {
    /// Rig-plane refusal (guest build, ABI validation).
    Rig(RigError),
    /// Patrol-plane endurance refusal.
    Patrol(EnduranceError),
}

impl From<RigError> for TestFailure {
    fn from(err: RigError) -> Self {
        Self::Rig(err)
    }
}

impl From<EnduranceError> for TestFailure {
    fn from(err: EnduranceError) -> Self {
        Self::Patrol(err)
    }
}

impl std::fmt::Display for TestFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rig(err) => write!(formatter, "rig refusal: {err}"),
            Self::Patrol(err) => write!(formatter, "patrol refusal: {err}"),
        }
    }
}

impl std::error::Error for TestFailure {}

fn guest_frame(tick: u64, fault: BusFault) -> BusFrame {
    BusFrame {
        tick,
        protocol: BusProtocol::ReactorTripBus,
        primary_sensor: 85.0,
        secondary_sensor: 152.0,
        tertiary_sensor: 295.0,
        fault,
        brownout_recovery: false,
    }
}

fn fresh_naval_guest() -> Result<WasmGuestSutKernel, RigError> {
    WasmGuestSutKernel::from_wasm_bytes(
        "patrol-naval-guest",
        TargetProfile::NavalNuclearPropulsion,
        naval_reference_wasm(),
        GUEST_FUEL_BUDGET,
    )
}

/// Host-side negative control: constant-fuel kernel whose RSS grows every
/// step and which latches `Scram` on any bus fault. Used only to prove the
/// soak's zero-RSS audit refuses fail-closed.
#[derive(Debug, Clone)]
struct LeakKernel {
    rss: u64,
    latched: bool,
}

impl LeakKernel {
    fn new() -> Self {
        Self { rss: 65_536, latched: false }
    }
}

impl Default for LeakKernel {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalSutKernel for LeakKernel {
    fn name(&self) -> &'static str {
        "leak-negative-control-kernel"
    }

    fn profile(&self) -> TargetProfile {
        TargetProfile::NavalNuclearPropulsion
    }

    fn step(&mut self, frame: &BusFrame) -> ActuatorOutput {
        self.rss = self.rss.saturating_add(4_096);
        if frame.fault != BusFault::None {
            self.latched = true;
        }
        ActuatorOutput {
            execution_us: 100,
            fail_closed_action: if self.latched { Some(FailClosedAction::Scram) } else { None },
            signals: BTreeMap::new(),
        }
    }

    fn brownout_reset(&mut self) {}

    fn rss_bytes(&self) -> u64 {
        self.rss
    }

    fn reset_to_initial(&mut self) {
        self.rss = 65_536;
        self.latched = false;
    }
}

/// MP-06 / N12: cut the naval guest at every instruction boundary across a
/// stride sweep; the scram latch must survive every cut, deterministic replay
/// must reproduce the pre-cut action, and recovery must be measured in guest
/// instructions, ticks, and recorded wall-clock.
#[test]
fn brownout_stride_sweep_retains_scram_latch_and_measures_recovery() -> Result<(), TestFailure> {
    for stride in [1_u64, 2, 3, 5, 8, 13, 64, 100, 1_000, 4_096] {
        let mut kernel = fresh_naval_guest()?;
        let trip_frame = guest_frame(TRIP_TICK, BusFault::CrcCorruption);
        let tripped = kernel.step(&trip_frame);
        assert_eq!(
            tripped.fail_closed_action,
            Some(FailClosedAction::Scram),
            "trip frame must latch the guest scram (stride {stride})"
        );

        let mut controller = ColdIronController::with_latch_probe(stride, FailClosedAction::Scram)?;

        let mut measured_wall_total = std::time::Duration::ZERO;
        for offset in 1..=GUARDED_TICKS {
            let frame = guest_frame(offset, BusFault::None);
            let probe = guest_frame(offset, BusFault::None);
            let report = controller.run_guarded_tick(&mut kernel, &frame, &probe)?;
            if report.cut_landed {
                measured_wall_total += report.recovery_wall;
            }
        }

        assert!(
            controller.cuts() > 0,
            "stride {stride} must land at least one cut over {GUARDED_TICKS} ticks"
        );
        if stride == 1 {
            assert_eq!(
                controller.cuts(),
                GUARDED_TICKS,
                "stride 1 must cut at every guarded tick (deterministic schedule)"
            );
        }
        assert!(
            controller.recovery_instructions() > 0 && controller.recovery_ticks() > 0,
            "recovery must be measured in guest instructions and ticks (stride {stride})"
        );
        assert_eq!(
            controller.total_recovery_wall(),
            measured_wall_total,
            "recorded wall-clock must equal the sum of per-cut measurements (stride {stride})"
        );
        assert!(
            !controller.max_recovery_wall().is_zero(),
            "recovery wall-clock must be recorded, not asserted (stride {stride})"
        );
        println!(
            "recorded recovery wall-clock: stride={stride} max_recovery_us={} total_recovery_us={}",
            controller.max_recovery_wall().as_micros(),
            controller.total_recovery_wall().as_micros()
        );
    }
    Ok(())
}

/// N12 positive-control sabotage: a kernel whose scram latch clears on
/// brownout reset (`UnlatchedReset`) must be detected and refused by the
/// cold-iron controller, proving the latch-retention court is non-vacuous.
#[test]
fn unlatched_brownout_reset_mutant_is_detected() -> Result<(), TestFailure> {
    let mut kernel = ReactorTripKernel::with_defect(ReactorDefect::UnlatchedReset);
    let trip_frame = guest_frame(TRIP_TICK, BusFault::CrcCorruption);
    assert_eq!(
        kernel.step(&trip_frame).fail_closed_action,
        Some(FailClosedAction::Scram),
        "trip frame must latch the defective kernel first"
    );

    let mut controller = ColdIronController::with_latch_probe(1, FailClosedAction::Scram)?;
    let frame = guest_frame(1, BusFault::None);
    let probe = guest_frame(1, BusFault::None);
    let outcome = controller.run_guarded_tick(&mut kernel, &frame, &probe);
    assert!(
        matches!(
            outcome,
            Err(EnduranceError::ReplayActionMismatch { .. })
                | Err(EnduranceError::LatchLostAcrossCut { .. })
        ),
        "unlatched-reset mutant must be refused, got {outcome:?}"
    );

    let mut healthy = ReactorTripKernel::new();
    let healthy_trip = guest_frame(TRIP_TICK, BusFault::CrcCorruption);
    healthy.step(&healthy_trip);
    let outcome = controller.run_guarded_tick(&mut healthy, &frame, &probe);
    assert!(outcome.is_ok(), "healthy latched kernel must survive the same cut: {outcome:?}");
    Ok(())
}

/// Power Bird torn-write model: an NVMe block interrupted mid-write exposes
/// either the old or the new block, never a hybrid, at every interruption
/// point; the committed content (the scram-latch record) survives every torn
/// write; and the naive in-place negative control demonstrably tears.
#[test]
fn torn_nvme_write_is_old_or_new_never_hybrid_and_latch_survives() -> Result<(), TestFailure> {
    let mut old_block = [0_u8; BLOCK_BYTES];
    for (index, byte) in old_block.iter_mut().enumerate() {
        *byte = u8::try_from((index % 251) + 1).unwrap_or(1);
    }
    let mut new_block = [0_u8; BLOCK_BYTES];
    for (index, byte) in new_block.iter_mut().enumerate() {
        *byte = u8::try_from(255 - (index % 251)).unwrap_or(254);
    }

    for words_completed in 0..=BLOCK_WORDS {
        let mut block = NvmeTornWriteBlock::with_block(&old_block);
        let outcome = block.write_interrupted(&new_block, words_completed)?;
        let observed = block.read();
        verify_discrete_outcome(&old_block, &new_block, observed)?;
        if words_completed == BLOCK_WORDS {
            assert_eq!(outcome, TornWriteOutcome::Committed);
            assert_eq!(observed, &new_block, "full write must commit the new block");
        } else {
            assert_eq!(outcome, TornWriteOutcome::RolledBack);
            assert_eq!(
                observed, &old_block,
                "torn write at {words_completed} must retain the old block (latch survives)"
            );
            assert_eq!(block.torn_write_count(), 1);
        }
    }

    let mut naive = NaiveInPlaceBlock::with_block(&old_block);
    let middle_words = BLOCK_WORDS / 2;
    naive.write_interrupted_in_place(&new_block, middle_words)?;
    let torn = naive.read();
    assert_ne!(torn, &old_block, "negative control must diverge from old");
    assert_ne!(torn, &new_block, "negative control must diverge from new");
    assert!(
        verify_discrete_outcome(&old_block, &new_block, torn).is_err(),
        "naive in-place write must tear into a hybrid (guard non-vacuity)"
    );

    let mut overflow = NvmeTornWriteBlock::with_block(&old_block);
    let overflow_outcome = overflow.write_interrupted(&new_block, BLOCK_WORDS + 1);
    assert!(
        matches!(overflow_outcome, Err(EnduranceError::TornWriteProgressInvalid { .. })),
        "out-of-range progress must be refused, got {overflow_outcome:?}"
    );
    Ok(())
}

/// N13: `u32` epoch and `u64` tick counters fast-forwarded across their wrap
/// boundaries keep exact monotonic telemetry — wraps are counted, the ledger
/// never drifts, and monotonic accounting continues past both wraps.
#[test]
fn epoch_rollover_crosses_u32_and_u64_wrap_without_telemetry_drift() -> Result<(), TestFailure> {
    let mut epoch_clock = PatrolClock::new();
    epoch_clock.advance_epoch(u32::MAX - 3);
    epoch_clock.advance_epoch(7);
    assert_eq!(epoch_clock.epoch_u32(), 3, "epoch must wrap to a deterministic value");
    assert_eq!(epoch_clock.epoch_wraps(), 1, "one u32 wrap must be counted");
    epoch_clock.advance_tick(u64::from(u32::MAX - 3) + 7)?;
    assert!(epoch_clock.verify_no_drift().is_ok(), "u32 rollover must not drift telemetry");

    let mut tick_clock = PatrolClock::new();
    tick_clock.advance_tick(u64::MAX)?;
    assert_eq!(tick_clock.tick_u64(), u64::MAX, "tick must land exactly on u64::MAX");
    tick_clock.advance_tick(1)?;
    assert_eq!(tick_clock.tick_u64(), 0, "u64 tick must wrap to zero");
    assert_eq!(tick_clock.tick_wraps(), 1, "one u64 wrap must be counted");
    assert_eq!(
        tick_clock.absolute_cycles(),
        u128::from(u64::MAX) + 1,
        "monotonic ledger must continue past the u64 wrap"
    );
    assert!(tick_clock.verify_no_drift().is_ok(), "u64 rollover must not drift telemetry");
    Ok(())
}

/// MP-06 / N06 / DoD 5: the `10^10`-cycle patrol burn-in delivered by
/// time compression over the real naval guest — zero delta RSS, constant
/// watermark, honest executed/compressed split, and a `99.999%` refusal storm
/// that leaves the latch policy intact. The leak kernel proves the zero-RSS
/// audit refuses fail-closed.
#[test]
fn patrol_burn_in_ten_billion_cycles_by_compression_with_zero_rss_drift() -> Result<(), TestFailure>
{
    let mut kernel = fresh_naval_guest()?;
    let mut runner = SoakRunner::new();
    let report = runner.run_soak(
        &mut kernel,
        BusProtocol::ReactorTripBus,
        TargetProfile::NavalNuclearPropulsion,
        SPEC_PATROL_BURN_IN_CYCLES,
    )?;

    assert_eq!(report.target_cycles, 10_000_000_000);
    assert!(
        report.delivered_cycles >= SPEC_PATROL_BURN_IN_CYCLES,
        "delivered cycles must cover the spec magnitude"
    );
    assert!(
        report.executed_cycles > 0 && report.compressed_cycles > 0,
        "honest split: both real and compressed cycles must be reported"
    );
    assert_eq!(report.boundaries_validated, 10, "one sample window per 10^9 span");
    assert!(
        report.calibration_fuel_per_cycle > 0,
        "per-cycle guest instruction fuel must be calibrated"
    );
    assert!(
        report.observed_guest_instructions > 0 && report.modeled_guest_instructions > 0,
        "instruction accounting must cover the compressed patrol"
    );
    assert_eq!(report.delta_rss_bytes, 0, "delta RSS must be exactly 0 B");
    assert_eq!(report.initial_rss_bytes, report.final_rss_bytes);
    assert!(runner.clock().verify_no_drift().is_ok(), "burn-in ledger must be drift-free");

    let storm = &report.storm;
    assert_eq!(storm.refusal_fraction_ppm, 999_990, "storm grade is 99.999%");
    assert_eq!(storm.refusal_grade_cycles, 99_999, "99.999% of the storm segment is refusal-grade");
    assert_eq!(storm.latch_scram_windows, 2, "pre-storm and post-storm windows");
    assert!(storm.latch_policy_intact, "latch policy must survive the storm");

    let mut leaking = LeakKernel::new();
    let mut leak_runner = SoakRunner::new();
    let outcome = leak_runner.run_soak(
        &mut leaking,
        BusProtocol::ReactorTripBus,
        TargetProfile::NavalNuclearPropulsion,
        10_000,
    );
    assert!(
        matches!(
            outcome,
            Err(EnduranceError::PageWatermarkGrowth { .. })
                | Err(EnduranceError::RssDriftDetected { .. })
        ),
        "post-boot allocation must be refused, got {outcome:?}"
    );
    Ok(())
}

/// N06 latch authority: the scram latch is irreversible until a Two-Person
/// Integrity reset with two distinct non-zero tokens; every refused attempt
/// is audited and leaves the trip intact.
#[test]
fn scram_latch_requires_two_distinct_reset_tokens_and_audits_refusals() {
    let mut latch = ScramLatch::new();
    assert!(!latch.is_tripped());

    let operator_a = ResetToken::from_label("watch-officer-a");
    let operator_b = ResetToken::from_label("engineering-officer-b");
    assert_ne!(operator_a, operator_b);
    assert!(!operator_a.is_zeroed() && !operator_b.is_zeroed());

    let clear_when_clear = latch.request_two_person_reset(&operator_a, &operator_b);
    assert!(
        matches!(clear_when_clear, Err(EnduranceError::ResetNotLatched)),
        "reset on a clear latch must be refused, got {clear_when_clear:?}"
    );

    latch.trip(ScramReason::EnvelopeBreach);
    assert!(latch.is_tripped());
    assert_eq!(latch.reason(), Some(ScramReason::EnvelopeBreach));

    latch.trip(ScramReason::BusFaultStorm);
    let identical = latch.request_two_person_reset(&operator_a, &operator_a);
    assert!(
        matches!(identical, Err(EnduranceError::ResetTokensIdentical)),
        "identical tokens must be refused, got {identical:?}"
    );
    assert!(latch.is_tripped(), "refused reset must leave the trip intact");

    let empty_token = ResetToken::zeroed();
    let zeroed = latch.request_two_person_reset(&empty_token, &operator_b);
    assert!(
        matches!(zeroed, Err(EnduranceError::ResetTokenEmpty)),
        "all-zero token must be refused, got {zeroed:?}"
    );
    assert!(latch.is_tripped());
    assert_eq!(latch.refused_resets(), 3, "every refusal must be audited");

    let admitted = latch.request_two_person_reset(&operator_a, &operator_b);
    assert!(admitted.is_ok(), "two distinct operator tokens must admit the reset: {admitted:?}");
    assert!(!latch.is_tripped(), "admitted reset clears the trip");
    assert_eq!(latch.reason(), None);
    assert_eq!(latch.completed_resets(), 1);
}
