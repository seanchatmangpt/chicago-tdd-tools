//! Joe Armstrong dissimilar-voter integration tests for `crate::rig_compiler::voter`.
//!
//! Verifies:
//! 1. **N09 dual-rail verdict codebook**: exhaustive pairwise Hamming
//!    distance `>= 16`, dual-rail complement parity `W ^ !W == u64::MAX`
//!    for every codeword, exhaustive single-bit SEU flips tombstoning, and
//!    burst flips never aliasing one verdict onto another.
//! 2. **N09 Weaklink/Stronglink exclusion algebra**: the Weaklink
//!    environmental fuse as an absorbing zero over the total verdict.
//! 3. **N14 OCEL64 packing + dual-kernel lockstep**: activity `[7:0]`,
//!    strictly sequential tick `[15:8]` with typed out-of-order refusals,
//!    PN64-vs-bcinr agreement on clean streams, and the injected
//!    out-of-order transition positive control collapsing the cycle to
//!    `Refused(dissimilar_voter_divergence)`.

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

use chicago_tdd_tools::conformance::pn64;
use chicago_tdd_tools::rig_compiler::error::{
    DualRailVerdict, RigError, RigVerdict, VERDICT_FAIL_CODEWORD, VERDICT_PASS_CODEWORD,
    VERDICT_REFUSED_CODEWORD, VERDICT_SCRAM_TOMBSTONED_CODEWORD,
};
use chicago_tdd_tools::rig_compiler::voter::{
    activity, classify_codeword, exclude_total, is_codeword, lockstep_replay,
    min_pairwise_distance, pack_word, tick, validate_sequence, VoterError, WeakLinkSignals,
    ALL_VERDICT_CODEWORDS, MIN_PAIRWISE_DISTANCE,
};

/// The three operational verdict codewords with their decoded verdicts.
const VERDICT_CODEWORDS: [(u64, RigVerdict); 3] = [
    (VERDICT_PASS_CODEWORD, RigVerdict::Pass),
    (VERDICT_FAIL_CODEWORD, RigVerdict::Fail),
    (VERDICT_REFUSED_CODEWORD, RigVerdict::Refused),
];

// ---------------------------------------------------------------------------
// N09 — dual-rail verdict codebook
// ---------------------------------------------------------------------------

#[test]
fn n09_codebook_exhaustive_pairwise_distance_and_dual_rail_parity() {
    // Exhaustive pairwise law: all n*(n-1)/2 pairs, distance >= 16.
    for (i, &wi) in ALL_VERDICT_CODEWORDS.iter().enumerate() {
        for (j, &wj) in ALL_VERDICT_CODEWORDS.iter().enumerate() {
            assert_eq!(wi ^ !wi, u64::MAX, "dual-rail parity must hold for codeword {i}");
            if i != j {
                let distance = (wi ^ wj).count_ones();
                assert!(
                    distance >= MIN_PAIRWISE_DISTANCE,
                    "codewords {i} and {j} at Hamming distance {distance} < {MIN_PAIRWISE_DISTANCE}"
                );
            }
        }
    }
    // The exhaustive minimum computed by the module agrees.
    assert!(min_pairwise_distance() >= MIN_PAIRWISE_DISTANCE);
    assert_eq!(min_pairwise_distance(), 32);
    // Exactly four members, all recognized.
    assert_eq!(ALL_VERDICT_CODEWORDS.len(), 4);
    for &word in &ALL_VERDICT_CODEWORDS {
        assert!(is_codeword(word));
    }
    assert!(!is_codeword(0x0000_0000_0000_0000));
    assert!(!is_codeword(u64::MAX));
}

#[test]
fn n09_every_single_bit_seu_flip_tombstones_exhaustively() {
    for &(word, verdict) in &VERDICT_CODEWORDS {
        // Control: the unflipped dual-rail word decodes to its verdict.
        let clean = classify_codeword(word, !word);
        assert_eq!(clean.decode(), Ok(verdict), "clean codeword must decode");

        for bit in 0..64u32 {
            let flip = 1u64 << bit;
            // Flip on the positive rail: parity breaks -> tombstone.
            let pos = classify_codeword(word ^ flip, !word);
            assert_eq!(
                pos,
                classify_codeword(
                    VERDICT_SCRAM_TOMBSTONED_CODEWORD,
                    !VERDICT_SCRAM_TOMBSTONED_CODEWORD
                ),
                "SEU flip on rail_pos bit {bit} must tombstone"
            );
            assert!(pos.decode().is_err(), "rail_pos flip bit {bit} must refuse decode");
            // Flip on the negative rail: parity breaks -> tombstone.
            let neg = classify_codeword(word, !(word ^ flip));
            assert!(neg.decode().is_err(), "rail_neg flip bit {bit} must refuse decode");
            // Identical flip on both rails: parity holds, word outside the
            // codebook -> tombstone.
            let both = classify_codeword(word ^ flip, !(word ^ flip));
            assert!(both.decode().is_err(), "dual-rail flip bit {bit} must refuse decode");
        }
    }
}

#[test]
fn n09_burst_flips_never_alias_a_different_verdict() {
    // Every 7-bit contiguous burst (58 windows) and every non-zero low-byte
    // mask (255 masks), applied to both rails so parity holds: the mutated
    // word must never decode to ANY verdict — it always tombstones. This is
    // the d >= 16 law doing its job: bursts shorter than 8 bits cannot move
    // a runtime word onto another codeword (min pairwise distance is 32).
    for &(word, verdict) in &VERDICT_CODEWORDS {
        for start in 0..58u32 {
            let mask = 0x7Fu64 << start;
            let candidate = classify_codeword(word ^ mask, !(word ^ mask));
            assert!(
                candidate.decode().is_err(),
                "burst {mask:#x} on {verdict:?} must tombstone, not decode"
            );
        }
        for low_byte in 1..=0xFFu64 {
            let candidate = classify_codeword(word ^ low_byte, !(word ^ low_byte));
            assert!(
                candidate.decode().is_err(),
                "low-byte mask {low_byte:#x} on {verdict:?} must tombstone"
            );
        }
    }
    // The SCRAM codeword itself is a codebook member whose decode is the
    // absorbing tombstone refusal.
    let scram =
        classify_codeword(VERDICT_SCRAM_TOMBSTONED_CODEWORD, !VERDICT_SCRAM_TOMBSTONED_CODEWORD);
    assert!(matches!(scram.decode(), Err(RigError::VerificationFailed(_))));
}

#[test]
fn n09_weaklink_exclusion_algebra_absorbing_zero() {
    let stronglinks = [
        DualRailVerdict::encode(RigVerdict::Pass),
        DualRailVerdict::encode(RigVerdict::Fail),
        DualRailVerdict::encode(RigVerdict::Refused),
    ];
    // Identity: healthy Weaklink passes the Stronglink verdict through.
    for stronglink in stronglinks {
        let total = exclude_total(WeakLinkSignals::all_healthy(), stronglink);
        assert_eq!(total, stronglink);
        assert_eq!(total.decode(), stronglink.decode());
    }
    // Absorbing zero: each individual tripped fuse collapses every
    // Stronglink verdict to SCRAM_TOMBSTONED.
    let trips = [
        WeakLinkSignals { canary_intact: false, ..WeakLinkSignals::all_healthy() },
        WeakLinkSignals { clock_monotonic: false, ..WeakLinkSignals::all_healthy() },
        WeakLinkSignals { control_flow_signature_ok: false, ..WeakLinkSignals::all_healthy() },
        WeakLinkSignals { policy_digest_ok: false, ..WeakLinkSignals::all_healthy() },
    ];
    for weaklink in trips {
        assert!(!weaklink.healthy());
        for stronglink in stronglinks {
            let total = exclude_total(weaklink, stronglink);
            assert_eq!(
                total,
                classify_codeword(
                    VERDICT_SCRAM_TOMBSTONED_CODEWORD,
                    !VERDICT_SCRAM_TOMBSTONED_CODEWORD
                )
            );
            assert!(matches!(total.decode(), Err(RigError::VerificationFailed(_))));
        }
    }
    // Idempotence of the absorbing zero: (bottom x bottom) = bottom.
    let bottom =
        classify_codeword(VERDICT_SCRAM_TOMBSTONED_CODEWORD, !VERDICT_SCRAM_TOMBSTONED_CODEWORD);
    assert_eq!(exclude_total(trips[0], exclude_total(trips[1], bottom)), bottom);
}

#[test]
fn n09_verdict_codewords_roundtrip_through_dual_rail() {
    for &(word, verdict) in &VERDICT_CODEWORDS {
        let encoded = DualRailVerdict::encode(verdict);
        assert_eq!(encoded.rail_pos, word);
        assert_eq!(encoded.rail_neg, !word);
        assert_eq!(encoded.rail_pos ^ encoded.rail_neg, u64::MAX);
        assert_eq!(encoded.decode(), Ok(verdict));
        // The voter-plane classifier passes exact codebook words through.
        assert_eq!(classify_codeword(encoded.rail_pos, encoded.rail_neg), encoded);
    }
    // SCRAM_TOMBSTONED is in the codebook but never decodes to a verdict.
    assert!(is_codeword(VERDICT_SCRAM_TOMBSTONED_CODEWORD));
    assert!(DualRailVerdict::scram_tombstoned().decode().is_err());
}

// ---------------------------------------------------------------------------
// N14 — OCEL64 packing, sequential tick law, dual-kernel lockstep
// ---------------------------------------------------------------------------

/// The hand-built PN64 net under test: four transitions forming a closed
/// token-replay trajectory over a 16-place marking.
fn test_net() -> [u64; 4] {
    [
        pn64::pack(0b0001, 0b0001, 0b0010, 0x11, 0),
        pn64::pack(0b0010, 0b0010, 0b0100, 0x22, 0),
        pn64::pack(0b0100, 0b0100, 0b1100, 0x33, 0),
        pn64::pack(0b1100, 0b1000, 0b0001, 0x44, 0),
    ]
}

/// The clean OCEL64 stream for [`test_net`]: activity equals the transition
/// id, ticks strictly sequential from zero.
fn clean_stream() -> Vec<u64> {
    let mut stream = Vec::new();
    let mut tick_value = 0u8;
    for &transition in &test_net() {
        stream.push(pack_word(
            pn64::tid(transition),
            tick_value,
            u64::from(pn64::tid(transition)) << 16,
        ));
        tick_value += 1;
    }
    stream
}

#[test]
fn n14_ocel64_field_law_and_sequential_stream_validation() {
    let word = pack_word(0xA5, 0x37, 0x0000_DEAD);
    assert_eq!(activity(word), 0xA5, "activity must occupy bits [7:0]");
    assert_eq!(tick(word), 0x37, "tick must occupy bits [15:8]");

    // The clean four-event stream validates; the full 256-tick run is
    // sequential including the 255 -> 0 wrap.
    assert!(validate_sequence(&clean_stream()).is_ok());
    let full: Vec<u64> = (0..=255u8).map(|t| pack_word(0x10, t, 0)).collect();
    assert!(validate_sequence(&full).is_ok());

    // Regression: rewound tick is a typed refusal with exact fields.
    let mut rewound = clean_stream();
    rewound[2] = pack_word(0x33, 1, 0);
    let refusal = validate_sequence(&rewound);
    assert!(
        matches!(refusal, Err(VoterError::TickOrderViolation { index: 2, expected: 2, found: 1 })),
        "rewound tick must refuse as TickOrderViolation(2, 2, 1), got {refusal:?}"
    );

    // Forward jump is equally out of order.
    let jumped = [pack_word(0x44, 200, 0), pack_word(0x44, 205, 0)];
    assert!(
        matches!(
            validate_sequence(&jumped),
            Err(VoterError::TickOrderViolation { index: 1, expected: 201, found: 205 })
        ),
        "forward jump must refuse as TickOrderViolation(1, 201, 205)"
    );
}

#[test]
fn n14_lockstep_clean_stream_agrees_and_matches_pn64_reference() {
    let net = test_net();
    let events = clean_stream();

    // Independent reference: the admitted PN64 kernel stepping the same
    // chain (this trajectory changes the marking on every commit).
    let mut reference_marking = 0b0001u16;
    let mut reference_committed = 0usize;
    for (i, &transition) in net.iter().enumerate() {
        let pn_word = pn64::pack(
            reference_marking,
            pn64::pre(transition),
            pn64::post(transition),
            pn64::tid(transition),
            0,
        );
        let after = pn64::step_branchless(pn_word, events[i], 0);
        if pn64::marking(after) != reference_marking {
            reference_committed += 1;
        }
        reference_marking = pn64::marking(after);
    }

    let outcome = lockstep_replay(0b0001, 0, &net, &events);
    let agreed = matches!(
        &outcome,
        Ok(ok)
            if ok.events == 4
                && ok.committed == reference_committed
                && ok.final_marking == reference_marking
                && ok.final_marking == 0b0101
                && ok.verdict.decode() == Ok(RigVerdict::Pass)
    );
    assert!(
        agreed,
        "lockstep must agree with the admitted PN64 reference, got {outcome:?} \
         (reference committed {reference_committed}, marking {reference_marking:#06x})"
    );
}

#[test]
fn n14_out_of_order_transition_positive_control_diverges() {
    let net = test_net();
    let mut events = clean_stream();
    // N14 positive control: inject an out-of-order transition into the
    // OCEL64 stream by rewinding event 2's tick (expected 2, found 1).
    events[2] = pack_word(0x33, 1, 0);

    // Packing layer: typed out-of-order refusal at ingestion.
    let packing = validate_sequence(&events);
    assert!(matches!(
        packing,
        Err(VoterError::TickOrderViolation { index: 2, expected: 2, found: 1 })
    ));

    // Lockstep layer: the PN64 token-replay engine cannot see the tick
    // byte (its word carries no tick field) and commits, while the
    // branchless bcinr partial-order kernel enforces the sequential law
    // and refuses. Disagreement is itself the fault signal.
    let replay = lockstep_replay(0b0001, 0, &net, &events);
    let diverged = matches!(
        replay,
        Err(VoterError::DissimilarVoterDivergence {
            step: 2,
            pn_committed: true,
            bcinr_committed: false,
            pn_marking: 0b1100,
            bcinr_marking: 0b0100,
        })
    );
    assert!(
        diverged,
        "injected out-of-order transition must yield Refused(dissimilar_voter_divergence), got {replay:?}"
    );
    if let Err(voter_error) = &replay {
        assert_eq!(voter_error.code(), "CTDD-VOTER-002");
        assert_eq!(voter_error.broken_term(), "mu_unlawful");
        assert!(
            voter_error.to_string().contains("dissimilar_voter_divergence"),
            "Display must carry the spec refusal token, got {voter_error}"
        );
    }

    // Repairing the tick restores full agreement.
    events[2] = pack_word(0x33, 2, 0);
    let repaired = lockstep_replay(0b0001, 0, &net, &events);
    let agreed = matches!(
        &repaired,
        Ok(ok) if ok.committed == 4 && ok.final_marking == 0b0101
    );
    assert!(agreed, "repaired stream must fully agree, got {repaired:?}");
}

#[test]
fn n14_lockstep_agreement_is_not_vacuous() {
    let net = test_net();

    // Identical refusals must agree: a verb mismatch makes BOTH engines
    // refuse, so lockstep succeeds with zero commits and the marking
    // bit-exact unchanged. This proves agreement is not just "everything
    // commits".
    let mismatched = vec![pack_word(0x99, 0, 0)];
    let outcome = lockstep_replay(0b0001, 0, &net[..1], &mismatched);
    let agreed_refusal = matches!(
        &outcome,
        Ok(ok) if ok.committed == 0 && ok.final_marking == 0b0001
    );
    assert!(agreed_refusal, "identical refusals must agree, got {outcome:?}");

    // Length mismatch is a typed refusal of the replay request itself.
    let short = lockstep_replay(0b0001, 0, &net[..2], &clean_stream());
    assert_eq!(short, Err(VoterError::StreamLengthMismatch { transitions: 2, events: 4 }));
    if let Err(stream_error) = &short {
        assert_eq!(stream_error.code(), "CTDD-VOTER-003");
        assert_eq!(stream_error.broken_term(), "mu_on_O");
    }

    // The tick fault positive control must have power: replaying the clean
    // stream cannot produce the same divergence refusal.
    let clean = lockstep_replay(0b0001, 0, &net, &clean_stream());
    assert!(
        matches!(&clean, Ok(ok) if ok.committed == 4),
        "clean stream must fully commit, got {clean:?}"
    );
}
