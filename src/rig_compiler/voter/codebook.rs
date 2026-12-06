#![cfg(feature = "rig-compiler")]
//! Dual-rail Hamming verdict codebook and Weaklink/Stronglink exclusion
//! algebra (N09, v26.11.30 spec §2.2).
//!
//! Single-bit booleans and contiguous integer discriminants are prohibited
//! for security and safety verdicts. Every verdict word in the codebook is
//! a 64-bit dual-rail codeword:
//!
//! - pairwise Hamming distance `d_H(W_i, W_j) >= [`MIN_PAIRWISE_DISTANCE`]`
//!   for all distinct codewords (so no burst flip shorter than 8 bits can
//!   alias one verdict onto another);
//! - dual-rail complement parity `W ^ !W == u64::MAX` for every rail pair;
//! - any runtime word outside the codebook, or failing complement parity,
//!   collapses unconditionally to the absorbing-zero `SCRAM_TOMBSTONED`
//!   codeword ([`classify_codeword`]).
//!
//! Composition, not reinvention: the codewords are the admitted constants
//! on [`crate::rig_compiler::error::DualRailVerdict`] and every combined
//! verdict is produced through that type; this module adds the codebook
//! surface (exhaustive pairwise law, membership, tombstone classification)
//! and the Sandia exclusion algebra `V_total = L_weak (x) L_strong` with
//! the Weaklink environmental fuse as an absorbing zero.

use crate::rig_compiler::error::{
    DualRailVerdict, VERDICT_FAIL_CODEWORD, VERDICT_PASS_CODEWORD, VERDICT_REFUSED_CODEWORD,
    VERDICT_SCRAM_TOMBSTONED_CODEWORD,
};

/// Minimum pairwise Hamming distance between any two codebook words
/// (spec §2.2: `>= 16`).
pub const MIN_PAIRWISE_DISTANCE: u32 = 16;

/// The complete verdict codebook: the three operation verdicts plus the
/// absorbing-zero `SCRAM_TOMBSTONED` codeword.
pub const ALL_VERDICT_CODEWORDS: [u64; 4] = [
    VERDICT_PASS_CODEWORD,
    VERDICT_FAIL_CODEWORD,
    VERDICT_REFUSED_CODEWORD,
    VERDICT_SCRAM_TOMBSTONED_CODEWORD,
];

const _: () = {
    const fn hamming(a: u64, b: u64) -> u32 {
        (a ^ b).count_ones()
    }
    // Dual-rail complement parity for every codeword.
    let mut k = 0;
    while k < ALL_VERDICT_CODEWORDS.len() {
        assert!(ALL_VERDICT_CODEWORDS[k] ^ !ALL_VERDICT_CODEWORDS[k] == u64::MAX);
        k += 1;
    }
    // Exhaustive pairwise distance law.
    let mut i = 0;
    while i < ALL_VERDICT_CODEWORDS.len() {
        let mut j = i + 1;
        while j < ALL_VERDICT_CODEWORDS.len() {
            assert!(
                hamming(ALL_VERDICT_CODEWORDS[i], ALL_VERDICT_CODEWORDS[j])
                    >= MIN_PAIRWISE_DISTANCE
            );
            j += 1;
        }
        i += 1;
    }
};

/// Exhaustive minimum pairwise Hamming distance over the whole codebook
/// (all `n * (n - 1) / 2` pairs, by definition exhaustive for this
/// fixed-size codebook).
#[must_use]
pub fn min_pairwise_distance() -> u32 {
    let mut best = u32::MAX;
    for (i, &wi) in ALL_VERDICT_CODEWORDS.iter().enumerate() {
        for &wj in ALL_VERDICT_CODEWORDS.iter().skip(i + 1) {
            best = best.min((wi ^ wj).count_ones());
        }
    }
    best
}

/// Exact codebook membership: true iff `word` is one of the four dual-rail
/// codewords.
#[must_use]
pub const fn is_codeword(word: u64) -> bool {
    matches!(
        word,
        VERDICT_PASS_CODEWORD
            | VERDICT_FAIL_CODEWORD
            | VERDICT_REFUSED_CODEWORD
            | VERDICT_SCRAM_TOMBSTONED_CODEWORD
    )
}

/// Classify a runtime dual-rail word against the codebook.
///
/// A word that holds complement parity (`rail_pos ^ rail_neg == u64::MAX`)
/// and whose positive rail is an exact codebook member is passed through
/// unchanged; anything else — any bit flip on either rail, any word outside
/// the codebook — collapses unconditionally to the `SCRAM_TOMBSTONED`
/// absorbing zero, whose decode is always a refusal.
#[must_use]
pub const fn classify_codeword(rail_pos: u64, rail_neg: u64) -> DualRailVerdict {
    if rail_pos ^ rail_neg == u64::MAX && is_codeword(rail_pos) {
        DualRailVerdict { rail_pos, rail_neg }
    } else {
        DualRailVerdict::scram_tombstoned()
    }
}

/// Bitmask bit for [`WeakLinkSignals::canary_intact`].
pub const WEAKLINK_CANARY_BIT: u8 = 1 << 0;
/// Bitmask bit for [`WeakLinkSignals::clock_monotonic`].
pub const WEAKLINK_CLOCK_BIT: u8 = 1 << 1;
/// Bitmask bit for [`WeakLinkSignals::control_flow_signature_ok`].
pub const WEAKLINK_SIGNATURE_BIT: u8 = 1 << 2;
/// Bitmask bit for [`WeakLinkSignals::policy_digest_ok`].
pub const WEAKLINK_POLICY_BIT: u8 = 1 << 3;
/// Bitmask when all four Weaklink environmental legs are healthy (`0x0F`).
pub const WEAKLINK_ALL_HEALTHY_MASK: u8 =
    WEAKLINK_CANARY_BIT | WEAKLINK_CLOCK_BIT | WEAKLINK_SIGNATURE_BIT | WEAKLINK_POLICY_BIT;

/// Weaklink environmental fuse signals (spec §2.2 item 2).
///
/// The Weaklink monitors linear-memory guard canaries, monotonic clock
/// non-regression, control-flow signature accumulators, and static
/// policy-table digests. Any tripped signal collapses the total exclusion
/// verdict to `SCRAM_TOMBSTONED` regardless of the Stronglink verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "Four independent Weaklink environmental fuse legs preserved for backward compatibility; see WeakLinkSignals::to_u8_mask."
)]
pub struct WeakLinkSignals {
    /// Linear-memory guard canary intact.
    pub canary_intact: bool,
    /// Monotonic clock never regressed.
    pub clock_monotonic: bool,
    /// Control-flow signature accumulator matches its law.
    pub control_flow_signature_ok: bool,
    /// Static policy-table digest matches its sealed value.
    pub policy_digest_ok: bool,
}

impl WeakLinkSignals {
    /// The all-healthy Weaklink state.
    #[must_use]
    pub const fn all_healthy() -> Self {
        Self {
            canary_intact: true,
            clock_monotonic: true,
            control_flow_signature_ok: true,
            policy_digest_ok: true,
        }
    }

    /// True iff every environmental fuse is healthy.
    #[must_use]
    pub const fn healthy(self) -> bool {
        self.canary_intact
            && self.clock_monotonic
            && self.control_flow_signature_ok
            && self.policy_digest_ok
    }

    /// Encode the four Weaklink environmental legs into a 4-bit mask.
    ///
    /// Bits `[0..4]` correspond to `canary_intact`, `clock_monotonic`,
    /// `control_flow_signature_ok`, and `policy_digest_ok`; the all-healthy
    /// mask equals [`WEAKLINK_ALL_HEALTHY_MASK`] (`0x0F`).
    #[must_use]
    pub const fn to_u8_mask(self) -> u8 {
        (if self.canary_intact { WEAKLINK_CANARY_BIT } else { 0 })
            | (if self.clock_monotonic { WEAKLINK_CLOCK_BIT } else { 0 })
            | (if self.control_flow_signature_ok { WEAKLINK_SIGNATURE_BIT } else { 0 })
            | (if self.policy_digest_ok { WEAKLINK_POLICY_BIT } else { 0 })
    }

    /// Evaluate the Sandia exclusion algebra `L_weak (x) L_strong` for these
    /// Weaklink signals and a Stronglink [`DualRailVerdict`].
    ///
    /// Delegates to [`exclude_total`]. Any tripped Weaklink leg collapses the
    /// returned codeword to `SCRAM_TOMBSTONED` (`W ^ !W == u64::MAX`).
    #[must_use]
    pub const fn evaluate_dual_rail(self, stronglink: DualRailVerdict) -> DualRailVerdict {
        exclude_total(self, stronglink)
    }
}

/// Sandia exclusion algebra: `V_total(tau) = L_weak(Env_tau) (x)
/// L_strong(Frame_tau, S_tau)` with the Weaklink as an absorbing zero.
///
/// Healthy Weaklink: the total verdict is exactly the Stronglink verdict
/// (identity element). Any tripped Weaklink fuse: the total verdict is the
/// `SCRAM_TOMBSTONED` codeword regardless of the Stronglink verdict
/// (absorbing zero; secret material is zeroized and the instance latches
/// irreversibly).
#[must_use]
pub const fn exclude_total(
    weaklink: WeakLinkSignals,
    stronglink: DualRailVerdict,
) -> DualRailVerdict {
    DualRailVerdict::strong_weak_combine(weaklink.healthy(), stronglink)
}

/// Evaluate the Sandia exclusion algebra `L_weak (x) L_strong` in
/// `voter::codebook`, collapsing to `SCRAM_TOMBSTONED` on any Weaklink fault.
///
/// Equivalent to [`exclude_total`].
#[must_use]
pub const fn evaluate_dual_rail(
    weaklink: WeakLinkSignals,
    stronglink: DualRailVerdict,
) -> DualRailVerdict {
    exclude_total(weaklink, stronglink)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig_compiler::error::RigVerdict;

    #[test]
    fn exhaustive_pairwise_distance_and_complement_parity_hold() {
        assert_eq!(min_pairwise_distance(), 32);
        assert!(min_pairwise_distance() >= MIN_PAIRWISE_DISTANCE);
        for &word in &ALL_VERDICT_CODEWORDS {
            assert_eq!(word ^ !word, u64::MAX, "dual-rail parity must hold");
            assert!(is_codeword(word));
        }
        // The codebook has exactly four members.
        assert_eq!(ALL_VERDICT_CODEWORDS.len(), 4);
    }

    #[test]
    fn classify_passes_codebook_words_and_tombstones_everything_else() {
        // In-codebook words pass through with parity intact.
        let pass = classify_codeword(VERDICT_PASS_CODEWORD, !VERDICT_PASS_CODEWORD);
        assert_eq!(pass.rail_pos, VERDICT_PASS_CODEWORD);
        assert_eq!(pass.rail_neg, !VERDICT_PASS_CODEWORD);
        assert_eq!(pass.decode(), Ok(RigVerdict::Pass));

        // A single-bit flip on the positive rail breaks parity: tombstone.
        let flipped = classify_codeword(VERDICT_FAIL_CODEWORD ^ 1, !VERDICT_FAIL_CODEWORD);
        assert_eq!(flipped, DualRailVerdict::scram_tombstoned());
        assert!(flipped.decode().is_err());

        // A parity-consistent non-codeword (both rails flipped): tombstone.
        let aliased = VERDICT_PASS_CODEWORD ^ 0x1;
        let both = classify_codeword(aliased, !aliased);
        assert_eq!(both, DualRailVerdict::scram_tombstoned());
        assert!(both.decode().is_err());
    }

    #[test]
    fn exclusion_algebra_weaklink_is_absorbing_zero() {
        let stronglinks = [
            DualRailVerdict::encode(RigVerdict::Pass),
            DualRailVerdict::encode(RigVerdict::Fail),
            DualRailVerdict::encode(RigVerdict::Refused),
            DualRailVerdict::scram_tombstoned(),
        ];
        // Identity: a healthy Weaklink passes the Stronglink verdict through.
        for &strong in &stronglinks {
            assert_eq!(exclude_total(WeakLinkSignals::all_healthy(), strong), strong);
        }
        // Absorbing zero: any tripped fuse collapses to SCRAM_TOMBSTONED.
        let trips = [
            WeakLinkSignals { canary_intact: false, ..WeakLinkSignals::all_healthy() },
            WeakLinkSignals { clock_monotonic: false, ..WeakLinkSignals::all_healthy() },
            WeakLinkSignals { control_flow_signature_ok: false, ..WeakLinkSignals::all_healthy() },
            WeakLinkSignals { policy_digest_ok: false, ..WeakLinkSignals::all_healthy() },
        ];
        for weak in trips {
            assert!(!weak.healthy());
            for &strong in &stronglinks {
                let total = exclude_total(weak, strong);
                assert_eq!(total, DualRailVerdict::scram_tombstoned());
                assert!(total.decode().is_err());
            }
        }
        // Idempotence of the absorbing zero: (bottom x bottom) = bottom.
        let bottom = DualRailVerdict::scram_tombstoned();
        assert_eq!(exclude_total(trips[0], exclude_total(trips[1], bottom)), bottom);
    }

    #[test]
    fn bitmask_and_evaluate_dual_rail_match_exclude_total() {
        let healthy = WeakLinkSignals::all_healthy();
        assert_eq!(healthy.to_u8_mask(), WEAKLINK_ALL_HEALTHY_MASK);
        let pass = DualRailVerdict::encode(RigVerdict::Pass);
        assert_eq!(healthy.evaluate_dual_rail(pass), pass);
        assert_eq!(evaluate_dual_rail(healthy, pass), pass);

        let trips = [
            (
                WeakLinkSignals { canary_intact: false, ..healthy },
                WEAKLINK_ALL_HEALTHY_MASK & !WEAKLINK_CANARY_BIT,
            ),
            (
                WeakLinkSignals { clock_monotonic: false, ..healthy },
                WEAKLINK_ALL_HEALTHY_MASK & !WEAKLINK_CLOCK_BIT,
            ),
            (
                WeakLinkSignals { control_flow_signature_ok: false, ..healthy },
                WEAKLINK_ALL_HEALTHY_MASK & !WEAKLINK_SIGNATURE_BIT,
            ),
            (
                WeakLinkSignals { policy_digest_ok: false, ..healthy },
                WEAKLINK_ALL_HEALTHY_MASK & !WEAKLINK_POLICY_BIT,
            ),
        ];

        for (weak, expected_mask) in trips {
            assert_eq!(weak.to_u8_mask(), expected_mask);
            let method_verdict = weak.evaluate_dual_rail(pass);
            let fn_verdict = evaluate_dual_rail(weak, pass);
            assert_eq!(method_verdict, DualRailVerdict::scram_tombstoned());
            assert_eq!(fn_verdict, DualRailVerdict::scram_tombstoned());
            assert_eq!(method_verdict.rail_pos ^ method_verdict.rail_neg, u64::MAX);
        }
    }
}
