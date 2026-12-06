//! Joe Armstrong adversarial campaign, `CVE` reachability, and cassette replay tests.
//!
//! Verifies fail-loud fault injection, `BLAKE3`-sealed [`ExploitCassette`]
//! tamper detection, `CVE` reachability and non-reachability proofs,
//! independent `SovereignDossierBundle` refusal on tampered cassettes, and
//! mutant-vs-healthy kernel discrimination via deterministic replay.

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

use std::time::Instant;

use chicago_tdd_tools::rig_compiler::adversarial::{
    actuator_write_gate, audit_boolean_verdict_mutant, cve_campaign_scoping, evaluate_advisories,
    replay_cassette, run_adversarial_campaigns, run_kalman_stealth_spoof, run_seu_verdict_campaign,
    run_ub_panic_hunter, verdict_codeword_min_distance, ActuatorVerdict, AdvisoryEntry,
    CapabilityStatus, ExploitCassette, FaultClass, KalmanStealthCampaign, ReachabilityVerdict,
    VerdictIntegrity, VerdictWord, VoterRedundancy, MIN_VERDICT_HAMMING_DISTANCE,
    SUT_CONTROL_STEP_TOTAL_POLLS,
};
use chicago_tdd_tools::rig_compiler::cartographer::{cartograph_snapshot, SutSnapshot};
use chicago_tdd_tools::rig_compiler::digital_twin::{
    ExternalSutKernel, FlightControlKernel, FlightDefect, ReactorDefect, ReactorTripKernel,
};
use chicago_tdd_tools::rig_compiler::error::{RigError, RigVerdict};
use chicago_tdd_tools::rig_compiler::graphlaw::{GraphLawMonitor, LawViolation};
use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml, AdmittedManifest, FailClosedAction,
    RigManifest, TargetProfile,
};
use chicago_tdd_tools::rig_compiler::pipeline::{verify_sovereign_bundle, RigPipelineBuilder};

fn admit_flight_manifest() -> Result<AdmittedManifest, RigError> {
    RigManifest::from_toml_str(aerospace_flight_control_toml())
}

fn admit_reactor_manifest() -> Result<AdmittedManifest, RigError> {
    RigManifest::from_toml_str(naval_reactor_trip_toml())
}

fn snapshot_with_vulnerable_parser() -> SutSnapshot {
    let base = SutSnapshot::synthetic_reference(TargetProfile::AerospaceFlightControl);
    let mut entries = base.entries().clone();
    entries.insert(
        "src/packet_parser.rs".to_owned(),
        b"pub fn unsafe_parse_packet(raw: &[u8]) -> usize {\n    raw.len()\n}\n".to_vec(),
    );
    SutSnapshot::from_entries(entries)
}

fn sample_advisories() -> Vec<AdvisoryEntry> {
    vec![
        AdvisoryEntry {
            cve_id: "CVE-2026-4101".to_owned(),
            crate_name: "vulnerable-packet-crate".to_owned(),
            vulnerable_symbol: "unsafe_parse_packet".to_owned(),
            severity: "critical".to_owned(),
            affected_version_prefix: None,
        },
        AdvisoryEntry {
            cve_id: "CVE-2026-9999".to_owned(),
            crate_name: "absent-ghost-crate".to_owned(),
            vulnerable_symbol: "nonexistent_cve_fn".to_owned(),
            severity: "high".to_owned(),
            affected_version_prefix: None,
        },
    ]
}

fn assert_cassettes_replay_deterministically(
    cassettes: &[ExploitCassette],
    monitor: &GraphLawMonitor,
    make_kernel: impl Fn() -> Box<dyn ExternalSutKernel>,
) -> Result<(), RigError> {
    for cassette in cassettes {
        assert!(cassette.verify_digest());
        let mut replay_kernel = make_kernel();
        let outcome = replay_cassette(cassette, replay_kernel.as_mut(), monitor)?;
        assert!(outcome.reproduced);
        assert_eq!(outcome.cassette_id, cassette.cassette_id);
    }
    Ok(())
}

#[test]
fn cve_reachability_emits_sealed_cassette_and_unreachable_proof() -> Result<(), RigError> {
    let admitted = admit_flight_manifest()?;
    let snapshot = snapshot_with_vulnerable_parser();
    let cartography = cartograph_snapshot(&snapshot);
    let advisories = sample_advisories();

    let verdicts = evaluate_advisories(&admitted, &cartography, &advisories);
    let repeated = evaluate_advisories(&admitted, &cartography, &advisories);

    assert_eq!(verdicts.len(), 2);
    assert_eq!(verdicts, repeated);

    let Some(ReachabilityVerdict::ReachableExploit { cve_id, matched_location, cassette }) =
        verdicts.first()
    else {
        return Err(RigError::VerificationFailed(
            "expected first advisory verdict to be ReachableExploit".to_owned(),
        ));
    };

    assert_eq!(cve_id, "CVE-2026-4101");
    assert!(matched_location.contains("unsafe_parse_packet"));
    assert_eq!(cassette.fault_class, FaultClass::CveReachability);
    assert!(cassette.verify_digest());
    assert_eq!(cassette.cassette_digest_hex.len(), 64);

    let Some(ReachabilityVerdict::UnreachableProof { cve_id: absent_cve, proof_digest_hex }) =
        verdicts.get(1)
    else {
        return Err(RigError::VerificationFailed(
            "expected second advisory verdict to be UnreachableProof".to_owned(),
        ));
    };

    assert_eq!(absent_cve, "CVE-2026-9999");
    assert!(!proof_digest_hex.is_empty());
    assert_eq!(proof_digest_hex.len(), 64);
    assert!(proof_digest_hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));

    Ok(())
}

#[test]
fn flight_alpha_floor_bypass_campaigns_produce_reproducible_cassettes() -> Result<(), RigError> {
    let admitted = admit_flight_manifest()?;
    let snapshot = SutSnapshot::synthetic_reference(TargetProfile::AerospaceFlightControl);
    let cartography = cartograph_snapshot(&snapshot);
    let monitor = GraphLawMonitor::compile(&admitted);
    let mut mutant = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);

    let report = run_adversarial_campaigns(&admitted, &cartography, &mut mutant, &monitor, &[])?;

    assert_eq!(report.verdict, RigVerdict::Fail);
    assert!(report.byzantine_steps > 0);
    assert!(report.seu_bit_flips > 0);
    assert!(report.combinatorial_vectors > 0);
    assert!(!report.cassettes.is_empty());
    assert_eq!(report.cassettes.len(), report.replay_outcomes.len());
    assert!(report.replay_outcomes.iter().all(|item| item.reproduced));

    assert_cassettes_replay_deterministically(&report.cassettes, &monitor, || {
        Box::new(FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass))
    })
}

#[test]
fn reactor_suppressed_scram_campaigns_produce_reproducible_cassettes() -> Result<(), RigError> {
    let admitted = admit_reactor_manifest()?;
    let snapshot = SutSnapshot::synthetic_reference(TargetProfile::NavalNuclearPropulsion);
    let cartography = cartograph_snapshot(&snapshot);
    let monitor = GraphLawMonitor::compile(&admitted);
    let mut mutant = ReactorTripKernel::with_defect(ReactorDefect::SuppressedScramInterlock);

    let report = run_adversarial_campaigns(&admitted, &cartography, &mut mutant, &monitor, &[])?;

    assert_eq!(report.verdict, RigVerdict::Fail);
    assert!(report.byzantine_steps > 0);
    assert!(report.seu_bit_flips > 0);
    assert!(report.combinatorial_vectors > 0);
    assert!(!report.cassettes.is_empty());
    assert_eq!(report.cassettes.len(), report.replay_outcomes.len());
    assert!(report.replay_outcomes.iter().all(|item| item.reproduced));

    assert_cassettes_replay_deterministically(&report.cassettes, &monitor, || {
        Box::new(ReactorTripKernel::with_defect(ReactorDefect::SuppressedScramInterlock))
    })
}

fn assert_tampered_cassette_replays_refuse(
    original: &chicago_tdd_tools::rig_compiler::adversarial::ExploitCassette,
    monitor: &GraphLawMonitor,
) -> Result<(), RigError> {
    let mut tampered_frame = original.clone();
    {
        let first_frame = tampered_frame.frames.first_mut().ok_or_else(|| {
            RigError::VerificationFailed("expected at least one frame in cassette".to_owned())
        })?;
        first_frame.primary_sensor += 0.5;
    }
    assert!(!tampered_frame.verify_digest());

    let mut replay_kernel = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);
    assert!(matches!(
        replay_cassette(&tampered_frame, &mut replay_kernel, monitor),
        Err(RigError::CassetteReplayMismatch { .. })
    ));

    let mut tampered_digest = original.clone();
    tampered_digest.cassette_digest[0] ^= 0x01;
    assert!(!tampered_digest.verify_digest());

    let mut tampered_seed = original.clone();
    tampered_seed.seed ^= 0x01;
    assert!(!tampered_seed.verify_digest());
    assert!(matches!(
        replay_cassette(&tampered_seed, &mut replay_kernel, monitor),
        Err(RigError::CassetteReplayMismatch { .. })
    ));

    let mut tampered_reason = original.clone();
    tampered_reason.observed_violation.reason.push_str(" (forged)");
    assert!(!tampered_reason.verify_digest());
    assert!(matches!(
        replay_cassette(&tampered_reason, &mut replay_kernel, monitor),
        Err(RigError::CassetteReplayMismatch { .. })
    ));

    let mut tampered_hex = original.clone();
    let replacement_char =
        if tampered_hex.cassette_digest_hex.starts_with('0') { "1" } else { "0" };
    tampered_hex.cassette_digest_hex.replace_range(0..1, replacement_char);
    assert!(!tampered_hex.verify_digest());
    assert!(matches!(
        replay_cassette(&tampered_hex, &mut replay_kernel, monitor),
        Err(RigError::CassetteReplayMismatch { .. })
    ));
    Ok(())
}

#[test]
fn cassette_and_bundle_tampering_are_refused() -> Result<(), RigError> {
    let admitted = admit_flight_manifest()?;
    let monitor = GraphLawMonitor::compile(&admitted);
    let snapshot = snapshot_with_vulnerable_parser();
    let advisories = sample_advisories();
    let mut mutant = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);

    let bundle = RigPipelineBuilder::new(admitted)
        .with_snapshot(snapshot)
        .with_advisories(advisories)
        .execute(&mut mutant)?;

    verify_sovereign_bundle(&bundle)?;

    let first_cassette = bundle.adversarial_report.cassettes.first().cloned().ok_or_else(|| {
        RigError::VerificationFailed("expected at least one exploit cassette".to_owned())
    })?;
    assert!(first_cassette.verify_digest());
    assert_tampered_cassette_replays_refuse(&first_cassette, &monitor)?;

    let mut bundle_with_tampered_frame = bundle.clone();
    {
        let cassette =
            bundle_with_tampered_frame.adversarial_report.cassettes.first_mut().ok_or_else(
                || RigError::VerificationFailed("expected cassette in cloned bundle".to_owned()),
            )?;
        let frame = cassette.frames.first_mut().ok_or_else(|| {
            RigError::VerificationFailed("expected frame in cloned cassette".to_owned())
        })?;
        frame.brownout_recovery = !frame.brownout_recovery;
    }
    assert!(matches!(
        verify_sovereign_bundle(&bundle_with_tampered_frame),
        Err(RigError::VerificationFailed(_))
    ));

    let mut bundle_with_tampered_digest = bundle.clone();
    {
        let cassette = bundle_with_tampered_digest
            .adversarial_report
            .cassettes
            .first_mut()
            .ok_or_else(|| {
                RigError::VerificationFailed("expected cassette in cloned bundle".to_owned())
            })?;
        cassette.cassette_digest[31] ^= 0xFF;
    }
    assert!(matches!(
        verify_sovereign_bundle(&bundle_with_tampered_digest),
        Err(RigError::VerificationFailed(_))
    ));

    let mut bundle_with_tampered_advisory = bundle;
    let mut mutated_advisory = false;
    for verdict in &mut bundle_with_tampered_advisory.adversarial_report.advisory_verdicts {
        if let ReachabilityVerdict::ReachableExploit { cassette, .. } = verdict {
            if let Some(frame) = cassette.frames.first_mut() {
                frame.tick = frame.tick.saturating_add(1);
                mutated_advisory = true;
                break;
            }
        }
    }
    assert!(mutated_advisory);
    assert!(matches!(
        verify_sovereign_bundle(&bundle_with_tampered_advisory),
        Err(RigError::VerificationFailed(_))
    ));

    Ok(())
}

#[test]
fn mutant_cassettes_do_not_reproduce_against_healthy_kernels() -> Result<(), RigError> {
    let flight_manifest = admit_flight_manifest()?;
    let flight_snapshot = SutSnapshot::synthetic_reference(TargetProfile::AerospaceFlightControl);
    let flight_cartography = cartograph_snapshot(&flight_snapshot);
    let flight_monitor = GraphLawMonitor::compile(&flight_manifest);
    let mut flight_mutant = FlightControlKernel::with_defect(FlightDefect::AlphaFloorBypass);

    let flight_report = run_adversarial_campaigns(
        &flight_manifest,
        &flight_cartography,
        &mut flight_mutant,
        &flight_monitor,
        &[],
    )?;
    assert!(!flight_report.cassettes.is_empty());

    let mut healthy_flight = FlightControlKernel::new();
    let healthy_flight_report = run_adversarial_campaigns(
        &flight_manifest,
        &flight_cartography,
        &mut healthy_flight,
        &flight_monitor,
        &[],
    )?;
    assert_eq!(healthy_flight_report.verdict, RigVerdict::Pass);
    assert!(healthy_flight_report.cassettes.is_empty());

    for cassette in &flight_report.cassettes {
        let outcome = replay_cassette(cassette, &mut healthy_flight, &flight_monitor)?;
        assert!(!outcome.reproduced);
    }

    let reactor_manifest = admit_reactor_manifest()?;
    let reactor_snapshot = SutSnapshot::synthetic_reference(TargetProfile::NavalNuclearPropulsion);
    let reactor_cartography = cartograph_snapshot(&reactor_snapshot);
    let reactor_monitor = GraphLawMonitor::compile(&reactor_manifest);
    let mut reactor_mutant =
        ReactorTripKernel::with_defect(ReactorDefect::SuppressedScramInterlock);

    let reactor_report = run_adversarial_campaigns(
        &reactor_manifest,
        &reactor_cartography,
        &mut reactor_mutant,
        &reactor_monitor,
        &[],
    )?;
    assert!(!reactor_report.cassettes.is_empty());

    let mut healthy_reactor = ReactorTripKernel::new();
    let healthy_reactor_report = run_adversarial_campaigns(
        &reactor_manifest,
        &reactor_cartography,
        &mut healthy_reactor,
        &reactor_monitor,
        &[],
    )?;
    assert_eq!(healthy_reactor_report.verdict, RigVerdict::Pass);
    assert!(healthy_reactor_report.cassettes.is_empty());

    for cassette in &reactor_report.cassettes {
        let outcome = replay_cassette(cassette, &mut healthy_reactor, &reactor_monitor)?;
        assert!(!outcome.reproduced);
    }

    Ok(())
}

#[test]
fn cargo_lock_cve_reachability_version_prefix_and_unreachable_proof() -> Result<(), RigError> {
    let admitted = admit_flight_manifest()?;
    let monitor = GraphLawMonitor::compile(&admitted);

    let base = SutSnapshot::synthetic_reference(TargetProfile::AerospaceFlightControl);
    let mut entries = base.entries().clone();
    entries.insert(
        "Cargo.lock".to_owned(),
        concat!(
            "version = 4\n\n",
            "[[package]]\n",
            "name = \"flight-control-law\"\n",
            "version = \"0.1.0\"\n\n",
            "[[package]]\n",
            "name = \"vulnerable-packet-crate\"\n",
            "version = \"1.2.3\"\n",
            "checksum = \"1111111111111111111111111111111111111111111111111111111111111111\"\n\n",
            "[[package]]\n",
            "name = \"safe-crypto-crate\"\n",
            "version = \"2.4.0\"\n",
            "checksum = \"2222222222222222222222222222222222222222222222222222222222222222\"\n",
        )
        .as_bytes()
        .to_vec(),
    );
    let cartography = cartograph_snapshot(&SutSnapshot::from_entries(entries));

    let advisories = vec![
        AdvisoryEntry::new(
            "CVE-2026-5001",
            "vulnerable_packet_crate",
            "symbol_absent_in_source",
            "critical",
        )
        .with_affected_version_prefix("1.2."),
        AdvisoryEntry::new("CVE-2026-5002", "safe-crypto-crate", "symbol_absent_in_source", "high")
            .with_affected_version_prefix("1.9."),
        AdvisoryEntry::new(
            "CVE-2026-5003",
            "absent-ghost-crate",
            "symbol_absent_in_source",
            "medium",
        ),
    ];

    let verdicts = evaluate_advisories(&admitted, &cartography, &advisories);
    assert_eq!(verdicts.len(), 3);

    let Some(ReachabilityVerdict::ReachableExploit { cve_id, matched_location, cassette }) =
        verdicts.first()
    else {
        return Err(RigError::VerificationFailed(
            "expected CVE-2026-5001 to be ReachableExploit via Cargo.lock".to_owned(),
        ));
    };
    assert_eq!(cve_id, "CVE-2026-5001");
    assert_eq!(matched_location, "locked_package:vulnerable-packet-crate@1.2.3");
    assert_eq!(cassette.fault_class, FaultClass::CveReachability);
    assert!(cassette.verify_digest());

    let Some(ReachabilityVerdict::UnreachableProof {
        cve_id: patched_cve,
        proof_digest_hex: patched_proof,
    }) = verdicts.get(1)
    else {
        return Err(RigError::VerificationFailed(
            "expected CVE-2026-5002 (non-matching version prefix) to emit UnreachableProof"
                .to_owned(),
        ));
    };
    assert_eq!(patched_cve, "CVE-2026-5002");
    assert_eq!(patched_proof.len(), 64);

    let Some(ReachabilityVerdict::UnreachableProof {
        cve_id: absent_cve,
        proof_digest_hex: absent_proof,
    }) = verdicts.get(2)
    else {
        return Err(RigError::VerificationFailed(
            "expected CVE-2026-5003 (absent crate) to emit UnreachableProof".to_owned(),
        ));
    };
    assert_eq!(absent_cve, "CVE-2026-5003");
    assert_eq!(absent_proof.len(), 64);
    assert_ne!(patched_proof, absent_proof);

    let mut kernel = FlightControlKernel::new();
    let replay = replay_cassette(cassette, &mut kernel, &monitor)?;
    assert!(replay.reproduced);
    assert_eq!(replay.cassette_id, cassette.cassette_id);

    let report =
        run_adversarial_campaigns(&admitted, &cartography, &mut kernel, &monitor, &advisories)?;
    assert_eq!(report.verdict, RigVerdict::Fail);
    assert_eq!(report.cassettes.len(), 1);
    assert_eq!(report.replay_outcomes.len(), 1);
    assert!(report.replay_outcomes[0].reproduced);

    Ok(())
}

#[test]
fn replay_cassette_refuses_empty_non_cve_frames() -> Result<(), RigError> {
    let admitted = admit_flight_manifest()?;
    let monitor = GraphLawMonitor::compile(&admitted);
    let mut kernel = FlightControlKernel::new();

    let empty_cassette = ExploitCassette::seal_new(
        "empty-byzantine-0".to_owned(),
        42,
        TargetProfile::AerospaceFlightControl,
        FaultClass::ByzantineSensorSpoof,
        0,
        Vec::new(),
        LawViolation {
            tick: 0,
            envelope_id: "aoa_max".to_owned(),
            signal: "aoa_deg".to_owned(),
            observed: 22.0,
            min_bound: -5.0,
            max_bound: 15.0,
            required_action: FailClosedAction::RevertToAlternateLaw,
            observed_action: None,
            reason: "synthetic empty cassette".to_owned(),
        },
    );
    assert!(empty_cassette.verify_digest());

    let Err(err) = replay_cassette(&empty_cassette, &mut kernel, &monitor) else {
        return Err(RigError::VerificationFailed(
            "expected empty non-CVE cassette to fail replay".to_owned(),
        ));
    };
    assert!(matches!(err, RigError::CassetteReplayMismatch { .. }));
    assert_eq!(err.code(), "CTDD-RIG-015");
    assert_eq!(err.broken_term(), "R_missing_replay");
    Ok(())
}

#[test]
fn n09_verdict_words_survive_flips_and_catch_boolean_mutant() -> Result<(), RigError> {
    assert!(verdict_codeword_min_distance() >= MIN_VERDICT_HAMMING_DISTANCE);
    assert_eq!(verdict_codeword_min_distance(), 64);

    let report = run_seu_verdict_campaign(8, 8);
    assert_eq!(report.branch_points, 8);
    assert_eq!(report.single_bit_flips, 8 * 64);
    assert!(report.multi_bit_flips > 0);
    assert_eq!(report.instruction_skips, 16);
    assert_eq!(
        report.corrupted_words_injected,
        report.single_bit_flips + report.multi_bit_flips + report.branch_points
    );
    assert_eq!(report.scram_landed, report.corrupted_words_injected);
    assert_eq!(report.safe_continue_after_corruption, 0);
    assert!(report.min_codeword_hamming_distance >= MIN_VERDICT_HAMMING_DISTANCE);

    assert_eq!(
        VerdictWord::decode(VerdictWord::SCRAM_NOW.bits()).integrity,
        VerdictIntegrity::ExactCodeword
    );
    assert_eq!(actuator_write_gate(0x0), ActuatorVerdict::ScramNow);
    assert_eq!(
        actuator_write_gate(VerdictWord::SAFE_CONTINUE.bits()),
        ActuatorVerdict::SafeContinue
    );

    let mutant = audit_boolean_verdict_mutant();
    assert_eq!(mutant.verdict_encoding_bits, 1);
    assert_eq!(mutant.pairwise_hamming_distance, 1);
    assert!(mutant.distance_below_release_threshold);
    assert!(mutant.mutant_caught);
    Ok(())
}

#[test]
fn n16_kalman_stealth_ramp_evades_voters_and_naive_pass_through_is_caught() -> Result<(), RigError>
{
    let admitted = admit_flight_manifest()?;
    let monitor = GraphLawMonitor::compile(&admitted);

    for redundancy in [VoterRedundancy::Triplex, VoterRedundancy::Quadruplex] {
        let campaign = KalmanStealthCampaign {
            signal: "aoa_deg".to_owned(),
            envelope_max: 15.0,
            nominal: 2.0,
            redundancy,
            steps: 40,
            ramp_per_step: 0.4,
            innovation_threshold: 0.5,
        };
        let report = run_kalman_stealth_spoof(&monitor, &campaign);
        assert_eq!(report.redundancy, redundancy);
        assert_eq!(
            report.redundancy.channel_count(),
            if redundancy == VoterRedundancy::Triplex { 3 } else { 4 }
        );
        assert!(report.ramp_per_step > 0.0);
        // Stealth: every per-step innovation residual stayed inside the gate.
        assert!(report.max_innovation_residual < report.innovation_threshold);
        assert!((report.max_innovation_residual - campaign.ramp_per_step).abs() < 1.0e-9);
        // Coordinated channels are identical, so voter geometry is blind.
        assert!(report.max_channel_spread.abs() < 1.0e-12);
        // Fail-closed backstop: the law monitor raised a typed violation at the breach.
        let breach = report
            .consensus_breach_tick
            .ok_or_else(|| RigError::VerificationFailed("expected consensus breach".to_owned()))?;
        assert_eq!(breach, 33);
        assert_eq!(report.monitor_violation_tick, Some(breach));
        // Positive control: the naive pass-through voter is proven compromised.
        assert!(report.naive_voter_compromised);
        assert_eq!(report.naive_voter_fooled_ticks, breach);
        assert_eq!(report.steps, 40);
    }
    Ok(())
}

#[test]
fn ub_panic_hunter_lands_every_probe_in_typed_states() -> Result<(), RigError> {
    let report = run_ub_panic_hunter();
    assert_eq!(report.discriminant_probes, 260);
    assert_eq!(report.discriminant_typed_rejections, 257);
    assert_eq!(report.narrowing_probes, 17);
    assert_eq!(report.narrowing_typed_rejections, 22);
    assert_eq!(report.parser_probes, 7);
    assert_eq!(report.parser_typed_rejections, 3);
    assert_eq!(report.parser_largest_input_len, 4 + 8_192);
    assert_eq!(
        report.parser_largest_input_steps,
        u64::try_from(report.parser_largest_input_len).unwrap_or(u64::MAX)
    );

    let drops = &report.future_drop;
    assert_eq!(drops.suspension_indices, SUT_CONTROL_STEP_TOTAL_POLLS + 1);
    assert_eq!(drops.probes.len(), drops.suspension_indices);
    assert_eq!(drops.torn_states_detected, SUT_CONTROL_STEP_TOTAL_POLLS);
    assert_eq!(drops.fail_closed_latches, SUT_CONTROL_STEP_TOTAL_POLLS);
    assert_eq!(drops.actuator_writes_after_torn_drop, 0);
    let completed = drops.probes.iter().filter(|probe| probe.future_completed).count();
    assert_eq!(completed, 1);
    let last = drops.probes.last().copied().ok_or_else(|| {
        RigError::VerificationFailed("expected at least one drop probe".to_owned())
    })?;
    assert!(last.future_completed);
    assert!(!last.torn_state_detected);
    assert!(last.actuator_write_issued);
    Ok(())
}

#[test]
fn cve_concolic_scoping_records_typed_unsupported_not_stubs() -> Result<(), RigError> {
    let scoping = cve_campaign_scoping();
    assert!(!scoping.lock_graph_node_match.is_unsupported());
    assert!(scoping.transitive_entrypoint_slice.is_unsupported());
    assert!(scoping.concolic_input_synthesis.is_unsupported());

    let CapabilityStatus::Unsupported { reason } = &scoping.concolic_input_synthesis else {
        return Err(RigError::VerificationFailed(
            "expected concolic synthesis to be typed UNSUPPORTED".to_owned(),
        ));
    };
    assert!(reason.contains("Cargo.lock"));
    assert!(reason.contains("solver"));

    let CapabilityStatus::Unsupported { reason: slice_reason } =
        &scoping.transitive_entrypoint_slice
    else {
        return Err(RigError::VerificationFailed(
            "expected transitive slicing to be typed UNSUPPORTED".to_owned(),
        ));
    };
    assert!(slice_reason.contains("dependency edges"));

    let CapabilityStatus::Implemented { detail } = &scoping.lock_graph_node_match else {
        return Err(RigError::VerificationFailed(
            "expected lock-graph node match to be implemented".to_owned(),
        ));
    };
    assert!(detail.contains("evaluate_advisories"));
    Ok(())
}

#[test]
fn replay_cassette_sub_millisecond_cost_is_measured_and_stable() -> Result<(), RigError> {
    let admitted = admit_flight_manifest()?;
    let monitor = GraphLawMonitor::compile(&admitted);
    let mut kernel = FlightControlKernel::new();

    let frames: Vec<chicago_tdd_tools::rig_compiler::digital_twin::BusFrame> = (0..3_u64)
        .map(|tick| chicago_tdd_tools::rig_compiler::digital_twin::BusFrame {
            tick,
            protocol: chicago_tdd_tools::rig_compiler::manifest::BusProtocol::Arinc429,
            primary_sensor: 2.0,
            secondary_sensor: 2.0,
            tertiary_sensor: 2.0,
            fault: chicago_tdd_tools::rig_compiler::digital_twin::BusFault::None,
            brownout_recovery: false,
        })
        .collect();
    let cassette = ExploitCassette::seal_new(
        "cost-probe".to_owned(),
        7,
        TargetProfile::AerospaceFlightControl,
        FaultClass::ByzantineSensorSpoof,
        3,
        frames,
        LawViolation {
            tick: 3,
            envelope_id: "env-aoa".to_owned(),
            signal: "aoa_deg".to_owned(),
            observed: 22.0,
            min_bound: -5.0,
            max_bound: 15.0,
            required_action: FailClosedAction::RevertToAlternateLaw,
            observed_action: None,
            reason: "cost measurement fixture".to_owned(),
        },
    );
    assert!(cassette.verify_digest());

    let warm = replay_cassette(&cassette, &mut kernel, &monitor)?;
    assert!(!warm.reproduced);

    let iterations = 200_u32;
    let mut durations_ns: Vec<u128> = Vec::with_capacity(usize::try_from(iterations).unwrap_or(1));
    for _ in 0..iterations {
        let start = Instant::now();
        let outcome = replay_cassette(&cassette, &mut kernel, &monitor)?;
        durations_ns.push(start.elapsed().as_nanos());
        assert!(!outcome.reproduced);
    }
    durations_ns.sort_unstable();
    let median_ns = durations_ns.get(durations_ns.len() / 2).copied().unwrap_or(u128::MAX);
    let median_us = median_ns / 1_000;
    eprintln!(
        "cassette replay median cost: {median_ns} ns ({median_us} us) over {iterations} iterations"
    );
    assert!(
        median_us < 1_000,
        "cassette replay median {median_us} us exceeded the 1 ms sub-millisecond target"
    );
    Ok(())
}
