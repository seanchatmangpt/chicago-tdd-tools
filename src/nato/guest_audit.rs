#![cfg(feature = "nato")]
//! W4 — guest-wasm import audit (NATO lane).
//!
//! Ported from strata's `just check-wasm-imports` inline-Python recipe
//! (hand-rolled wasm binary walk) into a zero-import pure-Rust audit: the
//! import section of a built ctt guest artifact is parsed DIRECTLY from the
//! binary — no `wasm-tools`/`wasm-objdump` dependency, no `std::process` in
//! the production path.
//!
//! Doctrine: the guest must have `imports = ∅` (a fuel-limited runtime cannot
//! service host calls). The census never lies by omission: when the artifact
//! is absent the court returns a typed [`GuestAuditStatus::Skipped`] with
//! [`SkipKind::ArtifactMissing`] — the N06 honest-skip law, never a silent
//! pass.
//!
//! Build command for the audited artifact (documented, not run here):
//!
//! ```text
//! cargo build -p <guest-crate> --target wasm32-unknown-unknown --release
//! # artifact lands at target/wasm32-unknown-unknown/release/<name>.wasm
//! ```

// Lint-scope note: NATO court-harness and ledger wire-format modules use
// domain literals, metric casts, and court-assertion panics by design; the
// style-class lints below are allowed at module scope with this
// justification rather than 300+ inline permits.
#![allow(
    clippy::doc_markdown,
    clippy::must_use_candidate,
    clippy::use_self,
    clippy::missing_const_for_fn,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::cast_precision_loss,
    clippy::too_long_first_doc_paragraph,
    clippy::doc_overindented_list_items,
    clippy::doc_lazy_continuation,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::explicit_iter_loop,
    clippy::unusual_byte_groupings,
    clippy::unreadable_literal,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::unused_self,
    clippy::needless_pass_by_value,
    clippy::uninlined_format_args,
    clippy::needless_range_loop,
    clippy::needless_continue,
    clippy::unnecessary_wraps,
    clippy::double_must_use,
    clippy::op_ref,
    clippy::match_same_arms,
    clippy::type_complexity,
    clippy::or_fun_call,
    clippy::nonminimal_bool,
    clippy::unnecessary_map_or,
    clippy::manual_is_multiple_of,
    clippy::manual_midpoint,
    clippy::identity_op,
    clippy::format_collect,
    clippy::trivially_copy_pass_by_ref
)]

use serde::{Deserialize, Serialize};
use std::path::Path;

// --- Receipt model ---------------------------------------------------------

/// Terminal status of a guest import audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GuestAuditStatus {
    /// The artifact was parsed and its imports listed. This status alone makes no
    /// bound claim: `guest_import_listing` returns it with no bound applied, while the
    /// census entry point additionally rejects a non-empty import set (against the ∅
    /// bound) with an `Err` instead of a `Pass` receipt.
    Pass,
    /// The audit could not run, for a typed, never-silent reason.
    Skipped {
        /// Typed skip reason.
        reason: SkipKind,
    },
}

/// Typed reason the audit was skipped (mirrors N06's `SkipReason`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SkipKind {
    /// The built guest artifact does not exist on this host.
    #[serde(rename = "ARTIFACT_MISSING")]
    ArtifactMissing {
        /// Path probed.
        path: String,
    },
}

/// Structured receipt for the guest import census.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestImportReceipt {
    /// Artifact audited (path as probed).
    pub artifact: String,
    /// Import entries as `module::name`. Doctrine bound: empty.
    pub imports: Vec<String>,
    /// Number of wasm section headers walked to produce the census.
    pub sections_checked: u32,
    /// Terminal status.
    pub status: GuestAuditStatus,
    /// Provenance: how the census was produced.
    pub tool: String,
}

/// Per-section counts exported for the receipt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionCensus {
    /// Type-section entry count (section id 1).
    pub types: u32,
    /// Import-section entry count (section id 2). Doctrine bound: 0.
    pub imports: u32,
    /// Function-section entry count (section id 3).
    pub functions: u32,
    /// Memory-section entry count (section id 5).
    pub memory: u32,
    /// Export-section entry count (section id 7).
    pub exports: u32,
}

/// Typed error for a malformed or non-wasm artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GuestAuditError {
    /// The file could not be read.
    Io(String),
    /// The bytes do not carry the `\0asm` magic / version header.
    NotWasm,
    /// The section walk ran off the end of the binary (truncated or corrupt).
    Truncated,
    /// A LEB128 varint was malformed (non-minimal or overlong).
    MalformedLeb128,
    /// An import entry's UTF-8 name fields were invalid.
    InvalidUtf8,
    /// The path exists but is not a regular file (directory, FIFO, device...).
    /// Refused before open so a FIFO can never block the audit.
    NotRegularFile(String),
    /// A limits descriptor carried flag bits outside the defined set.
    InvalidLimitsFlags(u8),
    /// A component-model binary (layer != 0); only core modules are audited.
    ComponentRefused,
    /// Core-module header with a version other than 1.
    UnsupportedVersion(u16),
    /// More than one import section (id 2) in one module.
    DuplicateImportSection,
    /// Bytes remained in the import section after its last declared entry.
    TrailingBytes,
    /// An import entry carried a kind byte outside 0..=4.
    InvalidImportKind(u8),
    /// A tag import carried an attribute byte other than 0.
    InvalidTagAttribute(u8),
    /// A non-custom section id appeared after a section that must follow it.
    SectionOutOfOrder(u8),
    /// A non-custom section id (other than 2, see `DuplicateImportSection`)
    /// appeared more than once.
    DuplicateSection(u8),
    /// A non-custom section id outside the known set (1..=13).
    UnknownSectionId(u8),
    /// A value/ref type byte that is not a defined wasm type encoding.
    InvalidValType(u8),
    /// A heap-type encoding that is unknown or a negative (undefined) s33.
    InvalidHeapType(u8),
    /// The import section is non-empty: violates the `imports = ∅` doctrine.
    /// Carries the `module::name` entries found.
    ImportsNonEmpty(Vec<String>),
}

impl std::fmt::Display for GuestAuditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::NotWasm => write!(f, "not a wasm binary (bad \\0asm magic)"),
            Self::Truncated => write!(f, "wasm binary truncated mid-section"),
            Self::MalformedLeb128 => write!(f, "malformed LEB128 varint"),
            Self::InvalidUtf8 => write!(f, "import name is not valid UTF-8"),
            Self::NotRegularFile(p) => write!(f, "not a regular file: {p}"),
            Self::InvalidLimitsFlags(b) => write!(f, "invalid limits flags 0x{b:02x}"),
            Self::ComponentRefused => write!(f, "component-model binary refused (layer != 0)"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported wasm version {v}"),
            Self::DuplicateImportSection => write!(f, "duplicate import section"),
            Self::TrailingBytes => write!(f, "trailing bytes after last import entry"),
            Self::InvalidImportKind(k) => write!(f, "invalid import kind 0x{k:02x}"),
            Self::InvalidTagAttribute(a) => write!(f, "invalid tag attribute 0x{a:02x}"),
            Self::SectionOutOfOrder(id) => write!(f, "section id {id} out of order"),
            Self::DuplicateSection(id) => write!(f, "duplicate section id {id}"),
            Self::UnknownSectionId(id) => write!(f, "unknown section id {id}"),
            Self::InvalidValType(b) => write!(f, "invalid value/ref type 0x{b:02x}"),
            Self::InvalidHeapType(b) => write!(f, "invalid heap type 0x{b:02x}"),
            Self::ImportsNonEmpty(v) => {
                write!(f, "guest imports must be empty, found {}: {}", v.len(), v.join(", "))
            }
        }
    }
}

impl std::error::Error for GuestAuditError {}

// --- Binary walk (pure Rust, no external wasm tooling) ---------------------

/// Read one unsigned LEB128 varint, bounded to `u32`.
fn read_uleb128(data: &[u8], pos: &mut usize) -> Result<u32, GuestAuditError> {
    let mut result: u32 = 0;
    let mut shift = 0;
    loop {
        let byte = data.get(*pos).ok_or(GuestAuditError::Truncated)?;
        *pos += 1;
        // u32 varints need at most 5 bytes (shift 28); a 6th byte with a
        // payload bit is overlong/malformed.
        if shift >= 32 || (shift == 28 && byte & 0x70 != 0) {
            return Err(GuestAuditError::MalformedLeb128);
        }
        result |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            // Non-minimal: a continuation chain ending in a zero byte.
            if shift > 0 && *byte == 0 {
                return Err(GuestAuditError::MalformedLeb128);
            }
            return Ok(result);
        }
        shift += 7;
    }
}

/// Position of a non-custom section id in the wasm spec order
/// (type, import, function, table, memory, tag, global, export, start,
/// element, datacount, code, data). `None` for custom or unknown ids.
fn section_rank(id: u8) -> Option<u8> {
    match id {
        1..=5 => Some(id),
        13 => Some(6),
        6..=9 => Some(id + 1),
        12 => Some(11),
        10 => Some(12),
        11 => Some(13),
        _ => None,
    }
}

/// Read a length-prefixed UTF-8 name.
fn read_name(data: &[u8], pos: &mut usize) -> Result<String, GuestAuditError> {
    let len = read_uleb128(data, pos)? as usize;
    let end = pos
        .checked_add(len)
        .filter(|&e| e <= data.len())
        .ok_or(GuestAuditError::Truncated)?;
    let bytes: &[u8] = &data[*pos..end];
    *pos = end;
    String::from_utf8(bytes.to_vec()).map_err(|_| GuestAuditError::InvalidUtf8)
}

/// Walk the section headers of a wasm binary directly from its bytes.
///
/// Returns the census of the five counted sections and the number of section
/// headers walked. Import entry names are collected when `collect` is `Some`.
fn walk_sections(
    data: &[u8],
    mut collect: Option<&mut Vec<String>>,
) -> Result<(SectionCensus, u32), GuestAuditError> {
    if data.len() < 8 || data[..4] != *b"\0asm" {
        return Err(GuestAuditError::NotWasm);
    }
    let version = u16::from_le_bytes([data[4], data[5]]);
    let layer = u16::from_le_bytes([data[6], data[7]]);
    if layer != 0 {
        return Err(GuestAuditError::ComponentRefused);
    }
    if version != 1 {
        return Err(GuestAuditError::UnsupportedVersion(version));
    }
    let mut last_rank: u8 = 0;
    let mut pos = 8;
    let mut census = SectionCensus::default();
    let mut sections_checked: u32 = 0;

    while pos < data.len() {
        let id = data[pos];
        pos += 1;
        let size = read_uleb128(data, &mut pos)? as usize;
        let body_end = pos
            .checked_add(size)
            .filter(|&e| e <= data.len())
            .ok_or(GuestAuditError::Truncated)?;
        let body = &data[pos..body_end];
        pos = body_end;
        sections_checked += 1;

        if id != 0 && section_rank(id).is_none() {
            return Err(GuestAuditError::UnknownSectionId(id));
        }
        if let Some(rank) = section_rank(id) {
            if rank == last_rank {
                return Err(if id == 2 {
                    GuestAuditError::DuplicateImportSection
                } else {
                    GuestAuditError::DuplicateSection(id)
                });
            }
            if rank < last_rank {
                return Err(GuestAuditError::SectionOutOfOrder(id));
            }
            last_rank = rank;
        }

        match id {
            // Custom sections (id 0): the name (uleb len + UTF-8) must lie
            // within the section bounds; payload is otherwise uncounted.
            0 => {
                read_name(body, &mut 0usize)?;
            }
            1 => census.types = read_uleb128(body, &mut 0usize)?,
            2 => {
                let mut idx = 0usize;
                let count = read_uleb128(body, &mut idx)?;
                census.imports = count;
                {
                    let mut sink: Vec<String> = Vec::new();
                    let out = collect.as_deref_mut().unwrap_or(&mut sink);
                    for _ in 0..count {
                        let module = read_name(body, &mut idx)?;
                        let name = read_name(body, &mut idx)?;
                        // kind byte: 0 func (typeidx), 1 table, 2 memory,
                        // 3 global, 4 tag — each followed by its type fields;
                        // we only need the names, so skip the kind byte's
                        // payload conservatively by not advancing further:
                        // entries are self-delimited only through their type
                        // descriptor, so parse it minimally per kind.
                        let kind = body.get(idx).ok_or(GuestAuditError::Truncated)?;
                        idx += 1;
                        match kind {
                            0 => {
                                let _ = read_uleb128(body, &mut idx)?; // typeidx
                            }
                            1 => {
                                // table: reftype (possibly multi-byte) + limits
                                skip_valtype(body, &mut idx, true)?; // reftype
                                skip_limits(body, &mut idx)?;
                            }
                            2 => skip_limits(body, &mut idx)?, // memory limits
                            3 => {
                                // global: valtype + mutability (1 byte)
                                skip_valtype(body, &mut idx, false)?; // valtype
                                take_byte(body, &mut idx)?; // mutability
                            }
                            4 => {
                                // tag: attribute byte (only 0 = exception defined)
                                // then the type index.
                                let attr = *body.get(idx).ok_or(GuestAuditError::Truncated)?;
                                idx += 1;
                                if attr != 0 {
                                    return Err(GuestAuditError::InvalidTagAttribute(attr));
                                }
                                let _ = read_uleb128(body, &mut idx)?; // typeidx
                            }
                            k => return Err(GuestAuditError::InvalidImportKind(*k)),
                        }
                        out.push(format!("{module}::{name}"));
                    }
                    if idx != body.len() {
                        return Err(GuestAuditError::TrailingBytes);
                    }
                }
            }
            3 => census.functions = read_uleb128(body, &mut 0usize)?,
            5 => census.memory = read_uleb128(body, &mut 0usize)?,
            7 => census.exports = read_uleb128(body, &mut 0usize)?,
            // 4 table, 6 global, 8 start, 9 element, 10 code, 11 data,
            // 12 data-count — counted in `sections_checked` only.
            _ => {}
        }
    }
    Ok((census, sections_checked))
}

/// Read one fixed-size byte, typed `Truncated` when absent.
fn take_byte(data: &[u8], idx: &mut usize) -> Result<u8, GuestAuditError> {
    let b = *data.get(*idx).ok_or(GuestAuditError::Truncated)?;
    *idx += 1;
    Ok(b)
}

/// Skip a heap type: one abstract-heap byte, or a non-negative s33 type index.
fn skip_heaptype(data: &[u8], idx: &mut usize) -> Result<(), GuestAuditError> {
    let first = *data.get(*idx).ok_or(GuestAuditError::Truncated)?;
    // Abstract heap types: exn..none (0x69..=0x74) incl. func 0x70, extern 0x6F.
    if (0x69..=0x74).contains(&first) {
        *idx += 1;
        return Ok(());
    }
    // Single-byte negative s33 that is not a defined abstract type.
    if first & 0x80 == 0 && first & 0x40 != 0 {
        return Err(GuestAuditError::InvalidHeapType(first));
    }
    // Non-negative s33 type index: up to 5 bytes.
    for n in 0..5 {
        let byte = *data.get(*idx).ok_or(GuestAuditError::Truncated)?;
        *idx += 1;
        if byte & 0x80 == 0 {
            // Last byte: sign bit (0x40) must be clear; 5th byte holds only
            // 5 payload bits (0x10 and above would exceed 33 bits).
            if byte & 0x40 != 0 || (n == 4 && byte & 0x70 != 0) {
                return Err(GuestAuditError::InvalidHeapType(byte));
            }
            return Ok(());
        }
    }
    Err(GuestAuditError::MalformedLeb128)
}

/// Skip a value type (or, when `ref_only`, a reference type).
fn skip_valtype(data: &[u8], idx: &mut usize, ref_only: bool) -> Result<(), GuestAuditError> {
    let b = take_byte(data, idx)?;
    match b {
        // i32 i64 f32 f64 v128
        0x7B..=0x7F if !ref_only => Ok(()),
        // shorthand abstract reftypes: exn..none
        0x69..=0x74 => Ok(()),
        // (ref null? ht)
        0x63 | 0x64 => skip_heaptype(data, idx),
        other => Err(GuestAuditError::InvalidValType(other)),
    }
}

/// Skip one unsigned LEB128 varint of up to 64 bits (10 bytes).
fn skip_uleb64(data: &[u8], idx: &mut usize) -> Result<(), GuestAuditError> {
    for n in 0..10 {
        let byte = *data.get(*idx).ok_or(GuestAuditError::Truncated)?;
        *idx += 1;
        // 10th byte carries only bit 63: payload > 1 (or a continuation bit)
        // overflows u64.
        if n == 9 && byte & 0xFE != 0 {
            return Err(GuestAuditError::MalformedLeb128);
        }
        if byte & 0x80 == 0 {
            if n > 0 && byte == 0 {
                return Err(GuestAuditError::MalformedLeb128);
            }
            return Ok(());
        }
    }
    Err(GuestAuditError::MalformedLeb128)
}

/// Skip a limits descriptor. Flags: bit 0 = has max, bit 1 = shared,
/// bit 2 = memory64 (min/max are then u64 varints). Other bits are refused.
fn skip_limits(data: &[u8], idx: &mut usize) -> Result<(), GuestAuditError> {
    let flags = *data.get(*idx).ok_or(GuestAuditError::Truncated)?;
    *idx += 1;
    if flags & !0x07 != 0 {
        return Err(GuestAuditError::InvalidLimitsFlags(flags));
    }
    let wide = flags & 0x04 != 0;
    let one = |idx: &mut usize| -> Result<(), GuestAuditError> {
        if wide {
            skip_uleb64(data, idx)
        } else {
            read_uleb128(data, idx).map(|_| ())
        }
    };
    one(idx)?;
    if flags & 0x01 != 0 {
        one(idx)?;
    }
    Ok(())
}

// --- Production API ---------------------------------------------------------

/// Default artifact path (relative to the crate root at test time).
pub const DEFAULT_GUEST_ARTIFACT: &str =
    "target/wasm32-unknown-unknown/release/ctt_wasm_guest.wasm";

/// Census the guest wasm's import section directly from the binary.
///
/// Returns a typed [`GuestImportReceipt`]. When the artifact does not exist,
/// returns a receipt with [`GuestAuditStatus::Skipped`] and
/// [`SkipKind::ArtifactMissing`] — the honest-skip law, never a silent pass.
/// Import entries are `module::name` strings; the doctrine bound is empty.
///
/// # Errors
/// Returns [`GuestAuditError`] when the artifact exists but is not a valid
/// wasm binary (bad magic, truncation, malformed varints or names).
pub fn guest_import_census(artifact_path: &Path) -> Result<GuestImportReceipt, GuestAuditError> {
    let receipt = guest_import_listing(artifact_path)?;
    if receipt.imports.is_empty() {
        Ok(receipt)
    } else {
        Err(GuestAuditError::ImportsNonEmpty(receipt.imports))
    }
}

/// List the guest wasm's imports without enforcing the `∅` bound.
///
/// `Pass` here means only "parsed"; callers needing the doctrine verdict use
/// [`guest_import_census`], which refuses non-empty imports with
/// [`GuestAuditError::ImportsNonEmpty`].
///
/// # Errors
/// Same as [`guest_import_census`] except for the non-empty refusal.
pub fn guest_import_listing(artifact_path: &Path) -> Result<GuestImportReceipt, GuestAuditError> {
    let artifact = artifact_path.display().to_string();
    // Only NotFound is an honest skip; any other metadata failure (permission,
    // not-a-directory...) is a typed Io error, and non-regular files are
    // refused in `read_bounded` before open.
    match std::fs::symlink_metadata(artifact_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(GuestImportReceipt {
                artifact: artifact.clone(),
                imports: Vec::new(),
                sections_checked: 0,
                status: GuestAuditStatus::Skipped {
                    reason: SkipKind::ArtifactMissing { path: artifact },
                },
                tool: tool_label(),
            });
        }
        Err(e) => return Err(GuestAuditError::Io(e.to_string())),
    }
    let data = read_bounded(artifact_path, MAX_ARTIFACT_BYTES)?;
    let mut imports = Vec::new();
    let (census, sections_checked) = walk_sections(&data, Some(&mut imports))?;
    // External bytes: mismatch is impossible (duplicates refused), never assert.
    let _ = census;
    Ok(GuestImportReceipt {
        artifact,
        imports,
        sections_checked,
        status: GuestAuditStatus::Pass,
        tool: tool_label(),
    })
}

/// Census the five counted sections of a wasm artifact (types, imports,
/// functions, memory, exports) for receipt emission.
///
/// # Errors
/// Same as [`guest_import_census`] for malformed/non-wasm bytes.
pub fn section_census(artifact_path: &Path) -> Result<(SectionCensus, u32), GuestAuditError> {
    let data = read_bounded(artifact_path, MAX_ARTIFACT_BYTES)?;
    walk_sections(&data, None)
}

/// `O_NONBLOCK` per target (no libc dependency).
#[cfg(all(
    unix,
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )
))]
const O_NONBLOCK: i32 = 0x0004;
#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64"
    ))
))]
const O_NONBLOCK: i32 = 0o4000;
#[cfg(all(unix, target_os = "linux", any(target_arch = "mips", target_arch = "mips64")))]
const O_NONBLOCK: i32 = 0x0080;
#[cfg(all(unix, target_os = "linux", any(target_arch = "sparc", target_arch = "sparc64")))]
const O_NONBLOCK: i32 = 0x4000;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    ))
))]
const O_NONBLOCK: i32 = 0;

/// Maximum accepted wasm artifact size: 256 MiB.
pub const MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// Read a file of at most `cap` bytes. Checks metadata length first, then
/// reads at most `cap + 1` bytes via `Read::take` so a file that grows (or
/// lies about its length) after the check is still bounded.
///
/// # Errors
/// [`GuestAuditError::Io`] on I/O failure or when the file exceeds `cap`.
fn read_bounded(path: &Path, cap: u64) -> Result<Vec<u8>, GuestAuditError> {
    use std::io::Read as _;
    let io = |e: std::io::Error| GuestAuditError::Io(e.to_string());
    // Refuse non-regular files BEFORE open: opening a FIFO for read blocks
    // until a writer appears. Symlinks are followed to their target's type.
    let md = std::fs::symlink_metadata(path).map_err(io)?;
    let md = if md.file_type().is_symlink() { std::fs::metadata(path).map_err(io)? } else { md };
    if !md.is_file() {
        return Err(GuestAuditError::NotRegularFile(path.display().to_string()));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // O_NONBLOCK so a FIFO swapped in after the pre-open check cannot
        // block open(); the handle's own type is re-checked below.
        opts.custom_flags(O_NONBLOCK);
    }
    let file = opts.open(path).map_err(io)?;
    let opened = file.metadata().map_err(io)?;
    if !opened.is_file() {
        return Err(GuestAuditError::NotRegularFile(path.display().to_string()));
    }
    let len = opened.len();
    if len > cap {
        return Err(GuestAuditError::Io(format!("artifact is {len} bytes, cap is {cap}")));
    }
    let mut data = Vec::new();
    file.take(cap.saturating_add(1)).read_to_end(&mut data).map_err(io)?;
    if data.len() as u64 > cap {
        return Err(GuestAuditError::Io(format!("artifact exceeds cap of {cap} bytes")));
    }
    Ok(data)
}

fn tool_label() -> String {
    "parsed-bytes (hand-rolled LEB128 section walk, no wasm tooling)".to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // JUSTIFICATION: test code only
mod tests {
    use super::*;

    fn temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("guest_audit_{}_{name}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn read_bounded_at_cap_ok() {
        let p = temp_file("at_cap", &[7u8; 16]);
        assert_eq!(read_bounded(&p, 16).unwrap().len(), 16);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn read_bounded_cap_plus_one_refused() {
        let p = temp_file("over_cap", &[7u8; 17]);
        assert!(matches!(read_bounded(&p, 16), Err(GuestAuditError::Io(_))));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn read_bounded_empty_ok_and_not_wasm() {
        let p = temp_file("empty", &[]);
        assert!(read_bounded(&p, 16).unwrap().is_empty());
        assert_eq!(section_census(&p).unwrap_err(), GuestAuditError::NotWasm);
        std::fs::remove_file(&p).unwrap();
    }

    fn artifact_path() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(DEFAULT_GUEST_ARTIFACT)
    }

    /// The W4 court: over the real built artifact, imports must be ∅.
    /// Honest skip when the artifact has not been built (typed, never
    /// silent). Build command:
    /// `cargo build -p <guest-crate> --target wasm32-unknown-unknown --release`
    #[test]
    fn w4_guest_imports_are_empty() {
        let path = artifact_path();
        let receipt = guest_import_census(&path).expect("audit failed on existing artifact");
        eprintln!("{:?}", serde_json::to_string(&receipt).unwrap());
        match receipt.status {
            GuestAuditStatus::Pass => {
                // Non-empty imports surface as `Err` from the census (expect above).
                assert_eq!(
                    receipt.artifact,
                    path.display().to_string(),
                    "receipt names probed path"
                );
                assert!(receipt.sections_checked > 0, "Pass requires a real section walk");
            }
            GuestAuditStatus::Skipped { reason: SkipKind::ArtifactMissing { ref path } } => {
                assert_eq!(
                    path, &receipt.artifact,
                    "skip reason must name the probed artifact path"
                );
                assert!(receipt.imports.is_empty(), "skipped census must not fabricate imports");
            }
        }
    }

    /// The census export reports the same import count as the receipt.
    #[test]
    fn section_census_agrees_with_receipt() {
        let path = artifact_path();
        if !path.is_file() {
            // Honest skip: nothing to cross-check without the artifact.
            return;
        }
        let receipt = guest_import_census(&path).unwrap();
        let (census, checked) = section_census(&path).unwrap();
        assert_eq!(census.imports as usize, receipt.imports.len());
        assert_eq!(checked, receipt.sections_checked);
        assert!(census.exports > 0 || census.functions > 0, "a cdylib guest exports code");
    }

    /// Court logic against a real, minimal, hand-assembled wasm module:
    /// `\0asm` + version + an import section declaring one import
    /// (`env::proxy_call`). The court must see it — a census that reported ∅
    /// over this bytes would be lying.
    #[test]
    fn detects_nonzero_imports_in_real_wasm_bytes() {
        // (module (import "env" "proxy_call" (func)))
        let mut wasm = Vec::new();
        wasm.extend_from_slice(b"\0asm\x01\0\0\0");
        // import section (id 2), body: count=1, module="env", name="proxy_call", kind=0 func, typeidx=0
        let mut body = Vec::new();
        body.push(0x01); // 1 import
        body.push(0x03);
        body.extend_from_slice(b"env");
        body.push(0x0A);
        body.extend_from_slice(b"proxy_call");
        body.push(0x00); // kind: func
        body.push(0x00); // typeidx 0
        wasm.push(2); // section id
        wasm.push(body.len() as u8);
        wasm.extend_from_slice(&body);

        let dir = std::env::temp_dir().join(format!("w4_court_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("one_import.wasm");
        std::fs::write(&path, &wasm).unwrap();

        assert_eq!(
            guest_import_census(&path).unwrap_err(),
            GuestAuditError::ImportsNonEmpty(vec!["env::proxy_call".to_string()])
        );
        let receipt = guest_import_listing(&path).unwrap();
        assert_eq!(receipt.status, GuestAuditStatus::Pass);
        assert_eq!(receipt.imports, vec!["env::proxy_call".to_string()]);
        let (census, _) = section_census(&path).unwrap();
        assert_eq!(census.imports, 1);
        assert_eq!(census.types, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Same hand-assembled module with zero imports: census must be ∅ — the
    /// shape a conforming guest compiles to.
    #[test]
    fn accepts_empty_import_section() {
        let mut wasm = Vec::new();
        wasm.extend_from_slice(b"\0asm\x01\0\0\0");
        let body = [0x00u8]; // count = 0 imports
        wasm.push(2);
        wasm.push(body.len() as u8);
        wasm.extend_from_slice(&body);

        let dir = std::env::temp_dir().join(format!("w4_court0_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("no_imports.wasm");
        std::fs::write(&path, &wasm).unwrap();

        let receipt = guest_import_census(&path).unwrap();
        assert_eq!(receipt.status, GuestAuditStatus::Pass);
        assert!(receipt.imports.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Missing artifact → typed skip, not an error and not a silent pass.
    #[test]
    fn missing_artifact_is_typed_skip() {
        let path = std::env::temp_dir().join(format!("w4_absent_{}.wasm", std::process::id()));
        let receipt = guest_import_census(&path).unwrap();
        assert_eq!(
            receipt.status,
            GuestAuditStatus::Skipped {
                reason: SkipKind::ArtifactMissing { path: path.display().to_string() },
            }
        );
        assert!(receipt.imports.is_empty());
    }

    /// Non-wasm bytes are refused with `NotWasm`, never read as a census.
    #[test]
    fn non_wasm_bytes_are_refused() {
        let dir = std::env::temp_dir().join(format!("w4_bad_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("elf.wasm");
        std::fs::write(&path, b"\x7fELF...........").unwrap();
        assert_eq!(guest_import_census(&path).unwrap_err(), GuestAuditError::NotWasm);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn module_with_import_body(body: &[u8]) -> Vec<u8> {
        let mut wasm = b"\0asm\x01\0\0\0".to_vec();
        wasm.push(2);
        wasm.push(body.len() as u8);
        wasm.extend_from_slice(body);
        wasm
    }

    fn import_prefix(count: u8) -> Vec<u8> {
        let mut b = vec![count, 1, b'm', 1, b'n'];
        b.shrink_to_fit();
        b
    }

    #[test]
    fn directory_is_refused_not_skipped() {
        let dir = std::env::temp_dir().join(format!("w4_dir_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(matches!(guest_import_census(&dir), Err(GuestAuditError::NotRegularFile(_))));
        assert!(matches!(section_census(&dir), Err(GuestAuditError::NotRegularFile(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn fifo_is_refused_without_blocking() {
        let path = std::env::temp_dir().join(format!("w4_fifo_{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let ok = std::process::Command::new("mkfifo").arg(&path).status().unwrap().success();
        assert!(ok, "mkfifo must succeed for this court");
        // Would hang forever on open() if the regular-file check were missing.
        assert!(matches!(guest_import_census(&path), Err(GuestAuditError::NotRegularFile(_))));
        assert!(matches!(section_census(&path), Err(GuestAuditError::NotRegularFile(_))));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn not_a_directory_component_is_io_not_skip() {
        let file = temp_file("parent_file", b"x");
        let child = file.join("child.wasm");
        // ENOTDIR is not NotFound: typed Io, never ArtifactMissing.
        assert!(matches!(guest_import_census(&child), Err(GuestAuditError::Io(_))));
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn tag_import_reads_attribute_and_type_index() {
        let mut body = import_prefix(1);
        body.extend_from_slice(&[4, 0, 0]); // kind tag, attr 0, typeidx 0
        let p = temp_file("tag_ok.wasm", &module_with_import_body(&body));
        let r = guest_import_listing(&p).unwrap();
        assert_eq!(r.imports, vec!["m::n".to_string()]);
        std::fs::remove_file(&p).unwrap();

        let mut bad = import_prefix(1);
        bad.extend_from_slice(&[4, 1, 0]); // attr 1 is undefined
        let p = temp_file("tag_bad.wasm", &module_with_import_body(&bad));
        assert_eq!(guest_import_census(&p).unwrap_err(), GuestAuditError::InvalidTagAttribute(1));
        std::fs::remove_file(&p).unwrap();

        let mut trunc = import_prefix(1);
        trunc.extend_from_slice(&[4, 0]); // type index missing
        let p = temp_file("tag_trunc.wasm", &module_with_import_body(&trunc));
        assert_eq!(guest_import_census(&p).unwrap_err(), GuestAuditError::Truncated);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn memory64_limits_use_wide_varints() {
        // flags 0x05 = memory64 + has-max; min = 2^32 (5-byte-plus LEB), max = 2^33.
        let mut body = import_prefix(1);
        body.extend_from_slice(&[2, 0x05]);
        body.extend_from_slice(&[0x80, 0x80, 0x80, 0x80, 0x10]); // 2^32
        body.extend_from_slice(&[0x80, 0x80, 0x80, 0x80, 0x20]); // 2^33
        let p = temp_file("mem64.wasm", &module_with_import_body(&body));
        let r = guest_import_listing(&p).unwrap();
        assert_eq!(r.imports, vec!["m::n".to_string()]);
        std::fs::remove_file(&p).unwrap();

        // Same bytes without the memory64 bit: the 32-bit varint overflows.
        let mut narrow = import_prefix(1);
        narrow.extend_from_slice(&[2, 0x01, 0x80, 0x80, 0x80, 0x80, 0x10]);
        let p = temp_file("mem32_overlong.wasm", &module_with_import_body(&narrow));
        assert_eq!(guest_import_census(&p).unwrap_err(), GuestAuditError::MalformedLeb128);
        std::fs::remove_file(&p).unwrap();

        // Undefined flag bit refused with a typed error.
        let mut junk = import_prefix(1);
        junk.extend_from_slice(&[2, 0x08, 0x00]);
        let p = temp_file("mem_badflags.wasm", &module_with_import_body(&junk));
        assert_eq!(guest_import_census(&p).unwrap_err(), GuestAuditError::InvalidLimitsFlags(8));
        std::fs::remove_file(&p).unwrap();
    }

    fn census_of(name: &str, wasm: &[u8]) -> Result<GuestImportReceipt, GuestAuditError> {
        let p = temp_file(name, wasm);
        let r = guest_import_listing(&p);
        std::fs::remove_file(&p).unwrap();
        r
    }

    fn import_with_type(type_bytes: &[u8]) -> Vec<u8> {
        let mut body = import_prefix(1);
        body.extend_from_slice(type_bytes);
        module_with_import_body(&body)
    }

    #[test]
    fn nonempty_imports_refused_by_census_not_pass() {
        let p = temp_file("refuse_nonempty.wasm", &import_with_type(&[0, 0]));
        let err = guest_import_census(&p).unwrap_err();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(err, GuestAuditError::ImportsNonEmpty(vec!["m::n".to_string()]));
    }

    #[test]
    fn unknown_section_ids_refused() {
        for id in [14u8, 42, 0xFF] {
            let wasm = module_with_sections(&[&[id, 1, 0]]);
            assert_eq!(
                census_of("unk_sec.wasm", &wasm).unwrap_err(),
                GuestAuditError::UnknownSectionId(id)
            );
        }
    }

    #[test]
    fn multibyte_reftype_table_import_parsed_in_sync() {
        // table (ref null $t5): 0x63 0x05, limits 0 min=1.
        let w = import_with_type(&[1, 0x63, 0x05, 0x00, 0x01]);
        assert_eq!(census_of("tbl_gc.wasm", &w).unwrap().imports, vec!["m::n".to_string()]);
        // table (ref func): 0x64 0x70
        let w = import_with_type(&[1, 0x64, 0x70, 0x00, 0x01]);
        assert!(census_of("tbl_ref_func.wasm", &w).is_ok());
        // multi-byte type index 200 = 0xC8 0x01
        let w = import_with_type(&[1, 0x63, 0xC8, 0x01, 0x00, 0x01]);
        assert!(census_of("tbl_idx200.wasm", &w).is_ok());
        // global (ref null $t5) const
        let w = import_with_type(&[3, 0x63, 0x05, 0x00]);
        assert!(census_of("glob_gc.wasm", &w).is_ok());
        // shorthand funcref global, mutable
        let w = import_with_type(&[3, 0x70, 0x01]);
        assert!(census_of("glob_funcref.wasm", &w).is_ok());
    }

    #[test]
    fn unknown_heap_and_val_types_refused() {
        // negative single-byte heap type 0x40 is undefined
        let w = import_with_type(&[1, 0x63, 0x40, 0x00, 0x01]);
        assert_eq!(
            census_of("heap_bad.wasm", &w).unwrap_err(),
            GuestAuditError::InvalidHeapType(0x40)
        );
        // table element type must be a reftype: i32 refused
        let w = import_with_type(&[1, 0x7F, 0x00, 0x01]);
        assert_eq!(
            census_of("tbl_i32.wasm", &w).unwrap_err(),
            GuestAuditError::InvalidValType(0x7F)
        );
        // undefined global valtype
        let w = import_with_type(&[3, 0x00, 0x00]);
        assert_eq!(census_of("glob_bad.wasm", &w).unwrap_err(), GuestAuditError::InvalidValType(0));
        // truncated heap type
        let w = import_with_type(&[3, 0x63]);
        assert_eq!(census_of("heap_trunc.wasm", &w).unwrap_err(), GuestAuditError::Truncated);
    }

    #[test]
    fn skip_uleb64_rejects_tenth_byte_payload_over_one() {
        let mut ok = vec![0x80u8; 9];
        ok.push(0x01);
        let mut i = 0;
        assert!(skip_uleb64(&ok, &mut i).is_ok());
        assert_eq!(i, 10);
        let mut bad = vec![0x80u8; 9];
        bad.push(0x02);
        let mut i = 0;
        assert_eq!(skip_uleb64(&bad, &mut i).unwrap_err(), GuestAuditError::MalformedLeb128);
        // via memory64 limits in an import
        let mut t = vec![2u8, 0x04];
        t.extend_from_slice(&bad);
        let w = import_with_type(&t);
        assert_eq!(census_of("mem64_over.wasm", &w).unwrap_err(), GuestAuditError::MalformedLeb128);
    }

    #[test]
    fn component_header_with_import_section_id_10_refused() {
        let mut wasm = b"\0asm\x0d\x00\x01\x00".to_vec();
        wasm.extend_from_slice(&[10, 1, 0]);
        assert_eq!(
            census_of("component.wasm", &wasm).unwrap_err(),
            GuestAuditError::ComponentRefused
        );
    }

    #[test]
    fn non_one_core_version_refused() {
        let wasm = b"\0asm\x02\x00\x00\x00".to_vec();
        assert_eq!(
            census_of("v2.wasm", &wasm).unwrap_err(),
            GuestAuditError::UnsupportedVersion(2)
        );
    }

    #[test]
    fn duplicate_import_sections_refused() {
        let mut wasm = b"\0asm\x01\0\0\0".to_vec();
        wasm.extend_from_slice(&[2, 1, 0, 2, 1, 0]);
        assert_eq!(
            census_of("dup.wasm", &wasm).unwrap_err(),
            GuestAuditError::DuplicateImportSection
        );
        let p = temp_file("dup_census.wasm", &wasm);
        assert_eq!(section_census(&p).unwrap_err(), GuestAuditError::DuplicateImportSection);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn truncated_global_import_is_truncated() {
        let mut body = import_prefix(1);
        body.extend_from_slice(&[3, 0x7F]); // global, valtype i32, mutability missing
        assert_eq!(
            census_of("glob_trunc.wasm", &module_with_import_body(&body)).unwrap_err(),
            GuestAuditError::Truncated
        );
        let mut tbl = import_prefix(1);
        tbl.push(1); // table kind, reftype missing
        assert_eq!(
            census_of("tbl_trunc.wasm", &module_with_import_body(&tbl)).unwrap_err(),
            GuestAuditError::Truncated
        );
    }

    #[test]
    fn trailing_garbage_in_import_section_refused() {
        let mut body = import_prefix(1);
        body.extend_from_slice(&[0, 0, 0xFF]); // func typeidx 0, then junk
        assert_eq!(
            census_of("trail.wasm", &module_with_import_body(&body)).unwrap_err(),
            GuestAuditError::TrailingBytes
        );
    }

    #[test]
    fn valid_minimal_module_still_passes() {
        let r = census_of("minimal.wasm", b"\0asm\x01\0\0\0").unwrap();
        assert_eq!(r.status, GuestAuditStatus::Pass);
        assert!(r.imports.is_empty());
        let mut body = import_prefix(1);
        body.extend_from_slice(&[3, 0x7F, 0x00]);
        let r = census_of("glob_ok.wasm", &module_with_import_body(&body)).unwrap();
        assert_eq!(r.imports, vec!["m::n".to_string()]);
    }

    fn module_with_sections(sections: &[&[u8]]) -> Vec<u8> {
        let mut wasm = b"\0asm\x01\0\0\0".to_vec();
        for s in sections {
            wasm.extend_from_slice(s);
        }
        wasm
    }

    #[test]
    fn non_minimal_leb128_refused() {
        // Section size encoded as 5-byte padded zero: 0x80 0x80 0x80 0x80 0x00.
        let wasm = module_with_sections(&[&[3, 0x80, 0x80, 0x80, 0x80, 0x00]]);
        assert_eq!(
            census_of("nonmin_size.wasm", &wasm).unwrap_err(),
            GuestAuditError::MalformedLeb128
        );
        // Padded entry count inside a function section.
        let wasm = module_with_sections(&[&[3, 2, 0x80, 0x00]]);
        assert_eq!(
            census_of("nonmin_count.wasm", &wasm).unwrap_err(),
            GuestAuditError::MalformedLeb128
        );
        // Minimal multi-byte value still accepted (128 = 0x80 0x01).
        let wasm = module_with_sections(&[&[3, 2, 0x80, 0x01]]);
        assert!(census_of("min_multi.wasm", &wasm).is_ok());
    }

    #[test]
    fn out_of_order_sections_refused() {
        // function(3) before type(1)
        let wasm = module_with_sections(&[&[3, 1, 0], &[1, 1, 0]]);
        assert_eq!(
            census_of("ooo.wasm", &wasm).unwrap_err(),
            GuestAuditError::SectionOutOfOrder(1)
        );
        // data(11) before code(10)
        let wasm = module_with_sections(&[&[11, 1, 0], &[10, 1, 0]]);
        assert_eq!(
            census_of("ooo2.wasm", &wasm).unwrap_err(),
            GuestAuditError::SectionOutOfOrder(10)
        );
        // global(6) before tag(13) is out of order; tag after memory is fine.
        let wasm = module_with_sections(&[&[6, 1, 0], &[13, 1, 0]]);
        assert_eq!(
            census_of("ooo3.wasm", &wasm).unwrap_err(),
            GuestAuditError::SectionOutOfOrder(13)
        );
        // datacount(12) before code(10) is the lawful order.
        let wasm = module_with_sections(&[
            &[1, 1, 0],
            &[5, 1, 0],
            &[13, 1, 0],
            &[6, 1, 0],
            &[12, 1, 0],
            &[10, 1, 0],
            &[11, 1, 0],
        ]);
        assert!(census_of("ordered.wasm", &wasm).is_ok());
    }

    #[test]
    fn duplicate_non_import_sections_refused() {
        let wasm = module_with_sections(&[&[1, 1, 0], &[1, 1, 0]]);
        assert_eq!(
            census_of("dup1.wasm", &wasm).unwrap_err(),
            GuestAuditError::DuplicateSection(1)
        );
        let wasm = module_with_sections(&[&[10, 1, 0], &[10, 1, 0]]);
        assert_eq!(
            census_of("dup10.wasm", &wasm).unwrap_err(),
            GuestAuditError::DuplicateSection(10)
        );
    }

    #[test]
    fn invalid_import_kind_and_tag_attribute_typed() {
        let mut body = import_prefix(1);
        body.extend_from_slice(&[5, 0]);
        assert_eq!(
            census_of("kind5.wasm", &module_with_import_body(&body)).unwrap_err(),
            GuestAuditError::InvalidImportKind(5)
        );
        let mut body = import_prefix(1);
        body.extend_from_slice(&[4, 2, 0]);
        assert_eq!(
            census_of("tagattr.wasm", &module_with_import_body(&body)).unwrap_err(),
            GuestAuditError::InvalidTagAttribute(2)
        );
    }

    #[test]
    fn custom_section_name_validated_and_allowed_anywhere() {
        // Custom section with name "ab" + payload, between and after others.
        let custom: &[u8] = &[0, 4, 2, b'a', b'b', 0xFF];
        let wasm = module_with_sections(&[custom, &[1, 1, 0], custom, &[3, 1, 0], custom]);
        let r = census_of("custom_ok.wasm", &wasm).unwrap();
        assert_eq!(r.sections_checked, 5);
        // Name length exceeds section bounds.
        let wasm = module_with_sections(&[&[0, 2, 5, b'a']]);
        assert_eq!(census_of("custom_trunc.wasm", &wasm).unwrap_err(), GuestAuditError::Truncated);
        // Empty custom section: no name length at all.
        let wasm = module_with_sections(&[&[0, 0]]);
        assert_eq!(census_of("custom_empty.wasm", &wasm).unwrap_err(), GuestAuditError::Truncated);
    }

    /// Receipt model round-trips through the wire format.
    #[test]
    fn receipt_round_trips() {
        let receipt = GuestImportReceipt {
            artifact: DEFAULT_GUEST_ARTIFACT.to_string(),
            imports: vec!["env::proxy_call".to_string()],
            sections_checked: 7,
            status: GuestAuditStatus::Pass,
            tool: tool_label(),
        };
        let json = serde_json::to_string(&receipt).unwrap();
        let back: GuestImportReceipt = serde_json::from_str(&json).unwrap();
        assert_eq!(back, receipt);
    }
}
