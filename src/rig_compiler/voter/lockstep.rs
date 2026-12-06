#![cfg(feature = "rig-compiler")]
//! Dual-kernel lockstep dissimilar voter (N14, v26.11.30 spec §2.3).
//!
//! Two independently built engines replay the same packed OCEL64 stream
//! against the same PN64 transition table:
//!
//! 1. **PN64 cooperative token replay** ([`pn64_engine_step`]) — a stateful
//!    16-bit marking driven through plain control flow over the admitted
//!    [`crate::conformance::pn64`] field accessors (`marking`, `pre`,
//!    `post`, `tid`, `MASK16`). Commit law: verb match ∧ token availability
//!    ∧ invariant disjointness; next marking by xor-then-deposit.
//! 2. **Branchless bcinr partial-order kernel** ([`BcinrKernel`]) —
//!    zero-dependency and branch-free: predicates fold to 0/1 through
//!    [`crate::conformance::pn64::ct_eq`] (the `x | x.wrapping_neg()`
//!    idiom), token availability is stated as superset-by-OR, the next
//!    marking as removal-then-deposit, and commit selection by arithmetic
//!    masking. It additionally carries the strictly sequential OCEL64 tick
//!    law (bits `[15:8]`).
//!
//! The engines are dissimilar by construction: different algebra, and
//! different observed invariants — the PN64 word carries no tick field, so
//! the token-replay engine cannot see stream order while the
//! partial-order kernel enforces it. Agreement on every transition is
//! required; the first disagreement collapses the cycle to
//! `Refused(dissimilar_voter_divergence)`. Disagreement is itself the
//! fault signal, and the agreed verdict is a Hamming-spaced codeword
//! ([`DualRailVerdict`]), not a bit.

use crate::conformance::pn64;
use crate::rig_compiler::error::{DualRailVerdict, RigVerdict};
use crate::rig_compiler::voter::ocel64;
use crate::rig_compiler::voter::VoterError;

/// One engine's observable step result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepOutcome {
    /// Whether the engine committed the transition.
    pub committed: bool,
    /// The engine's marking after the step.
    pub marking: u16,
}

/// PN64 cooperative token-replay engine (engine A).
///
/// Plain control flow over the admitted pn64 accessors. Commit requires
/// the OCEL64 activity byte to equal the transition id (the PN64 verb
/// gate), every precondition place to hold a token, and the post-fire
/// marking to be disjoint from the invariant mask. The next marking is the
/// xor-then-deposit form `(m ^ W-) | W+`; a refusal leaves the marking
/// bit-exact unchanged.
#[must_use]
pub const fn pn64_engine_step(
    current_marking: u16,
    transition: u64,
    event: u64,
    invariant_mask: u64,
) -> StepOutcome {
    let w_pre = pn64::pre(transition);
    let w_post = pn64::post(transition);
    let verb_ok = ocel64::activity(event) == pn64::tid(transition);
    let token_ok = (current_marking & w_pre) == w_pre;
    let next_marking = (current_marking ^ w_pre) | w_post;
    // JUSTIFICATION: the invariant field is the low 16 bits by pn64 law;
    // the narrowing cast is the field extraction itself.
    #[allow(clippy::cast_possible_truncation)]
    let invariant16 = (invariant_mask & pn64::MASK16) as u16;
    let inv_ok = (next_marking & invariant16) == 0;
    let committed = verb_ok && token_ok && inv_ok;
    StepOutcome { committed, marking: if committed { next_marking } else { current_marking } }
}

/// Branchless bcinr partial-order workflow kernel (engine B).
///
/// Zero dependency, zero data-dependent branches: every validity predicate
/// folds to 0/1 through [`pn64::ct_eq`], commit selection is arithmetic
/// masking (`valid.wrapping_neg()`), and the strictly sequential OCEL64
/// tick law is part of the kernel's commit predicate. The kernel advances
/// its expected tick by one per evaluated event (mod 256), regardless of
/// commit, because stream time advances even through refusals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BcinrKernel {
    expected_tick: u8,
}

impl BcinrKernel {
    /// Construct the kernel with the first expected stream tick.
    #[must_use]
    pub const fn new(first_tick: u8) -> Self {
        Self { expected_tick: first_tick }
    }

    /// Branch-free evaluation of one `(transition, event)` pair against the
    /// kernel's current marking and expected tick.
    pub fn step(
        &mut self,
        current_marking: u16,
        transition: u64,
        event: u64,
        invariant_mask: u64,
    ) -> StepOutcome {
        let m = u64::from(current_marking);
        let w_pre = u64::from(pn64::pre(transition));
        let w_post = u64::from(pn64::post(transition));

        // Verb match, folded through the constant-time equality idiom.
        let verb_ok =
            pn64::ct_eq(u64::from(ocel64::activity(event)), u64::from(pn64::tid(transition)));
        // Token availability as superset-by-OR: the dissimilar formulation
        // of `(m & W-) == W-`.
        let token_ok = pn64::ct_eq(m | w_pre, m);
        // Next marking as removal-then-deposit: the dissimilar formulation
        // of `(m ^ W-) | W+`; identical on the token-available domain.
        let next_marking = ((m & !w_pre) | w_post) & pn64::MASK16;
        let inv_ok = pn64::ct_eq(next_marking & (invariant_mask & pn64::MASK16), 0);
        // Partial-order law: the event tick must be exactly the expected
        // strictly sequential tick.
        let tick_ok = pn64::ct_eq(u64::from(ocel64::tick(event)), u64::from(self.expected_tick));

        let valid = verb_ok & token_ok & inv_ok & tick_ok;
        let mask = valid.wrapping_neg(); // all-ones iff valid
        let committed_marking = ((m & !mask) | (next_marking & mask)) & pn64::MASK16;
        self.expected_tick = self.expected_tick.wrapping_add(1);
        // JUSTIFICATION: committed_marking is masked to the 16-bit marking
        // field; the narrowing cast is the field extraction itself.
        #[allow(clippy::cast_possible_truncation)]
        let marking = committed_marking as u16;
        StepOutcome { committed: valid == 1, marking }
    }
}

/// Agreed lockstep trajectory outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockstepOutcome {
    /// Number of packed events evaluated (both engines, in lockstep).
    pub events: usize,
    /// Number of transitions both engines committed identically.
    pub committed: usize,
    /// The agreed final marking.
    pub final_marking: u16,
    /// The agreed verdict codeword: `RigVerdict::Pass` on full agreement.
    /// An empty stream yields a vacuous outcome; callers must not treat
    /// `events == 0` as evidence.
    pub verdict: DualRailVerdict,
}

/// Lockstep trajectory replay of one packed OCEL64 event stream across the
/// two dissimilar engines.
///
/// `transitions[i]` is the PN64 transition word (`W-`, `W+`, tid) for
/// event `events[i]`; both engines start from `initial_marking` and must
/// produce identical `(committed, marking)` observations on every
/// transition.
///
/// # Errors
///
/// Returns [`VoterError::StreamLengthMismatch`] when the transition table
/// and the event stream differ in length, and
/// [`VoterError::DissimilarVoterDivergence`] at the first transition where
/// the engines disagree (`Refused(dissimilar_voter_divergence)`).
pub fn lockstep_replay(
    initial_marking: u16,
    invariant_mask: u64,
    transitions: &[u64],
    events: &[u64],
) -> Result<LockstepOutcome, VoterError> {
    if transitions.len() != events.len() {
        return Err(VoterError::StreamLengthMismatch {
            transitions: transitions.len(),
            events: events.len(),
        });
    }
    let mut kernel = BcinrKernel::new(events.first().map_or(0, |&word| ocel64::tick(word)));
    let mut marking_a = initial_marking;
    let mut marking_b = initial_marking;
    let mut committed = 0usize;
    for (step, (&transition, &event)) in transitions.iter().zip(events.iter()).enumerate() {
        let a = pn64_engine_step(marking_a, transition, event, invariant_mask);
        let b = kernel.step(marking_b, transition, event, invariant_mask);
        if a != b {
            return Err(VoterError::DissimilarVoterDivergence {
                step,
                pn_committed: a.committed,
                pn_marking: a.marking,
                bcinr_committed: b.committed,
                bcinr_marking: b.marking,
            });
        }
        committed += usize::from(a.committed);
        marking_a = a.marking;
        marking_b = b.marking;
    }
    Ok(LockstepOutcome {
        events: events.len(),
        committed,
        final_marking: marking_a,
        verdict: DualRailVerdict::encode(RigVerdict::Pass),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic xorshift64* PRNG — fixed seed, reproducible corpus.
    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    /// Naive branched reference of the shared commit law, restated
    /// independently with plain `if` control flow (the sibling `pn64`
    /// differential pattern). On the token-available domain its
    /// removal-then-deposit algebra coincides with the xor form.
    fn reference_step(
        marking: u16,
        transition: u64,
        event: u64,
        invariant_mask: u64,
    ) -> StepOutcome {
        let w_pre = pn64::pre(transition);
        let w_post = pn64::post(transition);
        let verb_ok = ocel64::activity(event) == pn64::tid(transition);
        let token_ok = (marking & w_pre) == w_pre;
        let next = (marking & !w_pre) | w_post;
        let inv_ok = u64::from(next) & (invariant_mask & pn64::MASK16) == 0;
        if verb_ok && token_ok && inv_ok {
            StepOutcome { committed: true, marking: next }
        } else {
            StepOutcome { committed: false, marking }
        }
    }

    #[test]
    fn pn64_engine_matches_admitted_step_branchless_on_hand_trajectory() {
        // A real firing chain through the admitted kernel, stepped in
        // lockstep with the cooperative engine: identical markings.
        let transitions = [
            pn64::pack(0b0001, 0b0001, 0b0010, 0x11, 0),
            pn64::pack(0b0010, 0b0010, 0b0100, 0x22, 0),
            pn64::pack(0b0100, 0b0100, 0b1100, 0x33, 0),
            pn64::pack(0b1100, 0b1000, 0b0001, 0x44, 0),
        ];
        let mut events = Vec::with_capacity(transitions.len());
        let mut tick_value = 0u8;
        for &transition in &transitions {
            events.push(ocel64::pack_word(pn64::tid(transition), tick_value, 0));
            tick_value += 1;
        }
        let mut marking = 0b0001u16;
        for (i, &transition) in transitions.iter().enumerate() {
            let pn_word = pn64::pack(
                marking,
                pn64::pre(transition),
                pn64::post(transition),
                pn64::tid(transition),
                0,
            );
            let after = pn64::step_branchless(pn_word, events[i], 0);
            let step = pn64_engine_step(marking, transition, events[i], 0);
            assert_eq!(pn64::marking(after), step.marking, "step {i}");
            assert!(step.committed, "step {i} must commit");
            marking = step.marking;
        }
        assert_eq!(marking, 0b0101);
    }

    #[test]
    fn both_engines_match_branched_reference_over_structured_corpus() {
        // JUSTIFICATION: the seed literal is a fixed hex constant; the two
        // corpus loops below reuse it for reproducibility.
        let mut rng = Xorshift(0xD15A_11E5_4A1D_07E5);
        let mut marking_a = 0xFFFFu16;
        let mut marking_b = 0xFFFFu16;
        let mut kernel = BcinrKernel::new(0);
        let mut saw_commit = false;
        let mut saw_refusal = false;
        for tick_value in 0..20_000u32 {
            let pre = (rng.next() & 0xFF) as u16;
            let post = (rng.next() & 0xFF) as u16;
            let tid_value = (rng.next() & 0x0F) as u16;
            let activity_value = if rng.next() & 1 == 0 { tid_value } else { tid_value ^ 0x1F };
            let transition = pn64::pack(marking_a, pre, post, tid_value as u8, 0);
            let event = ocel64::pack_word(activity_value as u8, tick_value as u8, 0);
            let expected = reference_step(marking_a, transition, event, 0x0055);
            let a = pn64_engine_step(marking_a, transition, event, 0x0055);
            let b = kernel.step(marking_b, transition, event, 0x0055);
            // Sequential ticks (0..20_000) keep the kernel's tick law
            // satisfied, so all three engines must observe identically.
            assert_eq!(a, expected, "engine A at tick {tick_value}");
            assert_eq!(b, expected, "engine B at tick {tick_value}");
            saw_commit |= a.committed;
            saw_refusal |= !a.committed;
            marking_a = a.marking;
            marking_b = b.marking;
        }
        // The corpus must be live: some commits and some refusals.
        assert!(saw_commit, "VACUOUS: corpus never committed");
        assert!(saw_refusal, "VACUOUS: corpus never refused");
    }

    #[test]
    fn lockstep_clean_generated_stream_agrees_and_commits() {
        // pre = 0 transitions: always token-available, so every
        // verb-matching event commits and the marking accumulates post bits.
        let mut rng = Xorshift(0xC0FF_EE00_BAAD_F00D);
        let mut transitions = Vec::new();
        let mut events = Vec::new();
        for tick_value in 0..64u32 {
            let tid_value = (rng.next() & 0x0F) as u16;
            let post = (rng.next() & 0xFF) as u16;
            transitions.push(pn64::pack(0, 0, post, tid_value as u8, 0));
            events.push(ocel64::pack_word(tid_value as u8, tick_value as u8, 0));
        }
        let outcome = lockstep_replay(0x0001, 0, &transitions, &events);
        let agreed = matches!(
            &outcome,
            Ok(ok)
                if ok.events == 64
                    && ok.committed == 64
                    && ok.verdict.decode() == Ok(RigVerdict::Pass)
        );
        assert!(
            agreed,
            "clean stream must agree with 64 commits and a Pass codeword, got {outcome:?}"
        );
    }

    #[test]
    fn lockstep_empty_stream_is_vacuous_pass_and_mismatch_refuses() {
        let empty: [u64; 0] = [];
        let outcome = lockstep_replay(0b0010, 0, &empty, &empty);
        assert_eq!(
            outcome,
            Ok(LockstepOutcome {
                events: 0,
                committed: 0,
                final_marking: 0b0010,
                verdict: DualRailVerdict::encode(RigVerdict::Pass),
            })
        );

        let one = [ocel64::pack_word(1, 0, 0)];
        let mismatch = lockstep_replay(0, 0, &one, &empty);
        assert_eq!(mismatch, Err(VoterError::StreamLengthMismatch { transitions: 1, events: 0 }));
    }

    #[test]
    fn lockstep_injected_tick_regression_diverges() {
        // pre = 0 transitions commit on verb match; the tick fault makes
        // only the branchless kernel refuse -> divergence at that step.
        let transitions = [
            pn64::pack(0, 0, 0b0010, 0x11, 0),
            pn64::pack(0, 0, 0b0100, 0x22, 0),
            pn64::pack(0, 0, 0b1000, 0x33, 0),
        ];
        let mut events = vec![
            ocel64::pack_word(0x11, 7, 0),
            ocel64::pack_word(0x22, 8, 0),
            ocel64::pack_word(0x33, 8, 0), // rewound: expected 9
        ];
        let replay = lockstep_replay(0b0001, 0, &transitions, &events);
        let diverged = matches!(
            replay,
            Err(VoterError::DissimilarVoterDivergence {
                step: 2,
                pn_committed: true,
                bcinr_committed: false,
                ..
            })
        );
        assert!(diverged, "injected out-of-order tick must diverge at step 2, got {replay:?}");
        // Repairing the stream restores agreement.
        events[2] = ocel64::pack_word(0x33, 9, 0);
        let repaired = lockstep_replay(0b0001, 0, &transitions, &events);
        let agreed = matches!(&repaired, Ok(ok) if ok.committed == 3);
        assert!(agreed, "repaired stream must agree with 3 commits, got {repaired:?}");
    }

    #[test]
    fn lockstep_identical_refusals_agree() {
        // A verb mismatch: both engines must refuse identically and agree.
        let transitions = [pn64::pack(0xFFFF, 0b0001, 0b0010, 0x11, 0)];
        let events = [ocel64::pack_word(0x99, 0, 0)]; // activity != tid
        let outcome = lockstep_replay(0xFFFF, 0, &transitions, &events);
        let agreed = matches!(
            &outcome,
            Ok(ok)
                if ok.committed == 0
                    && ok.final_marking == 0xFFFF
                    && ok.verdict.decode() == Ok(RigVerdict::Pass)
        );
        assert!(agreed, "identical refusals must agree on a Pass codeword, got {outcome:?}");
    }
}
