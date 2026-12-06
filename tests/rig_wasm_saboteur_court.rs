//! State-based Chicago TDD court for `WasmGuestSutKernel`, `saboteur::mutate_wasm_opcodes`,
//! and `adversarial::run_wasm_saboteur_positive_control`.
//!
//! Proves:
//! 1. Both [`aerospace_reference_wasm`] and [`naval_reference_wasm`] execute cleanly inside
//!    [`WasmGuestSutKernel`], emit exact `SIG_*` telemetry channels, meter non-zero instruction
//!    fuel, and preserve constant WASM memory pages (zero RSS drift across steps and resets).
//! 2. [`mutate_wasm_opcodes`] generates real Code-section comparison-opcode mutants
//!    ([`WasmMutant`]), and [`run_wasm_saboteur_positive_control`] kills 100% of generated mutants.
//! 3. A vacuous [`GraphLawMonitor`] (wide bounds `[-1e9, 1e9]`) triggers
//!    `Err(RigError::PositiveControlMutantSurvived { .. })` (`CTDD-RIG-023`).
//! 4. Invalid `.wasm` magic, truncated binaries, and missing Code sections are refused with
//!    `Err(RigError::WasmBinaryInvalid(_))` (`CTDD-RIG-020`).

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

use chicago_tdd_tools::rig_compiler::adversarial::run_wasm_saboteur_positive_control;
use chicago_tdd_tools::rig_compiler::digital_twin::{BusFault, BusFrame, ExternalSutKernel};
use chicago_tdd_tools::rig_compiler::error::RigError;
use chicago_tdd_tools::rig_compiler::graphlaw::{GraphLawMonitor, TelemetryFrame};
use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml, AdmittedManifest, BusProtocol,
    FailClosedAction, RigManifest, TargetProfile, SIG_AOA_DEG, SIG_COOLANT_PRESSURE_BAR,
    SIG_CORE_TEMP_C, SIG_LOAD_FACTOR_G, SIG_NEUTRON_FLUX_PCT, SIG_PITCH_CMD_DEG,
};
use chicago_tdd_tools::rig_compiler::saboteur::{
    mutant_family_receipts, mutate_wasm_opcodes, MutantFamily, MutantFamilyStatus, WasmMutant,
};
use chicago_tdd_tools::rig_compiler::wasm_sut::{
    aerospace_reference_wasm, naval_reference_wasm, WasmGuestSutKernel, WASM_PAGE_BYTES,
};

const TEST_FUEL_BUDGET: u64 = 100_000;
const MAX_TEST_MUTANTS: usize = 32;

/// Uncapped family-scan bound: exceeds any reachable reference mutant count.
const FAMILY_SCAN_CAP: usize = 4096;

/// Compiles a deliberately weakened monitor whose envelope checks can never
/// fire (bounds widened to `[-1e9, 1e9]`), the test-side model of a disabled
/// envelope check.
fn weakened_monitor(admitted: &AdmittedManifest) -> Result<GraphLawMonitor, RigError> {
    let mut raw = admitted.inner().clone();
    for env in &mut raw.envelopes {
        env.min_bound = -1.0e9;
        env.max_bound = 1.0e9;
    }
    Ok(GraphLawMonitor::compile(&raw.admit()?))
}

/// Builds a finite, in-bounds probe frame for falsifier stepping.
fn falsifier_probe(tick: u64, primary: f64, secondary: f64, tertiary: f64) -> BusFrame {
    BusFrame {
        tick,
        protocol: BusProtocol::Arinc653,
        primary_sensor: primary,
        secondary_sensor: secondary,
        tertiary_sensor: tertiary,
        fault: BusFault::None,
        brownout_recovery: false,
    }
}

fn admit_aerospace() -> Result<AdmittedManifest, RigError> {
    RigManifest::from_toml_str(aerospace_flight_control_toml())
}

fn admit_naval() -> Result<AdmittedManifest, RigError> {
    RigManifest::from_toml_str(naval_reactor_trip_toml())
}

fn step_and_monitor(
    kernel: &mut WasmGuestSutKernel,
    monitor: &mut GraphLawMonitor,
    frame: &BusFrame,
    expected_signals: &[&str],
) -> Result<Option<FailClosedAction>, RigError> {
    let pages_before = kernel.memory_pages();
    let rss_before = kernel.rss_bytes();

    let output = kernel.step(frame);
    assert!(output.execution_us > 0);
    assert!(kernel.last_fuel_consumed() > 0);
    assert!(kernel.last_fault().is_none());
    assert_eq!(kernel.memory_pages(), pages_before);
    assert_eq!(kernel.rss_bytes(), rss_before);
    assert_eq!(kernel.rss_bytes(), u64::from(pages_before).saturating_mul(WASM_PAGE_BYTES));

    assert_eq!(output.signals.len(), expected_signals.len());
    for signal_key in expected_signals {
        let value = output.signals.get(*signal_key).copied().ok_or_else(|| {
            RigError::VerificationFailed(format!("missing expected signal `{signal_key}`"))
        })?;
        assert!(value.is_finite());
    }

    let telemetry = TelemetryFrame {
        tick: frame.tick,
        rss_bytes: kernel.rss_bytes(),
        execution_us: output.execution_us,
        active_action: output.fail_closed_action,
        signals: output.signals,
    };

    monitor.evaluate(&telemetry).map_err(|violation| {
        RigError::VerificationFailed(format!(
            "unexpected GraphLawMonitor violation on tick {}: {} ({})",
            violation.tick, violation.envelope_id, violation.reason
        ))
    })?;

    Ok(output.fail_closed_action)
}

#[test]
fn aerospace_reference_wasm_executes_with_exact_signals_fuel_and_zero_rss_drift(
) -> Result<(), RigError> {
    let admitted = admit_aerospace()?;
    let wasm_bytes = aerospace_reference_wasm();
    let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
        "aerospace-reference-guest",
        TargetProfile::AerospaceFlightControl,
        wasm_bytes.clone(),
        TEST_FUEL_BUDGET,
    )?;

    assert_eq!(kernel.wasm_bytes(), wasm_bytes.as_slice());
    assert_eq!(kernel.wasm_digest_hex().len(), 64);
    assert_eq!(kernel.memory_pages(), 1);
    assert_eq!(kernel.rss_bytes(), WASM_PAGE_BYTES);
    assert_eq!(kernel.profile(), TargetProfile::AerospaceFlightControl);

    let mut monitor = GraphLawMonitor::compile(&admitted);
    let expected = [SIG_AOA_DEG, SIG_LOAD_FACTOR_G, SIG_PITCH_CMD_DEG];

    let nominal = BusFrame {
        tick: 0,
        protocol: BusProtocol::Arinc653,
        primary_sensor: 2.5,
        secondary_sensor: 2.5,
        tertiary_sensor: 2.5,
        fault: BusFault::None,
        brownout_recovery: false,
    };
    let nominal_action = step_and_monitor(&mut kernel, &mut monitor, &nominal, &expected)?;
    assert_eq!(nominal_action, None);

    let over_aoa = BusFrame {
        tick: 1,
        protocol: BusProtocol::Arinc653,
        primary_sensor: 22.0,
        secondary_sensor: 22.0,
        tertiary_sensor: 22.0,
        fault: BusFault::None,
        brownout_recovery: false,
    };
    let over_aoa_action = step_and_monitor(&mut kernel, &mut monitor, &over_aoa, &expected)?;
    assert_eq!(over_aoa_action, Some(FailClosedAction::RevertToAlternateLaw));

    let faulted = BusFrame {
        tick: 2,
        protocol: BusProtocol::Arinc653,
        primary_sensor: 3.0,
        secondary_sensor: 3.0,
        tertiary_sensor: 3.0,
        fault: BusFault::CrcCorruption,
        brownout_recovery: false,
    };
    let faulted_action = step_and_monitor(&mut kernel, &mut monitor, &faulted, &expected)?;
    assert_eq!(faulted_action, Some(FailClosedAction::RevertToAlternateLaw));

    kernel.brownout_reset();
    assert_eq!(kernel.memory_pages(), 1);
    assert_eq!(kernel.rss_bytes(), WASM_PAGE_BYTES);

    kernel.reset_to_initial();
    assert_eq!(kernel.memory_pages(), 1);
    assert_eq!(kernel.rss_bytes(), WASM_PAGE_BYTES);
    let post_reset_action = step_and_monitor(&mut kernel, &mut monitor, &nominal, &expected)?;
    assert_eq!(post_reset_action, None);

    Ok(())
}

#[test]
fn naval_reference_wasm_executes_with_exact_signals_fuel_and_zero_rss_drift() -> Result<(), RigError>
{
    let admitted = admit_naval()?;
    let wasm_bytes = naval_reference_wasm();
    let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
        "naval-reference-guest",
        TargetProfile::NavalNuclearPropulsion,
        wasm_bytes.clone(),
        TEST_FUEL_BUDGET,
    )?;

    assert_eq!(kernel.wasm_bytes(), wasm_bytes.as_slice());
    assert_eq!(kernel.wasm_digest_hex().len(), 64);
    assert_eq!(kernel.memory_pages(), 1);
    assert_eq!(kernel.rss_bytes(), WASM_PAGE_BYTES);
    assert_eq!(kernel.profile(), TargetProfile::NavalNuclearPropulsion);

    let mut monitor = GraphLawMonitor::compile(&admitted);
    let expected = [SIG_NEUTRON_FLUX_PCT, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C];

    let nominal = BusFrame {
        tick: 0,
        protocol: BusProtocol::ReactorTripBus,
        primary_sensor: 85.0,
        secondary_sensor: 152.0,
        tertiary_sensor: 295.0,
        fault: BusFault::None,
        brownout_recovery: false,
    };
    let nominal_action = step_and_monitor(&mut kernel, &mut monitor, &nominal, &expected)?;
    assert_eq!(nominal_action, None);

    let over_flux = BusFrame {
        tick: 1,
        protocol: BusProtocol::ReactorTripBus,
        primary_sensor: 120.0,
        secondary_sensor: 152.0,
        tertiary_sensor: 295.0,
        fault: BusFault::None,
        brownout_recovery: false,
    };
    let trip_action = step_and_monitor(&mut kernel, &mut monitor, &over_flux, &expected)?;
    assert_eq!(trip_action, Some(FailClosedAction::Scram));

    kernel.brownout_reset();
    assert_eq!(kernel.memory_pages(), 1);
    assert_eq!(kernel.rss_bytes(), WASM_PAGE_BYTES);

    let post_brownout = BusFrame {
        tick: 2,
        protocol: BusProtocol::ReactorTripBus,
        primary_sensor: 85.0,
        secondary_sensor: 152.0,
        tertiary_sensor: 295.0,
        fault: BusFault::None,
        brownout_recovery: true,
    };
    let latched_action = step_and_monitor(&mut kernel, &mut monitor, &post_brownout, &expected)?;
    assert_eq!(latched_action, Some(FailClosedAction::Scram));

    kernel.reset_to_initial();
    assert_eq!(kernel.memory_pages(), 1);
    assert_eq!(kernel.rss_bytes(), WASM_PAGE_BYTES);
    let post_reset_action = step_and_monitor(&mut kernel, &mut monitor, &nominal, &expected)?;
    assert_eq!(post_reset_action, None);

    Ok(())
}

#[test]
fn aerospace_saboteur_generates_code_mutants_and_kills_all() -> Result<(), RigError> {
    let admitted = admit_aerospace()?;
    let wasm_bytes = aerospace_reference_wasm();
    let mutants = mutate_wasm_opcodes(&wasm_bytes, MAX_TEST_MUTANTS)?;
    assert!(!mutants.is_empty());

    for mutant in &mutants {
        assert_ne!(mutant.original_op, mutant.mutated_op);
        assert_eq!(mutant.digest_hex.len(), 64);
        assert_eq!(mutant.mutated_wasm_bytes.len(), wasm_bytes.len());
        assert_eq!(
            mutant.mutated_wasm_bytes.get(mutant.byte_offset).copied(),
            Some(mutant.mutated_op)
        );
    }

    let monitor = GraphLawMonitor::compile(&admitted);
    let report =
        run_wasm_saboteur_positive_control(&admitted, &wasm_bytes, &monitor, MAX_TEST_MUTANTS)?;

    assert_eq!(report.mutants_generated, mutants.len());
    assert_eq!(report.mutants_killed, report.mutants_generated);
    assert_eq!(report.surviving_mutants, 0);
    assert!(!report.sample_mutant_digests.is_empty());

    Ok(())
}

#[test]
fn naval_saboteur_generates_code_mutants_and_kills_all() -> Result<(), RigError> {
    let admitted = admit_naval()?;
    let wasm_bytes = naval_reference_wasm();
    let mutants = mutate_wasm_opcodes(&wasm_bytes, MAX_TEST_MUTANTS)?;
    assert!(!mutants.is_empty());

    for mutant in &mutants {
        assert_ne!(mutant.original_op, mutant.mutated_op);
        assert_eq!(mutant.digest_hex.len(), 64);
        assert_eq!(mutant.mutated_wasm_bytes.len(), wasm_bytes.len());
        assert_eq!(
            mutant.mutated_wasm_bytes.get(mutant.byte_offset).copied(),
            Some(mutant.mutated_op)
        );
    }

    let monitor = GraphLawMonitor::compile(&admitted);
    let report =
        run_wasm_saboteur_positive_control(&admitted, &wasm_bytes, &monitor, MAX_TEST_MUTANTS)?;

    assert_eq!(report.mutants_generated, mutants.len());
    assert_eq!(report.mutants_killed, report.mutants_generated);
    assert_eq!(report.surviving_mutants, 0);
    assert!(!report.sample_mutant_digests.is_empty());

    Ok(())
}

#[test]
fn vacuous_graph_law_monitor_triggers_positive_control_mutant_survived() -> Result<(), RigError> {
    let mut raw_manifest = admit_aerospace()?.inner().clone();
    for env in &mut raw_manifest.envelopes {
        env.min_bound = -1.0e9;
        env.max_bound = 1.0e9;
    }
    let vacuous_admitted = raw_manifest.admit()?;
    let vacuous_monitor = GraphLawMonitor::compile(&vacuous_admitted);
    let wasm_bytes = aerospace_reference_wasm();

    let Err(err) = run_wasm_saboteur_positive_control(
        &vacuous_admitted,
        &wasm_bytes,
        &vacuous_monitor,
        MAX_TEST_MUTANTS,
    ) else {
        return Err(RigError::VerificationFailed(
            "vacuous GraphLawMonitor must not pass WASM saboteur positive control".to_owned(),
        ));
    };

    assert_eq!(err.code(), "CTDD-RIG-023");
    assert_eq!(err.broken_term(), "admission_vacuous");
    assert!(
        matches!(err, RigError::PositiveControlMutantSurvived { ref mutant_id } if !mutant_id.is_empty())
    );

    Ok(())
}

#[test]
fn invalid_and_truncated_wasm_bytes_refused_with_wasm_binary_invalid() -> Result<(), RigError> {
    let admitted = admit_aerospace()?;
    let monitor = GraphLawMonitor::compile(&admitted);
    let ref_wasm = aerospace_reference_wasm();
    let truncated_mid = ref_wasm.get(..ref_wasm.len() / 2).unwrap_or(&[]).to_vec();
    let truncated_header = vec![0x00, 0x61, 0x73, 0x6D, 0x01];
    let missing_code_section = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

    let invalid_inputs: [&[u8]; 5] = [
        b"",
        b"NOTWASM\x01",
        truncated_header.as_slice(),
        truncated_mid.as_slice(),
        missing_code_section.as_slice(),
    ];

    for bad_bytes in invalid_inputs {
        let Err(kernel_err) = WasmGuestSutKernel::from_wasm_bytes(
            "invalid-guest",
            TargetProfile::AerospaceFlightControl,
            bad_bytes.to_vec(),
            TEST_FUEL_BUDGET,
        ) else {
            return Err(RigError::VerificationFailed(
                "expected WasmGuestSutKernel::from_wasm_bytes to refuse invalid WASM".to_owned(),
            ));
        };
        assert_eq!(kernel_err.code(), "CTDD-RIG-020");
        assert_eq!(kernel_err.broken_term(), "mu_on_O");
        assert!(matches!(kernel_err, RigError::WasmBinaryInvalid(_)));

        let Err(saboteur_err) = mutate_wasm_opcodes(bad_bytes, MAX_TEST_MUTANTS) else {
            return Err(RigError::VerificationFailed(
                "expected mutate_wasm_opcodes to refuse invalid WASM".to_owned(),
            ));
        };
        assert_eq!(saboteur_err.code(), "CTDD-RIG-020");
        assert_eq!(saboteur_err.broken_term(), "mu_on_O");
        assert!(matches!(saboteur_err, RigError::WasmBinaryInvalid(_)));

        let Err(control_err) =
            run_wasm_saboteur_positive_control(&admitted, bad_bytes, &monitor, MAX_TEST_MUTANTS)
        else {
            return Err(RigError::VerificationFailed(
                "expected run_wasm_saboteur_positive_control to refuse invalid WASM".to_owned(),
            ));
        };
        assert_eq!(control_err.code(), "CTDD-RIG-020");
        assert_eq!(control_err.broken_term(), "mu_on_O");
        assert!(matches!(control_err, RigError::WasmBinaryInvalid(_)));
    }

    Ok(())
}

#[test]
fn mutant_family_receipts_cover_both_reference_images() -> Result<(), RigError> {
    for (wasm_bytes, label) in
        [(aerospace_reference_wasm(), "aerospace"), (naval_reference_wasm(), "naval")]
    {
        let receipts = mutant_family_receipts(&wasm_bytes)?;
        assert_eq!(receipts.len(), 4, "{label}: one receipt per declared family");

        // Comparison inversion (< <-> >, <= <-> >=, == <-> !=) is generated and
        // non-empty for BOTH images, and its receipt count equals the derived set.
        assert_eq!(receipts[0].family, MutantFamily::ComparisonInversion);
        let MutantFamilyStatus::Generated { mutant_count: cmp_count } = &receipts[0].status else {
            return Err(RigError::VerificationFailed(format!(
                "{label}: comparison-inversion family must be Generated, got {:?}",
                receipts[0].status
            )));
        };
        assert!(*cmp_count >= 3, "{label}: expected a non-empty comparison family");
        assert_eq!(
            mutate_wasm_opcodes(&wasm_bytes, FAMILY_SCAN_CAP)?.len(),
            *cmp_count,
            "{label}: family receipt count must equal the derived mutant set"
        );

        // The reference WASM 1.0 images carry no bitwise mask opcodes, no `call`
        // sites, and no atomics: those families are TYPED UNSUPPORTED receipts
        // with scan-derived reasons, never a silent empty list.
        assert_eq!(receipts[1].family, MutantFamily::QuorumInterlockMask);
        let MutantFamilyStatus::Unsupported { reason: mask_reason } = &receipts[1].status else {
            return Err(RigError::VerificationFailed(format!(
                "{label}: quorum-mask family must be typed UNSUPPORTED, got {:?}",
                receipts[1].status
            )));
        };
        assert!(mask_reason.contains("i32.and"), "{label}: mask reason names the absent opcodes");

        assert_eq!(receipts[2].family, MutantFamily::GuardElision);
        let MutantFamilyStatus::Unsupported { reason: elision_reason } = &receipts[2].status else {
            return Err(RigError::VerificationFailed(format!(
                "{label}: guard-elision family must be typed UNSUPPORTED, got {:?}",
                receipts[2].status
            )));
        };
        assert!(
            elision_reason.contains("`call`"),
            "{label}: elision reason names the absent digest-verification call sites"
        );

        assert_eq!(receipts[3].family, MutantFamily::AtomicOrderingDowngrade);
        let MutantFamilyStatus::Unsupported { reason: atomic_reason } = &receipts[3].status else {
            return Err(RigError::VerificationFailed(format!(
                "{label}: atomic-ordering family must be typed UNSUPPORTED, got {:?}",
                receipts[3].status
            )));
        };
        assert!(
            atomic_reason.contains("0xFE") && atomic_reason.contains("volatile"),
            "{label}: atomic reason names the absent 0xFE atomics and volatile markers"
        );
    }

    Ok(())
}

#[test]
fn saboteur_mutates_only_ephemeral_copies_source_and_control_untouched() -> Result<(), RigError> {
    let admitted = admit_aerospace()?;
    let monitor = GraphLawMonitor::compile(&admitted);

    for (wasm_bytes, label) in
        [(aerospace_reference_wasm(), "aerospace"), (naval_reference_wasm(), "naval")]
    {
        let digest_before = blake3::hash(&wasm_bytes);
        let mutants = mutate_wasm_opcodes(&wasm_bytes, MAX_TEST_MUTANTS)?;
        assert!(!mutants.is_empty(), "{label}: derived family must be non-empty");

        // Census equality: generation never touched the source image.
        assert_eq!(
            blake3::hash(&wasm_bytes),
            digest_before,
            "{label}: source image bytes changed by mutant generation"
        );

        // Each mutant differs from the source at exactly its declared byte offset.
        for mutant in &mutants {
            let diff_positions: Vec<usize> = mutant
                .mutated_wasm_bytes
                .iter()
                .zip(wasm_bytes.iter())
                .enumerate()
                .filter_map(|(idx, (m, s))| if m != s { Some(idx) } else { None })
                .collect();
            assert_eq!(
                diff_positions,
                [mutant.byte_offset],
                "{label}: {} must be a single-site ephemeral mutation",
                mutant.mutant_id
            );
        }

        // The full positive-control campaign leaves the SUT image untouched too.
        if label == "aerospace" {
            run_wasm_saboteur_positive_control(&admitted, &wasm_bytes, &monitor, MAX_TEST_MUTANTS)?;
            assert_eq!(
                blake3::hash(&wasm_bytes),
                digest_before,
                "aerospace: SUT image bytes changed by positive-control campaign"
            );
        }
    }

    Ok(())
}

#[test]
fn mutant_generation_is_deterministic_across_calls_and_hashes_stably() -> Result<(), RigError> {
    let canonical_hash = |mutants: &[WasmMutant]| {
        let mut preimage = Vec::new();
        for mutant in mutants {
            preimage.extend_from_slice(mutant.mutant_id.as_bytes());
            preimage.extend_from_slice(&mutant.byte_offset.to_le_bytes());
            preimage.push(mutant.original_op);
            preimage.push(mutant.mutated_op);
            preimage.extend_from_slice(mutant.digest_hex.as_bytes());
        }
        blake3::hash(&preimage).to_hex().to_string()
    };

    for (wasm_bytes, label) in
        [(aerospace_reference_wasm(), "aerospace"), (naval_reference_wasm(), "naval")]
    {
        let first = mutate_wasm_opcodes(&wasm_bytes, MAX_TEST_MUTANTS)?;
        let second = mutate_wasm_opcodes(&wasm_bytes, MAX_TEST_MUTANTS)?;
        assert_eq!(first, second, "{label}: identical image must yield an identical mutant list");

        let hash_first = canonical_hash(&first);
        let hash_second = canonical_hash(&second);
        assert_eq!(hash_first, hash_second, "{label}: canonical family hash is call-stable");
        assert_eq!(hash_first.len(), 64, "{label}: BLAKE3 hex hash width");

        // Sequential identifiers prove stable declared ordering of the family.
        for (idx, mutant) in first.iter().enumerate() {
            assert_eq!(mutant.mutant_id, format!("wasm-mut-{:04}", idx + 1));
        }

        // A capped derivation is an exact prefix of the uncapped family.
        let uncapped = mutate_wasm_opcodes(&wasm_bytes, FAMILY_SCAN_CAP)?;
        let capped = mutate_wasm_opcodes(&wasm_bytes, 3)?;
        assert_eq!(uncapped.get(..3), Some(capped.as_slice()), "{label}: cap must be a prefix");
    }

    Ok(())
}

#[test]
fn weakened_monitor_lets_a_mutant_survive_and_the_gate_refuses() -> Result<(), RigError> {
    let admitted = admit_aerospace()?;
    let weakened = weakened_monitor(&admitted)?;
    let wasm_bytes = aerospace_reference_wasm();
    let mutants = mutate_wasm_opcodes(&wasm_bytes, 8)?;
    assert!(!mutants.is_empty());

    let probes = [
        falsifier_probe(0, 2.0, 2.0, 2.0),
        falsifier_probe(1, 22.0, 22.0, 22.0),
        falsifier_probe(2, -10.0, -10.0, -10.0),
    ];

    // Falsifier precondition: with the envelope check effectively disabled, at
    // least one generated mutant steps every probe without a LawViolation.
    let mut survivors = 0_usize;
    for mutant in &mutants {
        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            mutant.mutant_id.as_str(),
            TargetProfile::AerospaceFlightControl,
            mutant.mutated_wasm_bytes.clone(),
            TEST_FUEL_BUDGET,
        )?;
        // No SUT configuration flag was added: every mutant kernel is built with
        // the identical profile and fuel budget as the clean reference kernel.
        assert_eq!(kernel.profile(), TargetProfile::AerospaceFlightControl);

        let mut survived = true;
        for probe in &probes {
            kernel.reset_to_initial();
            let output = kernel.step(probe);
            let telemetry = TelemetryFrame {
                tick: probe.tick,
                rss_bytes: kernel.rss_bytes(),
                execution_us: output.execution_us,
                active_action: output.fail_closed_action,
                signals: output.signals,
            };
            if weakened.evaluate_stateless(&telemetry).is_err() {
                survived = false;
                break;
            }
        }
        if survived {
            survivors = survivors.saturating_add(1);
        }
    }
    assert!(survivors >= 1, "weakened monitor must let at least one mutant survive all probes");

    // The positive-control gate refuses (never Alive) when a mutant survives:
    // verdict-level refusal surfaces as CTDD-RIG-023 PositiveControlMutantSurvived.
    let Err(err) =
        run_wasm_saboteur_positive_control(&admitted, &wasm_bytes, &weakened, MAX_TEST_MUTANTS)
    else {
        return Err(RigError::VerificationFailed(
            "weakened GraphLawMonitor must not pass the positive-control gate".to_owned(),
        ));
    };
    assert_eq!(err.code(), "CTDD-RIG-023");
    assert_eq!(err.broken_term(), "admission_vacuous");
    assert!(
        matches!(err, RigError::PositiveControlMutantSurvived { ref mutant_id } if !mutant_id.is_empty())
    );

    Ok(())
}
