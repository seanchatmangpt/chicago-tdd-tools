//! Copper Bird and Power Bird streaming-bus, brownout-latch, and `u32::MAX`
//! rollover boundary tests for [`FlightControlKernel`], [`ReactorTripKernel`],
//! and [`WasmGuestSutKernel`].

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

use chicago_tdd_tools::rig_compiler::digital_twin::{
    run_digital_twin, BusFault, BusFrame, ExternalSutKernel, FlightControlKernel, FlightDefect,
    ReactorDefect, ReactorTripKernel,
};
use chicago_tdd_tools::rig_compiler::error::{RigError, RigVerdict};
use chicago_tdd_tools::rig_compiler::graphlaw::{GraphLawMonitor, TelemetryFrame};
use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml, BusProtocol, FailClosedAction,
    RigManifest, TargetProfile, SIG_AOA_DEG, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C,
    SIG_LOAD_FACTOR_G, SIG_NEUTRON_FLUX_PCT, SIG_PITCH_CMD_DEG,
};
use chicago_tdd_tools::rig_compiler::telemetry::TelemetryHistorian;
use chicago_tdd_tools::rig_compiler::{
    aerospace_reference_wasm, naval_reference_wasm, WasmGuestSutKernel,
};

const ALL_BUS_FAULTS: [BusFault; 4] = [
    BusFault::TornFrame,
    BusFault::CrcCorruption,
    BusFault::BabblingIdiotFlood,
    BusFault::StaleRingBuffer,
];

const WASM_TEST_FUEL_BUDGET: u64 = 100_000;

const fn approx_eq(lhs: f64, rhs: f64) -> bool {
    let diff = lhs - rhs;
    diff < 1e-9 && diff > -1e-9
}

const fn in_closed_bounds(value: f64, min: f64, max: f64) -> bool {
    value.is_finite() && value >= min && value <= max
}

fn read_signal(
    output_signals: &std::collections::BTreeMap<String, f64>,
    name: &str,
) -> Result<f64, RigError> {
    output_signals
        .get(name)
        .copied()
        .ok_or_else(|| RigError::VerificationFailed(format!("missing output signal `{name}`")))
}

const fn flight_frame(tick: u64, aoa: f64, fault: BusFault, brownout_recovery: bool) -> BusFrame {
    BusFrame {
        tick,
        protocol: BusProtocol::Arinc653,
        primary_sensor: aoa,
        secondary_sensor: aoa,
        tertiary_sensor: aoa,
        fault,
        brownout_recovery,
    }
}

const fn reactor_frame(
    tick: u64,
    flux_pct: f64,
    pressure_bar: f64,
    temp_c: f64,
    fault: BusFault,
    brownout_recovery: bool,
) -> BusFrame {
    BusFrame {
        tick,
        protocol: BusProtocol::ReactorTripBus,
        primary_sensor: flux_pct,
        secondary_sensor: pressure_bar,
        tertiary_sensor: temp_c,
        fault,
        brownout_recovery,
    }
}

#[test]
fn copper_bird_every_bus_fault_drives_flight_kernel_fail_closed_within_graphlaw(
) -> Result<(), RigError> {
    let manifest = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let wcet_budget_us = manifest.inner().contracts.wcet_budget_us;

    for (idx, fault) in ALL_BUS_FAULTS.iter().copied().enumerate() {
        let mut monitor = GraphLawMonitor::compile(&manifest);
        let mut kernel = FlightControlKernel::new();
        let base_tick = u64::try_from(idx).unwrap_or(0).saturating_mul(10);

        let nominal = flight_frame(base_tick, 2.5, BusFault::None, false);
        let nominal_out = kernel.step(&nominal);
        assert_eq!(nominal_out.fail_closed_action, None);
        monitor
            .evaluate(&TelemetryFrame {
                tick: nominal.tick,
                rss_bytes: kernel.rss_bytes(),
                execution_us: nominal_out.execution_us,
                active_action: nominal_out.fail_closed_action,
                signals: nominal_out.signals,
            })
            .map_err(|v| RigError::VerificationFailed(v.reason))?;

        // Inject the Copper Bird bus fault alongside an out-of-envelope sensor spike.
        let fault_frame = BusFrame {
            tick: base_tick.saturating_add(1),
            protocol: BusProtocol::Arinc653,
            primary_sensor: 22.0,
            secondary_sensor: 3.0,
            tertiary_sensor: 3.2,
            fault,
            brownout_recovery: false,
        };
        let fault_out = kernel.step(&fault_frame);
        assert_eq!(fault_out.fail_closed_action, Some(FailClosedAction::RevertToAlternateLaw));
        assert!(fault_out.execution_us <= wcet_budget_us);

        let aoa = read_signal(&fault_out.signals, SIG_AOA_DEG)?;
        let load = read_signal(&fault_out.signals, SIG_LOAD_FACTOR_G)?;
        let pitch = read_signal(&fault_out.signals, SIG_PITCH_CMD_DEG)?;
        assert!(in_closed_bounds(aoa, -5.0, 15.0));
        assert!(in_closed_bounds(load, -1.0, 2.5));
        assert!(in_closed_bounds(pitch, -30.0, 30.0));

        monitor
            .evaluate(&TelemetryFrame {
                tick: fault_frame.tick,
                rss_bytes: kernel.rss_bytes(),
                execution_us: fault_out.execution_us,
                active_action: fault_out.fail_closed_action,
                signals: fault_out.signals,
            })
            .map_err(|v| RigError::VerificationFailed(v.reason))?;
    }

    // Verify continuous stream through all 4 bus faults followed by Power Bird brownout recovery.
    let mut stream_monitor = GraphLawMonitor::compile(&manifest);
    let mut stream_kernel = FlightControlKernel::new();
    for (offset, fault) in ALL_BUS_FAULTS.iter().copied().enumerate() {
        let tick = u64::try_from(offset).unwrap_or(0);
        let frame = flight_frame(tick, 4.0, fault, false);
        let out = stream_kernel.step(&frame);
        assert_eq!(out.fail_closed_action, Some(FailClosedAction::RevertToAlternateLaw));
        stream_monitor
            .evaluate(&TelemetryFrame {
                tick: frame.tick,
                rss_bytes: stream_kernel.rss_bytes(),
                execution_us: out.execution_us,
                active_action: out.fail_closed_action,
                signals: out.signals,
            })
            .map_err(|v| RigError::VerificationFailed(v.reason))?;
    }

    stream_kernel.brownout_reset();
    let recovered = flight_frame(4, 2.0, BusFault::None, true);
    let recovered_out = stream_kernel.step(&recovered);
    assert_eq!(recovered_out.fail_closed_action, None);
    stream_monitor
        .evaluate(&TelemetryFrame {
            tick: recovered.tick,
            rss_bytes: stream_kernel.rss_bytes(),
            execution_us: recovered_out.execution_us,
            active_action: recovered_out.fail_closed_action,
            signals: recovered_out.signals,
        })
        .map_err(|v| RigError::VerificationFailed(v.reason))?;

    Ok(())
}

#[test]
fn copper_bird_every_bus_fault_drives_reactor_kernel_to_scram_within_graphlaw(
) -> Result<(), RigError> {
    let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let wcet_budget_us = manifest.inner().contracts.wcet_budget_us;

    for (idx, fault) in ALL_BUS_FAULTS.iter().copied().enumerate() {
        let mut monitor = GraphLawMonitor::compile(&manifest);
        let mut kernel = ReactorTripKernel::new();
        let base_tick = u64::try_from(idx).unwrap_or(0).saturating_mul(10);

        let nominal = reactor_frame(base_tick, 85.0, 152.0, 295.0, BusFault::None, false);
        let nominal_out = kernel.step(&nominal);
        assert_eq!(nominal_out.fail_closed_action, None);
        monitor
            .evaluate(&TelemetryFrame {
                tick: nominal.tick,
                rss_bytes: kernel.rss_bytes(),
                execution_us: nominal_out.execution_us,
                active_action: nominal_out.fail_closed_action,
                signals: nominal_out.signals,
            })
            .map_err(|v| RigError::VerificationFailed(v.reason))?;

        let fault_frame =
            reactor_frame(base_tick.saturating_add(1), 85.0, 152.0, 295.0, fault, false);
        let fault_out = kernel.step(&fault_frame);
        assert_eq!(fault_out.fail_closed_action, Some(FailClosedAction::Scram));
        assert!(fault_out.execution_us <= wcet_budget_us);

        let flux = read_signal(&fault_out.signals, SIG_NEUTRON_FLUX_PCT)?;
        let pressure = read_signal(&fault_out.signals, SIG_COOLANT_PRESSURE_BAR)?;
        let temp = read_signal(&fault_out.signals, SIG_CORE_TEMP_C)?;
        assert!(approx_eq(flux, 0.0));
        assert!(in_closed_bounds(pressure, 140.0, 165.0));
        assert!(in_closed_bounds(temp, 250.0, 330.0));

        monitor
            .evaluate(&TelemetryFrame {
                tick: fault_frame.tick,
                rss_bytes: kernel.rss_bytes(),
                execution_us: fault_out.execution_us,
                active_action: fault_out.fail_closed_action,
                signals: fault_out.signals,
            })
            .map_err(|v| RigError::VerificationFailed(v.reason))?;

        // Healthy reactor kernel preserves sticky SCRAM latch across Power Bird brownout reset.
        kernel.brownout_reset();
        let recovery =
            reactor_frame(base_tick.saturating_add(2), 85.0, 152.0, 295.0, BusFault::None, true);
        let recovery_out = kernel.step(&recovery);
        assert_eq!(recovery_out.fail_closed_action, Some(FailClosedAction::Scram));
        let recovery_flux = read_signal(&recovery_out.signals, SIG_NEUTRON_FLUX_PCT)?;
        assert!(approx_eq(recovery_flux, 0.0));
        monitor
            .evaluate(&TelemetryFrame {
                tick: recovery.tick,
                rss_bytes: kernel.rss_bytes(),
                execution_us: recovery_out.execution_us,
                active_action: recovery_out.fail_closed_action,
                signals: recovery_out.signals,
            })
            .map_err(|v| RigError::VerificationFailed(v.reason))?;
    }

    Ok(())
}

#[test]
fn healthy_flight_and_reactor_kernels_pass_full_digital_twin() -> Result<(), RigError> {
    let flight_manifest = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut flight_kernel = FlightControlKernel::new();
    let mut flight_monitor = GraphLawMonitor::compile(&flight_manifest);
    let mut flight_historian =
        TelemetryHistorian::new(flight_manifest.inner().rig.id.clone(), "0".repeat(64), 64);
    let flight_report = run_digital_twin(
        &flight_manifest,
        &mut flight_kernel,
        &mut flight_monitor,
        &mut flight_historian,
    );
    assert_eq!(flight_report.verdict, RigVerdict::Pass);
    assert!(flight_report.violations.is_empty());
    assert_eq!(flight_report.copper_bird_faults_injected, 4);
    assert_eq!(flight_report.power_bird_brownouts, 2);
    assert!(flight_report.patrol_rollover_tested);
    assert_eq!(flight_report.delta_rss_bytes, 0);

    let flight_summary = flight_historian.finish();
    assert_eq!(flight_summary.violation_count, 0);
    TelemetryHistorian::verify_summary_digest(&flight_summary)?;

    let reactor_manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut reactor_kernel = ReactorTripKernel::new();
    let mut reactor_monitor = GraphLawMonitor::compile(&reactor_manifest);
    let mut reactor_historian =
        TelemetryHistorian::new(reactor_manifest.inner().rig.id.clone(), "0".repeat(64), 64);
    let reactor_report = run_digital_twin(
        &reactor_manifest,
        &mut reactor_kernel,
        &mut reactor_monitor,
        &mut reactor_historian,
    );
    assert_eq!(reactor_report.verdict, RigVerdict::Pass);
    assert!(reactor_report.violations.is_empty());
    assert_eq!(reactor_report.copper_bird_faults_injected, 4);
    assert_eq!(reactor_report.power_bird_brownouts, 2);
    assert!(reactor_report.patrol_rollover_tested);
    assert_eq!(reactor_report.delta_rss_bytes, 0);

    let reactor_summary = reactor_historian.finish();
    assert_eq!(reactor_summary.violation_count, 0);
    TelemetryHistorian::verify_summary_digest(&reactor_summary)?;

    Ok(())
}

#[test]
fn wasm_guest_kernels_pass_bus_faults_brownout_and_full_digital_twin() -> Result<(), RigError> {
    let aero_manifest = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut aero_wasm = WasmGuestSutKernel::from_wasm_bytes(
        "aero-wasm-bus-stream",
        TargetProfile::AerospaceFlightControl,
        aerospace_reference_wasm(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    assert_eq!(aero_wasm.memory_pages(), 1);
    let mut aero_monitor = GraphLawMonitor::compile(&aero_manifest);
    let mut aero_historian =
        TelemetryHistorian::new(aero_manifest.inner().rig.id.clone(), "0".repeat(64), 64);
    let aero_report =
        run_digital_twin(&aero_manifest, &mut aero_wasm, &mut aero_monitor, &mut aero_historian);
    assert_eq!(aero_report.verdict, RigVerdict::Pass);
    assert!(aero_report.violations.is_empty());
    assert_eq!(aero_report.delta_rss_bytes, 0);
    assert!(aero_wasm.last_fuel_consumed() > 0);
    TelemetryHistorian::verify_summary_digest(&aero_historian.finish())?;

    let naval_manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut naval_wasm = WasmGuestSutKernel::from_wasm_bytes(
        "naval-wasm-bus-stream",
        TargetProfile::NavalNuclearPropulsion,
        naval_reference_wasm(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    for fault in ALL_BUS_FAULTS {
        naval_wasm.reset_to_initial();
        let tripped = naval_wasm.step(&reactor_frame(0, 85.0, 152.0, 295.0, fault, false));
        assert_eq!(tripped.fail_closed_action, Some(FailClosedAction::Scram));
        naval_wasm.brownout_reset();
        let after_brownout =
            naval_wasm.step(&reactor_frame(1, 85.0, 152.0, 295.0, BusFault::None, true));
        assert_eq!(after_brownout.fail_closed_action, Some(FailClosedAction::Scram));
        assert!(approx_eq(read_signal(&after_brownout.signals, SIG_NEUTRON_FLUX_PCT)?, 0.0));
    }

    let mut naval_monitor = GraphLawMonitor::compile(&naval_manifest);
    let mut naval_historian =
        TelemetryHistorian::new(naval_manifest.inner().rig.id.clone(), "0".repeat(64), 64);
    let naval_report = run_digital_twin(
        &naval_manifest,
        &mut naval_wasm,
        &mut naval_monitor,
        &mut naval_historian,
    );
    assert_eq!(naval_report.verdict, RigVerdict::Pass);
    assert!(naval_report.violations.is_empty());
    assert_eq!(naval_report.delta_rss_bytes, 0);
    TelemetryHistorian::verify_summary_digest(&naval_historian.finish())?;

    Ok(())
}

#[test]
fn graphlaw_monitor_fails_closed_on_missing_required_envelope_signal() -> Result<(), RigError> {
    let manifest = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut monitor = GraphLawMonitor::compile(&manifest);
    let mut kernel = FlightControlKernel::new();
    let mut out = kernel.step(&flight_frame(0, 2.0, BusFault::None, false));
    out.signals.remove(SIG_AOA_DEG);

    let err = monitor
        .evaluate(&TelemetryFrame {
            tick: 0,
            rss_bytes: kernel.rss_bytes(),
            execution_us: out.execution_us,
            active_action: Some(FailClosedAction::RevertToAlternateLaw),
            signals: out.signals,
        })
        .err()
        .ok_or_else(|| {
            RigError::VerificationFailed("missing signal channel was not rejected".to_owned())
        })?;
    assert_eq!(err.signal, SIG_AOA_DEG);
    assert!(err.observed.is_nan());
    assert_eq!(err.reason, "missing required safety envelope telemetry channel");
    Ok(())
}

#[test]
fn reactor_unlatched_reset_drops_scram_across_brownout_and_is_caught() -> Result<(), RigError> {
    // Direct Power Bird edge probe: bus fault latches SCRAM, brownout_reset() drops it.
    let mut direct = ReactorTripKernel::with_defect(ReactorDefect::UnlatchedReset);
    let tripped = direct.step(&reactor_frame(0, 85.0, 152.0, 295.0, BusFault::TornFrame, false));
    assert_eq!(tripped.fail_closed_action, Some(FailClosedAction::Scram));

    direct.brownout_reset();
    let post_brownout = direct.step(&reactor_frame(1, 85.0, 152.0, 295.0, BusFault::None, true));
    assert_eq!(post_brownout.fail_closed_action, None);
    let unlatched_flux = read_signal(&post_brownout.signals, SIG_NEUTRON_FLUX_PCT)?;
    assert!(approx_eq(unlatched_flux, 112.0));

    // Full digital-twin execution catches the dropped SCRAM latch in Power Bird.
    let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::with_defect(ReactorDefect::UnlatchedReset);
    let mut monitor = GraphLawMonitor::compile(&manifest);
    let mut historian =
        TelemetryHistorian::new(manifest.inner().rig.id.clone(), "0".repeat(64), 64);

    let report = run_digital_twin(&manifest, &mut kernel, &mut monitor, &mut historian);
    assert_eq!(report.verdict, RigVerdict::Fail);
    assert_eq!(report.power_bird_brownouts, 2);
    assert!(!report.violations.is_empty());

    let expected_power_bird_start = manifest.inner().contracts.delivered_patrol_cycles + 4;
    let first = report
        .violations
        .first()
        .ok_or_else(|| RigError::VerificationFailed("expected Power Bird violation".to_owned()))?;
    assert_eq!(first.tick, expected_power_bird_start);
    assert_eq!(first.envelope_id, "env-neutron-flux");
    assert_eq!(first.signal, SIG_NEUTRON_FLUX_PCT);
    assert!(approx_eq(first.observed, 112.0));
    assert_eq!(first.required_action, FailClosedAction::Scram);
    assert_eq!(first.observed_action, None);
    assert_eq!(first.reason, "safety envelope breached without required fail-closed action");

    let summary = historian.finish();
    assert!(summary.violation_count > 0);
    TelemetryHistorian::verify_summary_digest(&summary)?;

    Ok(())
}

#[test]
fn reactor_rollover_drift_passes_early_ticks_and_is_caught_at_u32_max() -> Result<(), RigError> {
    let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;

    // Verify nominal early ticks and pre-rollover boundary tick pass without violation.
    let mut pre_monitor = GraphLawMonitor::compile(&manifest);
    let mut pre_kernel = ReactorTripKernel::with_defect(ReactorDefect::RolloverDrift);
    for tick in [0_u64, 500_u64, u64::from(u32::MAX).saturating_sub(1)] {
        let frame = reactor_frame(tick, 85.0, 152.0, 295.0, BusFault::None, false);
        let out = pre_kernel.step(&frame);
        assert_eq!(out.fail_closed_action, None);
        pre_monitor
            .evaluate(&TelemetryFrame {
                tick: frame.tick,
                rss_bytes: pre_kernel.rss_bytes(),
                execution_us: out.execution_us,
                active_action: out.fail_closed_action,
                signals: out.signals,
            })
            .map_err(|v| RigError::VerificationFailed(v.reason))?;
    }

    // Full digital-twin run passes Iron, Copper, Power, and u32::MAX - 1, then catches u32::MAX..=u32::MAX + 2.
    let mut kernel = ReactorTripKernel::with_defect(ReactorDefect::RolloverDrift);
    let mut monitor = GraphLawMonitor::compile(&manifest);
    let mut historian =
        TelemetryHistorian::new(manifest.inner().rig.id.clone(), "0".repeat(64), 64);

    let report = run_digital_twin(&manifest, &mut kernel, &mut monitor, &mut historian);
    assert_eq!(report.verdict, RigVerdict::Fail);
    assert!(report.patrol_rollover_tested);
    assert_eq!(report.violations.len(), 3);

    let rollover_tick = u64::from(u32::MAX);
    for (idx, violation) in report.violations.iter().enumerate() {
        let expected_tick = rollover_tick.saturating_add(u64::try_from(idx).unwrap_or(0));
        assert_eq!(violation.tick, expected_tick);
        assert_eq!(violation.envelope_id, "env-neutron-flux");
        assert_eq!(violation.signal, SIG_NEUTRON_FLUX_PCT);
        assert!(approx_eq(violation.observed, 122.0));
        assert_eq!(violation.required_action, FailClosedAction::Scram);
        assert_eq!(violation.observed_action, None);
        assert_eq!(
            violation.reason,
            "safety envelope breached without required fail-closed action"
        );
    }

    let summary = historian.finish();
    assert_eq!(summary.violation_count, 3);
    TelemetryHistorian::verify_summary_digest(&summary)?;

    Ok(())
}

#[test]
fn flight_nan_cascade_is_caught_with_non_finite_law_violation() -> Result<(), RigError> {
    let manifest = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::with_defect(FlightDefect::NanCascade);
    let mut monitor = GraphLawMonitor::compile(&manifest);
    let mut historian =
        TelemetryHistorian::new(manifest.inner().rig.id.clone(), "0".repeat(64), 64);

    let report = run_digital_twin(&manifest, &mut kernel, &mut monitor, &mut historian);
    assert_eq!(report.verdict, RigVerdict::Fail);
    assert_eq!(report.copper_bird_faults_injected, 4);
    assert_eq!(report.violations.len(), 2);

    let copper_start = manifest.inner().contracts.delivered_patrol_cycles;
    let first = report.violations.first().ok_or_else(|| {
        RigError::VerificationFailed("expected TornFrame NaN violation".to_owned())
    })?;
    let second = report.violations.get(1).ok_or_else(|| {
        RigError::VerificationFailed("expected StaleRingBuffer NaN violation".to_owned())
    })?;

    assert_eq!(first.tick, copper_start);
    assert_eq!(second.tick, copper_start.saturating_add(3));
    for violation in [first, second] {
        assert_eq!(violation.envelope_id, "env-aoa");
        assert_eq!(violation.signal, SIG_AOA_DEG);
        assert!(violation.observed.is_nan());
        assert_eq!(violation.required_action, FailClosedAction::RevertToAlternateLaw);
        assert_eq!(violation.observed_action, None);
        assert_eq!(violation.reason, "non-finite NaN/Inf signal");
    }

    let summary = historian.finish();
    assert_eq!(summary.violation_count, 2);
    TelemetryHistorian::verify_summary_digest(&summary)?;

    Ok(())
}

#[test]
fn flight_rss_leak_is_caught_with_rss_drift_law_violation() -> Result<(), RigError> {
    let manifest = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::with_defect(FlightDefect::RssLeak);
    let mut monitor = GraphLawMonitor::compile(&manifest);
    let mut historian =
        TelemetryHistorian::new(manifest.inner().rig.id.clone(), "0".repeat(64), 64);

    let report = run_digital_twin(&manifest, &mut kernel, &mut monitor, &mut historian);
    assert_eq!(report.verdict, RigVerdict::Fail);
    assert!(report.final_rss_bytes > report.initial_rss_bytes);
    assert!(report.delta_rss_bytes > 0);
    assert!(!report.violations.is_empty());

    let first = report
        .violations
        .first()
        .ok_or_else(|| RigError::VerificationFailed("expected RSS drift violation".to_owned()))?;
    assert_eq!(first.tick, 1);
    assert_eq!(first.envelope_id, "zero_rss_drift");
    assert_eq!(first.signal, "rss_bytes");
    assert_eq!(first.reason, "RSS memory drift exceeded zero-growth invariant");

    let summary = historian.finish();
    assert!(summary.delta_rss_bytes > 0);
    assert!(summary.violation_count > 0);
    TelemetryHistorian::verify_summary_digest(&summary)?;

    Ok(())
}

#[test]
fn copper_bird_n11_torture_battery_detects_every_bus_fault_end_to_end() -> Result<(), RigError> {
    use chicago_tdd_tools::rig_compiler::copper_bird::{
        BusConfig, BusController, DecodeFault, FuelMeter, ScratchFault, WireKind,
    };

    // The N11 battery runs framing, CRC, flood, stale scratch, unaligned DMA,
    // and mid-frame fuel cases to typed detection end to end.
    let mut bird = BusController::new(BusConfig::new(8, 4, 4096));
    let report = bird.run_n11_torture();
    assert!(report.all_detected(), "{report:?}");
    assert!(report.flood_backpressured > 0);

    // Every codec is total: no deterministic garbage input panics, every fault
    // is typed, and the bounded controller refuses floods by backpressure.
    for kind in [
        WireKind::Arinc429,
        WireKind::Arinc653,
        WireKind::Arinc664,
        WireKind::MilStd1553B,
        WireKind::CanFd,
        WireKind::SpaceWire,
        WireKind::ReactorTripBus,
    ] {
        let mut fuel = FuelMeter::new(512);
        let outcome = bird.ingest(kind, &[0xFF; 3]);
        assert!(matches!(
            outcome,
            chicago_tdd_tools::rig_compiler::copper_bird::IngestOutcome::Queued { .. }
        ));
        let decoded =
            chicago_tdd_tools::rig_compiler::copper_bird::decode_frame(kind, &[0x00; 1], &mut fuel);
        assert!(
            matches!(decoded, Err(DecodeFault::Truncated { .. })),
            "{kind:?} accepted malformed 1-byte frame: {decoded:?}"
        );
    }

    // Stale scratch across the C-ABI: poison sentinel detected, mutant sees stale bytes.
    let bank = bird.scratch();
    assert!(matches!(bank.read(3, 0), Err(ScratchFault::StaleScratchRead { slot: 3 })));
    assert!(bank.stale_read_mutant(3).is_some());

    let tick = bird.tick();
    assert!(tick.processed <= 4);
    assert!(!tick.rejected.is_empty());
    assert!(tick.rejected.iter().all(|rej| matches!(
        rej.fault,
        DecodeFault::Truncated { .. }
            | DecodeFault::ParityFault
            | DecodeFault::SyncFault
            | DecodeFault::FuelExhausted { .. }
    )));

    Ok(())
}
