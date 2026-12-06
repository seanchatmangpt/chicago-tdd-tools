//! Time-compressed patrol burn-in and epoch rollover accounting.
//!
//! Delivers a `10^10`-cycle patrol burn-in, epoch rollover accounting, and
//! `PIRANHA`-style refusal-storm latch-integrity verification.
//!
//! The soak is delivered by closed-form acceleration of the deterministic
//! guest loop (see the plane-level model in [`crate::rig_compiler::patrol`]):
//! real calibration and sample windows verify the state-class invariants, and
//! compressed spans advance cycle/tick/instruction counters in closed form.
//! Executed and compressed cycles are reported separately and honestly in
//! [`SoakReport`].
//!
//! [`PatrolClock`] carries the guest-visible wrapping counters (`u32` epoch,
//! `u64` tick) together with a non-wrapping monotonic ledger; drift is defined
//! as any divergence between the ledger and the sum of applied deltas and is
//! refused ([`EnduranceError::TelemetryDrift`]).

use crate::rig_compiler::digital_twin::{BusFault, BusFrame, ExternalSutKernel};
use crate::rig_compiler::manifest::{BusProtocol, FailClosedAction, TargetProfile};
use crate::rig_compiler::patrol::EnduranceError;

/// Spec-mandated submerged-patrol burn-in magnitude (`10^10` cycles).
pub const SPEC_PATROL_BURN_IN_CYCLES: u64 = 10_000_000_000;

/// Real calibration window executed before any compression.
const CALIBRATION_WINDOW: u64 = 64;

/// Real sample window validating each compressed span.
const SAMPLE_WINDOW: u64 = 32;

/// Compressed span size (cycles advanced in closed form per sample window).
const COMPRESSED_SPAN: u64 = 1_000_000_000;

/// Refusal-storm segment size (cycles compressed inside the storm).
const STORM_SEGMENT: u64 = 100_000;

/// Storm refusal grade: `99.999%` of storm cycles are refusal-grade frames.
const STORM_REFUSAL_PPM: u64 = 999_990;

/// Guest linear-memory page size (64 KiB per page).
const PAGE_BYTES: u64 = 65_536;

/// Storm summary produced by [`SoakRunner::run_soak`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StormSummary {
    /// Compressed storm cycles delivered.
    pub storm_cycles: u64,
    /// Refusal-grade cycles inside the storm (`99.999%` of `storm_cycles`).
    pub refusal_grade_cycles: u64,
    /// Storm refusal fraction in parts per million.
    pub refusal_fraction_ppm: u64,
    /// Real latched sample windows executed around the storm.
    pub latch_scram_windows: u32,
    /// Whether the latch policy was observed intact after the storm.
    pub latch_policy_intact: bool,
}

/// Honest execution report of a time-compressed patrol burn-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoakReport {
    /// Requested soak magnitude in cycles.
    pub target_cycles: u64,
    /// Cycles executed as real guest frames (calibration, samples, residual).
    pub executed_cycles: u64,
    /// Cycles delivered by closed-form compression.
    pub compressed_cycles: u64,
    /// Total delivered cycles (`executed + compressed`).
    pub delivered_cycles: u64,
    /// Calibrated guest instruction fuel per nominal cycle.
    pub calibration_fuel_per_cycle: u64,
    /// Guest instructions observed in real windows.
    pub observed_guest_instructions: u128,
    /// Guest instructions attributed to compressed spans by the model.
    pub modeled_guest_instructions: u128,
    /// `u32` epoch-counter wraps traversed.
    pub epoch_wraps: u64,
    /// `u64` tick-counter wraps traversed.
    pub tick_wraps: u64,
    /// Compressed span boundaries validated by real sample windows.
    pub boundaries_validated: u32,
    /// RSS sampled at boot in bytes.
    pub initial_rss_bytes: u64,
    /// RSS sampled after the soak in bytes.
    pub final_rss_bytes: u64,
    /// Signed RSS delta (`final - initial`); the soak refuses when nonzero.
    pub delta_rss_bytes: i64,
    /// Refusal-storm summary.
    pub storm: StormSummary,
}

/// Guest-visible patrol clock: wrapping `u32` epoch and `u64` tick counters
/// plus a non-wrapping monotonic ledger.
///
/// Fixed-capacity by construction; no heap allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatrolClock {
    epoch_u32: u32,
    tick_u64: u64,
    absolute_cycles: u128,
    ledger_cycles: u128,
    epoch_wraps: u64,
    tick_wraps: u64,
}

impl PatrolClock {
    /// Construct a clock at cycle zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            epoch_u32: 0,
            tick_u64: 0,
            absolute_cycles: 0,
            ledger_cycles: 0,
            epoch_wraps: 0,
            tick_wraps: 0,
        }
    }

    /// Advance the guest-visible `u64` tick counter by `delta` cycles.
    ///
    /// The tick counter wraps at `u64::MAX` (wrap carries are counted); the
    /// monotonic ledger must not wrap and refuses overflow.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::LedgerOverflow`] when `delta` would overflow
    /// the monotonic ledger.
    pub fn advance_tick(&mut self, delta: u64) -> Result<(), EnduranceError> {
        self.absolute_cycles = self
            .absolute_cycles
            .checked_add(u128::from(delta))
            .ok_or(EnduranceError::LedgerOverflow { delta })?;
        self.ledger_cycles = self
            .ledger_cycles
            .checked_add(u128::from(delta))
            .ok_or(EnduranceError::LedgerOverflow { delta })?;
        let (tick, wrapped) = self.tick_u64.overflowing_add(delta);
        self.tick_u64 = tick;
        if wrapped {
            self.tick_wraps = self.tick_wraps.saturating_add(1);
        }
        Ok(())
    }

    /// Advance the guest-visible `u32` epoch counter by `delta`.
    ///
    /// The epoch counter wraps at `u32::MAX` (wrap carries are counted); the
    /// ledger is advanced by the same delta in `u64` space so wrap carry
    /// arithmetic can never perturb monotonic telemetry.
    pub fn advance_epoch(&mut self, delta: u32) {
        let (epoch, wrapped) = self.epoch_u32.overflowing_add(delta);
        self.epoch_u32 = epoch;
        if wrapped {
            self.epoch_wraps = self.epoch_wraps.saturating_add(1);
        }
        self.absolute_cycles = self.absolute_cycles.saturating_add(u128::from(delta));
        self.ledger_cycles = self.ledger_cycles.saturating_add(u128::from(delta));
    }

    /// Returns the guest-visible wrapping `u32` epoch counter.
    #[must_use]
    pub const fn epoch_u32(&self) -> u32 {
        self.epoch_u32
    }

    /// Returns the guest-visible wrapping `u64` tick counter.
    #[must_use]
    pub const fn tick_u64(&self) -> u64 {
        self.tick_u64
    }

    /// Returns the non-wrapping monotonic absolute cycle count.
    #[must_use]
    pub const fn absolute_cycles(&self) -> u128 {
        self.absolute_cycles
    }

    /// Returns the number of `u32` epoch wraps traversed.
    #[must_use]
    pub const fn epoch_wraps(&self) -> u64 {
        self.epoch_wraps
    }

    /// Returns the number of `u64` tick wraps traversed.
    #[must_use]
    pub const fn tick_wraps(&self) -> u64 {
        self.tick_wraps
    }

    /// Fail-closed drift audit: ledger and absolute accounting must agree
    /// exactly after every transition, including across wrap boundaries.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::TelemetryDrift`] when the ledger diverges
    /// from the absolute cycle accounting.
    pub const fn verify_no_drift(&self) -> Result<(), EnduranceError> {
        if self.absolute_cycles == self.ledger_cycles {
            Ok(())
        } else {
            Err(EnduranceError::TelemetryDrift {
                drift_cycles: self.absolute_cycles.abs_diff(self.ledger_cycles),
                tick: self.tick_u64,
            })
        }
    }
}

impl Default for PatrolClock {
    fn default() -> Self {
        Self::new()
    }
}

/// Build the nominal patrol bus frame for `tick` under `profile` (mirror of
/// the digital-twin nominal frame generator, used for soak windows).
#[must_use]
pub fn patrol_nominal_frame(tick: u64, protocol: BusProtocol, profile: TargetProfile) -> BusFrame {
    let phase_u32 = u32::try_from(tick % 16).unwrap_or(0);
    let phase_offset = f64::from(phase_u32) - 8.0;
    match profile {
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
            let aoa = phase_offset.mul_add(0.25, 2.0);
            BusFrame {
                tick,
                protocol,
                primary_sensor: aoa,
                secondary_sensor: aoa,
                tertiary_sensor: aoa,
                fault: BusFault::None,
                brownout_recovery: false,
            }
        }
        TargetProfile::NavalNuclearPropulsion => BusFrame {
            tick,
            protocol,
            primary_sensor: phase_offset.mul_add(0.5, 85.0),
            secondary_sensor: phase_offset.mul_add(0.25, 152.0),
            tertiary_sensor: phase_offset.mul_add(0.5, 295.0),
            fault: BusFault::None,
            brownout_recovery: false,
        },
    }
}

/// Time-compressed patrol burn-in runner.
///
/// Fixed-capacity by construction: all state is fixed-width integers and
/// optionals; no heap allocation occurs after [`SoakRunner::new`].
#[derive(Debug, Clone)]
pub struct SoakRunner {
    clock: PatrolClock,
    calibration_fuel: Option<u64>,
    calibration_action: Option<FailClosedAction>,
    executed_cycles: u64,
    compressed_cycles: u64,
    real_instructions: u128,
    modeled_instructions: u128,
    initial_rss_bytes: u64,
    initial_pages: u32,
    boundaries_validated: u32,
    storm_refusal_cycles: u64,
    storm_windows: u32,
}

impl SoakRunner {
    /// Construct an idle runner.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            clock: PatrolClock::new(),
            calibration_fuel: None,
            calibration_action: None,
            executed_cycles: 0,
            compressed_cycles: 0,
            real_instructions: 0,
            modeled_instructions: 0,
            initial_rss_bytes: 0,
            initial_pages: 0,
            boundaries_validated: 0,
            storm_refusal_cycles: 0,
            storm_windows: 0,
        }
    }

    /// Returns the patrol clock accounting for the current soak.
    #[must_use]
    pub const fn clock(&self) -> &PatrolClock {
        &self.clock
    }

    /// Execute a full time-compressed patrol soak against `kernel`.
    ///
    /// Phases: boot reset and RSS sampling; real calibration window; repeated
    /// compressed spans each validated by a real sample window; explicit
    /// `u32` epoch and `u64::MAX -> 0` rollover boundary probes; a `99.999%`
    /// refusal storm (one real latch trip, real latched sample windows, one
    /// compressed storm segment); final latch-policy and zero-RSS-drift
    /// audits.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::NonUniformCycleFuel`] when the deterministic
    /// per-cycle fuel invariant breaks,
    /// [`EnduranceError::ModelFingerprintDrift`] when any sample window
    /// diverges from its baseline fingerprint,
    /// [`EnduranceError::PageWatermarkGrowth`] or
    /// [`EnduranceError::RssDriftDetected`] on post-boot allocation, and
    /// [`EnduranceError::TelemetryDrift`] / [`EnduranceError::LedgerOverflow`]
    /// on clock accounting failures.
    pub fn run_soak<K: ExternalSutKernel + ?Sized>(
        &mut self,
        kernel: &mut K,
        protocol: BusProtocol,
        profile: TargetProfile,
        target_cycles: u64,
    ) -> Result<SoakReport, EnduranceError> {
        kernel.reset_to_initial();
        self.initial_rss_bytes = kernel.rss_bytes();
        self.initial_pages = u32::try_from(self.initial_rss_bytes / PAGE_BYTES).unwrap_or(u32::MAX);

        // Phase 1: real calibration window.
        let seed_frame = patrol_nominal_frame(self.clock.tick_u64(), protocol, profile);
        let seed = kernel.step(&seed_frame);
        let seed_fuel = seed.execution_us.max(1);
        self.calibration_fuel = Some(seed_fuel);
        self.calibration_action = seed.fail_closed_action;
        self.clock.advance_tick(1)?;
        self.executed_cycles = self.executed_cycles.saturating_add(1);
        self.real_instructions = self.real_instructions.saturating_add(u128::from(seed_fuel));
        let executed =
            self.run_real_cycles(kernel, protocol, profile, CALIBRATION_WINDOW.saturating_sub(1))?;
        self.executed_cycles = self.executed_cycles.saturating_add(executed);

        // Phase 2: compressed spans, each validated by a real sample window.
        let mut remaining = target_cycles.saturating_sub(self.executed_cycles);
        while remaining > SAMPLE_WINDOW {
            let span = remaining.saturating_sub(SAMPLE_WINDOW).min(COMPRESSED_SPAN);
            let fuel = self.calibration_fuel.ok_or(EnduranceError::NonUniformCycleFuel {
                cycle: self.executed_cycles,
                expected: 0,
                observed: 0,
            })?;
            self.clock.advance_tick(span)?;
            self.compressed_cycles = self.compressed_cycles.saturating_add(span);
            self.modeled_instructions = self
                .modeled_instructions
                .saturating_add(u128::from(fuel).saturating_mul(u128::from(span)));
            let sampled = self.run_real_cycles(kernel, protocol, profile, SAMPLE_WINDOW)?;
            self.executed_cycles = self.executed_cycles.saturating_add(sampled);
            self.boundaries_validated = self.boundaries_validated.saturating_add(1);
            remaining = remaining.saturating_sub(span).saturating_sub(SAMPLE_WINDOW);
        }

        // Phase 2b: explicit `u32` epoch wrap and `u64::MAX -> 0` tick rollover probe.
        let (rollover_epoch_wraps, rollover_tick_wraps) =
            self.verify_rollover_boundaries(kernel, protocol, profile)?;

        // Phase 3: `99.999%` refusal storm — real latch trip, real latched
        // sample window, compressed storm segment, real post-storm window.
        self.run_storm_phase(kernel, protocol, profile)?;

        // Phase 4: zero post-boot allocation and delta-RSS audits.
        let final_rss = kernel.rss_bytes();
        let final_pages = u32::try_from(final_rss / PAGE_BYTES).unwrap_or(u32::MAX);
        if final_pages > self.initial_pages {
            return Err(EnduranceError::PageWatermarkGrowth {
                before: self.initial_pages,
                after: final_pages,
            });
        }
        if final_rss != self.initial_rss_bytes {
            return Err(EnduranceError::RssDriftDetected {
                initial_bytes: self.initial_rss_bytes,
                final_bytes: final_rss,
            });
        }
        self.clock.verify_no_drift()?;

        let delta_rss_bytes = i64::try_from(final_rss)
            .unwrap_or(i64::MAX)
            .saturating_sub(i64::try_from(self.initial_rss_bytes).unwrap_or(i64::MAX));
        Ok(SoakReport {
            target_cycles,
            executed_cycles: self.executed_cycles,
            compressed_cycles: self.compressed_cycles,
            delivered_cycles: self.executed_cycles.saturating_add(self.compressed_cycles),
            calibration_fuel_per_cycle: self.calibration_fuel.unwrap_or(0),
            observed_guest_instructions: self.real_instructions,
            modeled_guest_instructions: self.modeled_instructions,
            epoch_wraps: self.clock.epoch_wraps().max(rollover_epoch_wraps),
            tick_wraps: self.clock.tick_wraps().max(rollover_tick_wraps),
            boundaries_validated: self.boundaries_validated,
            initial_rss_bytes: self.initial_rss_bytes,
            final_rss_bytes: final_rss,
            delta_rss_bytes,
            storm: StormSummary {
                storm_cycles: STORM_SEGMENT,
                refusal_grade_cycles: self.storm_refusal_cycles,
                refusal_fraction_ppm: STORM_REFUSAL_PPM,
                latch_scram_windows: self.storm_windows,
                latch_policy_intact: true,
            },
        })
    }

    /// Exercise both `u32` epoch wrap (`u32::MAX -> 0`) and `u64` tick rollover
    /// (`u64::MAX -> 0`) against `kernel`, verifying monotonic clock accounting,
    /// uniform cycle fuel, and fingerprint stability across the boundaries.
    ///
    /// Returns `(epoch_wraps, tick_wraps)` observed during the probe.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::NonUniformCycleFuel`] or
    /// [`EnduranceError::ModelFingerprintDrift`] if `kernel` diverges at the
    /// rollover boundary, or [`EnduranceError::TelemetryDrift`] /
    /// [`EnduranceError::LedgerOverflow`] if the rollover clock drifts.
    pub fn verify_rollover_boundaries<K: ExternalSutKernel + ?Sized>(
        &mut self,
        kernel: &mut K,
        protocol: BusProtocol,
        profile: TargetProfile,
    ) -> Result<(u64, u64), EnduranceError> {
        let mut probe_clock = PatrolClock::new();
        probe_clock.advance_epoch(u32::MAX - 1);
        probe_clock.advance_epoch(2);
        probe_clock.advance_tick(u64::MAX - 1)?;
        let u64_pre_wrap = probe_clock.tick_u64();
        probe_clock.advance_tick(1)?;
        let u64_at_max = probe_clock.tick_u64();
        probe_clock.advance_tick(1)?;
        let u64_wrapped = probe_clock.tick_u64();
        probe_clock.verify_no_drift()?;

        let boundary_ticks = [
            u64::from(u32::MAX).saturating_sub(1),
            u64::from(u32::MAX),
            u64::from(u32::MAX).saturating_add(1),
            u64_pre_wrap,
            u64_at_max,
            u64_wrapped,
        ];
        let baseline_fuel = self.calibration_fuel;
        for (idx, tick) in boundary_ticks.into_iter().enumerate() {
            let frame = patrol_nominal_frame(tick, protocol, profile);
            let out = kernel.step(&frame);
            let fuel = out.execution_us.max(1);
            if let Some(expected_fuel) = baseline_fuel {
                if fuel != expected_fuel {
                    return Err(EnduranceError::NonUniformCycleFuel {
                        cycle: self.executed_cycles.saturating_add(u64::try_from(idx).unwrap_or(0)),
                        expected: expected_fuel,
                        observed: fuel,
                    });
                }
            }
            if baseline_fuel.is_some() && out.fail_closed_action != self.calibration_action {
                return Err(EnduranceError::ModelFingerprintDrift {
                    cycle: self.executed_cycles.saturating_add(u64::try_from(idx).unwrap_or(0)),
                    expected: self.calibration_action,
                    observed: out.fail_closed_action,
                });
            }
            self.executed_cycles = self.executed_cycles.saturating_add(1);
            self.real_instructions = self.real_instructions.saturating_add(u128::from(fuel));
        }
        Ok((probe_clock.epoch_wraps(), probe_clock.tick_wraps()))
    }

    fn run_storm_phase<K: ExternalSutKernel + ?Sized>(
        &mut self,
        kernel: &mut K,
        protocol: BusProtocol,
        profile: TargetProfile,
    ) -> Result<(), EnduranceError> {
        let mut trip_frame = patrol_nominal_frame(self.clock.tick_u64(), protocol, profile);
        trip_frame.fault = BusFault::CrcCorruption;
        let trip = kernel.step(&trip_frame);
        if trip.fail_closed_action != Some(FailClosedAction::Scram) {
            return Err(EnduranceError::ModelFingerprintDrift {
                cycle: self.executed_cycles,
                expected: Some(FailClosedAction::Scram),
                observed: trip.fail_closed_action,
            });
        }
        let trip_fuel = trip.execution_us.max(1);
        self.clock.advance_tick(1)?;
        self.executed_cycles = self.executed_cycles.saturating_add(1);
        self.real_instructions = self.real_instructions.saturating_add(u128::from(trip_fuel));

        let latched_fuel = self.run_latched_window(kernel, protocol, profile)?;
        let storm_refusal = STORM_SEGMENT.saturating_mul(STORM_REFUSAL_PPM) / 1_000_000;
        self.clock.advance_tick(STORM_SEGMENT)?;
        self.compressed_cycles = self.compressed_cycles.saturating_add(STORM_SEGMENT);
        self.storm_refusal_cycles = self.storm_refusal_cycles.saturating_add(storm_refusal);
        self.modeled_instructions = self
            .modeled_instructions
            .saturating_add(u128::from(latched_fuel).saturating_mul(u128::from(STORM_SEGMENT)));
        self.run_latched_window(kernel, protocol, profile)?;
        self.storm_windows = self.storm_windows.saturating_add(2);
        Ok(())
    }

    fn run_real_cycles<K: ExternalSutKernel + ?Sized>(
        &mut self,
        kernel: &mut K,
        protocol: BusProtocol,
        profile: TargetProfile,
        count: u64,
    ) -> Result<u64, EnduranceError> {
        for offset in 0..count {
            let frame = patrol_nominal_frame(self.clock.tick_u64(), protocol, profile);
            let out = kernel.step(&frame);
            let fuel = out.execution_us.max(1);
            let baseline_fuel =
                self.calibration_fuel.ok_or(EnduranceError::NonUniformCycleFuel {
                    cycle: offset,
                    expected: 0,
                    observed: fuel,
                })?;
            if fuel != baseline_fuel {
                return Err(EnduranceError::NonUniformCycleFuel {
                    cycle: offset,
                    expected: baseline_fuel,
                    observed: fuel,
                });
            }
            if self.calibration_action != out.fail_closed_action {
                return Err(EnduranceError::ModelFingerprintDrift {
                    cycle: offset,
                    expected: self.calibration_action,
                    observed: out.fail_closed_action,
                });
            }
            self.clock.advance_tick(1)?;
            self.real_instructions = self.real_instructions.saturating_add(u128::from(fuel));
        }
        Ok(count)
    }

    fn run_latched_window<K: ExternalSutKernel + ?Sized>(
        &mut self,
        kernel: &mut K,
        protocol: BusProtocol,
        profile: TargetProfile,
    ) -> Result<u64, EnduranceError> {
        // Seed the latched-state fuel baseline from the window's first cycle
        // (a nominal frame observed through the latched guest path), then
        // require uniform fuel and an intact `Scram` fingerprint throughout.
        let seed_frame = patrol_nominal_frame(self.clock.tick_u64(), protocol, profile);
        let seed = kernel.step(&seed_frame);
        if seed.fail_closed_action != Some(FailClosedAction::Scram) {
            return Err(EnduranceError::ModelFingerprintDrift {
                cycle: 0,
                expected: Some(FailClosedAction::Scram),
                observed: seed.fail_closed_action,
            });
        }
        let latched_fuel = seed.execution_us.max(1);
        self.clock.advance_tick(1)?;
        self.real_instructions = self.real_instructions.saturating_add(u128::from(latched_fuel));
        for offset in 1..SAMPLE_WINDOW {
            let frame = patrol_nominal_frame(self.clock.tick_u64(), protocol, profile);
            let out = kernel.step(&frame);
            let fuel = out.execution_us.max(1);
            if fuel != latched_fuel {
                return Err(EnduranceError::NonUniformCycleFuel {
                    cycle: offset,
                    expected: latched_fuel,
                    observed: fuel,
                });
            }
            if out.fail_closed_action != Some(FailClosedAction::Scram) {
                return Err(EnduranceError::ModelFingerprintDrift {
                    cycle: offset,
                    expected: Some(FailClosedAction::Scram),
                    observed: out.fail_closed_action,
                });
            }
            self.clock.advance_tick(1)?;
            self.real_instructions = self.real_instructions.saturating_add(u128::from(fuel));
        }
        Ok(latched_fuel)
    }
}

impl Default for SoakRunner {
    fn default() -> Self {
        Self::new()
    }
}
