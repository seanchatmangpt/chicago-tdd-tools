#![cfg(feature = "rig-compiler")]
//! Bytecode-level WebAssembly 1.0 mutation saboteur for positive controls.
//!
//! Parses a WebAssembly binary by decoding section headers and walking
//! instruction streams inside the Code section (`0x0A`) with full immediate
//! skipping so that only true comparison, quorum/interlock mask, and mask
//! constant target bytes are mutated—never `f64.const` / `f32.const` payloads,
//! LEB128 constants, or `memarg` fields.
//!
//! Mutants are derived data: the declared family is scanned out of the SUT
//! image deterministically, never hand-picked. Every mutation is applied to an
//! ephemeral in-memory copy of the image; the caller's byte slice and the SUT
//! on disk are never touched. A family the guest format cannot express yields
//! a typed [`MutantFamilyStatus::Unsupported`] receipt, never a silent empty
//! list.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::rig_compiler::error::RigError;

/// Canonical WebAssembly 1.0 binary magic (`\0asm`) and version (`1`).
const WASM_HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

/// WebAssembly Code section identifier (`0x0A`).
const WASM_SECTION_CODE: u8 = 0x0A;

/// Maximum valid WebAssembly section identifier handled by the parser (`DataCount = 12`).
const MAX_WASM_SECTION_ID: u8 = 12;

/// Upper bound on total bytes held by the mutant set (image copies).
const MAX_MUTANT_COPY_BYTES: usize = 256 * 1024 * 1024;

/// `i32.and` opcode: bitwise quorum/interlock mask conjunction.
const OP_I32_AND: u8 = 0x71;

/// `i32.or` opcode: bitwise quorum/interlock mask disjunction.
const OP_I32_OR: u8 = 0x72;

/// `i64.and` opcode: 64-bit bitwise quorum/interlock mask conjunction.
const OP_I64_AND: u8 = 0x83;

/// `i64.or` opcode: 64-bit bitwise quorum/interlock mask disjunction.
const OP_I64_OR: u8 = 0x84;

/// `i32.const` opcode whose single-byte immediate may seed a mask-zeroing site.
const OP_I32_CONST: u8 = 0x41;

/// `i64.const` opcode whose single-byte immediate may seed a mask-zeroing site.
const OP_I64_CONST: u8 = 0x42;

/// Single-site bytecode mutant generated from an input WebAssembly module.
///
/// For comparison/mask opcode flips, `original_op` and `mutated_op` carry the
/// opcode bytes. For constant mask zeroing, they carry the original nonzero
/// `i32.const` immediate byte and its zeroed replacement (`0x00`) instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmMutant {
    /// Deterministic mutant identifier (`wasm-mut-NNNN`).
    pub mutant_id: String,
    /// Byte offset of the mutated opcode (or mask immediate) within the WebAssembly binary.
    pub byte_offset: usize,
    /// Original opcode or mask-immediate byte prior to mutation.
    pub original_op: u8,
    /// Replacement opcode or mask-immediate byte written at `byte_offset`.
    pub mutated_op: u8,
    /// Hex-encoded `BLAKE3` digest of `mutated_wasm_bytes`.
    pub digest_hex: String,
    /// Full mutated WebAssembly binary bytes.
    #[serde(default)]
    pub mutated_wasm_bytes: Vec<u8>,
}

/// Declared mutant family taxonomy derived from the SUT image by scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MutantFamily {
    /// Comparison opcode inversion (`<` ↔ `>`, `<=` ↔ `>=`, `==` ↔ `!=`)
    /// across `i32`, `f32`, and `f64`, including the unsigned bounds-check class.
    ComparisonInversion,
    /// Quorum/interlock mask mutation (`i32.and` ↔ `i32.or`, nonzero single-byte
    /// mask constant zeroing).
    QuorumInterlockMask,
    /// Digest-verification call and bounds-check guard elision (no-op replacement).
    GuardElision,
    /// Atomic memory-ordering downgrade or volatile marker stripping.
    AtomicOrderingDowngrade,
}

/// Scan-derived status of one declared mutant family for one SUT image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MutantFamilyStatus {
    /// The image expresses this family; `mutant_count` deterministic sites
    /// were derived from the image itself.
    Generated {
        /// Number of deterministic mutant sites in this family.
        mutant_count: usize,
    },
    /// The image or the WebAssembly 1.0 guest format cannot express this
    /// family. The typed reason states exactly what the scan found, so the
    /// absence is never silent.
    Unsupported {
        /// Scan-derived explanation of why the family is empty for this image.
        reason: String,
    },
}

/// Typed receipt pairing one declared [`MutantFamily`] with its scan-derived status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutantFamilyReceipt {
    /// The declared family this receipt describes.
    pub family: MutantFamily,
    /// Whether the family generated mutants for this image or is typed-unsupported.
    pub status: MutantFamilyStatus,
}

/// Candidate mutation location discovered inside a Code section body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MutationSite {
    byte_offset: usize,
    original_op: u8,
    mutated_op: u8,
    kind: MutationKind,
}

/// Classification of a mutation site used to split the family receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MutationKind {
    /// Pure comparison opcode inversion (`==`/`!=`, `<`/`>`, `<=`/`>=`).
    ComparisonFlip,
    /// Quorum/interlock mask opcode flip (`i32.and` ↔ `i32.or`).
    MaskFlip,
    /// Nonzero single-byte `i32.const` mask immediate zeroed in place.
    MaskZeroing,
}

/// Full scan of one WebAssembly module's mutable surface.
struct ModuleScan {
    /// All mutation sites in ascending `byte_offset` order.
    sites: Vec<MutationSite>,
    /// Number of `call` (0x10) opcodes found in Code section bodies.
    call_site_count: usize,
}

/// Generate single-site mutants from a WebAssembly 1.0 binary.
///
/// Decodes all WebAssembly sections, locates the Code section (`0x0A`), parses
/// every function body and local declaration header, and walks the instruction
/// stream while skipping all instruction immediates so only genuine comparison
/// opcodes (`i32.eq`/`i32.ne`, signed and unsigned relational pairs, `f32` and
/// `f64` relational pairs), quorum/interlock mask opcodes (`i32.and` ↔
/// `i32.or`), and nonzero single-byte mask constants feeding them are mutated.
/// Every mutant is produced on an ephemeral in-memory copy of `wasm_bytes`;
/// the input slice is never modified.
///
/// Returns an empty vector when `max_mutants == 0` or when a valid WebAssembly
/// binary contains no target opcodes.
///
/// # Errors
///
/// Returns [`RigError::WasmBinaryInvalid`] if `wasm_bytes` fails WebAssembly 1.0
/// header validation, contains truncated or overlong LEB128 fields, has a
/// missing or empty Code section (`0x0A`), contains malformed instructions, or
/// lacks a matching `end` (`0x0B`) terminator for any function body.
pub fn mutate_wasm_opcodes(
    wasm_bytes: &[u8],
    max_mutants: usize,
) -> Result<Vec<WasmMutant>, RigError> {
    let scan = scan_wasm_module(wasm_bytes)?;
    if max_mutants == 0 || scan.sites.is_empty() {
        return Ok(Vec::new());
    }

    // Each mutant owns a full copy of the image; bound total amplification so
    // a caller-supplied `max_mutants` cannot demand unbounded memory.
    let byte_budget_cap = MAX_MUTANT_COPY_BYTES / wasm_bytes.len().max(1);
    if byte_budget_cap == 0 {
        return Err(RigError::WasmBinaryInvalid(format!(
            "WASM image of {} bytes exceeds the {MAX_MUTANT_COPY_BYTES}-byte mutant copy budget",
            wasm_bytes.len()
        )));
    }
    let limit = scan.sites.len().min(max_mutants).min(byte_budget_cap);
    let mut mutants = Vec::with_capacity(limit);

    for (idx, site) in scan.sites.into_iter().take(limit).enumerate() {
        let mut mutated_wasm_bytes = wasm_bytes.to_vec();
        let target = mutated_wasm_bytes.get_mut(site.byte_offset).ok_or_else(|| {
            RigError::WasmBinaryInvalid(format!(
                "mutation offset {} out of bounds for binary length {}",
                site.byte_offset,
                wasm_bytes.len()
            ))
        })?;
        *target = site.mutated_op;

        let digest_hex = hex::encode(blake3::hash(&mutated_wasm_bytes).as_bytes());
        let mutant_id = format!("wasm-mut-{:04}", idx + 1);
        mutants.push(WasmMutant {
            mutant_id,
            byte_offset: site.byte_offset,
            original_op: site.original_op,
            mutated_op: site.mutated_op,
            digest_hex,
            mutated_wasm_bytes,
        });
    }

    Ok(mutants)
}

/// Derive the declared mutant family receipts for one WebAssembly 1.0 image.
///
/// The receipts are computed by the same deterministic scan that feeds
/// [`mutate_wasm_opcodes`], in the fixed declared family order
/// (`ComparisonInversion`, `QuorumInterlockMask`, `GuardElision`,
/// `AtomicOrderingDowngrade`). A family with zero expressible sites yields a
/// typed [`MutantFamilyStatus::Unsupported`] receipt naming what the scan
/// found—never a silent empty list.
///
/// # Errors
///
/// Returns [`RigError::WasmBinaryInvalid`] if `wasm_bytes` fails WebAssembly 1.0
/// structural validation (header, sections, function bodies, or `end`
/// terminators) exactly as [`mutate_wasm_opcodes`] does.
pub fn mutant_family_receipts(wasm_bytes: &[u8]) -> Result<Vec<MutantFamilyReceipt>, RigError> {
    let scan = scan_wasm_module(wasm_bytes)?;

    let comparison_count = scan
        .sites
        .iter()
        .filter(|site| site.kind == MutationKind::ComparisonFlip)
        .count();
    let mask_flip_count =
        scan.sites.iter().filter(|site| site.kind == MutationKind::MaskFlip).count();
    let mask_zero_count =
        scan.sites.iter().filter(|site| site.kind == MutationKind::MaskZeroing).count();
    let mask_count = mask_flip_count.saturating_add(mask_zero_count);

    let comparison_status = if comparison_count > 0 {
        MutantFamilyStatus::Generated { mutant_count: comparison_count }
    } else {
        MutantFamilyStatus::Unsupported {
            reason: "module expresses no comparison opcodes eligible for inversion".to_string(),
        }
    };

    let mask_status = if mask_count > 0 {
        MutantFamilyStatus::Generated { mutant_count: mask_count }
    } else {
        MutantFamilyStatus::Unsupported {
            reason: "module contains no `i32.and`/`i32.or`/`i32.xor` or \
                     `i64.and`/`i64.or`/`i64.xor` quorum or interlock mask opcodes \
                     and no nonzero single-byte `i32.const`/`i64.const` mask \
                     constants feeding them; WebAssembly 1.0 expresses quorum masks \
                     only through these opcodes"
                .to_string(),
        }
    };

    let elision_reason = if scan.call_site_count == 0 {
        "module contains zero `call` opcodes: no imported digest-verification call \
         sites exist to elide, and in-place elision of if-guarded comparisons is \
         inexpressible in WebAssembly 1.0 because no zero-immediate opcode shares \
         the comparison stack signature"
            .to_string()
    } else {
        format!(
            "module contains {call_count} `call` site(s); in-place call elision \
             requires call-result type knowledge and code relocation, which the \
             fixed-width WebAssembly 1.0 mutant lattice forbids",
            call_count = scan.call_site_count
        )
    };

    let receipts = vec![
        MutantFamilyReceipt {
            family: MutantFamily::ComparisonInversion,
            status: comparison_status,
        },
        MutantFamilyReceipt { family: MutantFamily::QuorumInterlockMask, status: mask_status },
        MutantFamilyReceipt {
            family: MutantFamily::GuardElision,
            status: MutantFamilyStatus::Unsupported { reason: elision_reason },
        },
        MutantFamilyReceipt {
            family: MutantFamily::AtomicOrderingDowngrade,
            status: MutantFamilyStatus::Unsupported {
                reason: "WebAssembly 1.0 core bytecode carries no threads-proposal \
                         atomic opcodes (0xFE prefix) and no volatile memory markers \
                         to strip; load/store align hints are advisory metadata, not \
                         ordering semantics"
                    .to_string(),
            },
        },
    ];

    Ok(receipts)
}

/// Validate the WebAssembly binary structure and scan every mutable site.
fn scan_wasm_module(wasm_bytes: &[u8]) -> Result<ModuleScan, RigError> {
    if wasm_bytes.len() < WASM_HEADER.len() || wasm_bytes[..WASM_HEADER.len()] != WASM_HEADER {
        return Err(RigError::WasmBinaryInvalid(
            "invalid WebAssembly header: expected `\\0asm` version 1".to_string(),
        ));
    }

    let mut pos = WASM_HEADER.len();
    let total_len = wasm_bytes.len();
    let mut saw_code_section = false;
    let mut scan = ModuleScan { sites: Vec::new(), call_site_count: 0 };

    while pos < total_len {
        let section_id = read_byte(wasm_bytes, &mut pos, total_len)?;
        if section_id > MAX_WASM_SECTION_ID {
            return Err(RigError::WasmBinaryInvalid(format!(
                "unsupported WebAssembly section id 0x{section_id:02X} at offset {}",
                pos.saturating_sub(1)
            )));
        }

        let section_len = read_u32_leb128(wasm_bytes, &mut pos, total_len)?;
        let section_len_usize = usize::try_from(section_len).map_err(|_| {
            RigError::WasmBinaryInvalid("WASM section length exceeds platform usize".to_string())
        })?;
        let section_end = pos.checked_add(section_len_usize).ok_or_else(|| {
            RigError::WasmBinaryInvalid("WASM section length arithmetic overflow".to_string())
        })?;
        if section_end > total_len {
            return Err(RigError::WasmBinaryInvalid(format!(
                "truncated WASM section 0x{section_id:02X}: ends at {section_end} > {total_len}"
            )));
        }

        if section_id == WASM_SECTION_CODE {
            if saw_code_section {
                return Err(RigError::WasmBinaryInvalid(
                    "duplicate WASM Code section (0x0A)".to_string(),
                ));
            }
            saw_code_section = true;
            parse_code_section(wasm_bytes, pos, section_end, &mut scan)?;
        }

        pos = section_end;
    }

    if !saw_code_section {
        return Err(RigError::WasmBinaryInvalid("missing WASM Code section (0x0A)".to_string()));
    }

    scan.sites.sort_by_key(|site| site.byte_offset);
    scan.sites.dedup_by_key(|site| site.byte_offset);

    Ok(scan)
}

/// Parse the WebAssembly Code section (`0x0A`) and scan every function body.
fn parse_code_section(
    bytes: &[u8],
    sec_start: usize,
    sec_end: usize,
    scan: &mut ModuleScan,
) -> Result<(), RigError> {
    let mut cursor = sec_start;
    let body_count = read_u32_leb128(bytes, &mut cursor, sec_end)?;
    if body_count == 0 {
        return Err(RigError::WasmBinaryInvalid(
            "WASM Code section contains zero function bodies".to_string(),
        ));
    }

    for body_idx in 0..body_count {
        let body_size = read_u32_leb128(bytes, &mut cursor, sec_end)?;
        let body_size_usize = usize::try_from(body_size).map_err(|_| {
            RigError::WasmBinaryInvalid("WASM body size exceeds platform usize".to_string())
        })?;
        let body_end = cursor.checked_add(body_size_usize).ok_or_else(|| {
            RigError::WasmBinaryInvalid("WASM body size arithmetic overflow".to_string())
        })?;
        if body_end > sec_end {
            return Err(RigError::WasmBinaryInvalid(format!(
                "truncated WASM function body #{body_idx}: ends at {body_end} > {sec_end}"
            )));
        }

        let local_decl_count = read_u32_leb128(bytes, &mut cursor, body_end)?;
        if usize::try_from(local_decl_count).unwrap_or(usize::MAX) > body_end.saturating_sub(cursor)
        {
            return Err(RigError::WasmBinaryInvalid(format!(
                "impossible local declaration count {local_decl_count} in body #{body_idx}"
            )));
        }
        for _ in 0..local_decl_count {
            let _count = read_u32_leb128(bytes, &mut cursor, body_end)?;
            let _valtype = read_byte(bytes, &mut cursor, body_end)?;
        }

        scan_function_expr(bytes, cursor, body_end, scan)?;
        cursor = body_end;
    }

    if cursor != sec_end {
        return Err(RigError::WasmBinaryInvalid(format!(
            "trailing bytes in WASM Code section: parsed to {cursor}, section ends at {sec_end}"
        )));
    }

    Ok(())
}

/// Single-byte mask constant candidate tracked on the abstract operand stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ConstMaskSite {
    imm_offset: usize,
    is_i64: bool,
}

/// Abstract operand-stack slot used to track mask constants across pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StackSlot {
    /// Nonzero single-byte `i32.const` or `i64.const` immediate offset.
    ConstMask(ConstMaskSite),
    /// Any other runtime operand.
    Opaque,
}

/// Abstract operand and local/global mask tracking state within a basic block.
struct MaskTrackState {
    stack: Vec<StackSlot>,
    local_masks: BTreeMap<u32, ConstMaskSite>,
    global_masks: BTreeMap<u32, ConstMaskSite>,
}

impl MaskTrackState {
    const fn new() -> Self {
        Self { stack: Vec::new(), local_masks: BTreeMap::new(), global_masks: BTreeMap::new() }
    }

    fn clear_block(&mut self) {
        self.stack.clear();
        self.local_masks.clear();
        self.global_masks.clear();
    }

    fn apply_unop(&mut self) {
        let _ = self.stack.pop();
        self.stack.push(StackSlot::Opaque);
    }

    fn apply_binop(&mut self) {
        let _ = self.stack.pop();
        let _ = self.stack.pop();
        self.stack.push(StackSlot::Opaque);
    }
}

/// Walk a single function's bytecode expression from `expr_start` to `body_end`.
///
/// Tracks nonzero single-byte `i32.const` / `i64.const` mask immediates across
/// operand pushes (`local.get`, `global.get`, and non-adjacent stack operands)
/// within a basic block so that any consumed `i32.and`/`i32.or`/`i32.xor` or
/// `i64.and`/`i64.or`/`i64.xor` mask opcode produces a mask-zeroing site in
/// addition to the opcode flip.
fn scan_function_expr(
    bytes: &[u8],
    expr_start: usize,
    body_end: usize,
    scan: &mut ModuleScan,
) -> Result<(), RigError> {
    let mut pc = expr_start;
    let mut depth: usize = 0;
    let mut track = MaskTrackState::new();

    while pc < body_end {
        let op_offset = pc;
        let op = read_byte(bytes, &mut pc, body_end)?;

        if let Some((mutated_op, kind)) = flip_opcode(op) {
            if kind == MutationKind::MaskFlip {
                let target_is_i64 = matches!(op, 0x83..=0x85);
                let rhs = track.stack.pop();
                let lhs = track.stack.pop();
                for slot in [lhs, rhs].into_iter().flatten() {
                    if let StackSlot::ConstMask(site) = slot {
                        if site.is_i64 == target_is_i64 {
                            scan.sites.push(MutationSite {
                                byte_offset: site.imm_offset,
                                original_op: bytes[site.imm_offset],
                                mutated_op: 0x00,
                                kind: MutationKind::MaskZeroing,
                            });
                        }
                    }
                }
                track.stack.push(StackSlot::Opaque);
            } else if matches!(op, 0x45 | 0x50) {
                track.apply_unop();
            } else {
                track.apply_binop();
            }
            scan.sites.push(MutationSite {
                byte_offset: op_offset,
                original_op: op,
                mutated_op,
                kind,
            });
            continue;
        }

        if op == OP_I32_CONST || op == OP_I64_CONST {
            let imm_offset = pc;
            let is_i64 = op == OP_I64_CONST;
            let single_nonzero =
                imm_offset < body_end && bytes[imm_offset] < 0x80 && bytes[imm_offset] != 0x00;
            let max_leb = if is_i64 { 10 } else { 5 };
            skip_sleb128(bytes, &mut pc, body_end, max_leb)?;
            track.stack.push(if single_nonzero {
                StackSlot::ConstMask(ConstMaskSite { imm_offset, is_i64 })
            } else {
                StackSlot::Opaque
            });
            continue;
        }

        match op {
            // Control flow with blocktype immediate (s33 signed LEB128).
            0x02..=0x04 => {
                depth = depth.checked_add(1).ok_or_else(|| {
                    RigError::WasmBinaryInvalid("WASM block nesting depth overflow".to_string())
                })?;
                skip_sleb128(bytes, &mut pc, body_end, 5)?;
                track.clear_block();
            }
            // `else`
            0x05 if depth == 0 => {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "unexpected `else` (0x05) at offset {op_offset} with zero block depth"
                )));
            }
            0x05 => {
                track.clear_block();
            }
            // `end`
            0x0B => {
                track.clear_block();
                if depth == 0 {
                    if pc != body_end {
                        return Err(RigError::WasmBinaryInvalid(format!(
                            "trailing bytes after function `end` (0x0B) at offset {pc} < {body_end}"
                        )));
                    }
                    return Ok(());
                }
                depth -= 1;
            }
            _ => {
                skip_non_control_immediates(
                    op, op_offset, bytes, &mut pc, body_end, scan, &mut track,
                )?;
            }
        }
    }

    Err(RigError::WasmBinaryInvalid("WASM function body missing closing `end` (0x0B)".to_string()))
}

/// Skip the immediate operands of a non-control WASM instruction starting after `op`.
fn skip_non_control_immediates(
    op: u8,
    op_offset: usize,
    bytes: &[u8],
    pc: &mut usize,
    body_end: usize,
    scan: &mut ModuleScan,
    track: &mut MaskTrackState,
) -> Result<(), RigError> {
    match op {
        // `br` / `br_if` / `call`: 1x u32 LEB128, clears basic-block tracking.
        0x0C | 0x0D | 0x10 => {
            if op == 0x10 {
                scan.call_site_count = scan.call_site_count.saturating_add(1);
            }
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            track.clear_block();
        }
        // `local.{get,set,tee}` / `global.{get,set}` / `table.{get,set}`
        0x20..=0x26 => skip_variable_or_table_op(op, bytes, pc, body_end, track)?,
        // `ref.func`
        0xD2 => {
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            track.stack.push(StackSlot::Opaque);
        }
        // `br_table`: count followed by count + 1 u32 label indices.
        0x0E => skip_br_table_immediates(bytes, pc, body_end, track)?,
        // `call_indirect` (typeidx + tableidx).
        0x11 => {
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            track.clear_block();
        }
        // Memory load memarg (align + offset).
        0x28..=0x35 => {
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            track.apply_unop();
        }
        // Memory store memarg (align + offset).
        0x36..=0x3E => {
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            let _ = track.stack.pop();
            let _ = track.stack.pop();
        }
        // Typed `select t*`: vec(valtype).
        0x1C => {
            let count = read_u32_leb128(bytes, pc, body_end)?;
            let count_usize = usize::try_from(count).map_err(|_| {
                RigError::WasmBinaryInvalid("typed select count overflow".to_string())
            })?;
            advance_exact(pc, body_end, count_usize)?;
            let _ = track.stack.pop();
            let _ = track.stack.pop();
            let _ = track.stack.pop();
            track.stack.push(StackSlot::Opaque);
        }
        // `memory.size`: 1-byte reserved memidx (`0x00`).
        0x3F => {
            let _ = read_byte(bytes, pc, body_end)?;
            track.stack.push(StackSlot::Opaque);
        }
        // `memory.grow`: 1-byte reserved memidx (`0x00`).
        0x40 => {
            let _ = read_byte(bytes, pc, body_end)?;
            track.apply_unop();
        }
        // `ref.null`: signed LEB128 (up to 5 bytes). (`i32.const`/`i64.const` are
        // handled by the mask-tracking path in `scan_function_expr`.)
        0xD0 => {
            skip_sleb128(bytes, pc, body_end, 5)?;
            track.stack.push(StackSlot::Opaque);
        }
        // `f32.const`: 4-byte IEEE-754 little-endian payload.
        0x43 => {
            advance_exact(pc, body_end, 4)?;
            track.stack.push(StackSlot::Opaque);
        }
        // `f64.const`: 8-byte IEEE-754 little-endian payload.
        0x44 => {
            advance_exact(pc, body_end, 8)?;
            track.stack.push(StackSlot::Opaque);
        }
        // `nop`
        0x01 => {}
        // `unreachable` / `return`
        0x00 | 0x0F => {
            track.clear_block();
        }
        // `drop`
        0x1A => {
            let _ = track.stack.pop();
        }
        // `select`
        0x1B => {
            let _ = track.stack.pop();
            let _ = track.stack.pop();
            let _ = track.stack.pop();
            track.stack.push(StackSlot::Opaque);
        }
        // Zero-immediate unary ops.
        0x67..=0x69 | 0x79..=0x7B | 0x8B..=0x91 | 0x99..=0x9F | 0xA7..=0xC4 | 0xD1 => {
            track.apply_unop();
        }
        // Zero-immediate binary ops (not intercepted by `flip_opcode`).
        0x46..=0x66 | 0x6A..=0x78 | 0x7C..=0x8A | 0x92..=0x98 | 0xA0..=0xA6 => {
            track.apply_binop();
        }
        // Saturating float-to-int & bulk-memory prefix (`0xFC`).
        0xFC => {
            skip_0xfc_immediate(bytes, pc, body_end)?;
            track.clear_block();
        }
        _ => {
            return Err(RigError::WasmBinaryInvalid(format!(
                "unsupported or invalid WASM opcode 0x{op:02X} at offset {op_offset}"
            )));
        }
    }
    Ok(())
}

/// Skip and track `local.{get,set,tee}`, `global.{get,set}`, and `table.{get,set}` ops.
fn skip_variable_or_table_op(
    op: u8,
    bytes: &[u8],
    pc: &mut usize,
    body_end: usize,
    track: &mut MaskTrackState,
) -> Result<(), RigError> {
    let idx = read_u32_leb128(bytes, pc, body_end)?;
    match op {
        0x20 => track.stack.push(
            track
                .local_masks
                .get(&idx)
                .copied()
                .map_or(StackSlot::Opaque, StackSlot::ConstMask),
        ),
        0x21 => {
            if let Some(StackSlot::ConstMask(site)) = track.stack.pop() {
                track.local_masks.insert(idx, site);
            } else {
                track.local_masks.remove(&idx);
            }
        }
        0x22 => {
            if let Some(StackSlot::ConstMask(site)) = track.stack.last().copied() {
                track.local_masks.insert(idx, site);
            } else {
                track.local_masks.remove(&idx);
            }
        }
        0x23 => track.stack.push(
            track
                .global_masks
                .get(&idx)
                .copied()
                .map_or(StackSlot::Opaque, StackSlot::ConstMask),
        ),
        0x24 => {
            if let Some(StackSlot::ConstMask(site)) = track.stack.pop() {
                track.global_masks.insert(idx, site);
            } else {
                track.global_masks.remove(&idx);
            }
        }
        0x25 => track.apply_unop(),
        _ => {
            let _ = track.stack.pop();
            let _ = track.stack.pop();
        }
    }
    Ok(())
}

/// Skip `br_table` label vector immediates and reset block tracking.
fn skip_br_table_immediates(
    bytes: &[u8],
    pc: &mut usize,
    body_end: usize,
    track: &mut MaskTrackState,
) -> Result<(), RigError> {
    let target_count = read_u32_leb128(bytes, pc, body_end)?;
    let target_count_usize = usize::try_from(target_count)
        .map_err(|_| RigError::WasmBinaryInvalid("br_table target count overflow".to_string()))?;
    let total_labels = target_count_usize
        .checked_add(1)
        .ok_or_else(|| RigError::WasmBinaryInvalid("br_table label count overflow".to_string()))?;
    if total_labels > body_end.saturating_sub(*pc) {
        return Err(RigError::WasmBinaryInvalid("truncated br_table immediate labels".to_string()));
    }
    for _ in 0..total_labels {
        let _ = read_u32_leb128(bytes, pc, body_end)?;
    }
    track.clear_block();
    Ok(())
}

/// Skip immediates following the `0xFC` multi-byte opcode prefix.
fn skip_0xfc_immediate(bytes: &[u8], pc: &mut usize, body_end: usize) -> Result<(), RigError> {
    let sub_op = read_u32_leb128(bytes, pc, body_end)?;
    match sub_op {
        // `i32.trunc_sat_*` / `i64.trunc_sat_*`
        0..=7 => Ok(()),
        // `memory.init`: dataidx (u32) + 0x00
        8 => {
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            let _ = read_byte(bytes, pc, body_end)?;
            Ok(())
        }
        // `data.drop` / `elem.drop` / `table.grow` / `table.size` / `table.fill`
        9 | 13 | 15..=17 => {
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            Ok(())
        }
        // `memory.copy`: 0x00 + 0x00
        10 => advance_exact(pc, body_end, 2),
        // `memory.fill`: 0x00
        11 => advance_exact(pc, body_end, 1),
        // `table.init` / `table.copy`: 2x u32 LEB128
        12 | 14 => {
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            let _ = read_u32_leb128(bytes, pc, body_end)?;
            Ok(())
        }
        _ => Err(RigError::WasmBinaryInvalid(format!("unsupported 0xFC sub-opcode {sub_op}"))),
    }
}

/// Map a mutable opcode to its inverse sabotage pair and family kind.
///
/// Pairs cover the declared comparison-inversion family (`eqz`, `==` ↔ `!=`,
/// `<` ↔ `>`, `<=` ↔ `>=`, signed and unsigned bounds-check classes across `i32`,
/// `i64`, `f32`, and `f64`) and the quorum/interlock mask family (`i32.and` ↔
/// `i32.or`, `i32.xor` → `i32.or`, `i64.and` ↔ `i64.or`, `i64.xor` → `i64.or`).
const fn flip_opcode(op: u8) -> Option<(u8, MutationKind)> {
    use MutationKind::{ComparisonFlip, MaskFlip};
    match op {
        0x45 => Some((0x01, ComparisonFlip)), // i32.eqz -> nop (inverts zero/nonzero truthiness)
        0x46 => Some((0x47, ComparisonFlip)), // i32.eq -> i32.ne
        0x47 => Some((0x46, ComparisonFlip)), // i32.ne -> i32.eq
        0x48 => Some((0x4A, ComparisonFlip)), // i32.lt_s -> i32.gt_s
        0x4A => Some((0x48, ComparisonFlip)), // i32.gt_s -> i32.lt_s
        0x4C => Some((0x4E, ComparisonFlip)), // i32.le_s -> i32.ge_s
        0x4E => Some((0x4C, ComparisonFlip)), // i32.ge_s -> i32.le_s
        0x49 => Some((0x4B, ComparisonFlip)), // i32.lt_u -> i32.gt_u (bounds-check class)
        0x4B => Some((0x49, ComparisonFlip)), // i32.gt_u -> i32.lt_u (bounds-check class)
        0x4D => Some((0x4F, ComparisonFlip)), // i32.le_u -> i32.ge_u (bounds-check class)
        0x4F => Some((0x4D, ComparisonFlip)), // i32.ge_u -> i32.le_u (bounds-check class)
        0x50 => Some((0xA7, ComparisonFlip)), // i64.eqz -> i32.wrap_i64 (inverts zero/nonzero)
        0x51 => Some((0x52, ComparisonFlip)), // i64.eq -> i64.ne
        0x52 => Some((0x51, ComparisonFlip)), // i64.ne -> i64.eq
        0x53 => Some((0x55, ComparisonFlip)), // i64.lt_s -> i64.gt_s
        0x55 => Some((0x53, ComparisonFlip)), // i64.gt_s -> i64.lt_s
        0x54 => Some((0x56, ComparisonFlip)), // i64.lt_u -> i64.gt_u
        0x56 => Some((0x54, ComparisonFlip)), // i64.gt_u -> i64.lt_u
        0x57 => Some((0x59, ComparisonFlip)), // i64.le_s -> i64.ge_s
        0x59 => Some((0x57, ComparisonFlip)), // i64.ge_s -> i64.le_s
        0x58 => Some((0x5A, ComparisonFlip)), // i64.le_u -> i64.ge_u
        0x5A => Some((0x58, ComparisonFlip)), // i64.ge_u -> i64.le_u
        0x5B => Some((0x5C, ComparisonFlip)), // f32.eq -> f32.ne
        0x5C => Some((0x5B, ComparisonFlip)), // f32.ne -> f32.eq
        0x5D => Some((0x5E, ComparisonFlip)), // f32.lt -> f32.gt
        0x5E => Some((0x5D, ComparisonFlip)), // f32.gt -> f32.lt
        0x5F => Some((0x60, ComparisonFlip)), // f32.le -> f32.ge
        0x60 => Some((0x5F, ComparisonFlip)), // f32.ge -> f32.le
        0x61 => Some((0x62, ComparisonFlip)), // f64.eq -> f64.ne
        0x62 => Some((0x61, ComparisonFlip)), // f64.ne -> f64.eq
        0x63 => Some((0x64, ComparisonFlip)), // f64.lt -> f64.gt
        0x64 => Some((0x63, ComparisonFlip)), // f64.gt -> f64.lt
        0x65 => Some((0x66, ComparisonFlip)), // f64.le -> f64.ge
        0x66 => Some((0x65, ComparisonFlip)), // f64.ge -> f64.le
        0x71 | 0x73 => Some((OP_I32_OR, MaskFlip)), // i32.{and,xor} -> i32.or
        0x72 => Some((OP_I32_AND, MaskFlip)), // i32.or -> i32.and
        0x83 | 0x85 => Some((OP_I64_OR, MaskFlip)), // i64.{and,xor} -> i64.or
        0x84 => Some((OP_I64_AND, MaskFlip)), // i64.or -> i64.and
        _ => None,
    }
}

/// Read a single byte bounded by `limit`.
fn read_byte(bytes: &[u8], pc: &mut usize, limit: usize) -> Result<u8, RigError> {
    if *pc >= limit {
        return Err(RigError::WasmBinaryInvalid(format!(
            "unexpected EOF at offset {} (limit {limit})",
            *pc
        )));
    }
    let byte = bytes[*pc];
    *pc += 1;
    Ok(byte)
}

/// Advance `pc` by `len` bytes, checking against `limit`.
fn advance_exact(pc: &mut usize, limit: usize, len: usize) -> Result<(), RigError> {
    let next = pc
        .checked_add(len)
        .ok_or_else(|| RigError::WasmBinaryInvalid("WASM immediate length overflow".to_string()))?;
    if next > limit {
        return Err(RigError::WasmBinaryInvalid(format!(
            "truncated WASM immediate: need {next} <= {limit}"
        )));
    }
    *pc = next;
    Ok(())
}

/// Decode an unsigned 32-bit LEB128 integer bounded by `limit`.
fn read_u32_leb128(bytes: &[u8], pc: &mut usize, limit: usize) -> Result<u32, RigError> {
    let mut result: u32 = 0;
    for shift in [0_u32, 7, 14, 21, 28] {
        let byte = read_byte(bytes, pc, limit)?;
        if shift == 28 && (byte & 0xF0) != 0 {
            return Err(RigError::WasmBinaryInvalid(
                "overlong or overflowing u32 LEB128".to_string(),
            ));
        }
        result |= u32::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
    }
    Err(RigError::WasmBinaryInvalid("unterminated u32 LEB128".to_string()))
}

/// Skip a signed LEB128 integer of at most `max_bytes` bytes bounded by `limit`.
fn skip_sleb128(
    bytes: &[u8],
    pc: &mut usize,
    limit: usize,
    max_bytes: usize,
) -> Result<(), RigError> {
    for _ in 0..max_bytes {
        let byte = read_byte(bytes, pc, limit)?;
        if (byte & 0x80) == 0 {
            return Ok(());
        }
    }
    Err(RigError::WasmBinaryInvalid(format!("overlong signed LEB128 exceeding {max_bytes} bytes")))
}

#[cfg(test)]
mod tests {
    use super::{
        mutant_family_receipts, mutate_wasm_opcodes, MutantFamily, MutantFamilyStatus, WasmMutant,
        WASM_HEADER,
    };
    use crate::rig_compiler::error::RigError;

    fn encode_u32_leb(mut val: u32, out: &mut Vec<u8>) {
        loop {
            let mut byte = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if val == 0 {
                break;
            }
        }
    }

    fn build_section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![id];
        encode_u32_leb(payload.len() as u32, &mut out);
        out.extend_from_slice(payload);
        out
    }

    fn wrap_wasm(bodies: &[Vec<u8>]) -> Vec<u8> {
        let mut wasm = WASM_HEADER.to_vec();

        // Type section: 1 signature () -> i32
        wasm.extend_from_slice(&build_section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7F]));

        // Function section: body_count entries of type 0
        let mut func_payload = Vec::new();
        encode_u32_leb(bodies.len() as u32, &mut func_payload);
        func_payload.resize(func_payload.len() + bodies.len(), 0x00);
        wasm.extend_from_slice(&build_section(0x03, &func_payload));

        // Code section
        let mut code_payload = Vec::new();
        encode_u32_leb(bodies.len() as u32, &mut code_payload);
        for body in bodies {
            encode_u32_leb(body.len() as u32, &mut code_payload);
            code_payload.extend_from_slice(body);
        }
        wasm.extend_from_slice(&build_section(0x0A, &code_payload));
        wasm
    }

    #[test]
    fn mutates_all_comparison_opcodes_and_preserves_immediates() {
        // Arrange: function body with 1 local (i32) and imms containing comparison-like bytes.
        let mut body = vec![
            0x01, 0x01, 0x7F, // 1 local decl: 1 x i32
            0x41, 0xE3, 0x64, // i32.const (SLEB128 bytes 0xE3, 0x64 - 0x64 MUST NOT mutate)
            0x1A, // drop
            0x43, 0x63, 0x64, 0x65,
            0x66, // f32.const 4 bytes matching f64 cmp opcodes - MUST NOT mutate
            0x1A, // drop
            0x44, 0x46, 0x47, 0x48, 0x4A, 0x63, 0x64, 0x65,
            0x66, // f64.const 8 bytes - MUST NOT mutate
            0x1A, // drop
            0x20, 0x00, // local.get 0
            0x41, 0x00, // i32.const 0
            0x46, // i32.eq -> 0x47
            0x1A, // drop
            0x20, 0x00, // local.get 0
            0x41, 0x01, // i32.const 1
            0x47, // i32.ne -> 0x46
            0x1A, // drop
            0x20, 0x00, // local.get 0
            0x41, 0x02, // i32.const 2
            0x48, // i32.lt_s -> 0x4A
            0x1A, // drop
            0x20, 0x00, // local.get 0
            0x41, 0x03, // i32.const 3
            0x4A, // i32.gt_s -> 0x48
            0x1A, // drop
            0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // f64.const 0.0
            0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // f64.const 0.0
            0x63, // f64.lt -> 0x64
            0x1A, // drop
            0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x64, // f64.gt -> 0x63
            0x1A, // drop
            0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x65, // f64.le -> 0x66
            0x1A, // drop
            0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x66, // f64.ge -> 0x65
            0x0B, // end
        ];
        // Also wrap a block/if with a nested comparison to test depth tracking.
        body.splice(
            3..3,
            [
                0x02, 0x40, // block void
                0x0B, // end block
            ],
        );

        let wasm = wrap_wasm(&[body]);

        // Act
        let mutants = mutate_wasm_opcodes(&wasm, 64).expect("valid wasm must mutate cleanly");

        // Assert
        let expected_pairs = [
            (0x46_u8, 0x47_u8),
            (0x47, 0x46),
            (0x48, 0x4A),
            (0x4A, 0x48),
            (0x63, 0x64),
            (0x64, 0x63),
            (0x65, 0x66),
            (0x66, 0x65),
        ];
        assert_eq!(mutants.len(), expected_pairs.len());

        for (idx, (mutant, (orig, flipped))) in mutants.iter().zip(expected_pairs).enumerate() {
            assert_eq!(mutant.mutant_id, format!("wasm-mut-{:04}", idx + 1));
            assert_eq!(mutant.original_op, orig);
            assert_eq!(mutant.mutated_op, flipped);
            assert_eq!(wasm[mutant.byte_offset], orig);
            assert_eq!(mutant.mutated_wasm_bytes[mutant.byte_offset], flipped);
            assert_eq!(
                mutant.digest_hex,
                hex::encode(blake3::hash(&mutant.mutated_wasm_bytes).as_bytes())
            );

            // Exactly one byte differs from original WASM.
            let diff_count =
                wasm.iter().zip(&mutant.mutated_wasm_bytes).filter(|(a, b)| a != b).count();
            assert_eq!(diff_count, 1);
        }

        // max_mutants cap works deterministically.
        let capped = mutate_wasm_opcodes(&wasm, 2).expect("capped mutation succeeds");
        assert_eq!(capped.len(), 2);
        let zero = mutate_wasm_opcodes(&wasm, 0).expect("zero max_mutants succeeds");
        assert!(zero.is_empty());
    }

    #[test]
    fn flips_unsigned_f32_f64eq_and_mask_opcodes_with_mask_zeroing() {
        // Body exercises: mask const zeroing (i32.const 7 -> i32.and), or flip,
        // zero const (no zeroing site), multi-byte const (no zeroing site),
        // unsigned bounds class, le/ge signed class, f64.eq/f64.ne.
        let mut body = vec![
            0x00, // 0 local decls
            0x41, 0x07, // i32.const 7  <- nonzero single-byte mask const
            0x71, // i32.and -> flip 0x72 + zero the 0x07 immediate
            0x1A, // drop
            0x41, 0x03, // i32.const 3  <- nonzero mask const
            0x72, // i32.or -> flip 0x71 + zero the 0x03 immediate
            0x1A, // drop
            0x41, 0x00, // i32.const 0  <- zero const: NO zeroing site
            0x71, // i32.and -> flip only
            0x1A, // drop
            0x41, 0x81, 0x01, // i32.const 129 (multi-byte LEB): NO zeroing site
            0x71, // i32.and -> flip only
            0x1A, // drop
            0x41, 0x01, 0x41, 0x02, 0x49, // i32.const 1, 2; i32.lt_u -> 0x4B
            0x1A, // drop
            0x41, 0x01, 0x41, 0x02, 0x4D, // i32.le_u -> 0x4F
            0x1A, // drop
            0x41, 0x01, 0x41, 0x02, 0x4B, // i32.gt_u -> 0x49
            0x1A, // drop
            0x41, 0x01, 0x41, 0x02, 0x4F, // i32.ge_u -> 0x4D
            0x1A, // drop
            0x41, 0x01, 0x41, 0x02, 0x4C, // i32.le_s -> 0x4E
            0x1A, // drop
            0x41, 0x01, 0x41, 0x02, 0x4E, // i32.ge_s -> 0x4C
            0x1A, // drop
        ];
        body.extend_from_slice(&{
            let mut seg = vec![0x44_u8, 0, 0, 0, 0, 0, 0, 0, 0]; // f64.const 0.0
            seg.extend_from_slice(&[0x44, 0, 0, 0, 0, 0, 0, 0, 0]);
            seg.push(0x61); // f64.eq -> 0x62
            seg.push(0x1A); // drop
            seg.extend_from_slice(&[0x44, 0, 0, 0, 0, 0, 0, 0, 0]);
            seg.extend_from_slice(&[0x44, 0, 0, 0, 0, 0, 0, 0, 0]);
            seg.push(0x62); // f64.ne -> 0x61
            seg.push(0x1A); // drop
            seg.push(0x0B); // end
            seg
        });

        let wasm = wrap_wasm(&[body]);
        let mutants = mutate_wasm_opcodes(&wasm, 128).expect("valid wasm mutates cleanly");

        let expected: [(u8, u8); 14] = [
            (0x07, 0x00), // mask zeroing: const immediate zeroed
            (0x71, 0x72),
            (0x03, 0x00), // mask zeroing: const immediate zeroed
            (0x72, 0x71),
            (0x71, 0x72),
            (0x71, 0x72),
            (0x49, 0x4B),
            (0x4D, 0x4F),
            (0x4B, 0x49),
            (0x4F, 0x4D),
            (0x4C, 0x4E),
            (0x4E, 0x4C),
            (0x61, 0x62),
            (0x62, 0x61),
        ];
        assert_eq!(mutants.len(), expected.len());
        for (idx, (mutant, (orig, flipped))) in mutants.iter().zip(expected).enumerate() {
            assert_eq!(mutant.original_op, orig, "mutant #{idx}");
            assert_eq!(mutant.mutated_op, flipped, "mutant #{idx}");
            assert_eq!(wasm[mutant.byte_offset], orig, "mutant #{idx}");
        }
        // Mask-zeroing sites sit at the const immediate (one byte before the mask op).
        assert!(mutants[0].byte_offset < mutants[1].byte_offset);
        assert!(mutants[2].byte_offset < mutants[3].byte_offset);
        // Byte offsets strictly ascending: deterministic declared order.
        for pair in mutants.windows(2) {
            assert!(pair[0].byte_offset < pair[1].byte_offset);
        }
    }

    #[test]
    fn family_receipts_declare_generated_and_typed_unsupported() {
        // Mask family: generated (and/or flips + two zeroing sites).
        let mask_body = vec![0x00, 0x41, 0x07, 0x71, 0x1A, 0x41, 0x03, 0x72, 0x1A, 0x0B];
        let mask_wasm = wrap_wasm(&[mask_body]);
        let receipts = mutant_family_receipts(&mask_wasm).expect("mask wasm scans cleanly");
        assert_eq!(receipts.len(), 4);
        assert_eq!(receipts[0].family, MutantFamily::ComparisonInversion);
        assert_eq!(
            receipts[0].status,
            MutantFamilyStatus::Unsupported {
                reason: "module expresses no comparison opcodes eligible for inversion".to_string()
            }
        );
        assert_eq!(receipts[1].family, MutantFamily::QuorumInterlockMask);
        assert_eq!(receipts[1].status, MutantFamilyStatus::Generated { mutant_count: 4 });
        assert!(matches!(
            receipts[2].status,
            MutantFamilyStatus::Unsupported { ref reason } if reason.contains("zero `call` opcodes")
        ));
        assert!(matches!(
            receipts[3].status,
            MutantFamilyStatus::Unsupported { ref reason } if reason.contains("atomic")
        ));

        // Empty-but-valid comparison-less module still yields typed receipts, never silence.
        let bare_body = vec![0x00, 0x41, 0x2A, 0x0B];
        let bare_wasm = wrap_wasm(&[bare_body]);
        let bare = mutant_family_receipts(&bare_wasm).expect("bare wasm scans cleanly");
        assert_eq!(bare.len(), 4);
        for receipt in &bare {
            match &receipt.status {
                MutantFamilyStatus::Generated { mutant_count } => {
                    assert!(*mutant_count > 0);
                }
                MutantFamilyStatus::Unsupported { reason } => {
                    assert!(!reason.is_empty());
                }
            }
        }
        assert!(matches!(
            &bare[1].status,
            MutantFamilyStatus::Unsupported { reason } if reason.contains("i32.and")
        ));
    }

    #[test]
    fn valid_wasm_without_comparisons_returns_empty() {
        let body = vec![0x00, 0x41, 0x2A, 0x0B]; // 0 locals, i32.const 42, end
        let wasm = wrap_wasm(&[body]);
        let mutants = mutate_wasm_opcodes(&wasm, 10).expect("valid wasm with no cmp succeeds");
        assert!(mutants.is_empty());
    }

    #[test]
    fn refuses_malformed_wasm_binaries() {
        // Bad magic
        let err_magic = mutate_wasm_opcodes(b"not-wasm", 10).unwrap_err();
        assert!(matches!(err_magic, RigError::WasmBinaryInvalid(_)));

        // Wrong version
        let err_ver =
            mutate_wasm_opcodes(&[0x00, 0x61, 0x73, 0x6D, 0x02, 0x00, 0x00, 0x00], 10).unwrap_err();
        assert!(matches!(err_ver, RigError::WasmBinaryInvalid(_)));

        // Missing Code section
        let mut no_code = WASM_HEADER.to_vec();
        no_code.extend_from_slice(&build_section(0x01, &[0x00]));
        let err_no_code = mutate_wasm_opcodes(&no_code, 10).unwrap_err();
        assert!(matches!(err_no_code, RigError::WasmBinaryInvalid(_)));

        // Empty Code section (0 bodies)
        let mut empty_code = WASM_HEADER.to_vec();
        empty_code.extend_from_slice(&build_section(0x0A, &[0x00]));
        let err_empty = mutate_wasm_opcodes(&empty_code, 10).unwrap_err();
        assert!(matches!(err_empty, RigError::WasmBinaryInvalid(_)));

        // Truncated section
        let mut truncated = WASM_HEADER.to_vec();
        truncated.extend_from_slice(&[0x0A, 0x10, 0x01]);
        let err_trunc = mutate_wasm_opcodes(&truncated, 10).unwrap_err();
        assert!(matches!(err_trunc, RigError::WasmBinaryInvalid(_)));

        // Missing end (0x0B)
        let bad_body = wrap_wasm(&[vec![0x00, 0x41, 0x01]]);
        let err_end = mutate_wasm_opcodes(&bad_body, 10).unwrap_err();
        assert!(matches!(err_end, RigError::WasmBinaryInvalid(_)));
    }

    #[test]
    fn wasm_mutant_roundtrips_through_toml_without_value_after_table() {
        let mutant = WasmMutant {
            mutant_id: "wasm-mut-0001".to_string(),
            byte_offset: 42,
            original_op: 0x64,
            mutated_op: 0x63,
            digest_hex: "00".repeat(32),
            mutated_wasm_bytes: vec![0x00, 0x61, 0x73, 0x6D],
        };
        let encoded = toml::to_string_pretty(&mutant).expect("toml serialization succeeds");
        let decoded: WasmMutant = toml::from_str(&encoded).expect("toml deserialization succeeds");
        assert_eq!(decoded, mutant);
    }

    #[test]
    fn flips_eqz_i64_comparisons_xor_and_non_adjacent_mask_consts() {
        let body = vec![
            0x01, 0x01, 0x7F, // 1 local: i32
            0x20, 0x00, 0x45, 0x1A, // local.get 0; i32.eqz -> 0x01; drop
            0x42, 0x05, 0x50, 0x1A, // i64.const 5; i64.eqz -> 0xA7; drop
            0x42, 0x01, 0x42, 0x02, 0x51, 0x1A, // i64.eq -> 0x52
            0x42, 0x01, 0x42, 0x02, 0x52, 0x1A, // i64.ne -> 0x51
            0x42, 0x01, 0x42, 0x02, 0x53, 0x1A, // i64.lt_s -> 0x55
            0x42, 0x01, 0x42, 0x02, 0x55, 0x1A, // i64.gt_s -> 0x53
            0x42, 0x01, 0x42, 0x02, 0x54, 0x1A, // i64.lt_u -> 0x56
            0x42, 0x01, 0x42, 0x02, 0x56, 0x1A, // i64.gt_u -> 0x54
            0x42, 0x01, 0x42, 0x02, 0x57, 0x1A, // i64.le_s -> 0x59
            0x42, 0x01, 0x42, 0x02, 0x59, 0x1A, // i64.ge_s -> 0x57
            0x42, 0x01, 0x42, 0x02, 0x58, 0x1A, // i64.le_u -> 0x5A
            0x42, 0x01, 0x42, 0x02, 0x5A, 0x1A, // i64.ge_u -> 0x58
            // Non-adjacent mask const across local.get push feeding i32.xor:
            0x41, 0x0D, // i32.const 0x0D (mask zeroing site!)
            0x20, 0x00, // local.get 0
            0x73, // i32.xor -> 0x72
            0x1A, // drop
            // Non-adjacent i64 mask const across global.get push feeding i64.and:
            0x42, 0x15, // i64.const 0x15 (mask zeroing site!)
            0x23, 0x00, // global.get 0
            0x83, // i64.and -> 0x84
            0x1A, // drop
            0x42, 0x00, 0x42, 0x00, 0x84, 0x1A, // i64.or -> 0x83
            0x42, 0x00, 0x42, 0x00, 0x85, 0x1A, // i64.xor -> 0x84
            0x0B, // end
        ];
        let wasm = wrap_wasm(&[body]);
        let mutants = mutate_wasm_opcodes(&wasm, 128).expect("expanded wasm mutates cleanly");

        let expected: [(u8, u8); 18] = [
            (0x45, 0x01),
            (0x50, 0xA7),
            (0x51, 0x52),
            (0x52, 0x51),
            (0x53, 0x55),
            (0x55, 0x53),
            (0x54, 0x56),
            (0x56, 0x54),
            (0x57, 0x59),
            (0x59, 0x57),
            (0x58, 0x5A),
            (0x5A, 0x58),
            (0x0D, 0x00),
            (0x73, 0x72),
            (0x15, 0x00),
            (0x83, 0x84),
            (0x84, 0x83),
            (0x85, 0x84),
        ];
        assert_eq!(mutants.len(), expected.len());
        for (idx, (mutant, (orig, flipped))) in mutants.iter().zip(expected).enumerate() {
            assert_eq!(mutant.original_op, orig, "mutant #{idx}");
            assert_eq!(mutant.mutated_op, flipped, "mutant #{idx}");
            assert_eq!(wasm[mutant.byte_offset], orig, "mutant #{idx}");
        }

        let receipts = mutant_family_receipts(&wasm).expect("receipts succeed");
        assert_eq!(receipts[0].status, MutantFamilyStatus::Generated { mutant_count: 12 });
        assert_eq!(receipts[1].status, MutantFamilyStatus::Generated { mutant_count: 6 });
    }
}
