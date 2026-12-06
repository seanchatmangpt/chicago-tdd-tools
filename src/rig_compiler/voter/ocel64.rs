#![cfg(feature = "rig-compiler")]
//! OCEL64 packed event words (v26.11.30 spec §2.3, court N14).
//!
//! Word layout (little-endian bit fields), one `u64` per event:
//! - bits `[7:0]`  : activity identifier (the PN64 verb gate reads exactly
//!   `ocel & 0xFF`, so this layout is directly consumable by
//!   [`crate::conformance::pn64::step_branchless`]);
//! - bits `[15:8]` : strictly sequential tick `E_tau = E_{tau-1} + 1`;
//! - bits `[63:16]`: payload (source/target/object words; the top 16 bits
//!   of a full `u64` payload are outside the field and are dropped by
//!   [`pack_word`]).
//!
//! The strictly sequential tick law is a stream invariant: across a packed
//! stream the tick byte must advance by exactly one per event (mod 256).
//! Any out-of-order tick — regression or forward jump — is a typed
//! refusal ([`VoterError::TickOrderViolation`], `CTDD-VOTER-001`).
//!
//! Note on siblings: the observability bridge
//! `src/observability/ocel/ocel64_bridge.rs` carries the richer strata
//! OCEL64 layout with the activity in bits `[15:0]` and no tick law. This
//! voter-plane layout is the spec §2.3 8-bit-tick law and is deliberately
//! independent of that string-keyed bridge.

use crate::rig_compiler::voter::VoterError;

/// 8-bit field mask (activity, tick).
pub const ACTIVITY_MASK: u64 = 0xFF;
/// 8-bit field mask for the tick byte.
pub const TICK_MASK: u64 = 0xFF;
/// Tick field low bit position.
pub const TICK_SHIFT: u32 = 8;
/// Payload field low bit position.
pub const PAYLOAD_SHIFT: u32 = 16;
/// Payload field mask: bits `[63:16]` of the word, i.e. the low 48 bits of
/// a payload value.
pub const PAYLOAD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// Pack one OCEL64 event word: activity in `[7:0]`, tick in `[15:8]`,
/// payload in `[63:16]`.
///
/// Payload bits above bit 47 are outside the field and are dropped
/// (callers treat that as their own field-width invariant).
#[inline]
#[must_use]
pub const fn pack_word(activity: u8, tick: u8, payload: u64) -> u64 {
    // JUSTIFICATION: `From<u8>` is not const-stable on the pinned
    // toolchain; the widening casts are field placement (same idiom as
    // `pn64::pack`) and can never truncate.
    #[allow(clippy::cast_lossless)]
    {
        (activity as u64) & ACTIVITY_MASK
            | ((tick as u64) & TICK_MASK) << TICK_SHIFT
            | (payload & PAYLOAD_MASK) << PAYLOAD_SHIFT
    }
}

/// Extract the activity identifier from bits `[7:0]`.
#[inline]
#[must_use]
pub const fn activity(word: u64) -> u8 {
    // JUSTIFICATION: the field is 8 bits wide ([7:0]); the narrowing cast
    // is the field extraction itself (same idiom as `pn64::tid`).
    {
        #[allow(clippy::cast_possible_truncation)]
        let a = (word & ACTIVITY_MASK) as u8;
        a
    }
}

/// Extract the sequential tick from bits `[15:8]`.
#[inline]
#[must_use]
pub const fn tick(word: u64) -> u8 {
    // JUSTIFICATION: the field is 8 bits wide ([15:8]); the narrowing cast
    // is the field extraction itself.
    {
        #[allow(clippy::cast_possible_truncation)]
        let t = ((word >> TICK_SHIFT) & TICK_MASK) as u8;
        t
    }
}

/// Extract the payload from bits `[63:16]`.
#[inline]
#[must_use]
pub const fn payload(word: u64) -> u64 {
    word >> PAYLOAD_SHIFT
}

/// Validate the strictly sequential tick law over a packed stream: the tick
/// byte must advance by exactly one per event (mod 256). The empty stream
/// and the single-event stream are trivially sequential.
///
/// # Errors
///
/// Returns [`VoterError::TickOrderViolation`] naming the first offending
/// event index, the expected tick (`previous + 1`), and the found tick.
pub fn validate_sequence(words: &[u64]) -> Result<(), VoterError> {
    for (index, pair) in words.windows(2).enumerate() {
        let (prev, found) = (tick(pair[0]), tick(pair[1]));
        let expected = prev.wrapping_add(1);
        if found != expected {
            return Err(VoterError::TickOrderViolation { index: index + 1, expected, found });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_extract_roundtrip_and_field_truncation() {
        let word = pack_word(0x2A, 0x51, 0x0000_0000_0000_BEEF);
        assert_eq!(activity(word), 0x2A);
        assert_eq!(tick(word), 0x51);
        assert_eq!(payload(word), 0x0000_0000_0000_BEEF);
        assert_eq!(word, 0x0000_0000_0000_BEEF_51_2A);

        // Payload bits above bit 47 are outside the field: dropped.
        let truncated = pack_word(0x01, 0x02, 0x0001_0000_0000_0001);
        assert_eq!(payload(truncated), 0x0000_0000_0000_0001);
    }

    #[test]
    fn clean_sequential_streams_validate() {
        let empty: [u64; 0] = [];
        assert!(validate_sequence(&empty).is_ok());
        let single = [pack_word(0x11, 0xE7, 0)];
        assert!(validate_sequence(&single).is_ok());
        let stream: Vec<u64> =
            (0..=255u16).map(|t| pack_word(0x10, t as u8, u64::from(t))).collect();
        // Full 256-event run including the 255 -> 0 wrap is sequential.
        assert!(validate_sequence(&stream).is_ok());
    }

    #[test]
    fn out_of_order_ticks_are_typed_refusals() {
        let regression = [
            pack_word(0x11, 0, 0),
            pack_word(0x11, 1, 0),
            pack_word(0x11, 0, 0), // rewound: expected 2, found 0
        ];
        let refused = matches!(
            validate_sequence(&regression),
            Err(VoterError::TickOrderViolation { index: 2, expected: 2, found: 0 })
        );
        assert!(refused, "rewound tick must refuse with index=2 expected=2 found=0");

        let jump = [pack_word(0x22, 40, 0), pack_word(0x22, 43, 0)];
        let refused = matches!(
            validate_sequence(&jump),
            Err(VoterError::TickOrderViolation { index: 1, expected: 41, found: 43 })
        );
        assert!(refused, "forward-jump tick must refuse with index=1 expected=41 found=43");
    }
}
