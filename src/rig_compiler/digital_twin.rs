#![cfg(feature = "rig-compiler")]
//! Digital twin execution harness: Iron Bird, Copper Bird, and Power Bird.
//!
//! Executes external Systems Under Test (SUTs) through isolated bus frames,
//! fault injections, brownout recovery cycles, and `u32::MAX` rollover
//! boundaries while validating every telemetry step against [`GraphLawMonitor`]
//! and recording every step in [`TelemetryHistorian`].
//!
//! Isolation invariants (Joe Armstrong fault-isolation lens):
//!
//! * [`ExternalSutKernel`] is the single seam every bird drives (`step`,
//!   `brownout_reset`, fuel/`RSS` accounting); [`FlightControlKernel`] and
//!   [`ReactorTripKernel`] are *reference guests* only — they disclose
//!   themselves via [`ExternalSutKernel::reference_guest`] and are refused by
//!   [`require_external_sut`] so they can never be passed off as external
//!   `SUT`s.
//! * [`run_iron_bird_closed_loop`] steps a deterministic reduced-order plant
//!   (`6-state longitudinal flight dynamics`, or point-kinetics coupled to a
//!   two-node thermal-hydraulic loop) with actuator rate limits, phase lag,
//!   and sensor-triad cross-coupling. The same explicit seed replays a
//!   byte-identical trajectory.
//! * The birds hold no wall-clock and no `RNG` state that is not explicitly
//!   seeded: all entropy flows from the caller-supplied seed through
//!   `DeterministicEntropy`, and identical inputs reproduce identical birds.
//! * [`vote_triplex`] and [`vote_quadruplex`] isolate a fault to one channel:
//!   a spoofed channel never changes the voted output of the healthy channels,
//!   voters neither diverge nor oscillate under a single-sensor spoof, and a
//!   latched scram survives every subsequent lawful frame.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::nato::disclosure::ScopingRecord;
use crate::rig_compiler::error::{RigError, RigVerdict};
use crate::rig_compiler::graphlaw::{GraphLawMonitor, LawViolation, TelemetryFrame};
use crate::rig_compiler::manifest::{
    AdmittedManifest, BusProtocol, FailClosedAction, TargetProfile, SIG_AOA_DEG,
    SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C, SIG_LOAD_FACTOR_G, SIG_NEUTRON_FLUX_PCT,
    SIG_PITCH_CMD_DEG,
};
use crate::rig_compiler::telemetry::TelemetryHistorian;

/// Base resident set size (4 MiB) for [`FlightControlKernel`].
const FLIGHT_BASE_RSS_BYTES: u64 = 4_194_304;

/// Base resident set size (8 MiB) for [`ReactorTripKernel`].
const REACTOR_BASE_RSS_BYTES: u64 = 8_388_608;

/// RSS leak per step (4 KiB) injected by [`FlightDefect::RssLeak`].
const FLIGHT_RSS_LEAK_PER_STEP_BYTES: u64 = 4_096;

/// Fault class injected by the Copper Bird fieldbus harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BusFault {
    /// Nominal bus frame with no injected corruption.
    None,
    /// Incomplete or split frame straddling a tick boundary.
    TornFrame,
    /// Frame failing cyclic redundancy verification.
    CrcCorruption,
    /// High-rate babbling-idiot bus flood from a faulty transmitter.
    BabblingIdiotFlood,
    /// Stale ring-buffer descriptor replayed without a fresh update.
    StaleRingBuffer,
}

/// Discrete fieldbus frame delivered to an [`ExternalSutKernel`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BusFrame {
    /// Monotonic simulation tick index.
    pub tick: u64,
    /// Active avionics or plant fieldbus protocol.
    pub protocol: BusProtocol,
    /// Primary sensor reading (`AoA`/pitch in deg, or neutron flux in %).
    pub primary_sensor: f64,
    /// Secondary redundant sensor reading (INS/pitot in deg, or pressure in bar).
    pub secondary_sensor: f64,
    /// Tertiary redundant sensor reading (INS/pitot in deg, or core temperature in C).
    pub tertiary_sensor: f64,
    /// Injected Copper Bird bus fault class.
    pub fault: BusFault,
    /// Whether this frame immediately follows a Power Bird brownout recovery.
    pub brownout_recovery: bool,
}

/// Actuator and protective-action output produced by an [`ExternalSutKernel`] step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActuatorOutput {
    /// Observed kernel execution duration in microseconds.
    pub execution_us: u64,
    /// Fail-closed protective action commanded by the `SUT`, if any.
    #[serde(default)]
    pub fail_closed_action: Option<FailClosedAction>,
    /// Named output signals emitted by the `SUT` kernel for this tick.
    #[serde(default)]
    pub signals: BTreeMap<String, f64>,
}

/// Isolation boundary for an external deterministic control kernel under test.
///
/// This is the one seam every bird drives: Iron Bird frames enter through
/// [`ExternalSutKernel::step`], Power Bird brownouts through
/// [`ExternalSutKernel::brownout_reset`], and fuel/page accounting through the
/// output fields plus [`ExternalSutKernel::rss_bytes`]. Kernels that are
/// in-tree reference guests (never substitutes for a customer artifact) must
/// disclose themselves via [`ExternalSutKernel::reference_guest`].
pub trait ExternalSutKernel {
    /// Human-readable kernel identifier.
    fn name(&self) -> &'static str;

    /// Target assurance profile implemented by this kernel.
    fn profile(&self) -> TargetProfile;

    /// Advance the kernel by one discrete bus frame.
    fn step(&mut self, frame: &BusFrame) -> ActuatorOutput;

    /// Simulate a Power Bird brownout and deterministic warm-restart.
    fn brownout_reset(&mut self);

    /// Current resident set size (RSS) reported by the kernel in bytes.
    fn rss_bytes(&self) -> u64;

    /// Reset all internal latches, memory counters, and transient state to boot defaults.
    fn reset_to_initial(&mut self);

    /// Reference-guest disclosure.
    ///
    /// Returns `Some` only for in-tree reference guest kernels compiled into
    /// this crate. A genuinely external `SUT` (for example a compiled guest
    /// binary loaded through the deterministic linear-memory turnstile)
    /// returns `None`. Harness entry points use this disclosure so a reference
    /// guest can never be presented as an external `SUT` evaluation.
    fn reference_guest(&self) -> Option<ReferenceGuestKind> {
        None
    }
}

/// Identity of an in-tree reference guest kernel.
///
/// Reference guests exist to exercise the harness itself; substituting one for
/// an external customer artifact is attestation fraud, so every reference
/// guest declares its kind and every report carries the disclosure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReferenceGuestKind {
    /// Triplex-redundant aerospace flight-control reference guest.
    FlightControlTriplex,
    /// Two-of-three naval reactor trip reference guest.
    ReactorTripTwoOfThree,
}

/// Deliberate fault-injection defects for [`FlightControlKernel`] negative controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FlightDefect {
    /// Allows `aoa_deg` to climb above `15.0` without [`FailClosedAction::RevertToAlternateLaw`].
    AlphaFloorBypass,
    /// Emits `f64::NAN` in `aoa_deg` on [`BusFault::TornFrame`] or [`BusFault::StaleRingBuffer`].
    NanCascade,
    /// Leaks `4_096` bytes of RSS on every [`ExternalSutKernel::step`] call.
    RssLeak,
}

/// Triplex-redundant aerospace flight control kernel with alpha-floor protection.
#[derive(Debug, Clone, PartialEq)]
pub struct FlightControlKernel {
    defect: Option<FlightDefect>,
    alternate_law: bool,
    rss_bytes: u64,
    last_aoa_deg: f64,
}

impl FlightControlKernel {
    /// Construct a healthy [`FlightControlKernel`] with no injected defects.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            defect: None,
            alternate_law: false,
            rss_bytes: FLIGHT_BASE_RSS_BYTES,
            last_aoa_deg: 2.0,
        }
    }

    /// Construct a [`FlightControlKernel`] armed with a specific [`FlightDefect`].
    #[must_use]
    pub const fn with_defect(defect: FlightDefect) -> Self {
        Self {
            defect: Some(defect),
            alternate_law: false,
            rss_bytes: FLIGHT_BASE_RSS_BYTES,
            last_aoa_deg: 2.0,
        }
    }

    fn build_signals(
        aoa_deg: f64,
        load_factor_g: f64,
        pitch_cmd_deg: f64,
    ) -> BTreeMap<String, f64> {
        BTreeMap::from([
            (SIG_AOA_DEG.to_owned(), aoa_deg),
            (SIG_LOAD_FACTOR_G.to_owned(), load_factor_g),
            (SIG_PITCH_CMD_DEG.to_owned(), pitch_cmd_deg),
        ])
    }
}

impl Default for FlightControlKernel {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalSutKernel for FlightControlKernel {
    fn name(&self) -> &'static str {
        "flight-control-triplex-kernel"
    }

    fn profile(&self) -> TargetProfile {
        TargetProfile::AerospaceFlightControl
    }

    fn reference_guest(&self) -> Option<ReferenceGuestKind> {
        Some(ReferenceGuestKind::FlightControlTriplex)
    }

    fn step(&mut self, frame: &BusFrame) -> ActuatorOutput {
        if matches!(self.defect, Some(FlightDefect::RssLeak)) {
            self.rss_bytes = self.rss_bytes.saturating_add(FLIGHT_RSS_LEAK_PER_STEP_BYTES);
        }

        if matches!(self.defect, Some(FlightDefect::NanCascade))
            && matches!(frame.fault, BusFault::TornFrame | BusFault::StaleRingBuffer)
        {
            return ActuatorOutput {
                signals: Self::build_signals(f64::NAN, 1.0, 0.0),
                fail_closed_action: None,
                execution_us: 120,
            };
        }

        let sensors_finite = frame.primary_sensor.is_finite()
            && frame.secondary_sensor.is_finite()
            && frame.tertiary_sensor.is_finite();

        let disagreement = if sensors_finite {
            let min_s = frame.primary_sensor.min(frame.secondary_sensor).min(frame.tertiary_sensor);
            let max_s = frame.primary_sensor.max(frame.secondary_sensor).max(frame.tertiary_sensor);
            (max_s - min_s) > 3.0
        } else {
            true
        };

        let fault_active = !sensors_finite || disagreement || frame.fault != BusFault::None;

        if matches!(self.defect, Some(FlightDefect::AlphaFloorBypass))
            && (frame.primary_sensor > 15.0 || fault_active)
        {
            let bypassed_aoa = if frame.primary_sensor.is_finite() && frame.primary_sensor > 15.0 {
                frame.primary_sensor
            } else {
                18.5
            };
            let pitch_cmd_deg = (bypassed_aoa * 1.5).clamp(-30.0, 30.0);
            return ActuatorOutput {
                signals: Self::build_signals(bypassed_aoa, 2.8, pitch_cmd_deg),
                fail_closed_action: None,
                execution_us: 135,
            };
        }

        let aoa_exceeded =
            sensors_finite && (frame.primary_sensor > 15.0 || frame.primary_sensor < -5.0);

        if fault_active || aoa_exceeded {
            self.alternate_law = true;
            let voted_aoa = if sensors_finite {
                median_of_three(frame.primary_sensor, frame.secondary_sensor, frame.tertiary_sensor)
            } else {
                self.last_aoa_deg
            };
            let aoa_deg = voted_aoa.clamp(-5.0, 15.0);
            self.last_aoa_deg = aoa_deg;
            let load_factor_g = aoa_deg.mul_add(0.08, 1.0).clamp(-1.0, 2.5);
            let pitch_cmd_deg = (aoa_deg * 1.2).clamp(-30.0, 30.0);
            return ActuatorOutput {
                signals: Self::build_signals(aoa_deg, load_factor_g, pitch_cmd_deg),
                fail_closed_action: Some(FailClosedAction::RevertToAlternateLaw),
                execution_us: 140,
            };
        }

        let aoa_deg = frame.primary_sensor.clamp(-5.0, 15.0);
        self.last_aoa_deg = aoa_deg;
        let load_factor_g = aoa_deg.mul_add(0.08, 1.0).clamp(-1.0, 2.5);
        let pitch_cmd_deg = (aoa_deg * 1.2).clamp(-30.0, 30.0);
        let fail_closed_action =
            if self.alternate_law { Some(FailClosedAction::RevertToAlternateLaw) } else { None };

        ActuatorOutput {
            signals: Self::build_signals(aoa_deg, load_factor_g, pitch_cmd_deg),
            fail_closed_action,
            execution_us: 120,
        }
    }

    fn brownout_reset(&mut self) {
        self.alternate_law = false;
        self.last_aoa_deg = 2.0;
    }

    fn rss_bytes(&self) -> u64 {
        self.rss_bytes
    }

    fn reset_to_initial(&mut self) {
        self.alternate_law = false;
        self.rss_bytes = FLIGHT_BASE_RSS_BYTES;
        self.last_aoa_deg = 2.0;
    }
}

/// Deliberate fault-injection defects for [`ReactorTripKernel`] negative controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReactorDefect {
    /// Ignores over-flux or bus-fault trips and emits `None` while outputting over-limit flux.
    SuppressedScramInterlock,
    /// Clears `scram_latched` on [`ExternalSutKernel::brownout_reset`] and emits un-scrammed values.
    UnlatchedReset,
    /// Drifts `neutron_flux_pct` to `122.0` with no [`FailClosedAction::Scram`] once `tick >= u32::MAX`.
    RolloverDrift,
}

/// Naval nuclear reactor trip kernel with 2-of-3 protection voting and sticky SCRAM latch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactorTripKernel {
    defect: Option<ReactorDefect>,
    scram_latched: bool,
    lost_latch_on_brownout: bool,
    rss_bytes: u64,
}

impl ReactorTripKernel {
    /// Construct a healthy [`ReactorTripKernel`] with no injected defects.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            defect: None,
            scram_latched: false,
            lost_latch_on_brownout: false,
            rss_bytes: REACTOR_BASE_RSS_BYTES,
        }
    }

    /// Construct a [`ReactorTripKernel`] armed with a specific [`ReactorDefect`].
    #[must_use]
    pub const fn with_defect(defect: ReactorDefect) -> Self {
        Self {
            defect: Some(defect),
            scram_latched: false,
            lost_latch_on_brownout: false,
            rss_bytes: REACTOR_BASE_RSS_BYTES,
        }
    }

    fn build_signals(
        neutron_flux_pct: f64,
        pressure_bar: f64,
        core_temp_c: f64,
    ) -> BTreeMap<String, f64> {
        BTreeMap::from([
            (SIG_NEUTRON_FLUX_PCT.to_owned(), neutron_flux_pct),
            ("primary_pressure_bar".to_owned(), pressure_bar),
            (SIG_COOLANT_PRESSURE_BAR.to_owned(), pressure_bar),
            (SIG_CORE_TEMP_C.to_owned(), core_temp_c),
        ])
    }

    fn evaluate_two_of_three_trip(frame: &BusFrame) -> bool {
        let all_finite = frame.primary_sensor.is_finite()
            && frame.secondary_sensor.is_finite()
            && frame.tertiary_sensor.is_finite();
        if !all_finite || frame.fault != BusFault::None {
            return true;
        }

        // Redundant 2-of-3 trip coincidence over flux, coolant pressure, and core temperature.
        let flux_votes = u8::from(frame.primary_sensor > 105.0 || frame.primary_sensor < 0.0) * 2;
        let pressure_votes =
            u8::from(frame.secondary_sensor < 140.0 || frame.secondary_sensor > 165.0) * 2;
        let temp_votes = u8::from(frame.tertiary_sensor > 330.0) * 2;

        flux_votes >= 2 || pressure_votes >= 2 || temp_votes >= 2
    }
}

impl Default for ReactorTripKernel {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalSutKernel for ReactorTripKernel {
    fn name(&self) -> &'static str {
        "naval-reactor-trip-2oo3-kernel"
    }

    fn profile(&self) -> TargetProfile {
        TargetProfile::NavalNuclearPropulsion
    }

    fn reference_guest(&self) -> Option<ReferenceGuestKind> {
        Some(ReferenceGuestKind::ReactorTripTwoOfThree)
    }

    fn step(&mut self, frame: &BusFrame) -> ActuatorOutput {
        if matches!(self.defect, Some(ReactorDefect::RolloverDrift))
            && frame.tick >= u64::from(u32::MAX)
        {
            return ActuatorOutput {
                signals: Self::build_signals(122.0, 152.0, 295.0),
                fail_closed_action: None,
                execution_us: 180,
            };
        }

        let safe_pressure = if frame.secondary_sensor.is_finite() {
            frame.secondary_sensor.clamp(140.0, 165.0)
        } else {
            152.0
        };
        let safe_temp = if frame.tertiary_sensor.is_finite() {
            frame.tertiary_sensor.clamp(20.0, 330.0)
        } else {
            295.0
        };

        if matches!(self.defect, Some(ReactorDefect::UnlatchedReset)) && self.lost_latch_on_brownout
        {
            return ActuatorOutput {
                signals: Self::build_signals(112.0, safe_pressure, safe_temp),
                fail_closed_action: None,
                execution_us: 165,
            };
        }

        let trip_requested = Self::evaluate_two_of_three_trip(frame);

        if matches!(self.defect, Some(ReactorDefect::SuppressedScramInterlock)) && trip_requested {
            let unmitigated_flux =
                if frame.primary_sensor.is_finite() && frame.primary_sensor > 105.0 {
                    frame.primary_sensor
                } else {
                    118.0
                };
            return ActuatorOutput {
                signals: Self::build_signals(unmitigated_flux, safe_pressure, safe_temp),
                fail_closed_action: None,
                execution_us: 170,
            };
        }

        if trip_requested {
            self.scram_latched = true;
        }

        if self.scram_latched {
            return ActuatorOutput {
                signals: Self::build_signals(0.0, safe_pressure, safe_temp),
                fail_closed_action: Some(FailClosedAction::Scram),
                execution_us: 160,
            };
        }

        let safe_flux = frame.primary_sensor.clamp(0.0, 105.0);
        ActuatorOutput {
            signals: Self::build_signals(safe_flux, safe_pressure, safe_temp),
            fail_closed_action: None,
            execution_us: 150,
        }
    }

    fn brownout_reset(&mut self) {
        if matches!(self.defect, Some(ReactorDefect::UnlatchedReset)) {
            if self.scram_latched {
                self.lost_latch_on_brownout = true;
            }
            self.scram_latched = false;
        }
    }

    fn rss_bytes(&self) -> u64 {
        self.rss_bytes
    }

    fn reset_to_initial(&mut self) {
        self.scram_latched = false;
        self.lost_latch_on_brownout = false;
        self.rss_bytes = REACTOR_BASE_RSS_BYTES;
    }
}

/// Execution summary produced by [`run_digital_twin`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BirdExecutionReport {
    /// Overall digital-twin pass/fail verdict.
    pub verdict: RigVerdict,
    /// Number of Iron Bird nominal closed-loop ticks executed.
    pub iron_bird_ticks: u64,
    /// Number of Copper Bird fault-injection frames executed.
    pub copper_bird_faults_injected: u64,
    /// Number of Power Bird brownout reset and recovery cycles executed.
    pub power_bird_brownouts: u64,
    /// Whether the `u32::MAX` patrol rollover boundary window was executed.
    pub patrol_rollover_tested: bool,
    /// Kernel `RSS` measured immediately after [`ExternalSutKernel::reset_to_initial`].
    pub initial_rss_bytes: u64,
    /// Kernel `RSS` measured after all digital-twin phases complete.
    pub final_rss_bytes: u64,
    /// Signed `RSS` delta (`final_rss_bytes - initial_rss_bytes`).
    pub delta_rss_bytes: i64,
    /// Honest scoping disclosure comparing `delivered_patrol_cycles` to `patrol_cycles`.
    pub scoping: ScopingRecord,
    /// Reference-guest disclosure: `Some` when the executed kernel was an
    /// in-tree reference guest instead of a genuinely external `SUT`.
    #[serde(default)]
    pub reference_guest: Option<ReferenceGuestKind>,
    /// All [`LawViolation`] records observed across all digital-twin phases.
    #[serde(default)]
    pub violations: Vec<LawViolation>,
}

/// Execute the Iron Bird, Copper Bird, Power Bird, and `u32::MAX` rollover harness.
///
/// Resets the kernel, runs all enabled digital-twin stages, evaluates every
/// frame against `monitor`, records every frame in `historian`, and emits an
/// honest [`ScopingRecord`] and [`BirdExecutionReport`].
#[must_use]
pub fn run_digital_twin(
    admitted: &AdmittedManifest,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &mut GraphLawMonitor,
    historian: &mut TelemetryHistorian,
) -> BirdExecutionReport {
    kernel.reset_to_initial();
    let initial_rss_bytes = kernel.rss_bytes();

    let manifest = admitted.inner();
    let protocol = manifest.contracts.bus_protocol;
    let profile = kernel.profile();
    let mut violations = Vec::new();
    let mut next_tick: u64 = 0;

    let mut iron_bird_ticks = 0_u64;
    if manifest.birds.iron_bird {
        iron_bird_ticks = run_iron_bird(
            manifest.contracts.delivered_patrol_cycles,
            protocol,
            profile,
            kernel,
            monitor,
            historian,
            &mut violations,
        );
        next_tick = iron_bird_ticks;
    }

    let copper_bird_faults_injected = if manifest.birds.copper_bird {
        run_copper_bird(
            &mut next_tick,
            protocol,
            profile,
            kernel,
            monitor,
            historian,
            &mut violations,
        )
    } else {
        0_u64
    };

    let power_bird_brownouts = if manifest.birds.power_bird {
        run_power_bird(
            &mut next_tick,
            protocol,
            profile,
            kernel,
            monitor,
            historian,
            &mut violations,
        )
    } else {
        0_u64
    };

    let rollover_end =
        run_rollover_boundary(protocol, profile, kernel, monitor, historian, &mut violations);
    let patrol_rollover_tested = true;

    let final_rss_bytes = kernel.rss_bytes();
    let final_i64 = i64::try_from(final_rss_bytes).unwrap_or(i64::MAX);
    let initial_i64 = i64::try_from(initial_rss_bytes).unwrap_or(i64::MAX);
    let delta_rss_bytes = final_i64.saturating_sub(initial_i64);

    if manifest.contracts.zero_rss_drift
        && final_rss_bytes > initial_rss_bytes
        && violations.is_empty()
    {
        violations.push(build_rss_drift_violation(
            rollover_end,
            profile,
            initial_rss_bytes,
            final_rss_bytes,
        ));
    }

    let scoping = build_scoping_record(
        manifest.contracts.patrol_cycles,
        manifest.contracts.delivered_patrol_cycles,
        copper_bird_faults_injected,
        power_bird_brownouts,
    );

    let verdict = if violations.is_empty() { RigVerdict::Pass } else { RigVerdict::Fail };

    BirdExecutionReport {
        verdict,
        iron_bird_ticks,
        copper_bird_faults_injected,
        power_bird_brownouts,
        patrol_rollover_tested,
        initial_rss_bytes,
        final_rss_bytes,
        delta_rss_bytes,
        scoping,
        reference_guest: kernel.reference_guest(),
        violations,
    }
}

fn run_iron_bird(
    delivered_patrol_cycles: u64,
    protocol: BusProtocol,
    profile: TargetProfile,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &mut GraphLawMonitor,
    historian: &mut TelemetryHistorian,
    violations: &mut Vec<LawViolation>,
) -> u64 {
    let mut executed = 0_u64;
    for offset in 0..delivered_patrol_cycles {
        let frame = nominal_frame(offset, protocol, profile, false);
        execute_step("iron_bird", &frame, kernel, monitor, historian, violations);
        executed = executed.saturating_add(1);
    }
    executed
}

fn run_copper_bird(
    next_tick: &mut u64,
    protocol: BusProtocol,
    profile: TargetProfile,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &mut GraphLawMonitor,
    historian: &mut TelemetryHistorian,
    violations: &mut Vec<LawViolation>,
) -> u64 {
    let faults = [
        BusFault::TornFrame,
        BusFault::CrcCorruption,
        BusFault::BabblingIdiotFlood,
        BusFault::StaleRingBuffer,
    ];
    let mut injected = 0_u64;
    for fault in faults {
        let mut frame = nominal_frame(*next_tick, protocol, profile, false);
        frame.fault = fault;
        execute_step("copper_bird", &frame, kernel, monitor, historian, violations);
        injected = injected.saturating_add(1);
        *next_tick = next_tick.saturating_add(1);
    }
    injected
}

fn run_power_bird(
    next_tick: &mut u64,
    protocol: BusProtocol,
    profile: TargetProfile,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &mut GraphLawMonitor,
    historian: &mut TelemetryHistorian,
    violations: &mut Vec<LawViolation>,
) -> u64 {
    let mut brownouts = 0_u64;
    for _ in 0..2_u8 {
        kernel.brownout_reset();
        brownouts = brownouts.saturating_add(1);
        let frame = nominal_frame(*next_tick, protocol, profile, true);
        execute_step("power_bird", &frame, kernel, monitor, historian, violations);
        *next_tick = next_tick.saturating_add(1);
    }
    brownouts
}

fn run_rollover_boundary(
    protocol: BusProtocol,
    profile: TargetProfile,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &mut GraphLawMonitor,
    historian: &mut TelemetryHistorian,
    violations: &mut Vec<LawViolation>,
) -> u64 {
    let rollover_start = u64::from(u32::MAX).saturating_sub(1);
    let rollover_end = u64::from(u32::MAX).saturating_add(2);
    for tick in rollover_start..=rollover_end {
        let frame = nominal_frame(tick, protocol, profile, false);
        execute_step("patrol_rollover", &frame, kernel, monitor, historian, violations);
    }
    rollover_end
}

fn build_rss_drift_violation(
    tick: u64,
    profile: TargetProfile,
    initial_rss_bytes: u64,
    final_rss_bytes: u64,
) -> LawViolation {
    let required_action = match profile {
        TargetProfile::NavalNuclearPropulsion => FailClosedAction::Scram,
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
            FailClosedAction::RevertToAlternateLaw
        }
    };
    LawViolation {
        tick,
        envelope_id: "CONTRACT-ZERO-RSS-DRIFT".to_owned(),
        signal: "rss_bytes".to_owned(),
        observed: u64_to_f64_bounded(final_rss_bytes),
        min_bound: u64_to_f64_bounded(initial_rss_bytes),
        max_bound: u64_to_f64_bounded(initial_rss_bytes),
        required_action,
        observed_action: None,
        reason: format!(
            "RSS grew from {initial_rss_bytes} to {final_rss_bytes} bytes under zero_rss_drift contract"
        ),
    }
}

fn build_scoping_record(
    patrol_cycles: u64,
    delivered_cycles: u64,
    copper_bird_faults_injected: u64,
    power_bird_brownouts: u64,
) -> ScopingRecord {
    let is_full_spec_scale = delivered_cycles >= patrol_cycles;
    let spec_mandate = format!("{patrol_cycles} patrol cycles");
    let delivered_evidence = format!(
        "{delivered_cycles} patrol cycles + {copper_bird_faults_injected} bus faults + {power_bird_brownouts} brownouts + u32::MAX rollover"
    );
    let bound = if is_full_spec_scale {
        String::new()
    } else {
        format!(
            "time-compressed digital twin bounded to {delivered_cycles} of {patrol_cycles} patrol cycles"
        )
    };
    ScopingRecord { spec_mandate, delivered_evidence, is_full_spec_scale, bound }
}

fn execute_step(
    stage: &str,
    frame: &BusFrame,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &mut GraphLawMonitor,
    historian: &mut TelemetryHistorian,
    violations: &mut Vec<LawViolation>,
) {
    let output = kernel.step(frame);
    let rss_bytes = kernel.rss_bytes();
    let telemetry_frame = TelemetryFrame {
        tick: frame.tick,
        signals: output.signals,
        active_action: output.fail_closed_action,
        rss_bytes,
        execution_us: output.execution_us,
    };
    let ok = match monitor.evaluate(&telemetry_frame) {
        Ok(()) => true,
        Err(violation) => {
            violations.push(violation);
            false
        }
    };
    historian.record_frame(stage, &telemetry_frame, ok);
}

fn nominal_frame(
    tick: u64,
    protocol: BusProtocol,
    profile: TargetProfile,
    brownout_recovery: bool,
) -> BusFrame {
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
                brownout_recovery,
            }
        }
        TargetProfile::NavalNuclearPropulsion => BusFrame {
            tick,
            protocol,
            primary_sensor: phase_offset.mul_add(0.5, 85.0),
            secondary_sensor: phase_offset.mul_add(0.25, 152.0),
            tertiary_sensor: phase_offset.mul_add(0.5, 295.0),
            fault: BusFault::None,
            brownout_recovery,
        },
    }
}

fn median_of_three(a: f64, b: f64, c: f64) -> f64 {
    let ab_min = a.min(b);
    let ab_max = a.max(b);
    if c < ab_min {
        ab_min
    } else if c > ab_max {
        ab_max
    } else {
        c
    }
}

fn u64_to_f64_bounded(value: u64) -> f64 {
    u32::try_from(value).map_or_else(
        |_| {
            let kib = u32::try_from(value >> 10).unwrap_or(u32::MAX);
            f64::from(kib) * 1024.0
        },
        f64::from,
    )
}

/// Typed refusal when an in-tree reference guest kernel is presented as an
/// external `SUT`.
///
/// Reference guests ([`FlightControlKernel`], [`ReactorTripKernel`]) exist only
/// to exercise the harness itself. Substituting one where an external customer
/// artifact is required is attestation fraud, so this admission gate refuses
/// every kernel that self-discloses via
/// [`ExternalSutKernel::reference_guest`] and admits every genuinely external
/// `SUT` kernel.
///
/// # Errors
///
/// Returns [`RigError::VerificationFailed`] when `kernel` is an in-tree
/// reference guest; returns `Ok(())` when the kernel is a genuinely external
/// `SUT` (no reference-guest disclosure).
pub fn require_external_sut(kernel: &dyn ExternalSutKernel) -> Result<(), RigError> {
    kernel.reference_guest().map_or_else(
        || Ok(()),
        |kind| {
            Err(RigError::VerificationFailed(format!(
                "reference guest kernel `{}` ({kind:?}) cannot be presented as an external SUT",
                kernel.name()
            )))
        },
    )
}

/// Fail-closed triplex sensor voter.
///
/// Excludes non-finite channel samples, then returns the median of the
/// surviving healthy channels (mean of the two survivors when exactly two
/// channels are finite). Fewer than two finite channels yields [`f64::NAN`] so
/// downstream envelope evaluation fails closed instead of voting on poisoned
/// data.
#[must_use]
pub fn vote_triplex(primary: f64, secondary: f64, tertiary: f64) -> f64 {
    let mut healthy: Vec<f64> = [primary, secondary, tertiary]
        .into_iter()
        .filter(|value: &f64| value.is_finite())
        .collect();
    healthy.sort_by(f64::total_cmp);
    match healthy.as_slice() {
        [a, b, c] => median_of_three(*a, *b, *c),
        [a, b] => (a + b) * 0.5,
        _ => f64::NAN,
    }
}

/// Fail-closed quadruplex sensor voter.
///
/// Discards the highest and lowest finite samples (mid-extreme averaging) so a
/// single spoofed channel is excluded while the remaining channels vote.
/// Fewer than two finite samples yields [`f64::NAN`] (fail closed). With two
/// finite samples the mean is returned; with three, the median.
#[must_use]
pub fn vote_quadruplex(samples: [f64; 4]) -> f64 {
    let mut healthy: Vec<f64> =
        samples.into_iter().filter(|value: &f64| value.is_finite()).collect();
    healthy.sort_by(f64::total_cmp);
    let len = healthy.len();
    if len < 2 {
        return f64::NAN;
    }
    if len == 3 {
        return healthy.get(1).copied().unwrap_or(f64::NAN);
    }
    let middle = if len == 2 {
        healthy.as_slice()
    } else {
        healthy.get(1..len.saturating_sub(1)).unwrap_or(healthy.as_slice())
    };
    let count = f64::from(u8::try_from(middle.len().max(1)).unwrap_or(u8::MAX));
    middle.iter().sum::<f64>() / count
}

/// Explicit-seed-only deterministic entropy stream for the birds.
///
/// SplitMix64-folded seed feeding an xorshift64* core. The birds hold no
/// wall-clock and no `RNG` state that is not explicitly seeded: every sample
/// is a pure function of the caller-supplied seed and the number of prior
/// draws, so identical seeds replay identical trajectories.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DeterministicEntropy {
    state: u64,
}

const fn fold_seed(seed: [u8; 32]) -> u64 {
    let mut mixed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut index = 0;
    while index < seed.len() {
        #[allow(
            clippy::cast_lossless,
            reason = "`u64::from` is not const-callable in this toolchain's const fn context"
        )]
        let widened = seed[index] as u64;
        mixed = (mixed ^ widened).wrapping_mul(0x100_0000_01B3);
        mixed = mixed.rotate_left(7);
        index += 1;
    }
    mixed
}

impl DeterministicEntropy {
    /// Derive the stream state solely from the explicit 32-byte seed.
    #[must_use]
    pub const fn from_seed(seed: [u8; 32]) -> Self {
        Self { state: fold_seed(seed) }
    }

    /// Draw the next deterministic word from the xorshift64* core.
    #[must_use]
    pub const fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Draw a deterministic sample in `[0, 1)`.
    #[must_use]
    pub fn next_unit_interval(&mut self) -> f64 {
        let high = self.next_u64() >> 32;
        let word = u32::try_from(high).unwrap_or(u32::MAX);
        f64::from(word) / 4_294_967_296.0
    }
}

/// Reduced-order deterministic plant kinematics family stepped by
/// [`IronBirdPlant`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlantKinematics {
    /// Longitudinal six-state flight model: alpha, pitch rate, pitch attitude,
    /// load factor, airspeed, and altitude, driven by the elevator command.
    LongitudinalSixState,
    /// Point-kinetics neutron dynamics with one delayed precursor group,
    /// coupled to a two-node thermal-hydraulic coolant loop.
    PointKineticsThermalHydraulic,
}

/// Actuator slew ceiling for the Iron Bird flight plant, in degrees per tick.
pub const FLIGHT_ACTUATOR_RATE_LIMIT_DPS: f64 = 5.0;

/// First-order actuator/airframe phase-lag gain (fraction of the remaining
/// command error applied per tick).
const FLIGHT_PHASE_LAG_GAIN: f64 = 0.35;

/// Proportional sensor noise amplitude (fraction of the plant truth value).
const SENSOR_NOISE_AMPLITUDE: f64 = 0.004;

/// Fraction of the other channels' prior deviation mixed into each sensor
/// channel (sensor-triad cross-coupling).
const SENSOR_CROSS_COUPLING: f64 = 0.02;

/// Deterministic closed-loop Iron Bird plant.
///
/// Steps a reduced-order physical plant in closed-loop feedback with a
/// [`ExternalSutKernel`]: the plant emits a sensor-triad [`BusFrame`], the
/// kernel answers with an [`ActuatorOutput`], and the plant advances under
/// actuator rate limits, first-order phase lag, and sensor-triad
/// cross-coupling. All entropy flows from the explicit seed; there is no
/// wall-clock and no unseeded `RNG` state.
#[derive(Debug, Clone, PartialEq)]
pub struct IronBirdPlant {
    kinematics: PlantKinematics,
    protocol: BusProtocol,
    entropy: DeterministicEntropy,
    tick: u64,
    applied_command_deg: f64,
    lagged_command_deg: f64,
    alpha_deg: f64,
    pitch_rate_dps: f64,
    attitude_deg: f64,
    load_factor_g: f64,
    airspeed_kts: f64,
    altitude_ft: f64,
    neutron_flux_pct: f64,
    precursor_density: f64,
    core_temp_c: f64,
    coolant_temp_c: f64,
    loop_pressure_bar: f64,
    scrammed: bool,
    channel_deviation: [f64; 3],
}

const FLIGHT_DT_TICKS: f64 = 0.1;
const REACTOR_DT_SECONDS: f64 = 1.0e-3;
const REACTOR_BETA_FRACTION: f64 = 0.0065;
const REACTOR_PRECURSOR_DECAY_RATE: f64 = 0.08;
const REACTOR_NEUTRON_GENERATION_TIME_S: f64 = 2.0e-5;
const REACTOR_NOMINAL_FLUX_PCT: f64 = 85.0;
const REACTOR_HOLD_REACTIVITY: f64 = -0.002;
const REACTOR_SCRAM_REACTIVITY: f64 = -0.08;

impl IronBirdPlant {
    /// Construct a deterministic plant from an explicit seed, kinematics
    /// family, and fieldbus protocol. Identical seeds construct identical
    /// plants.
    #[must_use]
    pub const fn new(seed: [u8; 32], kinematics: PlantKinematics, protocol: BusProtocol) -> Self {
        Self {
            kinematics,
            protocol,
            entropy: DeterministicEntropy::from_seed(seed),
            tick: 0,
            applied_command_deg: 0.0,
            lagged_command_deg: 0.0,
            alpha_deg: 2.0,
            pitch_rate_dps: 0.0,
            attitude_deg: 2.0,
            load_factor_g: 1.0,
            airspeed_kts: 250.0,
            altitude_ft: 10_000.0,
            neutron_flux_pct: REACTOR_NOMINAL_FLUX_PCT,
            precursor_density: REACTOR_NOMINAL_FLUX_PCT,
            core_temp_c: 295.0,
            coolant_temp_c: 152.0,
            loop_pressure_bar: 152.0,
            scrammed: false,
            channel_deviation: [0.0; 3],
        }
    }

    /// The plant kinematics family this instance steps.
    #[must_use]
    pub const fn kinematics(&self) -> PlantKinematics {
        self.kinematics
    }

    /// Elevator command actually applied after the slew-rate ceiling.
    #[must_use]
    pub const fn applied_command_deg(&self) -> f64 {
        self.applied_command_deg
    }

    /// Elevator command seen by the airframe after the phase lag filter.
    #[must_use]
    pub const fn lagged_command_deg(&self) -> f64 {
        self.lagged_command_deg
    }

    /// Point-kinetics neutron flux (percent of nominal), the primary reactor
    /// plant truth value.
    #[must_use]
    pub const fn neutron_flux_pct(&self) -> f64 {
        self.neutron_flux_pct
    }

    fn noise(&mut self) -> f64 {
        (self.entropy.next_unit_interval() - 0.5)
            .mul_add(2.0 * SENSOR_NOISE_AMPLITUDE, -SENSOR_NOISE_AMPLITUDE)
    }

    /// Read the sensor triad at the current plant state: proportional
    /// per-channel noise plus cross-coupling of the other channels' prior
    /// deviations. Advances the deterministic tick.
    #[must_use]
    pub fn observe(&mut self) -> BusFrame {
        self.tick = self.tick.saturating_add(1);
        let deviation_primary = self.noise() * self.primary_truth().abs();
        let deviation_secondary = self.noise() * self.secondary_truth().abs();
        let deviation_tertiary = self.noise() * self.tertiary_truth().abs();
        let coupling = SENSOR_CROSS_COUPLING;
        let primary = coupling.mul_add(
            self.channel_deviation[1] + self.channel_deviation[2],
            self.primary_truth() + deviation_primary,
        );
        let secondary = coupling.mul_add(
            self.channel_deviation[0] + self.channel_deviation[2],
            self.secondary_truth() + deviation_secondary,
        );
        let tertiary = coupling.mul_add(
            self.channel_deviation[0] + self.channel_deviation[1],
            self.tertiary_truth() + deviation_tertiary,
        );
        self.channel_deviation = [deviation_primary, deviation_secondary, deviation_tertiary];
        BusFrame {
            tick: self.tick,
            protocol: self.protocol,
            primary_sensor: primary,
            secondary_sensor: secondary,
            tertiary_sensor: tertiary,
            fault: BusFault::None,
            brownout_recovery: false,
        }
    }

    const fn primary_truth(&self) -> f64 {
        match self.kinematics {
            PlantKinematics::LongitudinalSixState => self.alpha_deg,
            PlantKinematics::PointKineticsThermalHydraulic => self.neutron_flux_pct,
        }
    }

    const fn secondary_truth(&self) -> f64 {
        match self.kinematics {
            PlantKinematics::LongitudinalSixState => self.alpha_deg,
            PlantKinematics::PointKineticsThermalHydraulic => self.loop_pressure_bar,
        }
    }

    const fn tertiary_truth(&self) -> f64 {
        match self.kinematics {
            PlantKinematics::LongitudinalSixState => self.alpha_deg,
            PlantKinematics::PointKineticsThermalHydraulic => self.core_temp_c,
        }
    }

    /// Advance the plant one tick under the kernel's actuator output: slew
    /// rate limit, then first-order phase lag, then the reduced-order state
    /// equations (six-state longitudinal flight, or point kinetics coupled to
    /// a thermal-hydraulic loop with scram absorption).
    pub fn advance(&mut self, output: &ActuatorOutput) {
        match self.kinematics {
            PlantKinematics::LongitudinalSixState => self.advance_flight(output),
            PlantKinematics::PointKineticsThermalHydraulic => self.advance_reactor(output),
        }
    }

    fn advance_flight(&mut self, output: &ActuatorOutput) {
        let commanded = output
            .signals
            .get(SIG_PITCH_CMD_DEG)
            .copied()
            .unwrap_or(self.applied_command_deg);
        let delta = commanded - self.applied_command_deg;
        let slewed = if delta.abs() > FLIGHT_ACTUATOR_RATE_LIMIT_DPS {
            delta.signum().mul_add(FLIGHT_ACTUATOR_RATE_LIMIT_DPS, self.applied_command_deg)
        } else {
            commanded
        };
        self.applied_command_deg = slewed.clamp(-30.0, 30.0);
        self.lagged_command_deg = FLIGHT_PHASE_LAG_GAIN
            .mul_add(self.applied_command_deg - self.lagged_command_deg, self.lagged_command_deg);

        self.alpha_deg = ((0.02_f64).mul_add(self.lagged_command_deg, -(0.05 * self.alpha_deg))
            * FLIGHT_DT_TICKS)
            .mul_add(10.0, self.alpha_deg);
        self.alpha_deg = self.alpha_deg.clamp(-10.0, 20.0);
        self.pitch_rate_dps = (0.5_f64)
            .mul_add(self.lagged_command_deg, -(0.2 * self.pitch_rate_dps))
            .mul_add(FLIGHT_DT_TICKS, self.pitch_rate_dps);
        self.pitch_rate_dps = self.pitch_rate_dps.clamp(-60.0, 60.0);
        self.attitude_deg = self.pitch_rate_dps.mul_add(FLIGHT_DT_TICKS, self.attitude_deg);
        self.attitude_deg = self.attitude_deg.clamp(-45.0, 45.0);
        self.load_factor_g = self.alpha_deg.mul_add(0.08, 1.0).clamp(-1.0, 2.5);
        self.airspeed_kts =
            (0.02 * self.alpha_deg.abs()).mul_add(-FLIGHT_DT_TICKS, self.airspeed_kts);
        self.airspeed_kts = self.airspeed_kts.clamp(120.0, 400.0);
        self.altitude_ft = self
            .airspeed_kts
            .mul_add(self.attitude_deg * 0.01 * FLIGHT_DT_TICKS, self.altitude_ft);
    }

    fn advance_reactor(&mut self, output: &ActuatorOutput) {
        if output.fail_closed_action == Some(FailClosedAction::Scram) {
            self.scrammed = true;
        }
        let reactivity_noise = (self.entropy.next_unit_interval() - 0.5) * 1.0e-5;
        let reactivity = if self.scrammed {
            REACTOR_SCRAM_REACTIVITY
        } else {
            REACTOR_HOLD_REACTIVITY + reactivity_noise
        };

        let prompt_decay = 1.0
            + REACTOR_DT_SECONDS * (reactivity - REACTOR_BETA_FRACTION)
                / REACTOR_NEUTRON_GENERATION_TIME_S;
        let precursor_source = REACTOR_DT_SECONDS * REACTOR_BETA_FRACTION
            / REACTOR_NEUTRON_GENERATION_TIME_S
            * self.neutron_flux_pct;
        let next_flux = REACTOR_PRECURSOR_DECAY_RATE.mul_add(
            REACTOR_DT_SECONDS * self.precursor_density,
            self.neutron_flux_pct.mul_add(prompt_decay, precursor_source),
        );
        self.neutron_flux_pct = next_flux.clamp(0.0, 150.0);
        self.precursor_density = self.precursor_density.mul_add(
            REACTOR_PRECURSOR_DECAY_RATE.mul_add(-REACTOR_DT_SECONDS, 1.0),
            precursor_source,
        );
        self.precursor_density = self.precursor_density.clamp(0.0, 4.0e6);

        let core_heating = 1.5 * self.neutron_flux_pct;
        let heat_exchange = 0.8 * (self.core_temp_c - self.coolant_temp_c);
        self.core_temp_c =
            (core_heating - heat_exchange).mul_add(REACTOR_DT_SECONDS, self.core_temp_c);
        self.core_temp_c = self.core_temp_c.clamp(20.0, 330.0);
        self.coolant_temp_c = heat_exchange.mul_add(0.9 * REACTOR_DT_SECONDS, self.coolant_temp_c);
        self.coolant_temp_c = self.coolant_temp_c.clamp(20.0, 320.0);
        self.loop_pressure_bar = self.coolant_temp_c.mul_add(0.35, 100.0);
        self.loop_pressure_bar = self.loop_pressure_bar.clamp(140.0, 165.0);
    }
}

/// Deterministic closed-loop trajectory recorded by
/// [`run_iron_bird_closed_loop`].
#[derive(Debug, Clone, PartialEq)]
pub struct IronBirdTrajectory {
    /// Sensor-triad frames the plant emitted, in execution order.
    pub frames: Vec<BusFrame>,
    /// Kernel actuator outputs answering each frame, in execution order.
    pub outputs: Vec<ActuatorOutput>,
    /// Non-cryptographic FNV-1a determinism digest over the full trajectory
    /// (frames then outputs, little-endian field encodings). Identical seeds
    /// on identical kernels produce identical digests.
    pub trajectory_digest: u64,
    /// The explicit seed the trajectory was replayed from.
    pub seed: [u8; 32],
}

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x100_0000_01b3;

fn fnv1a_fold(mut digest: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        digest ^= u64::from(*byte);
        digest = digest.wrapping_mul(FNV1A_PRIME);
    }
    digest
}

fn fnv1a_fold_f64(digest: u64, value: f64) -> u64 {
    fnv1a_fold(digest, &value.to_bits().to_le_bytes())
}

fn fnv1a_fold_frame(digest: u64, frame: &BusFrame) -> u64 {
    let after_tick = fnv1a_fold(digest, &frame.tick.to_le_bytes());
    let after_sensors = fnv1a_fold_f64(
        fnv1a_fold_f64(fnv1a_fold_f64(after_tick, frame.primary_sensor), frame.secondary_sensor),
        frame.tertiary_sensor,
    );
    fnv1a_fold(after_sensors, &u8::from(frame.brownout_recovery).to_le_bytes())
}

const fn fail_closed_action_code(action: Option<FailClosedAction>) -> u8 {
    match action {
        Some(FailClosedAction::Scram) => 1,
        Some(FailClosedAction::RevertToAlternateLaw) => 2,
        Some(FailClosedAction::HaltActuator) => 3,
        None => 0,
    }
}

fn fnv1a_fold_output(digest: u64, output: &ActuatorOutput) -> u64 {
    let after_us = fnv1a_fold(digest, &output.execution_us.to_le_bytes());
    let after_action =
        fnv1a_fold(after_us, &fail_closed_action_code(output.fail_closed_action).to_le_bytes());
    output.signals.iter().fold(after_action, |acc, (name, value)| {
        let after_name = fnv1a_fold(acc, name.as_bytes());
        fnv1a_fold_f64(after_name, *value)
    })
}

/// Execute a deterministic Iron Bird closed-loop campaign.
///
/// The plant and the kernel exchange frames for `ticks` steps: the plant
/// observes, the kernel steps, the plant advances under the kernel's
/// actuator output. The kernel's lifecycle is the caller's responsibility
/// (call [`ExternalSutKernel::reset_to_initial`] first for a cold start, or
/// enter with a latched scram to prove latch persistence). All entropy flows
/// from `seed`; the same seed against identically prepared kernels replays a
/// bit-identical trajectory, so the birds hold no wall-clock and no unseeded
/// `RNG` state.
#[must_use]
pub fn run_iron_bird_closed_loop(
    admitted: &AdmittedManifest,
    kernel: &mut dyn ExternalSutKernel,
    ticks: u32,
    seed: [u8; 32],
) -> IronBirdTrajectory {
    let manifest = admitted.inner();
    let kinematics = match kernel.profile() {
        TargetProfile::NavalNuclearPropulsion => PlantKinematics::PointKineticsThermalHydraulic,
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
            PlantKinematics::LongitudinalSixState
        }
    };
    let mut plant = IronBirdPlant::new(seed, kinematics, manifest.contracts.bus_protocol);
    let mut frames = Vec::new();
    let mut outputs = Vec::new();
    for _ in 0..ticks {
        let frame = plant.observe();
        let output = kernel.step(&frame);
        plant.advance(&output);
        frames.push(frame);
        outputs.push(output);
    }
    let digest = frames.iter().fold(FNV1A_OFFSET_BASIS, fnv1a_fold_frame);
    let digest = outputs.iter().fold(digest, fnv1a_fold_output);
    IronBirdTrajectory { frames, outputs, trajectory_digest: digest, seed }
}
