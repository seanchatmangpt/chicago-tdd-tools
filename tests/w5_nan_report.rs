//! W5 lane AE-16: NaN/non-finite metric discipline in the timing and hamming
//! courts, `ConformanceReport` wire validation, and guest step-status vs seal
//! outcome agreement. Real kernels, real serde, real guest ABI; no mocks.
//!
//! Sections are feature-gated; a section whose features are absent compiles to
//! nothing (the receipt names which features each section needs).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// JUSTIFICATION: integration-test code; panics are the failure channel.
#![allow(unsafe_code, missing_docs)]
#![allow(clippy::pedantic, clippy::nursery, clippy::cargo)]

// ---------------------------------------------------------------------------
// (a) timing + hamming courts: no non-finite F64 metric, no Pass on NaN
// ---------------------------------------------------------------------------
#[cfg(feature = "nato")]
mod courts {
    use chicago_tdd_tools::nato::court::{CandidateRef, Court, CourtOutcome, MetricValue, Verdict};
    use chicago_tdd_tools::nato::hamming::HammingProfileCourt;
    use chicago_tdd_tools::nato::timing::{passes, welch_t, TimingCourt, T_CAP};

    fn non_finite_f64_metrics(o: &CourtOutcome) -> Vec<&'static str> {
        o.metrics
            .iter()
            .filter_map(|(name, v)| match v {
                MetricValue::F64(x) if !x.is_finite() => Some(*name),
                _ => None,
            })
            .collect()
    }

    /// Zero-variance, equal means: the documented value is exactly 0.0
    /// (no divergence), a finite number, never NaN.
    #[test]
    fn welch_zero_variance_equal_means_is_finite_zero() {
        let a = [3.0_f64; 16];
        let b = [3.0_f64; 16];
        let t = welch_t(&a, &b);
        assert!(t.is_finite(), "zero-variance equal-mean t must be finite, got {t}");
        assert_eq!(t, 0.0);
        assert!(passes(t), "exact equality is a lawful pass");
    }

    /// Zero variance, different means: capped finite value that FAILS the rule.
    #[test]
    fn welch_zero_variance_different_means_is_capped_finite_and_fails() {
        let a = [3.0_f64; 16];
        let b = [4.0_f64; 16];
        let t = welch_t(&a, &b);
        assert!(t.is_finite(), "must be finite, got {t}");
        assert_eq!(t.abs(), T_CAP);
        assert!(!passes(t), "infinite-evidence divergence must not pass");
    }

    /// Empty / undersized / non-finite samples: the statistic is undefined.
    /// It must never be infinite, and an undefined statistic must never Pass.
    #[test]
    fn welch_empty_and_degenerate_samples_never_pass_and_never_infinite() {
        let cases: Vec<(Vec<f64>, Vec<f64>)> = vec![
            (vec![], vec![]),
            (vec![], vec![1.0, 2.0, 3.0]),
            (vec![1.0], vec![2.0]),
            (vec![1.0, f64::NAN, 3.0], vec![1.0, 2.0, 3.0]),
            (vec![1.0, f64::INFINITY], vec![1.0, 2.0]),
        ];
        for (a, b) in cases {
            let t = welch_t(&a, &b);
            assert!(!t.is_infinite(), "inf leaked for {a:?} vs {b:?}");
            assert!(
                !(t.is_nan() && passes(t)),
                "NaN statistic passes the rule for {a:?} vs {b:?} (undefined must not admit)"
            );
        }
    }

    #[test]
    fn hamming_court_run_emits_only_finite_f64_metrics_and_no_nan_pass() {
        let outcome = HammingProfileCourt.run(&CandidateRef("w5-nan-report".to_string()));
        let bad = non_finite_f64_metrics(&outcome);
        assert!(bad.is_empty(), "hamming court emitted non-finite F64 metrics: {bad:?}");
        if outcome.verdict == Verdict::Pass {
            for (name, v) in &outcome.metrics {
                if let MetricValue::F64(x) = v {
                    assert!(!x.is_nan(), "Pass verdict carries NaN metric {name}");
                }
            }
        }
        assert!(
            outcome.metrics.iter().any(|(_, v)| matches!(v, MetricValue::F64(_))),
            "vacuous: hamming court emitted no F64 metric at all"
        );
    }

    /// Real smoke-scale timing court. A typed soundness refusal (Str error
    /// metric, Fail verdict) is lawful; a non-finite F64 metric or a Pass with
    /// a NaN final_t is not.
    #[test]
    fn timing_court_run_emits_only_finite_f64_metrics_and_no_nan_pass() {
        let outcome = TimingCourt.run(&CandidateRef("w5-nan-report".to_string()));
        let bad = non_finite_f64_metrics(&outcome);
        assert!(bad.is_empty(), "timing court emitted non-finite F64 metrics: {bad:?}");
        if outcome.verdict == Verdict::Pass {
            let final_t = outcome.metrics.iter().find_map(|(n, v)| match (n, v) {
                (&"final_t", MetricValue::F64(x)) => Some(*x),
                _ => None,
            });
            let t = final_t.expect("Pass must carry a final_t metric");
            assert!(t.is_finite(), "Pass on non-finite final_t = {t}");
        }
    }
}

// ---------------------------------------------------------------------------
// (b) ConformanceReport validating deserialization
// ---------------------------------------------------------------------------
#[cfg(feature = "conformance")]
mod report_wire {
    use chicago_tdd_tools::conformance::{ConformanceReport, Deviation};

    fn parse(json: &str) -> Result<ConformanceReport, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn steps_exceeding_total_events_is_refused() {
        let json = r#"{"deviations":[],"explained":[],"steps":5,"total_events":3}"#;
        let err = parse(json).expect_err("steps > total_events must be refused");
        assert!(err.to_string().contains("exceeds"), "unexpected refusal: {err}");
    }

    #[test]
    fn unfinished_with_mismatched_steps_is_refused() {
        let json = r#"{"deviations":[{"Unfinished":{"steps_done":2,"total_events":4}}],
            "explained":[false],"steps":1,"total_events":4}"#;
        let err = parse(json).expect_err("Unfinished steps_done disagreeing with steps");
        assert!(err.to_string().contains("Unfinished"), "unexpected refusal: {err}");
    }

    #[test]
    fn unfinished_with_mismatched_total_is_refused() {
        let json = r#"{"deviations":[{"Unfinished":{"steps_done":1,"total_events":9}}],
            "explained":[false],"steps":1,"total_events":4}"#;
        assert!(parse(json).is_err(), "Unfinished total_events disagreeing with report");
    }

    #[test]
    fn consistent_unfinished_is_accepted_with_state_intact() {
        let json = r#"{"deviations":[{"Unfinished":{"steps_done":1,"total_events":4}}],
            "explained":[false],"steps":1,"total_events":4}"#;
        let r = parse(json).expect("consistent report must deserialize");
        assert_eq!(r.steps(), 1);
        assert_eq!(r.total_events(), 4);
        assert_eq!(r.open_deviations(), 1);
        assert!(!r.is_conforming());
        assert!(matches!(
            r.deviations(),
            [Deviation::Unfinished { steps_done: 1, total_events: 4 }]
        ));
    }

    #[test]
    fn constructed_report_roundtrips_through_the_validator() {
        let r = ConformanceReport::new(2, 5, vec![]);
        let json = serde_json::to_string(&r).unwrap();
        let back = parse(&json).expect("producer output must satisfy its own validator");
        assert_eq!(r, back);
    }
}

// ---------------------------------------------------------------------------
// (c) guest step-status outcome byte == seal outcome byte (wrong marking)
// ---------------------------------------------------------------------------
#[cfg(all(feature = "wasm-guest", feature = "ledger"))]
mod guest_agreement {
    use chicago_tdd_tools::conformance::guest::{
        ctt_session_attach, ctt_session_drop, ctt_session_new, ctt_session_seal, ctt_session_step,
        module_digest, DIGEST_LEN, SEAL_PREIMAGE_ACTIVE_LEN, SEAL_PREIMAGE_V2_LEN, STEP_STATUS_LEN,
    };

    const MODEL_DSL: &str = "\
activity a0 = sys.a0
activity a1 = sys.a1
activity a2 = sys.a2

sequence {
    a0
    a1
    a2
}
";

    fn net_wire(dsl: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"CTTG");
        buf.push(0x01);
        buf.push(0x00);
        buf.extend_from_slice(&(dsl.len() as u16).to_le_bytes());
        buf.extend_from_slice(&[0u8; 8]);
        buf.extend_from_slice(dsl.as_bytes());
        buf
    }

    fn event(tid: u8, tick: u8) -> u64 {
        u64::from(tid) | (u64::from(tick) << 8)
    }

    fn preimage(steps: u32, events: u32, marking: u64, outcome: u8) -> Vec<u8> {
        let mut p = vec![0u8; SEAL_PREIMAGE_V2_LEN];
        p[0..8].copy_from_slice(&u64::from(steps).to_le_bytes());
        p[8..16].copy_from_slice(&u64::from(events).to_le_bytes());
        p[16..24].copy_from_slice(&marking.to_le_bytes());
        p[24] = outcome;
        p[25] = 0;
        p[26..58].copy_from_slice(&module_digest());
        p.truncate(SEAL_PREIMAGE_ACTIVE_LEN);
        p
    }

    /// A lawful two-event prefix of a three-atom chain: every bound event
    /// replays (steps == events == 2) so the session latches Complete, but the
    /// marking never reaches the terminal place (1 << 3). Both the step record
    /// and the seal preimage must refuse to call that Complete, and agree.
    #[test]
    fn complete_with_wrong_marking_step_byte_equals_seal_byte() {
        let wire = net_wire(MODEL_DSL);
        let mut handle = 0u64;
        let code = unsafe { ctt_session_new(wire.as_ptr(), wire.len() as u32, &mut handle) };
        assert_eq!(code, 0);

        let mut stream = Vec::new();
        for (tid, tick) in [(0u8, 1u8), (1, 2)] {
            stream.extend_from_slice(&event(tid, tick).to_le_bytes());
        }
        let code = unsafe { ctt_session_attach(handle, stream.as_ptr(), stream.len() as u32) };
        assert_eq!(code, 0);

        let mut rec = [0u8; STEP_STATUS_LEN];
        let code = unsafe { ctt_session_step(handle, 16, rec.as_mut_ptr(), rec.len() as u32) };
        assert_eq!(code, 0);

        let steps = u32::from_le_bytes(rec[5..9].try_into().unwrap());
        let events = u32::from_le_bytes(rec[9..13].try_into().unwrap());
        let marking = u64::from_le_bytes(rec[13..21].try_into().unwrap());
        assert_eq!((steps, events), (2, 2), "premise: all bound events replayed");
        assert_ne!(marking, 1 << 3, "premise: terminal place not reached");
        let step_byte = rec[0];
        assert_eq!(step_byte, 0, "Complete-with-wrong-marking must not report Complete");

        let mut sealed = [0u8; 64];
        let mut sealed_len = 0u32;
        let code = unsafe {
            ctt_session_seal(handle, sealed.as_mut_ptr(), sealed.len() as u32, &mut sealed_len)
        };
        assert_eq!(code, 0);
        assert_eq!(usize::try_from(sealed_len).unwrap(), DIGEST_LEN);

        let with_step_byte = blake3::hash(&preimage(steps, events, marking, step_byte));
        assert_eq!(
            &sealed[..DIGEST_LEN],
            with_step_byte.as_bytes(),
            "seal preimage outcome byte disagrees with step-status outcome byte"
        );
        // Non-vacuity: a Complete (1) preimage digests differently.
        let as_complete = blake3::hash(&preimage(steps, events, marking, 1));
        assert_ne!(&sealed[..DIGEST_LEN], as_complete.as_bytes());

        let _ = ctt_session_drop(handle);
    }
}
