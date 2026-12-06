//! Telemetry historian and `OCEL 2.0` round-trip auditability tests.
//!
//! Verifies bounded streaming telemetry, `Welford` online mean/variance
//! accuracy, `max_events` capping, canonical `TOML` serialization round-trips,
//! and fail-closed `blake3` summary digest verification over both full
//! `RigPipelineBuilder` bundles (native and `WasmGuestSutKernel`) and
//! synthetic frame sequences. Also proves the `OCEL64` wire packing
//! (activity id bits `[7:0]`, strictly sequential tick byte bits `[15:8]`),
//! byte-identical digest determinism across replays, the deterministic
//! `PIRANHA` `CUSUM` drift trip, and a zero-`JSON` telemetry plane surface.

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

use chicago_tdd_tools::rig_compiler::graphlaw::TelemetryFrame;
use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml, KeyCustody, RigManifest, TargetProfile,
};
use chicago_tdd_tools::rig_compiler::telemetry::{
    verify_summary_digest, Ocel64Packer, Ocel64Word, OcelEvent, TelemetryHistorian,
    TelemetrySummary,
};
use chicago_tdd_tools::rig_compiler::{
    aerospace_reference_wasm, verify_sovereign_bundle, FlightControlKernel, ReactorTripKernel,
    RigError, RigPipelineBuilder, SovereignDossierBundle, WasmGuestSutKernel,
};
use wasm4pm_compat::ocel::{
    EventObjectLink, OCELAttributeValue, Object, OcelEvent as Wasm4pmOcelEvent, OcelLog,
};

const WASM_TEST_FUEL_BUDGET: u64 = 100_000;

/// Build a deterministic synthetic [`TelemetryFrame`] with empty signal map.
#[must_use]
const fn sample_frame(tick: u64, execution_us: u64, rss_bytes: u64) -> TelemetryFrame {
    TelemetryFrame { tick, rss_bytes, execution_us, active_action: None, signals: BTreeMap::new() }
}

/// Assert healthy pipeline telemetry invariants, `OCEL` provenance, and `TOML` round-trip.
fn assert_healthy_bundle_telemetry(bundle: &SovereignDossierBundle) -> Result<(), RigError> {
    let summary = &bundle.telemetry;

    assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
    assert!(summary.total_frames > 0);
    assert_eq!(summary.delta_rss_bytes, 0);
    assert_eq!(summary.violation_count, 0);
    assert!(!summary.ocel_events.is_empty());

    for event in &summary.ocel_events {
        assert_eq!(event.rig_id, bundle.rig_plan.rig_id);
        assert_eq!(event.sut_merkle_root_hex, bundle.cartography.census.merkle_root_hex);
        assert_eq!(event.outcome, "ok");
    }

    TelemetryHistorian::verify_summary_digest(summary)?;
    verify_summary_digest(summary)?;
    assert!(summary.ocel20_admitted);
    assert_eq!(summary.ocel20_object_count, 2);
    assert_eq!(summary.ocel20_e2o_link_count, summary.ocel_events.len() * 2);

    let admitted_evidence = summary.to_admitted_wasm4pm_ocel_log()?;
    assert_eq!(admitted_evidence.inner().events().len(), summary.ocel_events.len());
    assert_eq!(admitted_evidence.inner().objects().len(), 2);

    let std_ocel = summary.to_standard_ocel20();
    assert_eq!(std_ocel.event_set().len(), summary.ocel_events.len());
    assert_eq!(std_ocel.object_set().len(), 2);
    if let Some(first_ev) = std_ocel.event_set().first() {
        let eval_map = std_ocel
            .eval(&first_ev.id)
            .ok_or_else(|| RigError::VerificationFailed("missing OCEL eval map".to_owned()))?;
        assert_eq!(eval_map.get("outcome"), Some(&&OCELAttributeValue::String("ok".to_owned())));
    }

    let serialized = toml::to_string_pretty(summary)
        .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
    let deserialized: TelemetrySummary = toml::from_str(&serialized)
        .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
    assert_eq!(&deserialized, summary);
    TelemetryHistorian::verify_summary_digest(&deserialized)?;

    let bundle_toml = bundle.to_toml_string()?;
    let decoded_bundle = SovereignDossierBundle::from_toml_str(&bundle_toml)?;
    assert_eq!(&decoded_bundle, bundle);
    TelemetryHistorian::verify_summary_digest(&decoded_bundle.telemetry)?;

    Ok(())
}

/// Assert that a mutated [`TelemetrySummary`] fails closed in both verifiers.
fn assert_digest_fails_closed(tampered_bundle: &SovereignDossierBundle) {
    assert!(matches!(
        TelemetryHistorian::verify_summary_digest(&tampered_bundle.telemetry),
        Err(RigError::VerificationFailed(_))
    ));
    assert!(matches!(
        verify_summary_digest(&tampered_bundle.telemetry),
        Err(RigError::VerificationFailed(_))
    ));
    assert!(matches!(
        verify_sovereign_bundle(tampered_bundle),
        Err(RigError::VerificationFailed(_))
    ));
}

#[test]
fn healthy_aerospace_and_naval_bundles_produce_verifiable_ocel_telemetry() -> Result<(), RigError> {
    let aero_admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut aero_kernel = FlightControlKernel::new();
    let aero_bundle = RigPipelineBuilder::new(aero_admitted.clone()).execute(&mut aero_kernel)?;
    verify_sovereign_bundle(&aero_bundle)?;
    assert_healthy_bundle_telemetry(&aero_bundle)?;

    let aero_wasm = aerospace_reference_wasm();
    let mut aero_wasm_kernel = WasmGuestSutKernel::from_wasm_bytes(
        "aero-wasm-ocel",
        TargetProfile::AerospaceFlightControl,
        aero_wasm.clone(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    let aero_wasm_bundle = RigPipelineBuilder::new(aero_admitted)
        .with_wasm_bytes(aero_wasm)
        .execute(&mut aero_wasm_kernel)?;
    verify_sovereign_bundle(&aero_wasm_bundle)?;
    assert_healthy_bundle_telemetry(&aero_wasm_bundle)?;

    let naval_admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let mut naval_kernel = ReactorTripKernel::new();
    let naval_bundle = RigPipelineBuilder::new(naval_admitted).execute(&mut naval_kernel)?;
    verify_sovereign_bundle(&naval_bundle)?;
    assert_healthy_bundle_telemetry(&naval_bundle)?;

    Ok(())
}

#[test]
fn mutated_telemetry_summary_and_ocel_events_fail_closed() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::new();
    let base_bundle = RigPipelineBuilder::new(admitted).execute(&mut kernel)?;
    TelemetryHistorian::verify_summary_digest(&base_bundle.telemetry)?;
    assert!(!base_bundle.telemetry.ocel_events.is_empty());

    let mut mutated_rss = base_bundle.clone();
    mutated_rss.telemetry.delta_rss_bytes =
        mutated_rss.telemetry.delta_rss_bytes.saturating_add(4096);
    assert_digest_fails_closed(&mutated_rss);

    let mut mutated_frames = base_bundle.clone();
    mutated_frames.telemetry.total_frames = mutated_frames.telemetry.total_frames.saturating_add(1);
    assert_digest_fails_closed(&mutated_frames);

    let mut mutated_event_rig = base_bundle.clone();
    if let Some(first) = mutated_event_rig.telemetry.ocel_events.first_mut() {
        first.rig_id = "forged-rig-id".to_owned();
    }
    assert_digest_fails_closed(&mutated_event_rig);

    let mut mutated_event_merkle = base_bundle.clone();
    if let Some(first) = mutated_event_merkle.telemetry.ocel_events.first_mut() {
        first.sut_merkle_root_hex = "ff".repeat(32);
    }
    assert_digest_fails_closed(&mutated_event_merkle);

    let mut mutated_event_outcome = base_bundle;
    if let Some(first) = mutated_event_outcome.telemetry.ocel_events.first_mut() {
        first.outcome = "tampered".to_owned();
    }
    assert_digest_fails_closed(&mutated_event_outcome);

    Ok(())
}

#[test]
fn welford_mean_and_sample_variance_match_exact_synthetic_sequences() -> Result<(), RigError> {
    let rig_id = "synthetic-welford-rig";
    let merkle_root = "ab".repeat(32);

    let mut historian_a = TelemetryHistorian::new(rig_id, merkle_root.clone(), 16);
    let seq_a = [(10_u64, 1024_u64), (20, 2048), (30, 2048), (40, 1536), (50, 1024)];
    for (tick, (exec_us, rss_bytes)) in (0_u64..).zip(seq_a) {
        historian_a.record_frame("iron_bird", &sample_frame(tick, exec_us, rss_bytes), true);
    }
    let summary_a = historian_a.finish();
    assert_eq!(summary_a.total_frames, 5);
    assert!((summary_a.mean_execution_us - 30.0).abs() < 1e-12);
    assert!((summary_a.variance_execution_us - 250.0).abs() < 1e-12);
    assert_eq!(summary_a.max_execution_us, 50);
    assert_eq!(summary_a.initial_rss_bytes, 1024);
    assert_eq!(summary_a.max_rss_bytes, 2048);
    assert_eq!(summary_a.final_rss_bytes, 1024);
    assert_eq!(summary_a.delta_rss_bytes, 0);
    assert_eq!(summary_a.violation_count, 0);
    TelemetryHistorian::verify_summary_digest(&summary_a)?;

    let mut historian_b = TelemetryHistorian::new(rig_id, merkle_root, 16);
    let seq_b = [2_u64, 4, 4, 4, 5, 5, 7, 9];
    for (tick, exec_us) in (0_u64..).zip(seq_b) {
        let rss_bytes = if tick == 7 { 8192 } else { 4096 };
        let ok = tick != 7;
        historian_b.record_frame("copper_bird", &sample_frame(tick, exec_us, rss_bytes), ok);
    }
    let summary_b = historian_b.finish();
    assert_eq!(summary_b.total_frames, 8);
    assert!((summary_b.mean_execution_us - 5.0).abs() < 1e-12);
    assert!((summary_b.variance_execution_us - (32.0 / 7.0)).abs() < 1e-12);
    assert_eq!(summary_b.max_execution_us, 9);
    assert_eq!(summary_b.initial_rss_bytes, 4096);
    assert_eq!(summary_b.max_rss_bytes, 8192);
    assert_eq!(summary_b.final_rss_bytes, 8192);
    assert_eq!(summary_b.delta_rss_bytes, 4096);
    assert_eq!(summary_b.violation_count, 1);
    TelemetryHistorian::verify_summary_digest(&summary_b)?;

    Ok(())
}

#[test]
fn max_events_bounding_caps_stored_ocel_events_and_preserves_order() -> Result<(), RigError> {
    let rig_id = "synthetic-bounded-rig";
    let merkle_root = "cd".repeat(32);

    let mut zero_cap = TelemetryHistorian::new(rig_id, merkle_root.clone(), 0);
    for tick in 0_u64..12 {
        let ok = !matches!(tick, 2 | 5 | 8 | 11);
        zero_cap.record_frame("iron_bird", &sample_frame(tick, 25, 4096), ok);
    }
    let zero_summary = zero_cap.finish();
    assert_eq!(zero_cap.max_events(), 0);
    assert_eq!(zero_summary.total_frames, 12);
    assert_eq!(zero_summary.violation_count, 4);
    assert!(zero_summary.ocel_events.is_empty());
    TelemetryHistorian::verify_summary_digest(&zero_summary)?;

    let mut one_cap = TelemetryHistorian::new(rig_id, merkle_root.clone(), 1);
    for tick in 0_u64..10 {
        one_cap.record_frame("copper_bird", &sample_frame(tick, 30, 4096), true);
    }
    let one_summary = one_cap.finish();
    assert_eq!(one_cap.max_events(), 1);
    assert_eq!(one_summary.total_frames, 10);
    assert!(one_summary.ocel_events.len() <= 1);
    TelemetryHistorian::verify_summary_digest(&one_summary)?;

    let mut bounded = TelemetryHistorian::new(rig_id, merkle_root.clone(), 10);
    for tick in 0_u64..64 {
        let ok = !matches!(tick, 12 | 27 | 45);
        bounded.record_frame("power_bird", &sample_frame(tick, 15 + (tick % 7), 4096), ok);
    }
    let summary = bounded.finish();
    assert_eq!(bounded.max_events(), 10);
    assert_eq!(bounded.total_frames(), 64);
    assert_eq!(bounded.violation_count(), 3);
    assert_eq!(summary.total_frames, 64);
    assert_eq!(summary.violation_count, 3);
    assert_eq!(summary.ocel_events.len(), 10);
    assert_eq!(summary.ocel_events.first().map(|ev| ev.tick), Some(0));
    assert_eq!(summary.ocel_events.last().map(|ev| ev.tick), Some(63));

    for violation_tick in [12_u64, 27, 45] {
        assert!(summary
            .ocel_events
            .iter()
            .any(|ev| ev.tick == violation_tick && ev.outcome == "violation"));
    }
    for event in &summary.ocel_events {
        assert_eq!(event.rig_id, rig_id);
        assert_eq!(event.sut_merkle_root_hex, merkle_root);
    }
    for pair in summary.ocel_events.windows(2) {
        if let [prev, next] = pair {
            assert!(prev.tick < next.tick);
        }
    }
    TelemetryHistorian::verify_summary_digest(&summary)?;

    Ok(())
}

#[test]
fn wasm4pm_compat_ocel20_positive_control_refuses_dangling_and_empty_links() -> Result<(), RigError>
{
    let empty_links = OcelLog::new(
        [Object::new("rig:r1", "AssuranceRig")],
        [Wasm4pmOcelEvent::new("e1", "iron_bird").at_ns(1)],
        [],
        [],
        [],
    );
    let Err(empty_err) = TelemetryHistorian::admit_raw_ocel_log(empty_links) else {
        return Err(RigError::VerificationFailed(
            "expected EmptyEventObjectLinks refusal".to_owned(),
        ));
    };
    assert!(empty_err.to_string().contains("EmptyEventObjectLinks"));

    let dangling = OcelLog::new(
        [Object::new("rig:r1", "AssuranceRig")],
        [Wasm4pmOcelEvent::new("e1", "iron_bird").at_ns(1)],
        [EventObjectLink::new("e1", "sut:missing")],
        [],
        [],
    );
    let Err(dangling_err) = TelemetryHistorian::admit_raw_ocel_log(dangling) else {
        return Err(RigError::VerificationFailed(
            "expected DanglingEventObjectLink refusal".to_owned(),
        ));
    };
    assert!(dangling_err.to_string().contains("DanglingEventObjectLink"));

    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::new();
    let bundle = RigPipelineBuilder::new(admitted).execute(&mut kernel)?;
    let mut tampered_admitted = bundle;
    tampered_admitted.telemetry.ocel20_object_count = 999;
    assert!(matches!(
        TelemetryHistorian::verify_summary_digest(&tampered_admitted.telemetry),
        Err(RigError::VerificationFailed(_))
    ));
    Ok(())
}

#[test]
fn ocel64_word_bit_layout_roundtrips_and_refuses_corruption() -> Result<(), RigError> {
    // Wire TBox `wire-shape-ocel64-word` (sh:order 1..3): activity id occupies
    // bits [7:0], the strictly sequential tick byte bits [15:8], and bits
    // [63:16] are reserved and must decode as zero.
    let samples = [(0x00_u8, 0x00_u8), (0xA7, 0x01), (0xFF, 0xFE), (0x42, 0xFF)];
    for (activity_id, tick_byte) in samples {
        let word = Ocel64Word::from_parts(activity_id, tick_byte);
        assert_eq!(word.activity_id(), activity_id);
        assert_eq!(word.tick_byte(), tick_byte);
        assert_eq!(
            word.as_u64() & 0xFF,
            u64::from(activity_id),
            "activity id must occupy bits [7:0]"
        );
        assert_eq!(
            (word.as_u64() >> 8) & 0xFF,
            u64::from(tick_byte),
            "tick byte must occupy bits [15:8]"
        );
        assert_eq!(word.as_u64() >> 16, 0, "reserved bits [63:16] must pack as zero");

        let decoded = Ocel64Word::from_raw_bits(u64::from_le_bytes(word.to_le_bytes()))?;
        assert_eq!(decoded, word, "decode(encode(x)) must equal x");
    }
    Ok(())
}

#[test]
fn ocel64_packer_enforces_strictly_sequential_ticks() -> Result<(), RigError> {
    let trace: [(u8, u64); 8] =
        [(0x11, 0), (0x22, 1), (0x33, 2), (0x11, 3), (0x22, 4), (0x33, 5), (0x11, 6), (0x22, 7)];
    let mut packer = Ocel64Packer::new();
    let words = packer.pack_trace(&trace)?;
    assert_eq!(words.len(), 8);
    for (idx, word) in words.iter().enumerate() {
        assert_eq!(word.tick_byte(), u8::try_from(idx & 0xFF).unwrap_or(0));
        assert_eq!(word.activity_id(), trace[idx].0);
        assert_eq!(word.as_u64() >> 16, 0);
    }

    let mut replay = Ocel64Packer::new();
    assert_eq!(replay.pack_trace(&trace)?, words, "same trace must pack byte-identically");

    // u64 epoch-rollover boundary: u64::MAX is terminal, nothing follows it.
    let mut edge = Ocel64Packer::new();
    edge.pack(0x2A, u64::MAX - 1)?;
    assert!(edge.pack(0x2A, u64::MAX).is_ok());
    assert!(edge.pack(0x2A, u64::MAX).is_err());

    Ok(())
}

#[test]
fn ocel64_packer_refuses_non_sequential_tick_as_typed_refusal() -> Result<(), RigError> {
    let mut packer = Ocel64Packer::new();
    packer.pack(0x1C, 9)?;
    let Err(gap_err) = packer.pack(0x1C, 12) else {
        return Err(RigError::VerificationFailed(
            "expected OCEL64 non-sequential tick refusal".to_owned(),
        ));
    };
    assert!(gap_err.to_string().contains("non-sequential tick"));
    assert!(gap_err.to_string().contains("expected 10"));
    assert!(gap_err.to_string().contains("found 12"));

    // pack_event bridges retained OcelEvents with deterministic identifiers.
    let mut first_pass = Ocel64Packer::new();
    let mut second_pass = Ocel64Packer::new();
    for tick in 0_u64..12 {
        let event = OcelEvent {
            id: format!("ocel-{tick:06}"),
            activity: "iron_bird".to_owned(),
            tick,
            rig_id: "rig-ocel64-bridge".to_owned(),
            sut_merkle_root_hex: "9e".repeat(32),
            outcome: if tick == 5 { "violation".to_owned() } else { "ok".to_owned() },
        };
        let word = first_pass.pack_event(&event)?;
        let echo = second_pass.pack_event(&event)?;
        assert_eq!(word, echo, "activity identifiers must be deterministic");
        assert_eq!(word.tick_byte(), u8::try_from(tick & 0xFF).unwrap_or(0));
    }
    Ok(())
}

#[test]
fn telemetry_digests_are_byte_identical_across_two_runs_and_tamper_evident() -> Result<(), RigError>
{
    let mut run_a = TelemetryHistorian::new("rig-replay", "5a".repeat(32), 8);
    let mut run_b = TelemetryHistorian::new("rig-replay", "5a".repeat(32), 8);
    let seq = [
        (3_u64, 900_u64, true),
        (4, 1300, false),
        (5, 1500, true),
        (6, 1100, true),
        (7, 2100, true),
    ];
    for (tick, (exec_us, rss, ok)) in (0_u64..).zip(seq) {
        run_a.record_frame("iron_bird", &sample_frame(tick, exec_us, rss), ok);
        run_b.record_frame("iron_bird", &sample_frame(tick, exec_us, rss), ok);
    }
    let a = run_a.finish();
    let b = run_b.finish();
    assert_eq!(a, b, "same trace must produce byte-identical summaries");
    assert_eq!(a.summary_digest_hex, b.summary_digest_hex);
    assert_eq!(a.summary_digest_hex.len(), 64);
    verify_summary_digest(&a)?;
    verify_summary_digest(&b)?;

    // The PIRANHA EWMA/CUSUM canonical bits are digest-sealed too.
    let mut tampered_cusum = a.clone();
    tampered_cusum.cusum_execution_us += 1.0;
    assert!(matches!(verify_summary_digest(&tampered_cusum), Err(RigError::VerificationFailed(_))));

    let mut tampered_ewma = a.clone();
    tampered_ewma.ewma_execution_us += 0.5;
    assert!(matches!(verify_summary_digest(&tampered_ewma), Err(RigError::VerificationFailed(_))));

    // The historian chain-digest carrier field is digest-sealed too.
    let mut tampered_chain = a;
    tampered_chain.summary_chain_digest_hex = "ff".repeat(32);
    assert!(matches!(verify_summary_digest(&tampered_chain), Err(RigError::VerificationFailed(_))));
    Ok(())
}

#[test]
fn cusum_drift_detector_trips_deterministically() -> Result<(), RigError> {
    let baseline = 100_u64;
    let mut drifted = TelemetryHistorian::new("rig-cusum", "77".repeat(32), 4);
    for tick in 0_u64..10 {
        drifted.record_frame("iron_bird", &sample_frame(tick, baseline, 4096), true);
    }
    assert!(!drifted.drift_tripped(50.0), "steady input must not trip");

    for tick in 10_u64..22 {
        drifted.record_frame(
            "iron_bird",
            &sample_frame(tick, baseline + (tick - 9) * 40, 4096),
            true,
        );
    }
    assert!(drifted.drift_tripped(50.0), "upward latency ramp must trip");

    let mut replay = TelemetryHistorian::new("rig-cusum", "77".repeat(32), 4);
    for tick in 0_u64..22 {
        let exec_us = if tick < 10 { baseline } else { baseline + (tick - 9) * 40 };
        replay.record_frame("iron_bird", &sample_frame(tick, exec_us, 4096), true);
    }
    assert_eq!(replay.cusum_execution_us(), drifted.cusum_execution_us());
    assert_eq!(replay.drift_tripped(50.0), drifted.drift_tripped(50.0));
    assert!(drifted.drift_tripped(f64::NAN), "non-finite threshold must trip fail-closed");

    let fresh = TelemetryHistorian::new("rig-cusum-fresh", "77".repeat(32), 4);
    assert!(!fresh.drift_tripped(0.0), "fewer than two frames must never trip");
    Ok(())
}

#[test]
fn telemetry_plane_contains_no_json_surface() {
    let source = include_str!("../src/rig_compiler/telemetry.rs");
    assert!(
        !source.to_lowercase().contains("json"),
        "telemetry plane must serialize to canonical TOML and fixed-width binary only"
    );
}
