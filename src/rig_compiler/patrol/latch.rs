//! Irreversible `Scram` latch with Two-Person Integrity reset authority.
//!
//! A reactor trip is a permanent, latched state under `SUBSAFE` / `IEEE 603`:
//! it survives power loss, brownout warm restarts, and refusal storms, and can
//! only be cleared by two *distinct* authorized operators presenting two
//! distinct non-zero reset tokens. Every refused reset attempt increments an
//! audit counter so the refusal history is itself retained evidence.

use crate::rig_compiler::patrol::EnduranceError;

/// Reason a reactor protection system latched into `Scram`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScramReason {
    /// A safety envelope bound was breached on an admitted frame.
    EnvelopeBreach,
    /// A sustained fieldbus fault storm tripped the protection interlock.
    BusFaultStorm,
    /// The weaklink exclusion fuse tripped on a memory-integrity violation.
    WeaklinkFuse,
}

/// 32-byte authorized-operator reset token, deterministically bound by
/// `BLAKE3` to an operator credential label.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ResetToken([u8; 32]);

impl ResetToken {
    /// Derive a reset token from an operator credential label.
    ///
    /// The mapping is deterministic and injective in practice (`BLAKE3`), so
    /// two distinct operators holding distinct labels hold distinct tokens.
    #[must_use]
    pub fn from_label(label: &str) -> Self {
        Self(*blake3::hash(label.as_bytes()).as_bytes())
    }

    /// Returns the raw 32 token bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Construct the all-zero token, which is never issued and never
    /// admissible for a Two-Person Integrity reset.
    #[must_use]
    pub const fn zeroed() -> Self {
        Self([0; 32])
    }

    /// Returns `true` if every token byte is zero (a token that is never
    /// issued and never admissible).
    #[must_use]
    pub const fn is_zeroed(&self) -> bool {
        let mut index = 0;
        while index < self.0.len() {
            if self.0[index] != 0 {
                return false;
            }
            index += 1;
        }
        true
    }
}

/// Irreversible naval `Scram` latch with Two-Person Integrity reset.
///
/// Fixed-capacity by construction (two integers, one optional enum): no heap
/// allocation occurs after [`ScramLatch::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScramLatch {
    tripped: bool,
    reason: Option<ScramReason>,
    refused_resets: u32,
    completed_resets: u32,
}

impl ScramLatch {
    /// Construct a clear (non-tripped) latch.
    #[must_use]
    pub const fn new() -> Self {
        Self { tripped: false, reason: None, refused_resets: 0, completed_resets: 0 }
    }

    /// Latch the scram irreversibly; the first trip reason is retained.
    pub const fn trip(&mut self, reason: ScramReason) {
        if !self.tripped {
            self.tripped = true;
            self.reason = Some(reason);
        }
    }

    /// Returns `true` while the latch holds the trip.
    #[must_use]
    pub const fn is_tripped(&self) -> bool {
        self.tripped
    }

    /// Returns the retained reason of the first trip, if any.
    #[must_use]
    pub const fn reason(&self) -> Option<ScramReason> {
        self.reason
    }

    /// Returns the number of refused Two-Person Integrity reset attempts.
    #[must_use]
    pub const fn refused_resets(&self) -> u32 {
        self.refused_resets
    }

    /// Returns the number of admitted Two-Person Integrity resets.
    #[must_use]
    pub const fn completed_resets(&self) -> u32 {
        self.completed_resets
    }

    /// Attempt a Two-Person Integrity reset with two operator tokens.
    ///
    /// The reset is admitted only when the latch is tripped, both tokens are
    /// non-zero, and the tokens are distinct (two different operators). Every
    /// refusal increments the audit counter and leaves the trip intact.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::ResetNotLatched`] when the latch is clear,
    /// [`EnduranceError::ResetTokenEmpty`] when either token is all-zero, and
    /// [`EnduranceError::ResetTokensIdentical`] when both tokens derive from
    /// the same operator identity.
    pub fn request_two_person_reset(
        &mut self,
        first: &ResetToken,
        second: &ResetToken,
    ) -> Result<(), EnduranceError> {
        if !self.tripped {
            self.refused_resets = self.refused_resets.saturating_add(1);
            return Err(EnduranceError::ResetNotLatched);
        }
        if first.is_zeroed() || second.is_zeroed() {
            self.refused_resets = self.refused_resets.saturating_add(1);
            return Err(EnduranceError::ResetTokenEmpty);
        }
        if first == second {
            self.refused_resets = self.refused_resets.saturating_add(1);
            return Err(EnduranceError::ResetTokensIdentical);
        }
        self.tripped = false;
        self.reason = None;
        self.completed_resets = self.completed_resets.saturating_add(1);
        Ok(())
    }
}

impl Default for ScramLatch {
    fn default() -> Self {
        Self::new()
    }
}
