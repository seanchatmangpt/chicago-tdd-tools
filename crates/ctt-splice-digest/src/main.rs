//! ctt-splice-digest — splice the CTT_MODULE_DIGEST static into the guest wasm
//! artifact (W-ABI2 §2 splice pipeline).
//!
//! The guest declares a 32-byte zero-initialized static (`CTT_MODULE_DIGEST`)
//! that lands as a zero run in the wasm data section. This tool:
//!
//! 1. walks the wasm binary (LEB128 section ids/sizes) to the data section,
//! 2. locates the unique maximal 32-byte all-zero run in an active segment
//!    payload (refusing typed when absent or ambiguous),
//! 3. computes `digest = BLAKE3(artifact with slot zeroed)` and writes the 32
//!    digest bytes into the slot in place (length-preserving),
//! 4. `--verify` re-reads the artifact, zeroes the slot, recomputes, and
//!    asserts splice == recompute, length unchanged, digest non-zero.
//!
//! Slot forms:
//! - **Marker-prefixed (preferred)**: the 8-byte `SLOT_MARKER` immediately
//!   followed by the 32 slot bytes. The marker survives splicing, so `--verify`
//!   locates the slot once and hashes once (O(artifact)).
//! - **Legacy bare slot**: a maximal run of exactly 32 zero bytes. Only found
//!   before splicing; `--verify` of a legacy artifact falls back to a
//!   self-verifying window search (O(payload x artifact)). Use the marker form.
//!
//! Splice writes a temp file in the artifact's directory, fsyncs, copies the
//! original permissions, then renames over the artifact (atomic replace).
//!
//! Fail closed: every failure path is a typed error and exit 1.

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::process::ExitCode;

const SLOT_LEN: usize = 32;
/// Marker preceding the slot in the marker-prefixed form.
const SLOT_MARKER: &[u8; 8] = b"CTTDIGv1";
const WASM_MAGIC: [u8; 4] = *b"\0asm";
const SECTION_DATA: u8 = 11;
/// Maximum encoded length of an i32/i64 SLEB128 const operand.
const MAX_SLEB_LEN: usize = 10;

/// Typed failure surface. Every variant is fail-closed: no silent success.
#[derive(Debug)]
enum SpliceError {
    /// CLI usage error (missing artifact path argument).
    Usage,
    /// Artifact file could not be read (missing path, permissions, ...).
    ArtifactRead { path: String, source: std::io::Error },
    /// Artifact file could not be written back in place.
    ArtifactWrite { path: String, source: std::io::Error },
    /// Not a wasm module (bad magic or version).
    NotWasm { reason: String },
    /// Section framing is corrupt (truncated LEB128, section overruns file).
    Unparseable { reason: String },
    /// Data section present but no 32-byte zero run found.
    MissingSlot,
    /// More than one candidate zero run (or a run longer than 32 bytes): the
    /// CTT_MODULE_DIGEST slot cannot be identified uniquely.
    AmbiguousSlot { candidates: usize },
    /// A data segment's offset expression is not a supported const form, so
    /// the segment payload cannot be bounded safely.
    UnsupportedSegment { reason: String },
    /// Section id byte >= 0x80: the wasm binary format encodes section ids as
    /// a single byte, so a multi-byte LEB128 id is malformed.
    BadSectionId { id: u8 },
    /// Artifact changed length across splice (must be length-preserving).
    LengthChanged { before: u64, after: u64 },
    /// The spliced slot is all-zero (digest must be non-zero).
    ZeroDigest,
    /// The slot was located but its bytes differ from BLAKE3(artifact with
    /// slot zeroed): the artifact was modified after splice, or spliced wrongly.
    DigestMismatch,
}

impl fmt::Display for SpliceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => write!(f, "usage: ctt-splice-digest [--verify] <artifact.wasm>"),
            Self::ArtifactRead { path, source } => {
                write!(f, "cannot read artifact {path}: {source}")
            }
            Self::ArtifactWrite { path, source } => {
                write!(f, "cannot write artifact {path}: {source}")
            }
            Self::NotWasm { reason } => write!(f, "not a wasm module: {reason}"),
            Self::Unparseable { reason } => write!(f, "unparseable wasm section: {reason}"),
            Self::MissingSlot => write!(
                f,
                "no {SLOT_LEN}-byte zero slot for CTT_MODULE_DIGEST found in data section"
            ),
            Self::AmbiguousSlot { candidates } => write!(
                f,
                "ambiguous CTT_MODULE_DIGEST slot: {candidates} candidate zero runs in data section"
            ),
            Self::UnsupportedSegment { reason } => {
                write!(f, "unsupported data segment form: {reason}")
            }
            Self::BadSectionId { id } => {
                write!(f, "malformed section id byte 0x{id:02x} (must be < 0x80)")
            }
            Self::LengthChanged { before, after } => {
                write!(f, "artifact length changed: {before} -> {after}")
            }
            Self::ZeroDigest => write!(f, "spliced digest is all-zero"),
            Self::DigestMismatch => {
                write!(f, "slot digest does not match BLAKE3 of artifact with slot zeroed")
            }
        }
    }
}

/// Reads one unsigned LEB128 value from `bytes` starting at `pos`.
/// Returns `(value, new_pos)` or `None` on truncation/overflow.
fn read_leb128_u32(bytes: &[u8], pos: usize) -> Option<(u32, usize)> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    let mut i = pos;
    loop {
        let b = *bytes.get(i)?;
        i += 1;
        // 5 bytes max for u32 (last byte may only carry 4 bits).
        if shift >= 32 || (shift == 28 && b & 0x70 != 0) {
            return None;
        }
        result |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some((u32::try_from(result).ok()?, i));
        }
        shift += 7;
    }
}

/// Locates every data section (id 11) body range in the wasm binary.
fn find_data_sections(bytes: &[u8]) -> Result<Vec<(usize, usize)>, SpliceError> {
    if bytes.len() < 8 || bytes[..4] != WASM_MAGIC {
        return Err(SpliceError::NotWasm { reason: "missing \\0asm magic".into() });
    }
    if bytes[4..8] != [0x01, 0x00, 0x00, 0x00] {
        return Err(SpliceError::NotWasm { reason: "unsupported wasm version".into() });
    }
    let mut sections = Vec::new();
    let mut pos = 8usize;
    while pos < bytes.len() {
        // Section id is a single byte per the wasm binary format (not LEB128).
        let id = *bytes
            .get(pos)
            .ok_or(SpliceError::Unparseable { reason: "truncated section id".into() })?;
        if id >= 0x80 {
            return Err(SpliceError::BadSectionId { id });
        }
        let after_id = pos + 1;
        let (size, after_size) = read_leb128_u32(bytes, after_id)
            .ok_or(SpliceError::Unparseable { reason: "truncated section size".into() })?;
        let start = after_size;
        let end = start
            .checked_add(size as usize)
            .filter(|&e| e <= bytes.len())
            .ok_or(SpliceError::Unparseable { reason: format!("section id {id} overruns file") })?;
        if id == SECTION_DATA {
            sections.push((start, end));
        }
        pos = end;
    }
    Ok(sections)
}

/// Parses active data segments of one data section body, returning
/// `(file_offset_of_payload, payload)` pairs.
fn active_segment_payloads(
    bytes: &[u8],
    body: (usize, usize),
) -> Result<Vec<(usize, &[u8])>, SpliceError> {
    let (mut pos, end) = body;
    let (count, after) = read_leb128_u32(bytes, pos)
        .ok_or(SpliceError::Unparseable { reason: "truncated segment count".into() })?;
    pos = after;
    let mut payloads = Vec::new();
    for seg in 0..count {
        let (flags, after) = read_leb128_u32(bytes, pos).ok_or(SpliceError::Unparseable {
            reason: format!("segment {seg}: truncated flags"),
        })?;
        pos = after;
        // Active with flat memory index (0) or explicit memidx (2). Passive
        // (1) and other forms carry no static slot; skip their bodies safely.
        if flags == 0 {
            // offset expr follows directly
        } else if flags == 2 {
            let (_memidx, after) = read_leb128_u32(bytes, pos).ok_or(SpliceError::Unparseable {
                reason: format!("segment {seg}: truncated memidx"),
            })?;
            pos = after;
        } else {
            // Passive/declarative: payload length-prefixed, not static data.
            let (len, after) = read_leb128_u32(bytes, pos).ok_or(SpliceError::Unparseable {
                reason: format!("segment {seg}: truncated passive length"),
            })?;
            pos = after.checked_add(len as usize).filter(|&p| p <= end).ok_or(
                SpliceError::Unparseable {
                    reason: format!("segment {seg}: passive payload overruns section"),
                },
            )?;
            continue;
        }
        // Minimal const-expr parse: i32.const/i64.const <sleb> end, or
        // global.get <idx>. Anything else is refused (fail closed).
        let opcode = *bytes.get(pos).ok_or(SpliceError::UnsupportedSegment {
            reason: format!("segment {seg}: truncated offset expr"),
        })?;
        pos += 1;
        match opcode {
            0x41 | 0x42 => {
                // signed LEB128 payload — skip it
                let mut i = pos;
                loop {
                    let b = *bytes.get(i).ok_or(SpliceError::UnsupportedSegment {
                        reason: format!("segment {seg}: truncated const operand"),
                    })?;
                    i += 1;
                    if b & 0x80 == 0 {
                        break;
                    }
                    // SLEB128 of an i64 is at most 10 bytes.
                    if i - pos >= MAX_SLEB_LEN {
                        return Err(SpliceError::UnsupportedSegment {
                            reason: format!(
                                "segment {seg}: const operand exceeds {MAX_SLEB_LEN} bytes"
                            ),
                        });
                    }
                }
                pos = i;
            }
            0x23 => {
                let (_, after) =
                    read_leb128_u32(bytes, pos).ok_or(SpliceError::UnsupportedSegment {
                        reason: format!("segment {seg}: truncated global index"),
                    })?;
                pos = after;
            }
            other => {
                return Err(SpliceError::UnsupportedSegment {
                    reason: format!("segment {seg}: offset expr opcode 0x{other:02x}"),
                })
            }
        }
        if *bytes.get(pos).ok_or(SpliceError::UnsupportedSegment {
            reason: format!("segment {seg}: missing expr end"),
        })? != 0x0b
        {
            return Err(SpliceError::UnsupportedSegment {
                reason: format!("segment {seg}: offset expr not terminated by end (0x0b)"),
            });
        }
        pos += 1;
        let (len, after) = read_leb128_u32(bytes, pos).ok_or(SpliceError::Unparseable {
            reason: format!("segment {seg}: truncated data length"),
        })?;
        let payload_start = after;
        let payload_end = payload_start.checked_add(len as usize).filter(|&p| p <= end).ok_or(
            SpliceError::Unparseable { reason: format!("segment {seg}: payload overruns section") },
        )?;
        payloads.push((payload_start, &bytes[payload_start..payload_end]));
        pos = payload_end;
    }
    Ok(payloads)
}

/// Candidate slot: file offset of a maximal all-zero run of exactly
/// `SLOT_LEN` bytes within an active segment payload. Runs of other lengths
/// (including longer than 32) are not candidates — a longer run means the
/// slot boundary is not identifiable.
fn find_zero_slot(bytes: &[u8]) -> Result<usize, SpliceError> {
    let mut candidates: Vec<usize> = Vec::new();
    for body in find_data_sections(bytes)? {
        for (payload_off, payload) in active_segment_payloads(bytes, body)? {
            let mut i = 0usize;
            while i < payload.len() {
                if payload[i] != 0 {
                    i += 1;
                    continue;
                }
                let run_start = i;
                while i < payload.len() && payload[i] == 0 {
                    i += 1;
                }
                if i - run_start == SLOT_LEN {
                    candidates.push(payload_off + run_start);
                }
            }
        }
    }
    match candidates.len() {
        1 => Ok(candidates[0]),
        0 => Err(SpliceError::MissingSlot),
        n => Err(SpliceError::AmbiguousSlot { candidates: n }),
    }
}

/// Locates a marker-prefixed slot: the unique occurrence of `SLOT_MARKER` in
/// an active segment payload, followed by `SLOT_LEN` bytes in the same payload.
/// `Ok(None)` when no marker occurs (caller falls back to the legacy form).
fn find_marker_slot(bytes: &[u8]) -> Result<Option<usize>, SpliceError> {
    // Every occurrence with a full tail, and the subset that looks like a real
    // slot: tail all-zero (unspliced) or equal to the digest of the artifact
    // with that tail zeroed (already spliced / re-splice).
    let mut occurrences: Vec<usize> = Vec::new();
    for body in find_data_sections(bytes)? {
        for (payload_off, payload) in active_segment_payloads(bytes, body)? {
            let need = SLOT_MARKER.len() + SLOT_LEN;
            if payload.len() < SLOT_MARKER.len() {
                continue;
            }
            for w in 0..=payload.len() - SLOT_MARKER.len() {
                if payload[w..w + SLOT_MARKER.len()] == SLOT_MARKER[..] {
                    if w + need > payload.len() {
                        // Marker bytes without a full slot tail are payload
                        // data, not a marker.
                        continue;
                    }
                    occurrences.push(payload_off + w + SLOT_MARKER.len());
                }
            }
        }
    }
    let candidates: Vec<usize> = occurrences
        .iter()
        .copied()
        .filter(|&slot| {
            let tail = &bytes[slot..slot + SLOT_LEN];
            tail.iter().all(|&b| b == 0) || digest_zeroed(bytes, slot).as_bytes() == tail
        })
        .collect();
    match (candidates.len(), occurrences.len()) {
        (_, 0) => Ok(None),
        (1, _) => Ok(Some(candidates[0])),
        // A lone occurrence that matches neither form is a tampered slot:
        // return it so verify reports DigestMismatch rather than MissingSlot.
        (0, 1) => Ok(Some(occurrences[0])),
        (0, n) => Err(SpliceError::AmbiguousSlot { candidates: n }),
        (n, _) => Err(SpliceError::AmbiguousSlot { candidates: n }),
    }
}

/// Locates the slot: marker-prefixed form first, then the legacy bare
/// exact-32 zero run.
fn find_slot(bytes: &[u8]) -> Result<usize, SpliceError> {
    match find_marker_slot(bytes)? {
        Some(slot) => Ok(slot),
        None => find_zero_slot(bytes),
    }
}

#[cfg(test)]
fn zeroed_copy(bytes: &[u8], slot: usize) -> Vec<u8> {
    let mut copy = bytes.to_vec();
    copy[slot..slot + SLOT_LEN].fill(0);
    copy
}

/// BLAKE3 of `bytes` with `slot..slot+SLOT_LEN` treated as zero, hashed as
/// segments (before, 32 zeros, after) without copying the artifact.
fn digest_zeroed(bytes: &[u8], slot: usize) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&bytes[..slot]);
    hasher.update(&[0u8; SLOT_LEN]);
    hasher.update(&bytes[slot + SLOT_LEN..]);
    hasher.finalize()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Splice mode: digest = BLAKE3(artifact with slot zeroed); write digest into
/// the slot in place. Length-preserving by construction (32 bytes over 32).
fn splice(path: &str, bytes: &[u8]) -> Result<String, SpliceError> {
    let slot = find_slot(bytes)?;
    let digest = digest_zeroed(bytes, slot);
    let mut out = bytes.to_vec();
    out[slot..slot + SLOT_LEN].copy_from_slice(digest.as_bytes());
    write_atomic(path, &out)
        .map_err(|source| SpliceError::ArtifactWrite { path: path.to_string(), source })?;
    Ok(hex(digest.as_bytes()))
}

/// Writes `data` to a temp file beside `path`, fsyncs, copies the original
/// permissions, and renames over `path`. The temp file is removed on failure.
fn write_atomic(path: &str, data: &[u8]) -> std::io::Result<()> {
    // Resolve symlinks so the link's target is replaced, not the link itself.
    let target = fs::canonicalize(path)?;
    let perms = fs::metadata(&target)?.permissions();
    let base = target.file_name().map(std::ffi::OsString::from).unwrap_or_default();
    let mut attempt = 0u32;
    let (mut file, tmp) = loop {
        let mut tmp_name = base.clone();
        tmp_name.push(format!(".splice-tmp.{}.{attempt}", std::process::id()));
        let tmp = target.with_file_name(tmp_name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (file, tmp),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 64 => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        file.write_all(data)?;
        file.set_permissions(perms)?;
        file.sync_all()?;
        fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
        return result;
    }
    // Persist the rename: best-effort parent-directory fsync (the artifact is
    // already replaced; a dir-fsync failure must not fail the run).
    if let Some(parent) = target.parent() {
        sync_dir_best_effort(parent);
    }
    Ok(())
}

/// fsyncs a directory, ignoring every error (open or sync).
fn sync_dir_best_effort(dir: &std::path::Path) {
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Verify mode: re-read, locate the spliced slot, zero it, recompute, and
/// compare against the spliced bytes; assert length unchanged and digest
/// non-zero.
///
/// After a splice the 32-byte zero run is gone, so the slot cannot be found
/// by zero-run search. Instead the slot is located self-verifyingly: the
/// unique 32-byte window `w` in an active data-segment payload for which
/// `BLAKE3(artifact with w zeroed) == w` holds. A corrupted or unspliced
/// artifact therefore refuses typed (no matching window) instead of passing.
fn verify(path: &str, spliced_len_before: usize) -> Result<String, SpliceError> {
    let bytes = fs::read(path)
        .map_err(|source| SpliceError::ArtifactRead { path: path.to_string(), source })?;
    let marker_slot = find_marker_slot(&bytes)?;
    if marker_slot.is_none() && find_zero_slot(&bytes).is_ok() {
        // An exact-32 zero run still present: the artifact was never spliced.
        return Err(SpliceError::ZeroDigest);
    }
    let slot = if let Some(slot) = marker_slot {
        // Marker form: slot located once, hashed once below.
        Ok(slot)
    } else {
        // Legacy bare slot: brute-force self-verifying window search.
        let mut candidates: Vec<usize> = Vec::new();
        for body in find_data_sections(&bytes)? {
            for (payload_off, payload) in active_segment_payloads(&bytes, body)? {
                if payload.len() < SLOT_LEN {
                    continue;
                }
                for w in 0..=payload.len() - SLOT_LEN {
                    let candidate = payload_off + w;
                    let recomputed = digest_zeroed(&bytes, candidate);
                    if recomputed.as_bytes() == &bytes[candidate..candidate + SLOT_LEN] {
                        candidates.push(candidate);
                    }
                }
            }
        }
        match candidates.len() {
            1 => Ok(candidates[0]),
            0 => Err(SpliceError::MissingSlot),
            n => Err(SpliceError::AmbiguousSlot { candidates: n }),
        }
    }?;
    let spliced: [u8; SLOT_LEN] = bytes[slot..slot + SLOT_LEN]
        .try_into()
        .map_err(|_| SpliceError::Unparseable { reason: "slot range out of bounds".into() })?;
    if spliced == [0u8; SLOT_LEN] {
        return Err(SpliceError::ZeroDigest);
    }
    let recomputed = digest_zeroed(&bytes, slot);
    if spliced.as_slice() != recomputed.as_bytes() {
        return Err(SpliceError::DigestMismatch);
    }
    if bytes.len() != spliced_len_before {
        return Err(SpliceError::LengthChanged {
            before: spliced_len_before as u64,
            after: bytes.len() as u64,
        });
    }
    Ok(hex(recomputed.as_bytes()))
}

fn run() -> Result<(), SpliceError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (verify_mode, path) = match args.as_slice() {
        [p] => (false, p),
        [v, p] if v == "--verify" => (true, p),
        _ => return Err(SpliceError::Usage),
    };
    let bytes = fs::read(path)
        .map_err(|source| SpliceError::ArtifactRead { path: path.clone(), source })?;
    // Length of the module the digest is computed from (the buffer), not a
    // second read of the path.
    let len_before = bytes.len();
    let (digest_hex, mode) = if verify_mode {
        (verify(path, len_before)?, "verify")
    } else {
        let digest = splice(path, &bytes)?;
        let after = fs::read(path)
            .map_err(|source| SpliceError::ArtifactRead { path: path.clone(), source })?
            .len();
        check_len(len_before, after)?;
        (digest, "splice")
    };
    println!("{}", report_json(path, len_before, &digest_hex, mode));
    Ok(())
}

/// Splice must be length-preserving: `before` is the digested buffer length.
fn check_len(before: usize, after: usize) -> Result<(), SpliceError> {
    if before == after {
        Ok(())
    } else {
        Err(SpliceError::LengthChanged { before: before as u64, after: after as u64 })
    }
}

/// Escapes `s` as the body of an RFC 8259 JSON string.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn report_json(path: &str, len: usize, digest_hex: &str, mode: &str) -> String {
    format!(
        "{{\"path\":\"{}\",\"len\":{},\"digest_hex\":\"{}\",\"mode\":\"{}\"}}",
        json_escape(path),
        len,
        digest_hex,
        mode
    )
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-built minimal wasm module: magic + one data section with a single
    /// active segment (memory 0, offset i32.const 0) whose payload is
    /// [0xAA, 0xBB, 32 zeros, 0xCC].
    fn tiny_wasm_with_zero_slot() -> Vec<u8> {
        let mut payload: Vec<u8> = vec![0xAA, 0xBB];
        payload.extend_from_slice(&[0u8; SLOT_LEN]);
        payload.push(0xCC);

        let mut seg = vec![0x00]; // flags: active, flat memidx 0
        seg.extend_from_slice(&[0x41, 0x00, 0x0b]); // i32.const 0, end
                                                    // JUSTIFICATION: test code only; payload is 35 bytes
        seg.push(u8::try_from(payload.len()).unwrap() & 0x7f);
        seg.extend_from_slice(&payload);

        let mut data = Vec::new();
        data.push(0x01); // 1 segment
        data.extend_from_slice(&seg);

        let mut wasm = WASM_MAGIC.to_vec();
        wasm.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        wasm.push(SECTION_DATA);
        wasm.push(data.len() as u8); // section size (small enough for 1-byte LEB128)
        wasm.extend_from_slice(&data);
        wasm
    }

    #[test]
    fn splice_then_verify_roundtrip_on_tiny_wasm() {
        let dir = std::env::temp_dir().join("ctt-splice-digest-test");
        fs::create_dir_all(&dir).unwrap(); // JUSTIFICATION: test code only
        let path = dir.join("tiny.wasm");
        let wasm = tiny_wasm_with_zero_slot();
        fs::write(&path, &wasm).unwrap(); // JUSTIFICATION: test code only

        let path_str = path.to_str().unwrap(); // JUSTIFICATION: test code only
        let digest = splice(path_str, &wasm).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(digest.len(), 64);
        assert_ne!(digest, "0".repeat(64));

        // verify: splice == recompute must hold on the written artifact
        let written = fs::read(&path).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(written.len(), wasm.len(), "splice must be length-preserving");
        let verified = verify(path_str, written.len()).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(digest, verified);

        // verify refuses a zeroed slot
        let zeroed = zeroed_copy(&wasm, 8 + 1 + 1 + 1 + 1 + 1 + 1 + 2 + 2);
        let zpath = dir.join("zeroed.wasm");
        fs::write(&zpath, &zeroed).unwrap(); // JUSTIFICATION: test code only
        match verify(zpath.to_str().unwrap(), zeroed.len()) {
            // JUSTIFICATION: test code only
            Err(SpliceError::ZeroDigest) => {}
            other => panic!("expected ZeroDigest, got {other:?}"),
        }
    }

    #[test]
    fn ambiguous_two_zero_runs_refused() {
        let mut wasm = tiny_wasm_with_zero_slot();
        // Append a second data section holding another exact-32 zero run.
        let mut seg = vec![0x00, 0x41, 0x00, 0x0b, SLOT_LEN as u8];
        seg.extend_from_slice(&[0u8; SLOT_LEN]);
        let mut data = vec![0x01];
        data.extend_from_slice(&seg);
        wasm.push(SECTION_DATA);
        wasm.push(data.len() as u8);
        wasm.extend_from_slice(&data);
        assert!(matches!(find_slot(&wasm), Err(SpliceError::AmbiguousSlot { candidates: 2 })));
    }

    #[test]
    fn no_zero_run_refused() {
        let mut wasm = tiny_wasm_with_zero_slot();
        // Fill the slot run with non-zero bytes.
        let slot_in_file = 8 + 1 + 1 + 1 + 1 + 1 + 1 + 2 + 2;
        for b in &mut wasm[slot_in_file..slot_in_file + SLOT_LEN] {
            *b = 0x7f;
        }
        assert!(matches!(find_slot(&wasm), Err(SpliceError::MissingSlot)));
    }

    fn leb(mut v: u32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return out;
            }
            out.push(b | 0x80);
        }
    }

    /// Builds a wasm with one data section holding one active segment per
    /// payload, using full multi-byte LEB128 for every length.
    fn wasm_with_segments(payloads: &[Vec<u8>]) -> Vec<u8> {
        let mut data = leb(payloads.len() as u32);
        for p in payloads {
            data.extend_from_slice(&[0x00, 0x41, 0x00, 0x0b]);
            data.extend_from_slice(&leb(p.len() as u32));
            data.extend_from_slice(p);
        }
        let mut wasm = WASM_MAGIC.to_vec();
        wasm.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        wasm.push(SECTION_DATA);
        wasm.extend_from_slice(&leb(data.len() as u32));
        wasm.extend_from_slice(&data);
        wasm
    }

    fn marker_payload(prefix: usize, suffix: usize) -> Vec<u8> {
        let mut p: Vec<u8> = (0..prefix).map(|i| (i % 251) as u8 | 1).collect();
        p.extend_from_slice(SLOT_MARKER);
        p.extend_from_slice(&[0u8; SLOT_LEN]);
        p.extend((0..suffix).map(|i| (i % 241) as u8 | 1));
        p
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ctt-splice-digest-{name}"));
        fs::create_dir_all(&dir).unwrap(); // JUSTIFICATION: test code only
        dir.join("a.wasm")
    }

    #[test]
    fn multibyte_leb_multi_segment_legacy_slot_roundtrip() {
        // Slot in the second of three segments; payload and section sizes need
        // 2-byte (and 3-byte) LEB128 lengths.
        let mut second = vec![0xAA; 300];
        second.extend_from_slice(&[0u8; SLOT_LEN]);
        second.extend_from_slice(&[0xBB; 20000]);
        let wasm = wasm_with_segments(&[vec![1u8; 200], second, vec![2u8; 130]]);
        assert!(wasm[9] & 0x80 != 0, "section size must be multi-byte LEB128");
        let path = scratch("legacy-multi");
        fs::write(&path, &wasm).unwrap(); // JUSTIFICATION: test code only
        let p = path.to_str().unwrap(); // JUSTIFICATION: test code only
        let digest = splice(p, &wasm).unwrap(); // JUSTIFICATION: test code only
        let written = fs::read(&path).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(written.len(), wasm.len());
        assert_eq!(verify(p, written.len()).unwrap(), digest); // JUSTIFICATION: test code only
    }

    #[test]
    fn marker_slot_multibyte_leb_multi_segment_roundtrip_and_mismatch() {
        let wasm = wasm_with_segments(&[vec![9u8; 150], marker_payload(400, 5000), vec![7u8; 129]]);
        let path = scratch("marker-multi");
        fs::write(&path, &wasm).unwrap(); // JUSTIFICATION: test code only
        let p = path.to_str().unwrap(); // JUSTIFICATION: test code only

        // Unspliced marker artifact: slot is zero.
        assert!(matches!(verify(p, wasm.len()), Err(SpliceError::ZeroDigest)));

        let digest = splice(p, &wasm).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(verify(p, wasm.len()).unwrap(), digest); // JUSTIFICATION: test code only

        // Re-splice is idempotent.
        let again = fs::read(&path).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(splice(p, &again).unwrap(), digest); // JUSTIFICATION: test code only

        // Corrupt a byte outside the slot: DigestMismatch, not MissingSlot.
        let mut bad = fs::read(&path).unwrap(); // JUSTIFICATION: test code only
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        fs::write(&path, &bad).unwrap(); // JUSTIFICATION: test code only
        assert!(matches!(verify(p, bad.len()), Err(SpliceError::DigestMismatch)));
    }

    #[test]
    fn two_markers_are_ambiguous() {
        let wasm = wasm_with_segments(&[marker_payload(3, 3), marker_payload(5, 5)]);
        assert!(matches!(find_slot(&wasm), Err(SpliceError::AmbiguousSlot { candidates: 2 })));
    }

    #[cfg(unix)]
    #[test]
    fn splice_preserves_permissions_and_leaves_no_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        let wasm = wasm_with_segments(&[marker_payload(10, 10)]);
        let path = scratch("perms");
        fs::write(&path, &wasm).unwrap(); // JUSTIFICATION: test code only
        fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap(); // JUSTIFICATION: test code only
        splice(path.to_str().unwrap(), &wasm).unwrap(); // JUSTIFICATION: test code only
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777; // JUSTIFICATION: test code only
        assert_eq!(mode, 0o751);
        let leftovers = fs::read_dir(path.parent().unwrap()) // JUSTIFICATION: test code only
            .unwrap() // JUSTIFICATION: test code only
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".splice-tmp."))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn lone_marker_without_tail_falls_back_to_legacy_slot() {
        // Segment 1: marker bytes with only 5 bytes after (payload data).
        let mut lone = vec![0x11u8; 4];
        lone.extend_from_slice(SLOT_MARKER);
        lone.extend_from_slice(&[0x22u8; 5]);
        let mut legacy = vec![0x33u8; 10];
        legacy.extend_from_slice(&[0u8; SLOT_LEN]);
        legacy.extend_from_slice(&[0x44u8; 10]);
        let wasm = wasm_with_segments(&[lone, legacy]);
        assert!(matches!(find_marker_slot(&wasm), Ok(None)));
        let path = scratch("lone-marker");
        fs::write(&path, &wasm).unwrap(); // JUSTIFICATION: test code only
        let p = path.to_str().unwrap(); // JUSTIFICATION: test code only
        let digest = splice(p, &wasm).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(verify(p, wasm.len()).unwrap(), digest); // JUSTIFICATION: test code only
    }

    #[cfg(unix)]
    #[test]
    fn splice_through_symlink_replaces_target_not_link() {
        let wasm = wasm_with_segments(&[marker_payload(10, 10)]);
        let real = scratch("symlink-real");
        let link = real.with_file_name("link.wasm");
        let _ = fs::remove_file(&link);
        fs::write(&real, &wasm).unwrap(); // JUSTIFICATION: test code only
        std::os::unix::fs::symlink(&real, &link).unwrap(); // JUSTIFICATION: test code only
        let l = link.to_str().unwrap(); // JUSTIFICATION: test code only
        let digest = splice(l, &wasm).unwrap(); // JUSTIFICATION: test code only
        let meta = fs::symlink_metadata(&link).unwrap(); // JUSTIFICATION: test code only
        assert!(meta.file_type().is_symlink(), "link must remain a symlink");
        let real_bytes = fs::read(&real).unwrap(); // JUSTIFICATION: test code only
        assert_ne!(real_bytes, wasm, "target must be spliced");
        assert_eq!(verify(l, real_bytes.len()).unwrap(), digest); // JUSTIFICATION: test code only
    }

    #[test]
    fn big_legacy_payload_verify_is_correct() {
        let mut payload = vec![0x5Au8; 3000];
        payload.extend_from_slice(&[0u8; SLOT_LEN]);
        payload.extend_from_slice(&[0xA5u8; 3000]);
        let wasm = wasm_with_segments(&[payload]);
        let path = scratch("big-legacy");
        fs::write(&path, &wasm).unwrap(); // JUSTIFICATION: test code only
        let p = path.to_str().unwrap(); // JUSTIFICATION: test code only
        let digest = splice(p, &wasm).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(verify(p, wasm.len()).unwrap(), digest); // JUSTIFICATION: test code only
    }

    #[test]
    fn json_escape_quote_backslash_newline_and_control() {
        assert_eq!(json_escape("a\"b"), "a\\\"b");
        assert_eq!(json_escape("a\\b"), "a\\\\b");
        assert_eq!(json_escape("a\nb"), "a\\nb");
        assert_eq!(json_escape("a\u{01}b"), "a\\u0001b");
        assert_eq!(json_escape("plain/path.wasm"), "plain/path.wasm");
        let json = report_json("x\"\\\n.wasm", 3, "ab", "splice");
        assert!(json.starts_with("{\"path\":\"x\\\"\\\\\\n.wasm\",\"len\":3,"));
    }

    #[test]
    fn best_effort_dir_fsync_ignores_missing_dir() {
        // Must return normally (no panic, no error surface) for a dir that
        // cannot be opened.
        sync_dir_best_effort(std::path::Path::new("/nonexistent/ctt-splice-no-such-dir"));
        // And for a real dir.
        sync_dir_best_effort(&std::env::temp_dir());
    }

    #[test]
    fn check_len_detects_change_against_digested_buffer() {
        assert!(check_len(10, 10).is_ok());
        assert!(matches!(
            check_len(10, 11),
            Err(SpliceError::LengthChanged { before: 10, after: 11 })
        ));
    }

    #[test]
    fn embedded_marker_literal_elsewhere_is_ignored() {
        // Guest embeds the literal in a string with a non-zero 32-byte tail.
        let mut decoy = vec![0x11u8; 4];
        decoy.extend_from_slice(SLOT_MARKER);
        decoy.extend_from_slice(&[0x55u8; SLOT_LEN]);
        let wasm = wasm_with_segments(&[decoy, marker_payload(6, 6)]);
        let slot = find_marker_slot(&wasm).unwrap().unwrap(); // JUSTIFICATION: test code only
        assert_eq!(&wasm[slot..slot + SLOT_LEN], &[0u8; SLOT_LEN]);

        let path = scratch("decoy-marker");
        fs::write(&path, &wasm).unwrap(); // JUSTIFICATION: test code only
        let p = path.to_str().unwrap(); // JUSTIFICATION: test code only
        let digest = splice(p, &wasm).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(verify(p, wasm.len()).unwrap(), digest); // JUSTIFICATION: test code only
                                                            // Re-splice picks the spliced slot (tail == digest), still unique.
        let again = fs::read(&path).unwrap(); // JUSTIFICATION: test code only
        assert_eq!(splice(p, &again).unwrap(), digest); // JUSTIFICATION: test code only
    }

    #[test]
    fn two_unspliced_markers_plus_decoy_still_ambiguous() {
        let mut decoy = SLOT_MARKER.to_vec();
        decoy.extend_from_slice(&[0x55u8; SLOT_LEN]);
        let wasm = wasm_with_segments(&[decoy, marker_payload(1, 1), marker_payload(2, 2)]);
        assert!(matches!(find_slot(&wasm), Err(SpliceError::AmbiguousSlot { candidates: 2 })));
    }

    #[test]
    fn multibyte_section_id_refused_not_aliased() {
        // 0x8B 0x02 is LEB128 0x10B; `as u8` would alias it to the data section id 11.
        let mut wasm = WASM_MAGIC.to_vec();
        wasm.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        wasm.extend_from_slice(&[0x8B, 0x02, 0x00]);
        assert!(matches!(find_data_sections(&wasm), Err(SpliceError::BadSectionId { id: 0x8B })));
    }

    #[test]
    fn overlong_const_operand_refused() {
        let mut data = vec![0x01, 0x00, 0x42];
        data.extend_from_slice(&[0x80u8; 11]);
        data.extend_from_slice(&[0x00, 0x0b, 0x00]);
        let mut wasm = WASM_MAGIC.to_vec();
        wasm.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        wasm.push(SECTION_DATA);
        wasm.extend_from_slice(&leb(data.len() as u32));
        wasm.extend_from_slice(&data);
        assert!(matches!(find_slot(&wasm), Err(SpliceError::UnsupportedSegment { .. })));
    }

    #[test]
    fn non_wasm_input_refused() {
        assert!(matches!(find_slot(b"not a wasm"), Err(SpliceError::NotWasm { .. })));
    }
}
