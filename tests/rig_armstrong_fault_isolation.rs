//! Joe Armstrong fault-isolation, zero-leak burn-in endurance, and deterministic
//! state-reset integration tests for `crate::rig_compiler`.
//!
//! Verifies:
//! 1. Healthy `FlightControlKernel`, `ReactorTripKernel`, and `WasmGuestSutKernel`
//!    runs across `run_digital_twin` satisfy `delta_rss_bytes == 0`,
//!    `patrol_rollover_tested == true`, and honest `scoping.spec_mandate`
//!    reporting for both full-scale and time-compressed patrol cycles.
//! 2. Faulty kernel runs and latched fault states do not contaminate subsequent
//!    healthy kernel runs (`reset_to_initial()` + fresh `GraphLawMonitor` yield
//!    identical clean `RigVerdict::Pass` results and identical deterministic
//!    Merkle dossiers, with `KeyCustody::EphemeralCsprng` achieving `Alive` and
//!    `KeyCustody::DeterministicTestOnly` capped at `PartialAlive`).
//! 3. `verify_sovereign_bundle` fails closed on forged bundles where a failing
//!    `bird_report.verdict == RigVerdict::Fail` is manually overwritten to
//!    `bundle.verdict = RigVerdict::Pass` or `bundle.standing = GallStanding::Alive`,
//!    or where `DeterministicTestOnly` custody claims `GallStanding::Alive`.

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

use std::collections::{BTreeMap, BTreeSet};

use chicago_tdd_tools::rig_compiler::adversarial::{
    run_adversarial_campaigns, run_wasm_saboteur_positive_control,
};
use chicago_tdd_tools::rig_compiler::cartographer::{cartograph_snapshot, SutSnapshot};
use chicago_tdd_tools::rig_compiler::digital_twin::{
    require_external_sut, run_digital_twin, run_iron_bird_closed_loop, vote_quadruplex,
    vote_triplex, BirdExecutionReport, BusFault, BusFrame, ExternalSutKernel, FlightControlKernel,
    FlightDefect, IronBirdPlant, PlantKinematics, ReactorDefect, ReactorTripKernel,
    ReferenceGuestKind, FLIGHT_ACTUATOR_RATE_LIMIT_DPS,
};
use chicago_tdd_tools::rig_compiler::error::{GallStanding, RigError, RigVerdict};
use chicago_tdd_tools::rig_compiler::graphlaw::GraphLawMonitor;
use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml, AdmittedManifest, BusProtocol,
    FailClosedAction, KeyCustody, RigManifest, TargetProfile, SIG_PITCH_CMD_DEG,
};
use chicago_tdd_tools::rig_compiler::pipeline::{
    verify_sovereign_bundle, RigPipelineBuilder, SovereignDossierBundle,
};
use chicago_tdd_tools::rig_compiler::telemetry::{TelemetryHistorian, TelemetrySummary};
use chicago_tdd_tools::rig_compiler::{
    aerospace_reference_wasm, mutate_wasm_opcodes, ActuatorOutput, WasmGuestSutKernel,
};

const MAX_TEST_OCEL_EVENTS: usize = 1024;
const ROLLOVER_WINDOW_TICKS: u64 = 4;
const WASM_TEST_FUEL_BUDGET: u64 = 100_000;
const ISOLATION_TEST_SEED: [u8; 32] = [0x5A; 32];

fn run_twin_with_fresh_monitor(
    admitted: &AdmittedManifest,
    kernel: &mut dyn ExternalSutKernel,
) -> Result<(BirdExecutionReport, TelemetrySummary), RigError> {
    let mut monitor = GraphLawMonitor::compile(admitted);
    let mut historian = TelemetryHistorian::new(
        admitted.inner().rig.id.clone(),
        "0".repeat(64),
        MAX_TEST_OCEL_EVENTS,
    );
    let report = run_digital_twin(admitted, kernel, &mut monitor, &mut historian);
    let summary = historian.finish();
    TelemetryHistorian::verify_summary_digest(&summary)?;
    Ok((report, summary))
}

fn admit_with_patrol_window(
    base_toml: &str,
    patrol_cycles: u64,
    delivered_patrol_cycles: u64,
) -> Result<AdmittedManifest, RigError> {
    let base = RigManifest::from_toml_str(base_toml)?;
    let mut raw = base.inner().clone();
    raw.contracts.patrol_cycles = patrol_cycles;
    raw.contracts.delivered_patrol_cycles = delivered_patrol_cycles;
    raw.admit()
}

fn assert_clean_burn_in_report(
    report: &BirdExecutionReport,
    summary: &TelemetrySummary,
    expected_patrol_cycles: u64,
    expected_delivered_cycles: u64,
) {
    assert_eq!(report.verdict, RigVerdict::Pass);
    assert!(report.violations.is_empty());
    assert_eq!(report.initial_rss_bytes, report.final_rss_bytes);
    assert_eq!(report.delta_rss_bytes, 0);
    assert!(report.patrol_rollover_tested);
    assert_eq!(report.iron_bird_ticks, expected_delivered_cycles);
    assert_eq!(report.copper_bird_faults_injected, 4);
    assert_eq!(report.power_bird_brownouts, 2);

    assert_eq!(report.scoping.spec_mandate, format!("{expected_patrol_cycles} patrol cycles"));
    assert_eq!(
        report.scoping.delivered_evidence,
        format!(
            "{expected_delivered_cycles} patrol cycles + 4 bus faults + 2 brownouts + u32::MAX rollover"
        )
    );

    let full_scale = expected_delivered_cycles >= expected_patrol_cycles;
    assert_eq!(report.scoping.is_full_spec_scale, full_scale);
    if full_scale {
        assert!(report.scoping.bound.is_empty());
    } else {
        assert_eq!(
            report.scoping.bound,
            format!(
                "time-compressed digital twin bounded to {expected_delivered_cycles} of {expected_patrol_cycles} patrol cycles"
            )
        );
    }

    let expected_total_frames = expected_delivered_cycles
        .saturating_add(4)
        .saturating_add(2)
        .saturating_add(ROLLOVER_WINDOW_TICKS);
    assert_eq!(summary.total_frames, expected_total_frames);
    assert_eq!(summary.delta_rss_bytes, 0);
    assert_eq!(summary.violation_count, 0);
}

fn assert_forged_failed_bundle_refused(bundle: &SovereignDossierBundle) -> Result<(), RigError> {
    assert_eq!(bundle.bird_report.verdict, RigVerdict::Fail);
    assert_eq!(bundle.verdict, RigVerdict::Fail);
    assert_eq!(bundle.standing, GallStanding::PartialAlive);
    verify_sovereign_bundle(bundle)?;

    let mut forged_verdict = bundle.clone();
    forged_verdict.verdict = RigVerdict::Pass;
    assert!(matches!(
        verify_sovereign_bundle(&forged_verdict),
        Err(RigError::VerificationFailed(_))
    ));

    let mut forged_standing = bundle.clone();
    forged_standing.standing = GallStanding::Alive;
    assert!(matches!(
        verify_sovereign_bundle(&forged_standing),
        Err(RigError::VerificationFailed(_))
    ));

    let mut forged_both = bundle.clone();
    forged_both.verdict = RigVerdict::Pass;
    forged_both.standing = GallStanding::Alive;
    assert!(matches!(verify_sovereign_bundle(&forged_both), Err(RigError::VerificationFailed(_))));

    Ok(())
}

#[test]
fn healthy_flight_control_patrol_soak_and_scoping_invariants() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::new();

    let (report, summary) = run_twin_with_fresh_monitor(&admitted, &mut kernel)?;

    assert_clean_burn_in_report(&report, &summary, 1000, 1000);
    Ok(())
}

#[test]
fn healthy_reactor_trip_patrol_soak_and_scoping_invariants() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::new();

    let (report, summary) = run_twin_with_fresh_monitor(&admitted, &mut kernel)?;

    assert_clean_burn_in_report(&report, &summary, 2000, 2000);
    Ok(())
}

#[test]
fn scoping_honestly_records_time_compressed_vs_full_patrol_cycles() -> Result<(), RigError> {
    let compressed_flight = admit_with_patrol_window(aerospace_flight_control_toml(), 10_000, 250)?;
    let mut flight_kernel = FlightControlKernel::new();
    let (flight_report, flight_summary) =
        run_twin_with_fresh_monitor(&compressed_flight, &mut flight_kernel)?;
    assert_clean_burn_in_report(&flight_report, &flight_summary, 10_000, 250);

    let compressed_reactor = admit_with_patrol_window(naval_reactor_trip_toml(), 50_000, 500)?;
    let mut reactor_kernel = ReactorTripKernel::new();
    let (reactor_report, reactor_summary) =
        run_twin_with_fresh_monitor(&compressed_reactor, &mut reactor_kernel)?;
    assert_clean_burn_in_report(&reactor_report, &reactor_summary, 50_000, 500);

    Ok(())
}

#[test]
fn faulty_flight_control_runs_do_not_contaminate_healthy_runs() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut baseline_kernel = FlightControlKernel::new();
    let (baseline_report, baseline_summary) =
        run_twin_with_fresh_monitor(&admitted, &mut baseline_kernel)?;

    for defect in [FlightDefect::AlphaFloorBypass, FlightDefect::NanCascade, FlightDefect::RssLeak]
    {
        let mut faulty = FlightControlKernel::with_defect(defect);
        let (fault_report, fault_summary) = run_twin_with_fresh_monitor(&admitted, &mut faulty)?;
        assert_eq!(fault_report.verdict, RigVerdict::Fail);
        assert!(!fault_report.violations.is_empty());
        assert!(fault_summary.violation_count > 0);
        if defect == FlightDefect::RssLeak {
            assert!(fault_report.delta_rss_bytes > 0);
        }
        faulty.reset_to_initial();
        assert_eq!(faulty.rss_bytes(), baseline_report.initial_rss_bytes);
    }

    // Drive a healthy kernel into alternate law via a torn over-AoA fault, then reset.
    let mut recovered = FlightControlKernel::new();
    let latched_output = recovered.step(&BusFrame {
        tick: 0,
        protocol: BusProtocol::Arinc653,
        primary_sensor: 22.0,
        secondary_sensor: 22.0,
        tertiary_sensor: 22.0,
        fault: BusFault::TornFrame,
        brownout_recovery: false,
    });
    assert_eq!(latched_output.fail_closed_action, Some(FailClosedAction::RevertToAlternateLaw));
    recovered.reset_to_initial();

    let (clean_report, clean_summary) = run_twin_with_fresh_monitor(&admitted, &mut recovered)?;
    assert_eq!(clean_report.verdict, RigVerdict::Pass);
    assert_eq!(clean_report.delta_rss_bytes, 0);
    assert_eq!(clean_report, baseline_report);
    assert_eq!(clean_summary, baseline_summary);
    Ok(())
}

#[test]
fn faulty_reactor_trip_runs_do_not_contaminate_healthy_runs() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut baseline_kernel = ReactorTripKernel::new();
    let (baseline_report, baseline_summary) =
        run_twin_with_fresh_monitor(&admitted, &mut baseline_kernel)?;

    for defect in [
        ReactorDefect::SuppressedScramInterlock,
        ReactorDefect::UnlatchedReset,
        ReactorDefect::RolloverDrift,
    ] {
        let mut faulty = ReactorTripKernel::with_defect(defect);
        let (fault_report, fault_summary) = run_twin_with_fresh_monitor(&admitted, &mut faulty)?;
        assert_eq!(fault_report.verdict, RigVerdict::Fail);
        assert!(!fault_report.violations.is_empty());
        assert!(fault_summary.violation_count > 0);
    }

    // Latch SCRAM on a healthy kernel, verify brownout keeps SCRAM sticky, then reset_to_initial.
    let mut recovered = ReactorTripKernel::new();
    let scram_out = recovered.step(&BusFrame {
        tick: 0,
        protocol: BusProtocol::ReactorTripBus,
        primary_sensor: 120.0,
        secondary_sensor: 152.0,
        tertiary_sensor: 295.0,
        fault: BusFault::CrcCorruption,
        brownout_recovery: false,
    });
    assert_eq!(scram_out.fail_closed_action, Some(FailClosedAction::Scram));
    recovered.brownout_reset();
    let sticky_out = recovered.step(&BusFrame {
        tick: 1,
        protocol: BusProtocol::ReactorTripBus,
        primary_sensor: 85.0,
        secondary_sensor: 152.0,
        tertiary_sensor: 295.0,
        fault: BusFault::None,
        brownout_recovery: true,
    });
    assert_eq!(sticky_out.fail_closed_action, Some(FailClosedAction::Scram));

    recovered.reset_to_initial();
    let (clean_report, clean_summary) = run_twin_with_fresh_monitor(&admitted, &mut recovered)?;
    assert_eq!(clean_report.verdict, RigVerdict::Pass);
    assert_eq!(clean_report.delta_rss_bytes, 0);
    assert_eq!(clean_report, baseline_report);
    assert_eq!(clean_summary, baseline_summary);
    Ok(())
}

#[test]
fn wasm_guest_fault_and_mutant_isolation_preserves_clean_twin_runs() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let clean_wasm = aerospace_reference_wasm();

    let mut baseline_wasm = WasmGuestSutKernel::from_wasm_bytes(
        "aero-wasm-baseline",
        TargetProfile::AerospaceFlightControl,
        clean_wasm.clone(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    let (baseline_report, baseline_summary) =
        run_twin_with_fresh_monitor(&admitted, &mut baseline_wasm)?;
    assert_eq!(baseline_report.verdict, RigVerdict::Pass);
    assert_eq!(baseline_report.delta_rss_bytes, 0);

    let monitor = GraphLawMonitor::compile(&admitted);
    let cartography = cartograph_snapshot(&SutSnapshot::synthetic_reference(
        TargetProfile::AerospaceFlightControl,
    ));
    let sabotage_control =
        run_wasm_saboteur_positive_control(&admitted, &clean_wasm, &monitor, 16)?;
    assert!(sabotage_control.mutants_generated > 0);
    assert_eq!(sabotage_control.surviving_mutants, 0);

    let mutants = mutate_wasm_opcodes(&clean_wasm, 4)?;
    assert!(!mutants.is_empty());
    let mut saw_killed_mutant = false;
    for mutant in mutants {
        let mut mutant_kernel = WasmGuestSutKernel::from_wasm_bytes(
            mutant.mutant_id,
            TargetProfile::AerospaceFlightControl,
            mutant.mutated_wasm_bytes,
            WASM_TEST_FUEL_BUDGET,
        )?;
        let adv_report =
            run_adversarial_campaigns(&admitted, &cartography, &mut mutant_kernel, &monitor, &[])?;
        if adv_report.verdict == RigVerdict::Fail {
            saw_killed_mutant = true;
            break;
        }
    }
    assert!(saw_killed_mutant, "at least one WASM mutant must fail adversarial campaigns");

    // Latch fault state on a clean WASM guest, reset_to_initial, and verify exact clean replay.
    let _ = baseline_wasm.step(&BusFrame {
        tick: 0,
        protocol: BusProtocol::Arinc653,
        primary_sensor: 22.0,
        secondary_sensor: 22.0,
        tertiary_sensor: 22.0,
        fault: BusFault::TornFrame,
        brownout_recovery: false,
    });
    baseline_wasm.reset_to_initial();
    let (recovered_report, recovered_summary) =
        run_twin_with_fresh_monitor(&admitted, &mut baseline_wasm)?;
    assert_eq!(recovered_report, baseline_report);
    assert_eq!(recovered_summary, baseline_summary);

    Ok(())
}

#[test]
fn pipeline_fault_isolation_preserves_clean_sovereign_dossier() -> Result<(), RigError> {
    let flight_admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut clean_flight = FlightControlKernel::new();
    let baseline_bundle =
        RigPipelineBuilder::new(flight_admitted.clone()).execute(&mut clean_flight)?;
    assert_eq!(baseline_bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(
        baseline_bundle.verdict,
        RigVerdict::Pass,
        "stage verdicts: bird={:?} adversarial={:?} nato_receipts={:?}",
        baseline_bundle.bird_report.verdict,
        baseline_bundle.adversarial_report.verdict,
        baseline_bundle.nato_receipts
    );
    assert_eq!(baseline_bundle.standing, GallStanding::Alive);
    verify_sovereign_bundle(&baseline_bundle)?;

    let mut leaky_flight = FlightControlKernel::with_defect(FlightDefect::RssLeak);
    let leaky_bundle =
        RigPipelineBuilder::new(flight_admitted.clone()).execute(&mut leaky_flight)?;
    assert_eq!(leaky_bundle.bird_report.verdict, RigVerdict::Fail);
    assert_eq!(leaky_bundle.verdict, RigVerdict::Fail);
    assert_eq!(leaky_bundle.standing, GallStanding::PartialAlive);

    // Subsequent healthy kernel run after faulty pipeline run yields identical sealed dossier root.
    let mut post_fault_flight = FlightControlKernel::new();
    let latched = post_fault_flight.step(&BusFrame {
        tick: 0,
        protocol: BusProtocol::Arinc653,
        primary_sensor: 20.0,
        secondary_sensor: 20.0,
        tertiary_sensor: 20.0,
        fault: BusFault::StaleRingBuffer,
        brownout_recovery: false,
    });
    assert_eq!(latched.fail_closed_action, Some(FailClosedAction::RevertToAlternateLaw));
    post_fault_flight.reset_to_initial();

    let recovered_bundle =
        RigPipelineBuilder::new(flight_admitted.clone()).execute(&mut post_fault_flight)?;
    assert_eq!(recovered_bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert_eq!(recovered_bundle.verdict, RigVerdict::Pass);
    assert_eq!(recovered_bundle.standing, GallStanding::Alive);
    assert!(recovered_bundle.seal_verified);
    verify_sovereign_bundle(&recovered_bundle)?;
    assert_eq!(recovered_bundle.dossier_merkle_root_hex, baseline_bundle.dossier_merkle_root_hex);
    assert_eq!(recovered_bundle.rig_plan, baseline_bundle.rig_plan);
    assert_eq!(recovered_bundle.bird_report, baseline_bundle.bird_report);
    assert_eq!(recovered_bundle.telemetry, baseline_bundle.telemetry);
    assert_eq!(recovered_bundle.nato_receipts, baseline_bundle.nato_receipts);
    assert_ne!(recovered_bundle.sealing_public_key_hex, baseline_bundle.sealing_public_key_hex);

    // Deterministic test seed reproduces byte-identical wire seals while capping standing at PartialAlive.
    let mut det_first_kernel = FlightControlKernel::new();
    let det_first = RigPipelineBuilder::new(flight_admitted.clone())
        .with_deterministic_test_seed(ISOLATION_TEST_SEED)
        .execute(&mut det_first_kernel)?;
    assert_eq!(det_first.key_custody, KeyCustody::DeterministicTestOnly);
    assert_eq!(det_first.standing, GallStanding::PartialAlive);

    let mut det_second_kernel = FlightControlKernel::new();
    let det_second = RigPipelineBuilder::new(flight_admitted)
        .with_deterministic_test_seed(ISOLATION_TEST_SEED)
        .execute(&mut det_second_kernel)?;
    assert_eq!(det_second.dossier_merkle_root_hex, det_first.dossier_merkle_root_hex);
    assert_eq!(det_second.sealing_public_key_hex, det_first.sealing_public_key_hex);
    assert_eq!(det_second.sealed_dossier_wire_hex, det_first.sealed_dossier_wire_hex);
    assert_eq!(det_second.to_toml_string()?, det_first.to_toml_string()?);

    Ok(())
}

#[test]
fn verify_sovereign_bundle_refuses_forged_verdict_and_standing_on_failed_bird_report(
) -> Result<(), RigError> {
    let flight_admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut leaky_flight = FlightControlKernel::with_defect(FlightDefect::RssLeak);
    let leaky_bundle =
        RigPipelineBuilder::new(flight_admitted.clone()).execute(&mut leaky_flight)?;
    assert_forged_failed_bundle_refused(&leaky_bundle)?;

    let reactor_admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut rollover_reactor = ReactorTripKernel::with_defect(ReactorDefect::RolloverDrift);
    let rollover_bundle =
        RigPipelineBuilder::new(reactor_admitted).execute(&mut rollover_reactor)?;
    assert_eq!(rollover_bundle.adversarial_report.verdict, RigVerdict::Pass);
    assert_forged_failed_bundle_refused(&rollover_bundle)?;

    let mut det_kernel = FlightControlKernel::new();
    let mut det_bundle = RigPipelineBuilder::new(flight_admitted)
        .with_deterministic_test_seed(ISOLATION_TEST_SEED)
        .execute(&mut det_kernel)?;
    det_bundle.standing = GallStanding::Alive;
    assert!(matches!(verify_sovereign_bundle(&det_bundle), Err(RigError::KeyCustodyViolation(_))));

    Ok(())
}

#[test]
fn reference_guest_kernels_are_typed_distinct_from_external_suts() -> Result<(), RigError> {
    // Reference guests disclose themselves; they are harness fixtures, never SUTs.
    let flight = FlightControlKernel::new();
    assert_eq!(flight.reference_guest(), Some(ReferenceGuestKind::FlightControlTriplex));
    let reactor = ReactorTripKernel::new();
    assert_eq!(reactor.reference_guest(), Some(ReferenceGuestKind::ReactorTripTwoOfThree));

    // The admission gate refuses every reference guest by name, with a typed error.
    let mut guest_kernel = FlightControlKernel::new();
    assert!(matches!(
        require_external_sut(&mut guest_kernel),
        Err(RigError::VerificationFailed(_))
    ));
    let mut guest_reactor = ReactorTripKernel::new();
    assert!(matches!(
        require_external_sut(&mut guest_reactor),
        Err(RigError::VerificationFailed(_))
    ));

    // A genuinely external SUT vehicle (compiled guest binary) is admitted.
    let mut wasm_guest = WasmGuestSutKernel::from_wasm_bytes(
        "a2-external-sut",
        TargetProfile::AerospaceFlightControl,
        aerospace_reference_wasm(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    assert_eq!(wasm_guest.reference_guest(), None);
    require_external_sut(&mut wasm_guest)?;

    // Every twin report carries the disclosure so fraud is auditable downstream.
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::new();
    let (report, _) = run_twin_with_fresh_monitor(&admitted, &mut kernel)?;
    assert_eq!(report.reference_guest, Some(ReferenceGuestKind::FlightControlTriplex));
    Ok(())
}

#[test]
fn iron_bird_closed_loop_is_seed_deterministic_with_no_unseeded_state() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;

    let mut first_kernel = FlightControlKernel::new();
    let first_pass = run_iron_bird_closed_loop(&admitted, &mut first_kernel, 64, [0x11; 32]);
    let mut second_kernel = FlightControlKernel::new();
    let second_pass = run_iron_bird_closed_loop(&admitted, &mut second_kernel, 64, [0x11; 32]);

    // Same seed, identically prepared kernels: bit-identical trajectory, digest,
    // frame-for-frame and output-for-output. No wall-clock, no hidden RNG.
    assert_eq!(first_pass.frames.len(), 64);
    assert_eq!(first_pass.outputs.len(), 64);
    assert_eq!(first_pass.frames, second_pass.frames);
    assert_eq!(first_pass.outputs, second_pass.outputs);
    assert_eq!(first_pass.trajectory_digest, second_pass.trajectory_digest);
    assert_eq!(first_pass.seed, [0x11; 32]);

    // A different explicit seed yields a different noise realization: seeding is
    // the only entropy source.
    let mut third_kernel = FlightControlKernel::new();
    let third_pass = run_iron_bird_closed_loop(&admitted, &mut third_kernel, 64, [0x12; 32]);
    assert_ne!(first_pass.trajectory_digest, third_pass.trajectory_digest);

    // Plant-level identity: two plants constructed from one seed emit identical
    // sensor triads, proving all state flows from the explicit seed.
    let mut plant_a = IronBirdPlant::new(
        [0x13; 32],
        PlantKinematics::LongitudinalSixState,
        BusProtocol::Arinc653,
    );
    let mut plant_b = IronBirdPlant::new(
        [0x13; 32],
        PlantKinematics::LongitudinalSixState,
        BusProtocol::Arinc653,
    );
    for _ in 0..8 {
        assert_eq!(plant_a.observe(), plant_b.observe());
    }
    Ok(())
}

#[test]
fn iron_bird_plant_applies_actuator_rate_limit_and_phase_lag() -> Result<(), RigError> {
    let mut plant = IronBirdPlant::new(
        [0x21; 32],
        PlantKinematics::LongitudinalSixState,
        BusProtocol::Arinc653,
    );
    let slam_command = ActuatorOutput {
        execution_us: 100,
        fail_closed_action: None,
        signals: BTreeMap::from([(SIG_PITCH_CMD_DEG.to_owned(), 30.0)]),
    };

    let mut previous_applied = plant.applied_command_deg();
    let mut previous_lagged = plant.lagged_command_deg();
    for _ in 0..4 {
        plant.advance(&slam_command);
        let applied = plant.applied_command_deg();
        let lagged = plant.lagged_command_deg();
        // Slew ceiling: the actuator never moves faster than the rate limit.
        assert!((applied - previous_applied).abs() <= FLIGHT_ACTUATOR_RATE_LIMIT_DPS + 1e-9);
        // Phase lag: the airframe sees a delayed, monotone approach to the command.
        assert!(lagged > previous_lagged);
        assert!(lagged < 30.0);
        previous_applied = applied;
        previous_lagged = lagged;
    }
    // Exactly four ticks at the slew ceiling from zero: deterministic kinematics.
    assert!((previous_applied - (4.0 * FLIGHT_ACTUATOR_RATE_LIMIT_DPS)).abs() < 1e-9);
    Ok(())
}

#[test]
fn latched_scram_survives_lawful_frames_and_closed_loop_reactor_decay() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut kernel = ReactorTripKernel::new();

    // Latch the scram on a genuine trip frame.
    let trip_frame = BusFrame {
        tick: 0,
        protocol: BusProtocol::ReactorTripBus,
        primary_sensor: 120.0,
        secondary_sensor: 152.0,
        tertiary_sensor: 295.0,
        fault: BusFault::CrcCorruption,
        brownout_recovery: false,
    };
    assert_eq!(kernel.step(&trip_frame).fail_closed_action, Some(FailClosedAction::Scram));

    // The latch survives every subsequent lawful frame.
    for tick in 1..=6_u64 {
        let lawful = BusFrame {
            tick,
            protocol: BusProtocol::ReactorTripBus,
            primary_sensor: 85.0,
            secondary_sensor: 152.0,
            tertiary_sensor: 295.0,
            fault: BusFault::None,
            brownout_recovery: false,
        };
        assert_eq!(kernel.step(&lawful).fail_closed_action, Some(FailClosedAction::Scram));
    }

    // Closed loop with the latched kernel: the point-kinetics plant absorbs the
    // scram, flux decays monotonically to zero, and every sensor stays finite
    // and bounded (thermal-hydraulic loop intact).
    let trajectory = run_iron_bird_closed_loop(&admitted, &mut kernel, 16, [0x31; 32]);
    assert_eq!(trajectory.outputs.len(), 16);
    for output in &trajectory.outputs {
        assert_eq!(output.fail_closed_action, Some(FailClosedAction::Scram));
    }
    let flux_first = trajectory.frames.first().map_or(f64::NAN, |f| f.primary_sensor);
    let flux_last = trajectory.frames.last().map_or(f64::NAN, |f| f.primary_sensor);
    assert!(flux_first.is_finite());
    assert!(flux_last.is_finite());
    assert!(flux_last < flux_first, "flux must decay under scram");
    assert!(flux_last <= 1.0);
    for frame in &trajectory.frames {
        assert!(frame.primary_sensor.is_finite());
        assert!(frame.secondary_sensor.is_finite());
        assert!(frame.tertiary_sensor.is_finite());
    }
    Ok(())
}

#[test]
fn single_channel_fault_does_not_move_healthy_channel_outputs_or_oscillate_voters(
) -> Result<(), RigError> {
    // Voter isolation: spoofing one channel never moves the voted output.
    assert_eq!(vote_triplex(10.0, 10.0, 10.0), vote_triplex(99.0, 10.0, 10.0));
    assert!((vote_quadruplex([99.0, 10.0, 10.0, 10.5]) - 10.25).abs() < 1e-9);

    // Non-finite channels fail closed, never vote on poisoned data.
    assert!(vote_triplex(f64::NAN, 10.0, 10.2).is_finite());
    assert!(vote_triplex(f64::NAN, f64::NAN, 10.0).is_nan());
    assert!(vote_quadruplex([f64::NAN; 4]).is_nan());
    assert!(vote_triplex(f64::INFINITY, f64::NEG_INFINITY, f64::NAN).is_nan());

    // Ramping single-sensor spoof: triplex and quadruplex stay at the healthy
    // vote, agree with each other, and never oscillate or diverge.
    for spoof_deg in [12.0, 16.0, 22.0, 31.0, 48.0, 90.0] {
        let triplex = vote_triplex(spoof_deg, 10.0, 10.2);
        let quadruplex = vote_quadruplex([spoof_deg, 10.0, 10.2, 10.1]);
        assert!((triplex - 10.2).abs() < 1e-9);
        assert!((quadruplex - 10.15).abs() < 1e-9);
        assert!((triplex - quadruplex).abs() < 0.5);
    }

    // Kernel-level fixed point: repeating the same spoofed frame yields the
    // identical output every tick (no oscillation), the voted channel output
    // equals the healthy median, and the kernel announces the fail-closed law.
    let mut kernel = FlightControlKernel::new();
    let spoofed = BusFrame {
        tick: 7,
        protocol: BusProtocol::Arinc653,
        primary_sensor: 40.0,
        secondary_sensor: 10.0,
        tertiary_sensor: 10.2,
        fault: BusFault::None,
        brownout_recovery: false,
    };
    let first_output = kernel.step(&spoofed);
    for _ in 0..7 {
        assert_eq!(kernel.step(&spoofed), first_output);
    }
    let voted_aoa = first_output.signals.get("aoa_deg").copied().unwrap_or(f64::NAN);
    assert!((voted_aoa - 10.2).abs() < 1e-9);
    assert_eq!(first_output.fail_closed_action, Some(FailClosedAction::RevertToAlternateLaw));
    Ok(())
}

/// AST-lite extraction of the call graph from the reference-kernel module
/// source (compile-time embedded, so the audit cannot desync). Honest scoping:
/// edges are call-syntax edges (`ident(`); function-to-function edges are
/// resolved only against names declared in the same module, mirroring the
/// `N16` stack-bound court's in-tree technique.
const N05_AUDITED_SOURCE: &str = include_str!("../src/rig_compiler/digital_twin.rs");

fn n05_strip_comments_and_literals(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut index = 0_usize;
    let mut block_depth = 0_usize;
    while let Some(&current) = chars.get(index) {
        if block_depth > 0 {
            if current == '*' && chars.get(index + 1) == Some(&'/') {
                block_depth -= 1;
                index += 2;
                out.push(' ');
            } else if current == '/' && chars.get(index + 1) == Some(&'*') {
                block_depth += 1;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if current == '/' && chars.get(index + 1) == Some(&'/') {
            while let Some(&next) = chars.get(index) {
                if next == '\n' {
                    break;
                }
                index += 1;
            }
            continue;
        }
        if current == '/' && chars.get(index + 1) == Some(&'*') {
            block_depth += 1;
            index += 2;
            continue;
        }
        if current == '"' {
            index += 1;
            while let Some(&next) = chars.get(index) {
                let escaped = next == '\\';
                index += if escaped { 2 } else { 1 };
                if next == '"' {
                    break;
                }
            }
            out.push(' ');
            continue;
        }
        if current == '\'' {
            let char_literal = match chars.get(index + 1) {
                Some('\\') => true,
                Some(&inner) => inner != '\'' && chars.get(index + 2) == Some(&'\''),
                None => false,
            };
            if char_literal {
                index += 1;
                while let Some(&next) = chars.get(index) {
                    let escaped = next == '\\';
                    index += if escaped { 2 } else { 1 };
                    if next == '\'' {
                        break;
                    }
                }
                out.push(' ');
                continue;
            }
        }
        out.push(current);
        index += 1;
    }
    out
}

fn n05_is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn n05_declared_functions(stripped: &str) -> Vec<String> {
    let chars: Vec<char> = stripped.chars().collect();
    let mut names = Vec::new();
    let mut index = 0_usize;
    while index + 2 < chars.len() {
        let boundary_before = index == 0 || !n05_is_ident_char(chars[index - 1]);
        if boundary_before
            && chars[index] == 'f'
            && chars[index + 1] == 'n'
            && chars[index + 2] == ' '
        {
            let mut cursor = index + 3;
            while chars.get(cursor).is_some_and(|&c| c == ' ') {
                cursor += 1;
            }
            let mut name = String::new();
            while let Some(&c) = chars.get(cursor) {
                if !n05_is_ident_char(c) {
                    break;
                }
                name.push(c);
                cursor += 1;
            }
            if !name.is_empty() {
                names.push(name);
            }
            index = cursor;
        } else {
            index += 1;
        }
    }
    names
}

fn n05_call_graph(stripped: &str, declared: &[String]) -> BTreeMap<String, BTreeSet<String>> {
    let chars: Vec<char> = stripped.chars().collect();
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut index = 0_usize;
    while index + 2 < chars.len() {
        let boundary_before = index == 0 || !n05_is_ident_char(chars[index - 1]);
        let is_fn = boundary_before
            && chars[index] == 'f'
            && chars[index + 1] == 'n'
            && chars[index + 2] == ' ';
        if !is_fn {
            index += 1;
            continue;
        }
        let mut cursor = index + 3;
        while chars.get(cursor).is_some_and(|&c| c == ' ') {
            cursor += 1;
        }
        let mut owner = String::new();
        while let Some(&c) = chars.get(cursor) {
            if !n05_is_ident_char(c) {
                break;
            }
            owner.push(c);
            cursor += 1;
        }
        while let Some(&c) = chars.get(cursor) {
            if c == '{' {
                break;
            }
            if c == ';' {
                break;
            }
            cursor += 1;
        }
        if chars.get(cursor) != Some(&'{') {
            index = cursor.max(index + 1);
            continue;
        }
        let mut depth = 0_usize;
        let body_start = cursor;
        while let Some(&c) = chars.get(cursor) {
            if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            cursor += 1;
        }
        let body: String = chars
            .get(body_start + 1..cursor.min(chars.len()))
            .map_or_else(String::new, |slice| slice.iter().collect());
        let body_chars: Vec<char> = body.chars().collect();
        let mut edges = BTreeSet::new();
        let mut scan = 0_usize;
        while scan < body_chars.len() {
            if !n05_is_ident_char(body_chars[scan])
                || (scan > 0 && n05_is_ident_char(body_chars[scan - 1]))
            {
                scan += 1;
                continue;
            }
            let mut ident = String::new();
            let mut probe = scan;
            while let Some(&c) = body_chars.get(probe) {
                if !n05_is_ident_char(c) {
                    break;
                }
                ident.push(c);
                probe += 1;
            }
            while body_chars.get(probe).is_some_and(|&c| c == ' ') {
                probe += 1;
            }
            let ident_length = ident.len();
            if body_chars.get(probe) == Some(&'(') && declared.contains(&ident) {
                edges.insert(ident);
            }
            scan += ident_length.max(1);
        }
        graph.insert(owner, edges);
        index = cursor + 1;
    }
    graph
}

fn n05_detect_cycles(graph: &BTreeMap<String, BTreeSet<String>>) -> Vec<String> {
    const WHITE: u8 = 0;
    const GRAY: u8 = 1;
    const BLACK: u8 = 2;
    let mut color: BTreeMap<String, u8> = graph.keys().map(|key| (key.clone(), WHITE)).collect();
    let mut cycles = Vec::new();
    for root in graph.keys() {
        if color.get(root).copied().unwrap_or(WHITE) != WHITE {
            continue;
        }
        let mut stack: Vec<(String, Vec<String>)> = vec![(
            root.clone(),
            graph.get(root).map_or_else(Vec::new, |edges| edges.iter().cloned().collect()),
        )];
        color.insert(root.clone(), GRAY);
        while let Some((node, mut neighbors)) = stack.pop() {
            match neighbors.pop() {
                Some(next) => {
                    stack.push((node.clone(), neighbors));
                    match color.get(&next).copied().unwrap_or(WHITE) {
                        GRAY => cycles.push(format!("{node} -> {next}")),
                        WHITE => {
                            color.insert(next.clone(), GRAY);
                            let child_edges = graph
                                .get(&next)
                                .map_or_else(Vec::new, |edges| edges.iter().cloned().collect());
                            stack.push((next, child_edges));
                        }
                        _ => {}
                    }
                }
                None => {
                    color.insert(node, BLACK);
                }
            }
        }
    }
    cycles
}

#[test]
fn n05_reference_kernel_module_call_graph_is_acyclic() {
    let stripped = n05_strip_comments_and_literals(N05_AUDITED_SOURCE);
    let declared = n05_declared_functions(&stripped);

    // Audit sanity: the extraction actually found the reference-kernel methods.
    for expected in [
        "new",
        "with_defect",
        "step",
        "brownout_reset",
        "reset_to_initial",
        "rss_bytes",
        "evaluate_two_of_three_trip",
        "build_signals",
        "run_digital_twin",
        "run_iron_bird_closed_loop",
        "median_of_three",
        "vote_triplex",
        "vote_quadruplex",
        "require_external_sut",
    ] {
        assert!(declared.iter().any(|name| name == expected), "fn `{expected}` not extracted");
    }

    let graph = n05_call_graph(&stripped, &declared);
    let cycles = n05_detect_cycles(&graph);
    assert!(
        cycles.is_empty(),
        "N05 FAIL: recursion detected in reference-kernel module: {cycles:?}"
    );
}
