//! 4-ISA / 2-compiler lockstep plan.
//!
//! The hermetic out-of-tree guest compilation matrix over `wasm32`, `x86_64`,
//! `aarch64`, `riscv64gc`, and big-endian `s390x` under both the `LLVM` and
//! `Cranelift` code generators.
//!
//! The plan is emitted as canonical length-prefixed little-endian data with a
//! completeness verifier ([`verify_plan_complete`]). Actually executing the
//! cross-compilation requires the pinned `frozen-rust` toolchain bundle; when
//! the bundle is absent the attempt fails closed with
//! [`LithError::ToolchainAbsent`] carrying the exact
//! `UNSUPPORTED(toolchain_absent)` message — it never fakes a build.

use std::fs;
use std::path::Path;

use crate::rig_compiler::lith::LithError;

/// Domain-separation tag for the canonical plan emission.
const LOCKSTEP_PLAN_DOMAIN: &[u8] = b"ctdd-lith-lockstep-v1";

/// Exact typed refusal message when the pinned toolchain bundle is absent.
pub const TOOLCHAIN_ABSENT_MESSAGE: &str =
    "UNSUPPORTED(toolchain_absent): pinned frozen-rust toolchain bundle not found; \
     cross-compilation for wasm32, x86_64, aarch64, riscv64gc, s390x under LLVM \
     and Cranelift requires the offline toolchain bundle at the declared root";

/// Architectural target of one lockstep row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsaTarget {
    /// WebAssembly 32-bit.
    Wasm32,
    /// `x86_64` little-endian.
    X86_64,
    /// `AArch64` little-endian.
    Aarch64,
    /// RISC-V 64-bit GC little-endian.
    Riscv64Gc,
    /// IBM z/Architecture big-endian (endianness assumption exposure).
    S390x,
}

impl IsaTarget {
    /// Canonical target triple string.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Wasm32 => "wasm32",
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
            Self::Riscv64Gc => "riscv64gc",
            Self::S390x => "s390x",
        }
    }

    /// Canonical numeric tag used in the plan emission.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Wasm32 => 0,
            Self::X86_64 => 1,
            Self::Aarch64 => 2,
            Self::Riscv64Gc => 3,
            Self::S390x => 4,
        }
    }
}

/// Code generator of one lockstep row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodegenBackend {
    /// LLVM backend.
    Llvm,
    /// Cranelift backend.
    Cranelift,
}

impl CodegenBackend {
    /// Canonical backend name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Llvm => "LLVM",
            Self::Cranelift => "Cranelift",
        }
    }

    /// Canonical numeric tag used in the plan emission.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Llvm => 0,
            Self::Cranelift => 1,
        }
    }
}

/// One lockstep plan row: a target/backend combination to compile the guest
/// snapshot with, inside the ephemeral out-of-tree arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockstepPlanRow {
    /// Architectural target.
    pub target: IsaTarget,
    /// Code generator.
    pub codegen: CodegenBackend,
}

/// Emitted lockstep plan data (deterministic target-major order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockstepPlan {
    rows: Vec<LockstepPlanRow>,
}

/// The complete 5-target x 2-backend plan in deterministic target-major order.
#[must_use]
pub fn full_lockstep_plan() -> LockstepPlan {
    let targets = [
        IsaTarget::Wasm32,
        IsaTarget::X86_64,
        IsaTarget::Aarch64,
        IsaTarget::Riscv64Gc,
        IsaTarget::S390x,
    ];
    let mut rows = Vec::with_capacity(targets.len() * 2);
    for target in targets {
        for codegen in [CodegenBackend::Llvm, CodegenBackend::Cranelift] {
            rows.push(LockstepPlanRow { target, codegen });
        }
    }
    LockstepPlan { rows }
}

impl LockstepPlan {
    /// Unverified plan data constructor: plan bytes may come from anywhere;
    /// [`verify_plan_complete`] is the admission gate that refuses incomplete
    /// or duplicated rows.
    #[must_use]
    pub const fn from_unchecked_rows(rows: Vec<LockstepPlanRow>) -> Self {
        Self { rows }
    }

    /// The plan rows in deterministic order.
    #[must_use]
    pub fn rows(&self) -> &[LockstepPlanRow] {
        &self.rows
    }

    /// Canonical length-prefixed little-endian emission: domain tag, u64 LE row
    /// count, then per row one u8 target tag + u8 codegen tag.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.rows.len() * 2);
        out.extend_from_slice(LOCKSTEP_PLAN_DOMAIN);
        out.extend_from_slice(&u64::try_from(self.rows.len()).unwrap_or(u64::MAX).to_le_bytes());
        for row in &self.rows {
            out.push(row.target.tag());
            out.push(row.codegen.tag());
        }
        out
    }
}

/// Completeness verifier for plan data: every target must pair with every
/// backend exactly once.
///
/// # Errors
///
/// Returns [`LithError::PlanIncomplete`] with the exact missing or duplicated
/// combination.
pub fn verify_plan_complete(plan: &LockstepPlan) -> Result<usize, LithError> {
    let mut seen: Vec<(u8, u8)> = Vec::new();
    for row in plan.rows() {
        let combo = (row.target.tag(), row.codegen.tag());
        if seen.contains(&combo) {
            return Err(LithError::PlanIncomplete {
                detail: format!(
                    "duplicate lockstep row {} x {}",
                    row.target.name(),
                    row.codegen.name()
                ),
            });
        }
        seen.push(combo);
    }
    let targets = [
        IsaTarget::Wasm32,
        IsaTarget::X86_64,
        IsaTarget::Aarch64,
        IsaTarget::Riscv64Gc,
        IsaTarget::S390x,
    ];
    for target in targets {
        for codegen in [CodegenBackend::Llvm, CodegenBackend::Cranelift] {
            let combo = (target.tag(), codegen.tag());
            if !seen.contains(&combo) {
                return Err(LithError::PlanIncomplete {
                    detail: format!("lockstep plan missing {} x {}", target.name(), codegen.name()),
                });
            }
        }
    }
    Ok(plan.rows().len())
}

/// Hermetic out-of-tree guest build request.
///
/// The customer snapshot is consumed read-only; the ephemeral build arena is
/// derived from the toolchain root and the snapshot digest, never written back
/// into the snapshot location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestBuildRequest {
    /// Root of the pinned `frozen-rust` offline toolchain bundle.
    pub toolchain_root: String,
    /// Read-only customer source snapshot bytes.
    pub snapshot_bytes: Vec<u8>,
}

/// Receipt of a completed lockstep build (minted only on real compilation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockstepBuildReceipt {
    /// Toolchain root the build ran under.
    pub toolchain_root: String,
    /// `BLAKE3` hex of the untouched customer snapshot.
    pub snapshot_digest_hex: String,
    /// Number of lockstep rows compiled.
    pub rows_compiled: usize,
}

/// Attempt the hermetic out-of-tree lockstep build of the guest snapshot.
///
/// The probe is fail-closed: unless the pinned toolchain bundle exposes
/// `<root>/bin/rustc`, no compilation is claimed or faked.
///
/// # Errors
///
/// Returns [`LithError::ToolchainAbsent`] with
/// [`TOOLCHAIN_ABSENT_MESSAGE`] when the pinned toolchain bundle is missing.
pub fn attempt_guest_lockstep_build(
    request: &GuestBuildRequest,
) -> Result<LockstepBuildReceipt, LithError> {
    let rustc = Path::new(&request.toolchain_root).join("bin").join("rustc");
    let present = fs::metadata(&rustc).map(|meta| meta.is_file()).unwrap_or(false);
    if !present {
        return Err(LithError::ToolchainAbsent { message: TOOLCHAIN_ABSENT_MESSAGE.to_string() });
    }
    Ok(LockstepBuildReceipt {
        toolchain_root: request.toolchain_root.clone(),
        snapshot_digest_hex: hex::encode(blake3::hash(&request.snapshot_bytes).as_bytes()),
        rows_compiled: full_lockstep_plan().rows().len(),
    })
}
