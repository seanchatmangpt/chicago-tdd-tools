#![cfg(feature = "rig-compiler")]
//! Read-only SUT cartography, census hashing, and Rust lexical hazard scanning.
//!
//! This module takes an immutable [`SutSnapshot`] (from an in-memory map, a
//! read-only filesystem traversal refusing symlinks, or a synthetic reference
//! profile), computes a domain-separated `blake3` Merkle census, strips comments
//! and literals with a typed fail-closed lexical state machine while preserving
//! 1-to-1 line numbers, and unifies workspace-wide cone-of-influence slicing,
//! safe-Rust trap enumeration, lock inventory, `unsafe`, panic, async,
//! supply-chain trojan, and ambient-authority surfaces.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::rig_compiler::error::RigError;
use crate::rig_compiler::manifest::TargetProfile;

/// Typed lexical masking state machine refusing unterminated constructs.
#[path = "cartography/lexical.rs"]
pub mod lexical;

/// Unsafe cone-of-influence slicer tracing constructs to exported safe pub symbols.
#[path = "cartography/coi.rs"]
pub mod coi;

/// Safe-Rust trap enumerator and async/lock preemption map.
#[path = "cartography/traps.rs"]
pub mod traps;

/// Cryptographic dependency lock inventory with lifecycle scopes and edges.
#[path = "cartography/lock_inventory.rs"]
pub mod lock_inventory;

/// Domain-separation prefix for the SUT Merkle root calculation.
const MERKLE_DOMAIN: &[u8] = b"ctdd-sut-merkle-v1";

/// Domain-separation prefix for the SUT cartography digest calculation.
const CARTOGRAPHY_DOMAIN: &[u8] = b"ctdd-sut-cartography-v1";

/// Narrowing primitive cast target types (including 32-bit `wasm32` `usize`/`isize`).
const NARROWING_CAST_TARGETS: [&str; 9] =
    ["u8", "u16", "u32", "i8", "i16", "i32", "f32", "isize", "usize"];

/// Per-file cryptographic digest inside a [`SutCensus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDigest {
    /// Forward-slash normalized relative path within the SUT root.
    pub relative_path: String,
    /// Exact byte length of the file.
    pub byte_len: u64,
    /// Lowercase hexadecimal `blake3` digest of the file contents.
    pub blake3_hex: String,
}

/// Deterministic cryptographic census of an entire SUT snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SutCensus {
    /// Raw 32-byte domain-separated `blake3` Merkle root across all files.
    pub merkle_root: [u8; 32],
    /// Lowercase hexadecimal representation of `merkle_root`.
    pub merkle_root_hex: String,
    /// Total number of files in the snapshot.
    pub file_count: usize,
    /// Sum of byte lengths across all files in the snapshot.
    pub total_bytes: u64,
    /// Sorted per-file digests included in the Merkle root.
    #[serde(default)]
    pub files: Vec<FileDigest>,
}

/// Immutable, sorted in-memory snapshot of a Subject Under Test workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SutSnapshot {
    entries: BTreeMap<String, Vec<u8>>,
}

impl SutSnapshot {
    /// Constructs a [`SutSnapshot`] directly from sorted relative-path entries.
    #[must_use]
    pub const fn from_entries(entries: BTreeMap<String, Vec<u8>>) -> Self {
        Self { entries }
    }

    /// Returns a read-only reference to the underlying path-to-bytes map.
    #[must_use]
    pub const fn entries(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.entries
    }

    /// Walks `root` read-only (skipping `.git` and `target`), normalizing paths
    /// to forward slashes, refusing symlinks and special non-regular files,
    /// and capturing every regular file's bytes.
    ///
    /// # Errors
    /// Returns [`RigError::IoFailure`] if `root` does not exist, is a symlink,
    /// is not a directory, contains any symlink or non-regular special file, or
    /// any directory/file read fails.
    pub fn from_directory(root: &Path) -> Result<Self, RigError> {
        let root_meta = fs::symlink_metadata(root).map_err(|err| RigError::IoFailure {
            path: root.display().to_string(),
            detail: err.to_string(),
        })?;
        if root_meta.file_type().is_symlink() {
            return Err(RigError::IoFailure {
                path: root.display().to_string(),
                detail: String::from("symlinks are forbidden as SUT root"),
            });
        }
        if !root_meta.is_dir() {
            return Err(RigError::IoFailure {
                path: root.display().to_string(),
                detail: String::from("path is not a directory"),
            });
        }

        let mut entries = BTreeMap::new();
        let mut dir_stack = vec![root.to_path_buf()];

        while let Some(dir) = dir_stack.pop() {
            let read_dir = fs::read_dir(&dir).map_err(|err| RigError::IoFailure {
                path: dir.display().to_string(),
                detail: err.to_string(),
            })?;

            let mut child_paths = Vec::new();
            for item in read_dir {
                let entry = item.map_err(|err| RigError::IoFailure {
                    path: dir.display().to_string(),
                    detail: err.to_string(),
                })?;
                child_paths.push(entry.path());
            }
            child_paths.sort();

            for path in child_paths {
                let file_type = fs::symlink_metadata(&path)
                    .map_err(|err| RigError::IoFailure {
                        path: path.display().to_string(),
                        detail: err.to_string(),
                    })?
                    .file_type();

                if file_type.is_symlink() {
                    return Err(RigError::IoFailure {
                        path: path.display().to_string(),
                        detail: String::from("symlinks are forbidden in cold SUT snapshots"),
                    });
                }
                if file_type.is_dir() {
                    let is_skipped = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name == ".git" || name == "target");
                    if !is_skipped {
                        dir_stack.push(path);
                    }
                } else if file_type.is_file() {
                    let rel_path = normalize_relative_path(root, &path)?;
                    let bytes = fs::read(&path).map_err(|err| RigError::IoFailure {
                        path: path.display().to_string(),
                        detail: err.to_string(),
                    })?;
                    entries.insert(rel_path, bytes);
                } else {
                    return Err(RigError::IoFailure {
                        path: path.display().to_string(),
                        detail: String::from(
                            "special non-regular files are forbidden in cold SUT snapshots",
                        ),
                    });
                }
            }
        }

        Ok(Self { entries })
    }

    /// Builds a clean, multi-file in-memory reference Rust workspace for the
    /// requested [`TargetProfile`], with finite-math safety checks and zero
    /// `unsafe`, panic, trojan, or ambient-authority hazards.
    #[must_use]
    pub fn synthetic_reference(profile: TargetProfile) -> Self {
        let mut entries = BTreeMap::new();
        match profile {
            TargetProfile::AerospaceFlightControl => {
                entries
                    .insert(String::from("Cargo.toml"), AEROSPACE_CARGO_TOML.as_bytes().to_vec());
                entries
                    .insert(String::from("Cargo.lock"), AEROSPACE_CARGO_LOCK.as_bytes().to_vec());
                entries.insert(String::from("src/lib.rs"), AEROSPACE_LIB_RS.as_bytes().to_vec());
                entries
                    .insert(String::from("src/voter.rs"), AEROSPACE_VOTER_RS.as_bytes().to_vec());
            }
            TargetProfile::NavalNuclearPropulsion => {
                entries.insert(String::from("Cargo.toml"), NAVAL_CARGO_TOML.as_bytes().to_vec());
                entries.insert(String::from("Cargo.lock"), NAVAL_CARGO_LOCK.as_bytes().to_vec());
                entries.insert(String::from("src/lib.rs"), NAVAL_LIB_RS.as_bytes().to_vec());
                entries.insert(
                    String::from("src/flux_voter.rs"),
                    NAVAL_FLUX_VOTER_RS.as_bytes().to_vec(),
                );
            }
            TargetProfile::Custom => {
                entries.insert(String::from("Cargo.toml"), CUSTOM_CARGO_TOML.as_bytes().to_vec());
                entries.insert(String::from("Cargo.lock"), CUSTOM_CARGO_LOCK.as_bytes().to_vec());
                entries.insert(String::from("src/lib.rs"), CUSTOM_LIB_RS.as_bytes().to_vec());
            }
        }
        Self { entries }
    }

    /// Computes the deterministic `blake3` per-file digests and Merkle root
    /// across all files in this snapshot.
    #[must_use]
    pub fn census(&self) -> SutCensus {
        let mut merkle_hasher = blake3::Hasher::new();
        merkle_hasher.update(MERKLE_DOMAIN);

        let mut files = Vec::with_capacity(self.entries.len());
        let mut total_bytes: u64 = 0;

        for (rel_path, bytes) in &self.entries {
            let byte_len = usize_to_u64(bytes.len());
            total_bytes = total_bytes.saturating_add(byte_len);
            let file_hash = blake3::hash(bytes);
            let blake3_hex = file_hash.to_hex().as_str().to_owned();

            let path_bytes = rel_path.as_bytes();
            merkle_hasher.update(&usize_to_u64(path_bytes.len()).to_le_bytes());
            merkle_hasher.update(path_bytes);
            merkle_hasher.update(&byte_len.to_le_bytes());
            merkle_hasher.update(file_hash.as_bytes());

            files.push(FileDigest { relative_path: rel_path.clone(), byte_len, blake3_hex });
        }

        let merkle_root_hash = merkle_hasher.finalize();
        let merkle_root = *merkle_root_hash.as_bytes();
        let merkle_root_hex = merkle_root_hash.to_hex().as_str().to_owned();

        SutCensus { merkle_root, merkle_root_hex, file_count: files.len(), total_bytes, files }
    }

    /// Re-snapshots `root` read-only and verifies that its Merkle root matches
    /// `expected`, refusing any modification detected during a rig run.
    ///
    /// # Errors
    /// Returns [`RigError::IoFailure`] if `root` cannot be read, or
    /// [`RigError::SutModifiedDuringRun`] if the Merkle root differs from
    /// `expected`.
    pub fn verify_directory_unchanged(root: &Path, expected: &SutCensus) -> Result<(), RigError> {
        let current = Self::from_directory(root)?;
        let current_census = current.census();
        if current_census.merkle_root_hex != expected.merkle_root_hex {
            return Err(RigError::SutModifiedDuringRun {
                before: expected.merkle_root_hex.clone(),
                after: current_census.merkle_root_hex,
            });
        }
        Ok(())
    }
}

/// Classification of `unsafe` constructs found in Rust source files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum UnsafeKind {
    /// `unsafe { ... }` block.
    Block,
    /// `unsafe fn` declaration.
    Fn,
    /// `unsafe impl` block.
    Impl,
    /// `transmute` call.
    Transmute,
    /// `MaybeUninit` usage.
    MaybeUninit,
    /// `static mut` item.
    StaticMut,
    /// `extern "C"` ABI linkage or block.
    ExternC,
    /// Inline assembly macro (`asm!`, `naked_asm!`, `global_asm!`).
    InlineAsm,
}

impl UnsafeKind {
    const fn tag(self) -> u8 {
        match self {
            Self::Block => 1,
            Self::Fn => 2,
            Self::Impl => 3,
            Self::Transmute => 4,
            Self::MaybeUninit => 5,
            Self::StaticMut => 6,
            Self::ExternC => 7,
            Self::InlineAsm => 8,
        }
    }
}

/// A single `unsafe` construct site recorded during cartography.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsafeSite {
    /// Normalized relative file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// Kind of `unsafe` construct.
    pub kind: UnsafeKind,
    /// Trimmed code snippet on that line.
    pub snippet: String,
}

/// Classification of panic or truncation-prone surfaces in Rust source files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PanicKind {
    /// `unwrap` or `unwrap_unchecked` method call.
    Unwrap,
    /// Option/Result `expect` method call.
    Expect,
    /// `panic!(...)` macro invocation.
    PanicMacro,
    /// `todo!(...)` macro invocation.
    TodoMacro,
    /// `unimplemented!(...)` macro invocation.
    UnimplementedMacro,
    /// `unreachable!(...)` macro invocation.
    UnreachableMacro,
    /// `borrow_mut(...)` dynamic borrow check.
    RefCellBorrow,
    /// Narrowing primitive cast (`as u8`, `as u16`, `as u32`, `as i8`, `as i16`, `as i32`, `as f32`, `as isize`, `as usize`).
    NarrowingCast,
}

impl PanicKind {
    const fn tag(self) -> u8 {
        match self {
            Self::Unwrap => 1,
            Self::Expect => 2,
            Self::PanicMacro => 3,
            Self::TodoMacro => 4,
            Self::UnimplementedMacro => 5,
            Self::UnreachableMacro => 6,
            Self::RefCellBorrow => 7,
            Self::NarrowingCast => 8,
        }
    }
}

/// A single panic or narrowing-cast surface recorded during cartography.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanicSurface {
    /// Normalized relative file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// Kind of panic surface.
    pub kind: PanicKind,
    /// Trimmed code snippet on that line.
    pub snippet: String,
}

/// An asynchronous suspension point (`.await`) found in Rust source files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncAwaitPoint {
    /// Normalized relative file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// Trimmed code snippet on that line.
    pub snippet: String,
}

/// Classification of supply-chain trojan or hidden-execution indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TrojanKind {
    /// Presence of a `build.rs` build script.
    BuildScript,
    /// `proc-macro = true` declared in `Cargo.toml`.
    ProcMacro,
    /// `std::process::Command` invocation.
    ProcessCommand,
    /// `include_bytes!` or `include_str!` / `include!` macro embedding external payloads.
    IncludeBytes,
    /// UAX #9 Unicode bidirectional control or zero-width invisible character.
    UnicodeBidi,
}

impl TrojanKind {
    const fn tag(self) -> u8 {
        match self {
            Self::BuildScript => 1,
            Self::ProcMacro => 2,
            Self::ProcessCommand => 3,
            Self::IncludeBytes => 4,
            Self::UnicodeBidi => 5,
        }
    }
}

/// A supply-chain trojan indicator discovered in the SUT snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrojanFinding {
    /// Normalized relative file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// Classification of the finding.
    pub kind: TrojanKind,
    /// Human-readable diagnostic detail.
    pub detail: String,
}

/// An ambient-authority API call site (`std::env::`, `std::fs::`, `std::net::`,
/// or `SystemTime::now`) found in Rust source files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmbientAuthoritySite {
    /// Normalized relative file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// Matched ambient-authority API prefix.
    pub api: String,
}

/// A single locked package entry extracted from `Cargo.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPackage {
    /// Crate package name.
    pub name: String,
    /// Exact locked semantic version.
    pub version: String,
    /// Optional SHA-256 checksum recorded in `Cargo.lock`.
    #[serde(default)]
    pub checksum: Option<String>,
}

/// Complete static cartography report for a [`SutSnapshot`].
///
/// Field ordering follows strict TOML 1.1 serialization rules: all scalar
/// values and primitive/tuple arrays precede nested tables (`census`) and
/// arrays of tables (`unsafe_sites`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SutCartography {
    /// Count of `.rs` files scanned.
    pub rust_files_scanned: usize,
    /// Deterministic 32-byte `blake3` digest over the census root and all findings.
    pub cartography_digest: [u8; 32],
    /// Lowercase hexadecimal representation of `cartography_digest`.
    pub cartography_digest_hex: String,
    /// Lowercase hex BLAKE3 digest of the dependency lock inventory.
    #[serde(default)]
    pub lock_inventory_digest_hex: String,
    /// Lowercase hex BLAKE3 digest of the workspace cone-of-influence call graph.
    #[serde(default)]
    pub coi_callgraph_digest_hex: String,
    /// Total number of safe-Rust traps enumerated across all `.rs` files.
    #[serde(default)]
    pub trap_count: usize,
    /// Discovered public item symbols (`pub fn`, `pub struct`, `pub enum`, `pub trait`, and `pub use` re-exports).
    #[serde(default)]
    pub public_symbols: Vec<String>,
    /// Exported safe `pub` symbols whose forward call cone reaches unsafe constructs.
    #[serde(default)]
    pub workspace_coi_exposed_symbols: Vec<String>,
    /// Workspace-wide inter-procedural call and `pub use` re-export edges `(caller, callee)`.
    #[serde(default)]
    pub workspace_coi_edges: Vec<(String, String)>,
    /// Lifecycle-scoped dependencies formatted as `"<pkg>:<runtime|build|test>"`.
    #[serde(default)]
    pub scoped_dependencies: Vec<String>,
    /// Directed dependency edges `(from, to)` from `Cargo.lock` (version-disambiguated when needed).
    #[serde(default)]
    pub lock_dependency_edges: Vec<(String, String)>,
    /// Cryptographic Merkle census of the scanned snapshot.
    pub census: SutCensus,
    /// Discovered `unsafe` construct sites.
    #[serde(default)]
    pub unsafe_sites: Vec<UnsafeSite>,
    /// Discovered panic and narrowing-cast surfaces.
    #[serde(default)]
    pub panic_surfaces: Vec<PanicSurface>,
    /// Discovered `.await` suspension points.
    #[serde(default)]
    pub async_await_points: Vec<AsyncAwaitPoint>,
    /// Discovered supply-chain trojan findings.
    #[serde(default)]
    pub trojan_findings: Vec<TrojanFinding>,
    /// Discovered ambient-authority call sites.
    #[serde(default)]
    pub ambient_authority_sites: Vec<AmbientAuthoritySite>,
    /// Locked dependency packages parsed from `Cargo.lock` entries in the snapshot.
    #[serde(default)]
    pub locked_packages: Vec<LockedPackage>,
}

impl SutCartography {
    /// Checks whether `symbol` or `crate_name` is reachable from the SUT's
    /// exported public surface (`public_symbols`, `workspace_coi_exposed_symbols`,
    /// `workspace_coi_edges`) or runtime dependency lock graph (`scoped_dependencies`,
    /// `lock_dependency_edges`, `locked_packages`).
    ///
    /// Returns `Some(matched_location)` when a concrete call-cone or runtime
    /// dependency path exists, or `None` when unreachable (including private
    /// dead functions or dev/build-only dependencies with no runtime path).
    #[must_use]
    pub fn is_symbol_or_crate_reachable_from_exports(
        &self,
        crate_name: &str,
        symbol: &str,
    ) -> Option<String> {
        let reachable = compute_reachable_from_exports(self);

        if !symbol.is_empty() {
            for node in &reachable {
                if node == symbol
                    || node.ends_with(&format!("::{symbol}"))
                    || (symbol.contains("::") && node.ends_with(symbol))
                {
                    return Some(format!("coi_reachable:{node}"));
                }
            }

            for pub_sym in &self.public_symbols {
                if pub_sym == symbol {
                    return Some(format!("public_symbol:{pub_sym}"));
                }
            }

            // Only fall back to site snippets when no callgraph edges exist at all.
            if self.workspace_coi_edges.is_empty() {
                for site in &self.unsafe_sites {
                    if snippet_has_ident(&site.snippet, symbol) {
                        return Some(format!("unsafe_site:{}:{}", site.file, site.line));
                    }
                }
                for surf in &self.panic_surfaces {
                    if snippet_has_ident(&surf.snippet, symbol) {
                        return Some(format!("panic_surface:{}:{}", surf.file, surf.line));
                    }
                }
            }
        }

        if !crate_name.is_empty() {
            let crate_ident = normalize_crate_ident(crate_name);
            for node in &reachable {
                if node.starts_with(&format!("{crate_ident}::")) {
                    return Some(format!("coi_reachable:{node}"));
                }
            }

            if let Some(matched) = find_runtime_locked_package(self, crate_name) {
                return Some(matched);
            }
        }

        None
    }
}

/// Parses `[[package]]` and `[root]` entries from a `Cargo.lock` (v1/v2/v3/v4)
/// TOML document into [`LockedPackage`] records.
///
/// Invalid TOML inputs, missing package tables, or entries missing a
/// non-empty `name` or `version` are ignored fail-safe without panicking.
#[must_use]
pub fn parse_cargo_lock_packages(lock_toml: &str) -> Vec<LockedPackage> {
    lock_inventory::parse_cargo_lock_packages_lossless(lock_toml)
}

/// Strips Rust comments and string/char literals while preserving line numbers.
///
/// Strips line comments (`//`), nested block comments (`/* ... */`), string
/// literals (`"..."`, `b"..."`, `c"..."` with `\` escapes), raw string literals
/// (`r#"..."#`, `br#"..."#`, `cr#"..."#`), and character/byte-char literals
/// (`'a'`, `'"'`, `'\''`, `b'a'`) from `src`, replacing comment and literal
/// contents with `' '` while preserving every `'\n'` so line numbers remain
/// 1-to-1 with `src`.
///
/// Lifetimes such as `'a` and `'static` and raw identifiers such as `r#async`
/// are preserved intact.
#[must_use]
pub fn strip_rust_comments_and_literals(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut idx = 0;

    while let Some(&ch) = chars.get(idx) {
        if ch == '/' && chars.get(idx + 1) == Some(&'/') {
            idx = consume_line_comment(&chars, idx, &mut out);
            continue;
        }
        if ch == '/' && chars.get(idx + 1) == Some(&'*') {
            idx = consume_block_comment(&chars, idx, &mut out);
            continue;
        }
        if let Some(next_idx) = try_consume_raw_string(&chars, idx, &mut out) {
            idx = next_idx;
            continue;
        }
        let prev_is_ident = idx > 0 && chars.get(idx - 1).copied().is_some_and(is_ident_continue);
        if !prev_is_ident && matches!(ch, 'b' | 'c') && chars.get(idx + 1) == Some(&'"') {
            out.push(' ');
            idx = consume_normal_string(&chars, idx + 1, &mut out);
            continue;
        }
        if ch == '"' {
            idx = consume_normal_string(&chars, idx, &mut out);
            continue;
        }
        if !prev_is_ident && ch == 'b' && chars.get(idx + 1) == Some(&'\'') {
            if let Some(next_idx) = try_consume_char_literal(&chars, idx + 1, &mut out, true) {
                idx = next_idx;
                continue;
            }
        }
        if let Some(next_idx) = try_consume_char_literal(&chars, idx, &mut out, false) {
            idx = next_idx;
            continue;
        }
        out.push(ch);
        idx += 1;
    }

    out
}

/// Scans an immutable [`SutSnapshot`] with fail-closed validation, unifying
/// typed lexical stripping, workspace-wide `CoI` slicing, trap enumeration,
/// and strict TOML lock inventory.
///
/// # Errors
/// Returns [`RigError::VerificationFailed`] if any `.rs`, `Cargo.toml`, or
/// `Cargo.lock` file contains invalid UTF-8 bytes, if any `.rs` file contains
/// an unterminated comment/string/raw-string/char construct, or if any
/// `Cargo.lock` or `Cargo.toml` file contains malformed TOML.
pub fn cartograph_snapshot_checked(snapshot: &SutSnapshot) -> Result<SutCartography, RigError> {
    cartograph_snapshot_inner(snapshot, true)
}

/// Scans an immutable [`SutSnapshot`] for safety and supply-chain markers.
///
/// Delegates to [`cartograph_snapshot_checked`] and falls back to lossless
/// scanning only if an input contains invalid UTF-8, unterminated lexical
/// constructs, or malformed TOML.
#[must_use]
pub fn cartograph_snapshot(snapshot: &SutSnapshot) -> SutCartography {
    cartograph_snapshot_inner(snapshot, true).unwrap_or_else(|_| {
        cartograph_snapshot_inner(snapshot, false).unwrap_or_else(|_| empty_cartography(snapshot))
    })
}

fn empty_cartography(snapshot: &SutSnapshot) -> SutCartography {
    let census = snapshot.census();
    let cartography_digest = [0u8; 32];
    let cartography_digest_hex =
        blake3::Hash::from(cartography_digest).to_hex().as_str().to_owned();
    SutCartography {
        rust_files_scanned: 0,
        cartography_digest,
        cartography_digest_hex,
        lock_inventory_digest_hex: String::new(),
        coi_callgraph_digest_hex: String::new(),
        trap_count: 0,
        public_symbols: Vec::new(),
        workspace_coi_exposed_symbols: Vec::new(),
        workspace_coi_edges: Vec::new(),
        scoped_dependencies: Vec::new(),
        lock_dependency_edges: Vec::new(),
        census,
        unsafe_sites: Vec::new(),
        panic_surfaces: Vec::new(),
        async_await_points: Vec::new(),
        trojan_findings: Vec::new(),
        ambient_authority_sites: Vec::new(),
        locked_packages: Vec::new(),
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "unified cartography orchestrates UTF-8, lexical, CoI, trap, and lock inventory planes"
)]
fn cartograph_snapshot_inner(
    snapshot: &SutSnapshot,
    strict: bool,
) -> Result<SutCartography, RigError> {
    let census = snapshot.census();
    let mut rust_files_scanned: usize = 0;
    let mut public_symbols = Vec::new();
    let mut unsafe_sites = Vec::new();
    let mut panic_surfaces = Vec::new();
    let mut async_await_points = Vec::new();
    let mut trojan_findings = Vec::new();
    let mut ambient_authority_sites = Vec::new();

    let mut rust_texts: Vec<(String, String, String)> = Vec::new();
    let mut cargo_locks: Vec<String> = Vec::new();
    let mut cargo_tomls: Vec<String> = Vec::new();

    for (rel_path, bytes) in snapshot.entries() {
        let is_rust = Path::new(rel_path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"));
        let is_lock = rel_path == "Cargo.lock" || rel_path.ends_with("/Cargo.lock");
        let is_toml = rel_path == "Cargo.toml"
            || rel_path.ends_with("/Cargo.toml")
            || Path::new(rel_path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));

        let raw_text = match std::str::from_utf8(bytes) {
            Ok(valid) => valid.to_owned(),
            Err(err) => {
                if strict && (is_rust || is_lock || is_toml) {
                    return Err(RigError::VerificationFailed(format!(
                        "invalid UTF-8 bytes in `{rel_path}`: {err}"
                    )));
                }
                trojan_findings.push(TrojanFinding {
                    file: rel_path.clone(),
                    line: 1,
                    kind: TrojanKind::UnicodeBidi,
                    detail: format!("invalid UTF-8 byte sequence in `{rel_path}`"),
                });
                String::from_utf8_lossy(bytes).into_owned()
            }
        };

        scan_raw_trojans(rel_path, &raw_text, &mut trojan_findings);

        if is_lock {
            cargo_locks.push(raw_text.clone());
        }
        if rel_path == "Cargo.toml" || rel_path.ends_with("/Cargo.toml") {
            cargo_tomls.push(raw_text.clone());
        }

        if is_rust {
            rust_files_scanned += 1;
            let stripped = if strict {
                lexical::strip_checked(&raw_text).map_err(|err| {
                    RigError::VerificationFailed(format!("lexical error in `{rel_path}`: {err}"))
                })?
            } else {
                strip_rust_comments_and_literals(&raw_text)
            };

            scan_rust_source_multiline(
                rel_path,
                &raw_text,
                &stripped,
                &mut public_symbols,
                &mut unsafe_sites,
                &mut panic_surfaces,
                &mut async_await_points,
                &mut trojan_findings,
                &mut ambient_authority_sites,
            );
            rust_texts.push((rel_path.clone(), raw_text, stripped));
        }
    }

    // Workspace-wide CoI across all `.rs` files.
    let coi_inputs: Vec<(&str, &str, &str)> = rust_texts
        .iter()
        .map(|(path, raw, stripped)| (path.as_str(), raw.as_str(), stripped.as_str()))
        .collect();
    let ws_coi = coi::slice_workspace_cone_stripped(&coi_inputs);
    let coi_callgraph_digest_hex = ws_coi.call_graph_digest_hex;
    let workspace_coi_edges = ws_coi.call_edges;
    let mut workspace_coi_exposed_symbols: Vec<String> = ws_coi
        .exposed_safe_symbols
        .iter()
        .map(|sym| {
            let mod_path = coi::file_to_module_path(&sym.file);
            format!("{mod_path}::{}", sym.name)
        })
        .collect();
    workspace_coi_exposed_symbols.sort();
    workspace_coi_exposed_symbols.dedup();

    // Also run traps enumerator and preemption mapper uniformly on every `.rs` file.
    let mut trap_count = 0usize;
    for (rel_path, _raw, stripped) in &rust_texts {
        let traps = traps::enumerate_traps_from_stripped(rel_path, stripped);
        let _preemption = traps::map_preemption_sites_from_stripped(rel_path, stripped);
        trap_count = trap_count.saturating_add(traps.len());
    }

    // Dependency lock inventory across `Cargo.lock` and `Cargo.toml` documents.
    let manifest_refs: Vec<&str> = cargo_tomls.iter().map(String::as_str).collect();
    let lock_inv = if cargo_locks.is_empty() {
        if strict {
            lock_inventory::compute_lock_inventory_checked("", &manifest_refs)?
        } else {
            lock_inventory::compute_lock_inventory("", &manifest_refs)
        }
    } else if cargo_locks.len() == 1 {
        if strict {
            lock_inventory::compute_lock_inventory_checked(&cargo_locks[0], &manifest_refs)?
        } else {
            lock_inventory::compute_lock_inventory(&cargo_locks[0], &manifest_refs)
        }
    } else {
        combine_lock_inventories(&cargo_locks, &manifest_refs, strict)?
    };

    let locked_packages = lock_inv.packages;
    let lock_inventory_digest_hex = lock_inv.inventory_digest_hex;
    let scoped_dependencies: Vec<String> = lock_inv
        .scoped_packages
        .into_iter()
        .map(|s| format!("{}:{}", s.package, s.scope.as_str()))
        .collect();
    let lock_dependency_edges: Vec<(String, String)> =
        lock_inv.edges.into_iter().map(|e| (e.from, e.to)).collect();

    let cartography_digest = compute_cartography_digest(
        &census.merkle_root,
        rust_files_scanned,
        &lock_inventory_digest_hex,
        &coi_callgraph_digest_hex,
        trap_count,
        &public_symbols,
        &workspace_coi_exposed_symbols,
        &workspace_coi_edges,
        &scoped_dependencies,
        &lock_dependency_edges,
        &unsafe_sites,
        &panic_surfaces,
        &async_await_points,
        &trojan_findings,
        &ambient_authority_sites,
        &locked_packages,
    );
    let cartography_digest_hex =
        blake3::Hash::from(cartography_digest).to_hex().as_str().to_owned();

    Ok(SutCartography {
        rust_files_scanned,
        cartography_digest,
        cartography_digest_hex,
        lock_inventory_digest_hex,
        coi_callgraph_digest_hex,
        trap_count,
        public_symbols,
        workspace_coi_exposed_symbols,
        workspace_coi_edges,
        scoped_dependencies,
        lock_dependency_edges,
        census,
        unsafe_sites,
        panic_surfaces,
        async_await_points,
        trojan_findings,
        ambient_authority_sites,
        locked_packages,
    })
}

fn combine_lock_inventories(
    cargo_locks: &[String],
    manifest_refs: &[&str],
    strict: bool,
) -> Result<lock_inventory::LockInventory, RigError> {
    let mut packages = Vec::new();
    let mut edges_set = BTreeSet::new();
    let mut scoped_packages = Vec::new();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ctdd-lock-inventory-multi-v1");

    for (idx, lock_toml) in cargo_locks.iter().enumerate() {
        let manifests = if idx == 0 { manifest_refs } else { &[] };
        let inv = if strict {
            lock_inventory::compute_lock_inventory_checked(lock_toml, manifests)?
        } else {
            lock_inventory::compute_lock_inventory(lock_toml, manifests)
        };
        hasher.update(&inv.inventory_digest);
        packages.extend(inv.packages);
        edges_set.extend(inv.edges);
        if idx == 0 {
            scoped_packages = inv.scoped_packages;
        }
    }

    let inventory_digest = *hasher.finalize().as_bytes();
    let inventory_digest_hex = blake3::Hash::from(inventory_digest).to_hex().as_str().to_owned();
    Ok(lock_inventory::LockInventory {
        packages,
        edges: edges_set.into_iter().collect(),
        scoped_packages,
        inventory_digest,
        inventory_digest_hex,
    })
}

fn normalize_relative_path(root: &Path, file_path: &Path) -> Result<String, RigError> {
    let rel = file_path.strip_prefix(root).map_err(|err| RigError::IoFailure {
        path: file_path.display().to_string(),
        detail: err.to_string(),
    })?;
    let mut parts = Vec::new();
    for component in rel.components() {
        if let Component::Normal(seg) = component {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    Ok(parts.join("/"))
}

fn usize_to_u64(val: usize) -> u64 {
    u64::try_from(val).unwrap_or(u64::MAX)
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// Returns true for all UAX #9 `Bidi_Control` code points and zero-width /
/// invisible formatting code points used in Trojan Source attacks.
const fn is_trojan_unicode_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn push_masked(out: &mut String, ch: char) {
    out.push(if ch == '\n' { '\n' } else { ' ' });
}

fn consume_line_comment(chars: &[char], start: usize, out: &mut String) -> usize {
    let mut idx = start;
    while let Some(&ch) = chars.get(idx) {
        if ch == '\n' {
            break;
        }
        out.push(' ');
        idx += 1;
    }
    idx
}

fn consume_block_comment(chars: &[char], start: usize, out: &mut String) -> usize {
    out.push(' ');
    out.push(' ');
    let mut idx = start + 2;
    let mut depth: usize = 1;

    while depth > 0 {
        let Some(&ch) = chars.get(idx) else {
            break;
        };
        if ch == '/' && chars.get(idx + 1) == Some(&'*') {
            out.push(' ');
            out.push(' ');
            depth += 1;
            idx += 2;
        } else if ch == '*' && chars.get(idx + 1) == Some(&'/') {
            out.push(' ');
            out.push(' ');
            depth -= 1;
            idx += 2;
        } else {
            push_masked(out, ch);
            idx += 1;
        }
    }
    idx
}

fn try_consume_raw_string(chars: &[char], start: usize, out: &mut String) -> Option<usize> {
    if start > 0 && chars.get(start - 1).copied().is_some_and(is_ident_continue) {
        return None;
    }

    let prefix_len = if chars.get(start) == Some(&'r') {
        1
    } else if matches!(chars.get(start), Some(&'b' | &'c')) && chars.get(start + 1) == Some(&'r') {
        2
    } else {
        return None;
    };

    let mut hash_count: usize = 0;
    let mut probe = start + prefix_len;
    while chars.get(probe) == Some(&'#') {
        hash_count += 1;
        probe += 1;
    }
    if chars.get(probe) != Some(&'"') {
        return None;
    }

    for _ in start..=probe {
        out.push(' ');
    }
    let mut idx = probe + 1;

    while let Some(&ch) = chars.get(idx) {
        if ch == '"' {
            let closes = (1..=hash_count).all(|offset| chars.get(idx + offset) == Some(&'#'));
            if closes {
                for _ in 0..=hash_count {
                    out.push(' ');
                }
                return Some(idx + 1 + hash_count);
            }
        }
        push_masked(out, ch);
        idx += 1;
    }

    Some(idx)
}

fn consume_normal_string(chars: &[char], start: usize, out: &mut String) -> usize {
    out.push(' ');
    let mut idx = start + 1;

    while let Some(&ch) = chars.get(idx) {
        if ch == '\\' {
            out.push(' ');
            idx += 1;
            if let Some(&escaped) = chars.get(idx) {
                push_masked(out, escaped);
                idx += 1;
            }
        } else if ch == '"' {
            out.push(' ');
            return idx + 1;
        } else {
            push_masked(out, ch);
            idx += 1;
        }
    }

    idx
}

fn try_consume_char_literal(
    chars: &[char],
    start: usize,
    out: &mut String,
    has_byte_prefix: bool,
) -> Option<usize> {
    if chars.get(start) != Some(&'\'') {
        return None;
    }
    let first = *chars.get(start + 1)?;
    if first == '\n' || first == '\'' {
        return None;
    }

    if first == '\\' {
        let mut idx = start + 2;
        let &escaped = chars.get(idx)?;
        if escaped == '\n' {
            return None;
        }
        idx += 1;
        let max_scan = idx + 16;
        while idx < max_scan {
            let &ch = chars.get(idx)?;
            if ch == '\n' {
                return None;
            }
            if ch == '\'' {
                if has_byte_prefix {
                    out.push(' ');
                }
                for _ in start..=idx {
                    out.push(' ');
                }
                return Some(idx + 1);
            }
            idx += 1;
        }
        return None;
    }

    if chars.get(start + 2) == Some(&'\'') {
        if has_byte_prefix {
            out.push(' ');
        }
        out.push(' ');
        out.push(' ');
        out.push(' ');
        return Some(start + 3);
    }

    None
}

fn scan_raw_trojans(rel_path: &str, raw_text: &str, out: &mut Vec<TrojanFinding>) {
    if rel_path == "build.rs" || rel_path.ends_with("/build.rs") {
        out.push(TrojanFinding {
            file: rel_path.to_owned(),
            line: 1,
            kind: TrojanKind::BuildScript,
            detail: String::from("custom build.rs script present in SUT"),
        });
    }

    let is_cargo_toml = rel_path == "Cargo.toml" || rel_path.ends_with("/Cargo.toml");
    for (idx, line) in raw_text.split('\n').enumerate() {
        let line_no = idx + 1;
        if let Some(trojan_ch) = line.chars().find(|&ch| is_trojan_unicode_char(ch)) {
            out.push(TrojanFinding {
                file: rel_path.to_owned(),
                line: line_no,
                kind: TrojanKind::UnicodeBidi,
                detail: format!(
                    "unicode Trojan/invisible control character U+{:04X} at line {line_no}",
                    u32::from(trojan_ch)
                ),
            });
        }
        if is_cargo_toml && is_proc_macro_manifest_line(line) {
            out.push(TrojanFinding {
                file: rel_path.to_owned(),
                line: line_no,
                kind: TrojanKind::ProcMacro,
                detail: String::from("proc-macro = true declared in Cargo.toml"),
            });
        }
    }
}

fn is_proc_macro_manifest_line(line: &str) -> bool {
    let without_comment = line.split('#').next().unwrap_or("");
    let compact: String = without_comment.chars().filter(|ch| !ch.is_whitespace()).collect();
    compact == "proc-macro=true" || compact == "proc_macro=true"
}

pub(super) struct SpannedToken {
    pub(super) text: String,
    pub(super) line: usize,
    pub(super) char_start: usize,
    pub(super) char_end: usize,
}

pub(super) fn tokenize_with_lines(src: &str) -> Vec<SpannedToken> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut current_line: usize = 1;
    let mut current_start: usize = 0;
    let mut line_no: usize = 1;

    for (char_idx, ch) in src.chars().enumerate() {
        if is_ident_continue(ch) {
            if current.is_empty() {
                current_line = line_no;
                current_start = char_idx;
            }
            current.push(ch);
        } else {
            if !current.is_empty() {
                tokens.push(SpannedToken {
                    text: core::mem::take(&mut current),
                    line: current_line,
                    char_start: current_start,
                    char_end: char_idx,
                });
            }
            if ch == '\n' {
                line_no += 1;
            } else if !ch.is_whitespace() {
                tokens.push(SpannedToken {
                    text: ch.to_string(),
                    line: line_no,
                    char_start: char_idx,
                    char_end: char_idx + 1,
                });
            }
        }
    }
    if !current.is_empty() {
        let end_idx = src.chars().count();
        tokens.push(SpannedToken {
            text: current,
            line: current_line,
            char_start: current_start,
            char_end: end_idx,
        });
    }
    tokens
}

fn push_unique_unsafe(
    out: &mut Vec<UnsafeSite>,
    file: &str,
    line: usize,
    kind: UnsafeKind,
    snippet: &str,
) {
    if !out
        .iter()
        .any(|site| site.file == file && site.line == line && site.kind == kind)
    {
        out.push(UnsafeSite { file: file.to_owned(), line, kind, snippet: snippet.to_owned() });
    }
}

fn push_unique_panic(
    out: &mut Vec<PanicSurface>,
    file: &str,
    line: usize,
    kind: PanicKind,
    snippet: &str,
) {
    if !out
        .iter()
        .any(|surf| surf.file == file && surf.line == line && surf.kind == kind)
    {
        out.push(PanicSurface { file: file.to_owned(), line, kind, snippet: snippet.to_owned() });
    }
}

fn push_unique_trojan(
    out: &mut Vec<TrojanFinding>,
    file: &str,
    line: usize,
    kind: TrojanKind,
    detail: &str,
) {
    if !out
        .iter()
        .any(|f| f.file == file && f.line == line && f.kind == kind && f.detail == detail)
    {
        out.push(TrojanFinding { file: file.to_owned(), line, kind, detail: detail.to_owned() });
    }
}

fn push_unique_ambient(out: &mut Vec<AmbientAuthoritySite>, file: &str, line: usize, api: &str) {
    if !out.iter().any(|site| site.file == file && site.line == line && site.api == api) {
        out.push(AmbientAuthoritySite { file: file.to_owned(), line, api: api.to_owned() });
    }
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "single unified multiline pass over stripped tokens populates all hazard vectors"
)]
fn scan_rust_source_multiline(
    rel_path: &str,
    raw_text: &str,
    stripped: &str,
    public_symbols: &mut Vec<String>,
    unsafe_sites: &mut Vec<UnsafeSite>,
    panic_surfaces: &mut Vec<PanicSurface>,
    async_await_points: &mut Vec<AsyncAwaitPoint>,
    trojan_findings: &mut Vec<TrojanFinding>,
    ambient_authority_sites: &mut Vec<AmbientAuthoritySite>,
) {
    let comment_stripped_chars: Vec<char> =
        lexical::strip_comments_preserving_strings(raw_text).chars().collect();
    let clean_lines: Vec<&str> = stripped.split('\n').collect();
    let snippet_at = |line_no: usize| -> String {
        clean_lines
            .get(line_no.saturating_sub(1))
            .map_or_else(String::new, |s| s.trim().to_owned())
    };
    let tokens = tokenize_with_lines(stripped);
    let mod_path = coi::file_to_module_path(rel_path);
    let use_bindings = coi::parse_use_statements(&tokens, &mod_path);

    // Record `pub use` re-exported aliases into `public_symbols` (when non-glob).
    for binding in &use_bindings {
        if binding.is_pub && !binding.is_glob && !public_symbols.contains(&binding.alias) {
            public_symbols.push(binding.alias.clone());
        }
    }

    let mut matched_ambient_use_lines: BTreeSet<usize> = BTreeSet::new();

    for idx in 0..tokens.len() {
        let tok = &tokens[idx];
        let next = tokens.get(idx + 1);
        let third = tokens.get(idx + 2);

        match tok.text.as_str() {
            "." => {
                if let Some(method) = next {
                    let after_turbofish = traps::skip_optional_turbofish(&tokens, idx + 2);
                    let calls = tokens.get(after_turbofish).is_some_and(|t| t.text == "(");
                    if calls && matches!(method.text.as_str(), "unwrap" | "unwrap_unchecked") {
                        let snip = snippet_at(method.line);
                        push_unique_panic(
                            panic_surfaces,
                            rel_path,
                            method.line,
                            PanicKind::Unwrap,
                            &snip,
                        );
                    } else if calls && method.text == "expect" {
                        let snip = snippet_at(method.line);
                        push_unique_panic(
                            panic_surfaces,
                            rel_path,
                            method.line,
                            PanicKind::Expect,
                            &snip,
                        );
                    } else if calls && method.text == "borrow_mut" {
                        let snip = snippet_at(method.line);
                        push_unique_panic(
                            panic_surfaces,
                            rel_path,
                            method.line,
                            PanicKind::RefCellBorrow,
                            &snip,
                        );
                    } else if method.text == "await"
                        && !async_await_points
                            .iter()
                            .any(|pt| pt.file == rel_path && pt.line == method.line)
                    {
                        async_await_points.push(AsyncAwaitPoint {
                            file: rel_path.to_owned(),
                            line: method.line,
                            snippet: snippet_at(method.line),
                        });
                    }
                }
            }
            "unsafe" => {
                if let Some(after) = next {
                    let snip = snippet_at(tok.line);
                    if after.text == "{" {
                        push_unique_unsafe(
                            unsafe_sites,
                            rel_path,
                            tok.line,
                            UnsafeKind::Block,
                            &snip,
                        );
                    } else if after.text == "fn"
                        || (after.text == "extern" && third.is_some_and(|t| t.text == "fn"))
                    {
                        push_unique_unsafe(unsafe_sites, rel_path, tok.line, UnsafeKind::Fn, &snip);
                    } else if after.text == "impl" {
                        push_unique_unsafe(
                            unsafe_sites,
                            rel_path,
                            tok.line,
                            UnsafeKind::Impl,
                            &snip,
                        );
                    }
                }
            }
            "transmute" => {
                let snip = snippet_at(tok.line);
                push_unique_unsafe(unsafe_sites, rel_path, tok.line, UnsafeKind::Transmute, &snip);
            }
            "MaybeUninit" => {
                let snip = snippet_at(tok.line);
                push_unique_unsafe(
                    unsafe_sites,
                    rel_path,
                    tok.line,
                    UnsafeKind::MaybeUninit,
                    &snip,
                );
            }
            "static" if next.is_some_and(|t| t.text == "mut") => {
                let snip = snippet_at(tok.line);
                push_unique_unsafe(unsafe_sites, rel_path, tok.line, UnsafeKind::StaticMut, &snip);
            }
            "extern"
                if next.is_some_and(|t| t.text != "crate")
                    && coi::extern_has_c_abi(&tokens, idx, &comment_stripped_chars) =>
            {
                let snip = snippet_at(tok.line);
                push_unique_unsafe(unsafe_sites, rel_path, tok.line, UnsafeKind::ExternC, &snip);
            }
            "asm" | "naked_asm" | "global_asm" if is_macro_token_at(&tokens, idx) => {
                let snip = snippet_at(tok.line);
                push_unique_unsafe(unsafe_sites, rel_path, tok.line, UnsafeKind::InlineAsm, &snip);
            }
            "panic" | "todo" | "unimplemented" | "unreachable"
                if is_macro_token_at(&tokens, idx) =>
            {
                let kind = match tok.text.as_str() {
                    "panic" => PanicKind::PanicMacro,
                    "todo" => PanicKind::TodoMacro,
                    "unimplemented" => PanicKind::UnimplementedMacro,
                    _ => PanicKind::UnreachableMacro,
                };
                let snip = snippet_at(tok.line);
                push_unique_panic(panic_surfaces, rel_path, tok.line, kind, &snip);
            }
            "include_bytes" | "include_str" | "include" if is_macro_token_at(&tokens, idx) => {
                let detail = match tok.text.as_str() {
                    "include_bytes" => "include_bytes! binary payload embedding",
                    "include_str" => "include_str! compile-time file inclusion",
                    _ => "include! compile-time source inclusion",
                };
                push_unique_trojan(
                    trojan_findings,
                    rel_path,
                    tok.line,
                    TrojanKind::IncludeBytes,
                    detail,
                );
            }
            "as" if next.is_some_and(|n| NARROWING_CAST_TARGETS.contains(&n.text.as_str())) => {
                let snip = snippet_at(tok.line);
                push_unique_panic(
                    panic_surfaces,
                    rel_path,
                    tok.line,
                    PanicKind::NarrowingCast,
                    &snip,
                );
            }
            "pub" => {
                extract_pub_symbol_from_tokens(&tokens, idx, public_symbols);
            }
            _ => {}
        }

        // Multiline path + `use`-aliased detection for `std::process::Command` and ambient APIs.
        let preceded_by_colon = idx > 0 && tokens[idx - 1].text == ":";
        if !preceded_by_colon && is_valid_rust_ident(&tok.text) {
            if let Some((path_segs, path_lines)) = extract_path_at(&tokens, idx) {
                if let Some((api, site_line)) =
                    classify_ambient_or_process(&path_segs, &path_lines, &use_bindings, tok.line)
                {
                    match api {
                        AmbientOrTrojan::ProcessCommand => {
                            push_unique_trojan(
                                trojan_findings,
                                rel_path,
                                site_line,
                                TrojanKind::ProcessCommand,
                                "std::process::Command process spawning reference",
                            );
                        }
                        AmbientOrTrojan::Ambient(api_str) => {
                            let is_use_stmt = idx > 0 && is_inside_use_stmt(&tokens, idx);
                            if is_use_stmt {
                                matched_ambient_use_lines.insert(site_line);
                            }
                            if !is_use_stmt || path_segs.len() >= 3 {
                                push_unique_ambient(
                                    ambient_authority_sites,
                                    rel_path,
                                    site_line,
                                    api_str,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // If a `use std::fs;` / `use std::env;` / `use std::net;` import had no resolved call sites, still flag it.
    for binding in &use_bindings {
        if let Some(api) = classify_use_binding_ambient(&binding.target) {
            let already_on_target =
                ambient_authority_sites.iter().any(|s| s.file == rel_path && s.api == api);
            if !already_on_target && !matched_ambient_use_lines.contains(&binding.line) {
                push_unique_ambient(ambient_authority_sites, rel_path, binding.line, api);
            }
        } else if binding.target == "std::process" || binding.target == "std::process::Command" {
            let already = trojan_findings
                .iter()
                .any(|f| f.file == rel_path && f.kind == TrojanKind::ProcessCommand);
            if !already {
                push_unique_trojan(
                    trojan_findings,
                    rel_path,
                    binding.line,
                    TrojanKind::ProcessCommand,
                    "std::process::Command process spawning reference",
                );
            }
        }
    }
}

enum AmbientOrTrojan {
    ProcessCommand,
    Ambient(&'static str),
}

fn is_macro_token_at(tokens: &[SpannedToken], ident_idx: usize) -> bool {
    tokens.get(ident_idx + 1).is_some_and(|t| t.text == "!")
        && tokens
            .get(ident_idx + 2)
            .is_some_and(|t| matches!(t.text.as_str(), "(" | "[" | "{"))
}

fn extract_pub_symbol_from_tokens(
    tokens: &[SpannedToken],
    pub_idx: usize,
    public_symbols: &mut Vec<String>,
) {
    let mut look = pub_idx + 1;
    // Skip `pub(crate)` / `pub(super)` / `pub(self)` (do not export restricted items).
    if tokens.get(look).is_some_and(|t| t.text == "(") {
        let mut depth = 1usize;
        let mut restricted = false;
        let mut scan = look + 1;
        while let Some(tok) = tokens.get(scan) {
            match tok.text.as_str() {
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        look = scan + 1;
                        break;
                    }
                }
                "crate" | "super" | "self" => restricted = true,
                _ => {}
            }
            scan += 1;
        }
        if restricted {
            return;
        }
    }

    while let Some(mod_tok) = tokens.get(look) {
        if matches!(mod_tok.text.as_str(), "const" | "async" | "unsafe" | "extern") {
            look += 1;
        } else {
            break;
        }
    }
    if let (Some(kind_tok), Some(name_tok)) = (tokens.get(look), tokens.get(look + 1)) {
        if matches!(kind_tok.text.as_str(), "fn" | "struct" | "enum" | "trait")
            && is_valid_rust_ident(&name_tok.text)
            && !public_symbols.contains(&name_tok.text)
        {
            public_symbols.push(name_tok.text.clone());
        }
    }
}

fn extract_path_at(tokens: &[SpannedToken], start: usize) -> Option<(Vec<String>, Vec<usize>)> {
    let mut segs = vec![tokens[start].text.clone()];
    let mut lines = vec![tokens[start].line];
    let mut cursor = start + 1;

    while tokens.get(cursor).is_some_and(|t| t.text == ":")
        && tokens.get(cursor + 1).is_some_and(|t| t.text == ":")
    {
        let Some(next_seg) = tokens.get(cursor + 2) else {
            break;
        };
        if !is_valid_rust_ident(&next_seg.text) {
            break;
        }
        segs.push(next_seg.text.clone());
        lines.push(next_seg.line);
        cursor += 3;
    }

    if segs.len() >= 2 || tokens.get(cursor).is_some_and(|t| t.text == "(") {
        Some((segs, lines))
    } else {
        None
    }
}

fn is_inside_use_stmt(tokens: &[SpannedToken], idx: usize) -> bool {
    let mut cursor = idx;
    while cursor > 0 {
        cursor -= 1;
        let text = tokens[cursor].text.as_str();
        if text == "use" {
            return true;
        }
        if matches!(text, ";" | "{" | "}" | "fn") {
            return false;
        }
    }
    false
}

fn classify_use_binding_ambient(target: &str) -> Option<&'static str> {
    if target == "std::env" || target.starts_with("std::env::") {
        Some("std::env::")
    } else if target == "std::fs" || target.starts_with("std::fs::") {
        Some("std::fs::")
    } else if target == "std::net" || target.starts_with("std::net::") {
        Some("std::net::")
    } else if target == "std::time::SystemTime" || target.starts_with("std::time::SystemTime::") {
        Some("SystemTime::now")
    } else {
        None
    }
}

fn classify_ambient_or_process(
    segs: &[String],
    lines: &[usize],
    uses: &[coi::UseBinding],
    first_line: usize,
) -> Option<(AmbientOrTrojan, usize)> {
    // Expand first segment via `use` aliases if not already rooted at `std`/`core`.
    let expanded: Vec<String> = if segs[0] != "std" && segs[0] != "core" {
        uses.iter().rev().find(|u| !u.is_glob && u.alias == segs[0]).map_or_else(
            || segs.to_vec(),
            |binding| {
                let mut parts: Vec<String> =
                    binding.target.split("::").map(ToOwned::to_owned).collect();
                parts.extend(segs[1..].iter().cloned());
                parts
            },
        )
    } else {
        segs.to_vec()
    };

    let strs: Vec<&str> = expanded.iter().map(String::as_str).collect();
    let last_line = lines.last().copied().unwrap_or(first_line);

    if strs.len() >= 3 && strs[0] == "std" && strs[1] == "process" && strs[2] == "Command" {
        return Some((AmbientOrTrojan::ProcessCommand, last_line));
    }
    if strs.len() >= 3 && strs[0] == "std" && strs[1] == "env" {
        return Some((AmbientOrTrojan::Ambient("std::env::"), first_line));
    }
    if strs.len() >= 3 && strs[0] == "std" && strs[1] == "fs" {
        return Some((AmbientOrTrojan::Ambient("std::fs::"), first_line));
    }
    if strs.len() >= 3 && strs[0] == "std" && strs[1] == "net" {
        return Some((AmbientOrTrojan::Ambient("std::net::"), first_line));
    }
    if (strs.len() >= 4
        && strs[0] == "std"
        && strs[1] == "time"
        && strs[2] == "SystemTime"
        && strs[3] == "now")
        || (strs.len() >= 2 && strs[0] == "SystemTime" && strs[1] == "now")
    {
        return Some((AmbientOrTrojan::Ambient("SystemTime::now"), first_line));
    }

    None
}

pub(super) fn is_valid_rust_ident(token: &str) -> bool {
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_alphabetic()) && chars.all(is_ident_continue)
}

pub(super) fn has_macro_invocation(tokens: &[String], name: &str) -> bool {
    tokens
        .windows(3)
        .any(|win| win[0] == name && win[1] == "!" && matches!(win[2].as_str(), "(" | "[" | "{"))
}

fn normalize_crate_ident(name: &str) -> String {
    name.chars().map(|ch| if ch == '-' { '_' } else { ch }).collect()
}

fn crate_name_matches(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.bytes().zip(right.bytes()).all(|(a, b)| {
        let na = if a == b'_' { b'-' } else { a.to_ascii_lowercase() };
        let nb = if b == b'_' { b'-' } else { b.to_ascii_lowercase() };
        na == nb
    })
}

fn snippet_has_ident(snippet: &str, target: &str) -> bool {
    if target.is_empty() {
        return false;
    }
    if target.contains("::") {
        return snippet.contains(target);
    }
    tokenize_with_lines(snippet).iter().any(|t| t.text == target)
}

fn compute_reachable_from_exports(cart: &SutCartography) -> BTreeSet<String> {
    let mut export_short_names: BTreeSet<&str> = BTreeSet::new();
    for sym in &cart.public_symbols {
        export_short_names.insert(sym.as_str());
    }
    for sym in &cart.workspace_coi_exposed_symbols {
        export_short_names.insert(sym.as_str());
        if let Some(short) = sym.rsplit("::").next() {
            export_short_names.insert(short);
        }
    }

    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (caller, callee) in &cart.workspace_coi_edges {
        adj.entry(caller.as_str()).or_default().push(callee.as_str());
    }

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();

    for sym in &cart.public_symbols {
        if visited.insert(sym.clone()) {
            queue.push_back(sym.clone());
        }
    }
    for sym in &cart.workspace_coi_exposed_symbols {
        if visited.insert(sym.clone()) {
            queue.push_back(sym.clone());
        }
    }
    for (caller, _) in &cart.workspace_coi_edges {
        let short = caller.rsplit("::").next().unwrap_or(caller.as_str());
        if (export_short_names.contains(caller.as_str()) || export_short_names.contains(short))
            && visited.insert(caller.clone())
        {
            queue.push_back(caller.clone());
        }
    }

    while let Some(cur) = queue.pop_front() {
        if let Some(nexts) = adj.get(cur.as_str()) {
            for &next in nexts {
                if visited.insert(next.to_owned()) {
                    queue.push_back(next.to_owned());
                }
            }
        }
    }

    visited
}

fn find_runtime_locked_package(cart: &SutCartography, crate_name: &str) -> Option<String> {
    if cart.scoped_dependencies.is_empty() {
        for pkg in &cart.locked_packages {
            if crate_name_matches(&pkg.name, crate_name) {
                return Some(format!("locked_package:{}@{}", pkg.name, pkg.version));
            }
        }
        return None;
    }

    let mut runtime_roots: BTreeSet<String> = BTreeSet::new();
    let mut non_runtime_declared: BTreeSet<String> = BTreeSet::new();
    for entry in &cart.scoped_dependencies {
        if let Some((pkg, scope)) = entry.rsplit_once(':') {
            let norm = pkg.to_ascii_lowercase().replace('_', "-");
            if scope == "runtime" {
                runtime_roots.insert(norm);
            } else {
                non_runtime_declared.insert(norm);
            }
        }
    }

    let mut lock_adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (from, to) in &cart.lock_dependency_edges {
        let from_name =
            from.split('@').next().unwrap_or(from).to_ascii_lowercase().replace('_', "-");
        let to_name = to.split('@').next().unwrap_or(to).to_ascii_lowercase().replace('_', "-");
        lock_adj.entry(from_name).or_default().push(to_name);
    }

    let mut runtime_reachable: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = runtime_roots.into_iter().collect();
    while let Some(cur) = queue.pop_front() {
        if !runtime_reachable.insert(cur.clone()) {
            continue;
        }
        if let Some(nexts) = lock_adj.get(&cur) {
            for next in nexts {
                if !runtime_reachable.contains(next) {
                    queue.push_back(next.clone());
                }
            }
        }
    }

    let target_norm = crate_name.to_ascii_lowercase().replace('_', "-");
    for pkg in &cart.locked_packages {
        if crate_name_matches(&pkg.name, crate_name) {
            let is_reachable = runtime_reachable.contains(&target_norm)
                || !non_runtime_declared.contains(&target_norm);
            if is_reachable {
                return Some(format!("locked_package:{}@{}", pkg.name, pkg.version));
            }
        }
    }

    None
}

pub(super) fn hash_str(hasher: &mut blake3::Hasher, text: &str) {
    let bytes = text.as_bytes();
    hasher.update(&usize_to_u64(bytes.len()).to_le_bytes());
    hasher.update(bytes);
}

#[allow(
    clippy::too_many_arguments,
    reason = "computes canonical domain-separated digest over every cartography section"
)]
fn compute_cartography_digest(
    merkle_root: &[u8; 32],
    rust_files_scanned: usize,
    lock_inventory_digest_hex: &str,
    coi_callgraph_digest_hex: &str,
    trap_count: usize,
    public_symbols: &[String],
    workspace_coi_exposed_symbols: &[String],
    workspace_coi_edges: &[(String, String)],
    scoped_dependencies: &[String],
    lock_dependency_edges: &[(String, String)],
    unsafe_sites: &[UnsafeSite],
    panic_surfaces: &[PanicSurface],
    async_await_points: &[AsyncAwaitPoint],
    trojan_findings: &[TrojanFinding],
    ambient_authority_sites: &[AmbientAuthoritySite],
    locked_packages: &[LockedPackage],
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CARTOGRAPHY_DOMAIN);
    hasher.update(merkle_root);
    hasher.update(&usize_to_u64(rust_files_scanned).to_le_bytes());
    hash_str(&mut hasher, lock_inventory_digest_hex);
    hash_str(&mut hasher, coi_callgraph_digest_hex);
    hasher.update(&usize_to_u64(trap_count).to_le_bytes());

    hash_str_slice(&mut hasher, public_symbols);
    hash_str_slice(&mut hasher, workspace_coi_exposed_symbols);
    hash_pair_slice(&mut hasher, workspace_coi_edges);
    hash_str_slice(&mut hasher, scoped_dependencies);
    hash_pair_slice(&mut hasher, lock_dependency_edges);

    hasher.update(&usize_to_u64(unsafe_sites.len()).to_le_bytes());
    for site in unsafe_sites {
        hash_str(&mut hasher, &site.file);
        hasher.update(&usize_to_u64(site.line).to_le_bytes());
        hasher.update(&[site.kind.tag()]);
        hash_str(&mut hasher, &site.snippet);
    }

    hasher.update(&usize_to_u64(panic_surfaces.len()).to_le_bytes());
    for surf in panic_surfaces {
        hash_str(&mut hasher, &surf.file);
        hasher.update(&usize_to_u64(surf.line).to_le_bytes());
        hasher.update(&[surf.kind.tag()]);
        hash_str(&mut hasher, &surf.snippet);
    }

    hasher.update(&usize_to_u64(async_await_points.len()).to_le_bytes());
    for pt in async_await_points {
        hash_str(&mut hasher, &pt.file);
        hasher.update(&usize_to_u64(pt.line).to_le_bytes());
        hash_str(&mut hasher, &pt.snippet);
    }

    hasher.update(&usize_to_u64(trojan_findings.len()).to_le_bytes());
    for finding in trojan_findings {
        hash_str(&mut hasher, &finding.file);
        hasher.update(&usize_to_u64(finding.line).to_le_bytes());
        hasher.update(&[finding.kind.tag()]);
        hash_str(&mut hasher, &finding.detail);
    }

    hasher.update(&usize_to_u64(ambient_authority_sites.len()).to_le_bytes());
    for site in ambient_authority_sites {
        hash_str(&mut hasher, &site.file);
        hasher.update(&usize_to_u64(site.line).to_le_bytes());
        hash_str(&mut hasher, &site.api);
    }

    hasher.update(&usize_to_u64(locked_packages.len()).to_le_bytes());
    for pkg in locked_packages {
        hash_str(&mut hasher, &pkg.name);
        hash_str(&mut hasher, &pkg.version);
        match &pkg.checksum {
            Some(checksum) => {
                hasher.update(&[1]);
                hash_str(&mut hasher, checksum);
            }
            None => {
                hasher.update(&[0]);
            }
        }
    }

    *hasher.finalize().as_bytes()
}

fn hash_str_slice(hasher: &mut blake3::Hasher, items: &[String]) {
    hasher.update(&usize_to_u64(items.len()).to_le_bytes());
    for item in items {
        hash_str(hasher, item);
    }
}

fn hash_pair_slice(hasher: &mut blake3::Hasher, items: &[(String, String)]) {
    hasher.update(&usize_to_u64(items.len()).to_le_bytes());
    for (left, right) in items {
        hash_str(hasher, left);
        hash_str(hasher, right);
    }
}

const AEROSPACE_CARGO_TOML: &str = r#"[package]
name = "flight-control-law"
version = "0.1.0"
edition = "2021"

[lib]
path = "src/lib.rs"
"#;

const AEROSPACE_CARGO_LOCK: &str = r#"# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 3

[[package]]
name = "flight-control-law"
version = "0.1.0"
dependencies = [
 "libm",
]

[[package]]
name = "libm"
version = "0.2.11"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "8355be11b20d696c8f18f4cc018c42b98216194605a6a0c842c27f99fbfa6e2e"
"#;

const AEROSPACE_LIB_RS: &str = r"#![no_std]
#![forbid(unsafe_code)]

pub mod voter;

pub enum ControlMode {
    NormalLaw,
    AlternateLaw,
}

pub struct FlightControlSurface {
    pub elevator_deg: f64,
    pub mode: ControlMode,
}

pub fn step_flight_control(
    alpha_deg: f64,
    pitch_rate_dps: f64,
    triplex_a: f64,
    triplex_b: f64,
    triplex_c: f64,
) -> FlightControlSurface {
    let Some(voted_alpha) = voter::triplex_median(triplex_a, triplex_b, triplex_c) else {
        return FlightControlSurface {
            elevator_deg: 0.0,
            mode: ControlMode::AlternateLaw,
        };
    };
    if !alpha_deg.is_finite() || !pitch_rate_dps.is_finite() {
        return FlightControlSurface {
            elevator_deg: 0.0,
            mode: ControlMode::AlternateLaw,
        };
    }
    let effective_alpha = if voted_alpha > 15.0 { 15.0 } else { voted_alpha };
    let cmd = (effective_alpha * 0.65) - (pitch_rate_dps * 0.25);
    FlightControlSurface {
        elevator_deg: cmd.clamp(-25.0, 25.0),
        mode: ControlMode::NormalLaw,
    }
}
";

const AEROSPACE_VOTER_RS: &str = r"#![forbid(unsafe_code)]

pub fn triplex_median(ch_a: f64, ch_b: f64, ch_c: f64) -> Option<f64> {
    if !ch_a.is_finite() || !ch_b.is_finite() || !ch_c.is_finite() {
        return None;
    }
    let min_ab = ch_a.min(ch_b);
    let max_ab = ch_a.max(ch_b);
    Some(ch_c.clamp(min_ab, max_ab))
}
";

const NAVAL_CARGO_TOML: &str = r#"[package]
name = "reactor-trip-interlock"
version = "0.1.0"
edition = "2021"

[lib]
path = "src/lib.rs"
"#;

const NAVAL_CARGO_LOCK: &str = r#"# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 3

[[package]]
name = "heapless"
version = "0.8.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0bfb9eb618601c89945a70e254898da93b13be0388091d42117462b265bb3fad"

[[package]]
name = "reactor-trip-interlock"
version = "0.1.0"
dependencies = [
 "heapless",
]
"#;

const NAVAL_LIB_RS: &str = r"#![no_std]
#![forbid(unsafe_code)]

pub mod flux_voter;

pub enum TripCommand {
    Run,
    ScramLatched,
}

pub struct ReactorInterlockState {
    pub latched_scram: bool,
    pub cycle_counter: u64,
}

pub fn evaluate_scram_interlock(
    state: &mut ReactorInterlockState,
    flux_a: f64,
    flux_b: f64,
    flux_c: f64,
    trip_limit: f64,
) -> TripCommand {
    state.cycle_counter = state.cycle_counter.saturating_add(1);
    if state.latched_scram || flux_voter::two_of_three_trip(flux_a, flux_b, flux_c, trip_limit) {
        state.latched_scram = true;
        return TripCommand::ScramLatched;
    }
    TripCommand::Run
}
";

const NAVAL_FLUX_VOTER_RS: &str = r"#![forbid(unsafe_code)]

pub fn two_of_three_trip(ch_a: f64, ch_b: f64, ch_c: f64, trip_limit: f64) -> bool {
    if !ch_a.is_finite() || !ch_b.is_finite() || !ch_c.is_finite() || !trip_limit.is_finite() {
        return true;
    }
    let votes = usize::from(ch_a >= trip_limit)
        + usize::from(ch_b >= trip_limit)
        + usize::from(ch_c >= trip_limit);
    votes >= 2
}
";

const CUSTOM_CARGO_TOML: &str = r#"[package]
name = "custom-deterministic-sut"
version = "0.1.0"
edition = "2021"

[lib]
path = "src/lib.rs"
"#;

const CUSTOM_CARGO_LOCK: &str = r#"# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 3

[[package]]
name = "custom-deterministic-sut"
version = "0.1.0"
"#;

const CUSTOM_LIB_RS: &str = r"#![no_std]
#![forbid(unsafe_code)]

pub struct DeterministicFrame {
    pub value: f64,
    pub bounded: bool,
}

pub fn evaluate_step(input: f64, min_bound: f64, max_bound: f64) -> Option<DeterministicFrame> {
    if !input.is_finite() || !min_bound.is_finite() || !max_bound.is_finite() || min_bound > max_bound {
        return None;
    }
    Some(DeterministicFrame {
        value: input.clamp(min_bound, max_bound),
        bounded: input >= min_bound && input <= max_bound,
    })
}
";

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot_with_single_rust_file(code: &str) -> SutSnapshot {
        let mut entries = BTreeMap::new();
        entries.insert(String::from("src/lib.rs"), code.as_bytes().to_vec());
        SutSnapshot::from_entries(entries)
    }

    #[test]
    fn comment_and_string_masking_prevents_false_positives_and_preserves_lines() {
        let src = concat!(
            "// unsafe { std::mem::transmute(x); .unwrap() }\n",
            "/* nested /* unsafe fn evil() {} .await */ std::fs::read(\"x\") */\n",
            "pub fn clean<'a>(msg: &'a str) -> &'a str {\n",
            "    let decoy1 = \"unsafe { panic!(\\\"boom\\\") }\";\n",
            "    let decoy2 = r#\"std::process::Command::new(\"sh\")\"#;\n",
            "    let quote_ch = '\"';\n",
            "    let escaped_ch = '\\'';\n",
            "    let _ = (decoy1, decoy2, quote_ch, escaped_ch);\n",
            "    msg\n",
            "}\n",
        );

        let stripped = strip_rust_comments_and_literals(src);
        assert_eq!(stripped.matches('\n').count(), src.matches('\n').count());
        assert!(!stripped.contains("unsafe"));
        assert!(!stripped.contains("transmute"));
        assert!(!stripped.contains("unwrap"));
        assert!(!stripped.contains("Command"));
        assert!(stripped.contains("pub fn clean<'a>(msg: &'a str) -> &'a str"));

        let cart = cartograph_snapshot(&snapshot_with_single_rust_file(src));
        assert_eq!(cart.rust_files_scanned, 1);
        assert_eq!(cart.public_symbols, vec![String::from("clean")]);
        assert!(cart.unsafe_sites.is_empty());
        assert!(cart.panic_surfaces.is_empty());
        assert!(cart.async_await_points.is_empty());
        assert!(cart.trojan_findings.is_empty());
        assert!(cart.ambient_authority_sites.is_empty());
    }

    #[test]
    fn real_unsafe_panic_await_and_ambient_authority_are_detected() {
        let src = concat!(
            "pub struct Controller;\n",
            "pub unsafe fn raw_op(ptr: *const u8) -> u8 {\n",
            "    let val: u32 = unsafe { std::mem::transmute::<f32, u32>(1.0) };\n",
            "    let _ = ptr;\n",
            "    val as u8\n",
            "}\n",
            "pub async fn fetch(opt: Option<u64>) -> u64 {\n",
            "    let _ = std::fs::read_to_string(\"cfg\");\n",
            "    let _ = async { 1_u64 }.await;\n",
            "    opt.unwrap()\n",
            "}\n",
        );

        let cart = cartograph_snapshot(&snapshot_with_single_rust_file(src));
        assert_eq!(
            cart.public_symbols,
            vec![String::from("Controller"), String::from("raw_op"), String::from("fetch")]
        );
        assert!(cart.unsafe_sites.iter().any(|s| s.kind == UnsafeKind::Fn && s.line == 2));
        assert!(cart.unsafe_sites.iter().any(|s| s.kind == UnsafeKind::Block && s.line == 3));
        assert!(cart.unsafe_sites.iter().any(|s| s.kind == UnsafeKind::Transmute && s.line == 3));
        assert!(cart
            .panic_surfaces
            .iter()
            .any(|p| p.kind == PanicKind::NarrowingCast && p.line == 5));
        assert!(cart.panic_surfaces.iter().any(|p| p.kind == PanicKind::Unwrap && p.line == 10));
        assert_eq!(cart.async_await_points.len(), 1);
        assert_eq!(cart.async_await_points[0].line, 9);
        assert_eq!(cart.ambient_authority_sites.len(), 1);
        assert_eq!(cart.ambient_authority_sites[0].api, "std::fs::");
        assert_eq!(cart.ambient_authority_sites[0].line, 8);
    }

    #[test]
    fn trojan_detection_catches_bidi_build_script_and_proc_macro() {
        let mut entries = BTreeMap::new();
        entries.insert(String::from("Cargo.toml"), b"[lib]\nproc-macro = true\n".to_vec());
        entries.insert(String::from("build.rs"), b"fn main() {}\n".to_vec());
        entries.insert(
            String::from("src/lib.rs"),
            "// hidden \u{202E} bidi\npub fn entry() {}\n".as_bytes().to_vec(),
        );

        let cart = cartograph_snapshot(&SutSnapshot::from_entries(entries));
        assert!(cart
            .trojan_findings
            .iter()
            .any(|f| f.kind == TrojanKind::ProcMacro && f.file == "Cargo.toml"));
        assert!(cart
            .trojan_findings
            .iter()
            .any(|f| f.kind == TrojanKind::BuildScript && f.file == "build.rs"));
        assert!(cart
            .trojan_findings
            .iter()
            .any(|f| f.kind == TrojanKind::UnicodeBidi && f.file == "src/lib.rs" && f.line == 1));
    }

    #[test]
    fn synthetic_references_are_clean_and_deterministic() -> Result<(), String> {
        for profile in [
            TargetProfile::AerospaceFlightControl,
            TargetProfile::NavalNuclearPropulsion,
            TargetProfile::Custom,
        ] {
            let snap = SutSnapshot::synthetic_reference(profile);
            let cart_a = cartograph_snapshot_checked(&snap).map_err(|e| e.to_string())?;
            let cart_b = cartograph_snapshot(&snap);

            assert_eq!(cart_a.cartography_digest, cart_b.cartography_digest);
            assert!(!cart_a.public_symbols.is_empty());
            assert!(!cart_a.locked_packages.is_empty());
            assert!(!cart_a.lock_inventory_digest_hex.is_empty());
            assert!(!cart_a.coi_callgraph_digest_hex.is_empty());
            assert_eq!(cart_a.trap_count, 0);
            assert!(cart_a.unsafe_sites.is_empty());
            assert!(cart_a.panic_surfaces.is_empty());
            assert!(cart_a.async_await_points.is_empty());
            assert!(cart_a.trojan_findings.is_empty());
            assert!(cart_a.ambient_authority_sites.is_empty());

            let encoded = toml::to_string_pretty(&cart_a).map_err(|err| err.to_string())?;
            let decoded: SutCartography =
                toml::from_str(&encoded).map_err(|err| err.to_string())?;
            assert_eq!(decoded, cart_a);
        }
        Ok(())
    }

    #[test]
    fn parse_cargo_lock_packages_extracts_exact_names_versions_and_checksums() {
        let lock_toml = r#"
version = 3

[[package]]
name = "flight-control-law"
version = "0.1.0"

[[package]]
name = "libm"
version = "0.2.11"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "8355be11b20d696c8f18f4cc018c42b98216194605a6a0c842c27f99fbfa6e2e"

[[package]]
name = "zerocopy"
version = "0.8.14"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "9999999999999999999999999999999999999999999999999999999999999999"
"#;

        let parsed = parse_cargo_lock_packages(lock_toml);
        assert_eq!(
            parsed,
            vec![
                LockedPackage {
                    name: String::from("flight-control-law"),
                    version: String::from("0.1.0"),
                    checksum: None,
                },
                LockedPackage {
                    name: String::from("libm"),
                    version: String::from("0.2.11"),
                    checksum: Some(String::from(
                        "8355be11b20d696c8f18f4cc018c42b98216194605a6a0c842c27f99fbfa6e2e",
                    )),
                },
                LockedPackage {
                    name: String::from("zerocopy"),
                    version: String::from("0.8.14"),
                    checksum: Some(String::from(
                        "9999999999999999999999999999999999999999999999999999999999999999",
                    )),
                },
            ]
        );

        assert!(parse_cargo_lock_packages("not = [valid").is_empty());
        assert!(parse_cargo_lock_packages("version = 3\n").is_empty());

        let mut entries_a = BTreeMap::new();
        entries_a.insert(String::from("Cargo.lock"), lock_toml.as_bytes().to_vec());
        entries_a.insert(String::from("src/lib.rs"), b"pub fn step() {}\n".to_vec());
        let cart_a = cartograph_snapshot(&SutSnapshot::from_entries(entries_a));
        assert_eq!(cart_a.locked_packages, parsed);

        let mut entries_b = BTreeMap::new();
        entries_b
            .insert(String::from("Cargo.lock"), lock_toml.replace("0.8.14", "0.8.15").into_bytes());
        entries_b.insert(String::from("src/lib.rs"), b"pub fn step() {}\n".to_vec());
        let cart_b = cartograph_snapshot(&SutSnapshot::from_entries(entries_b));
        assert_ne!(cart_a.cartography_digest, cart_b.cartography_digest);
    }

    #[test]
    fn directory_snapshot_and_modification_refusal() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let src_dir = dir.path().join("src");
        fs::create_dir_all(&src_dir).map_err(|err| err.to_string())?;
        fs::write(src_dir.join("lib.rs"), b"pub fn stable() -> u64 { 7 }\n")
            .map_err(|err| err.to_string())?;

        // `.git` and `target` must be skipped by read-only snapshot traversal.
        let git_dir = dir.path().join(".git");
        fs::create_dir_all(&git_dir).map_err(|err| err.to_string())?;
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n")
            .map_err(|err| err.to_string())?;

        let snap = SutSnapshot::from_directory(dir.path()).map_err(|err| err.to_string())?;
        let census = snap.census();
        assert_eq!(census.file_count, 1);
        assert_eq!(census.files[0].relative_path, "src/lib.rs");

        SutSnapshot::verify_directory_unchanged(dir.path(), &census)
            .map_err(|err| err.to_string())?;

        // Mutate SUT on disk and verify refusal.
        fs::write(src_dir.join("lib.rs"), b"pub fn stable() -> u64 { 8 }\n")
            .map_err(|err| err.to_string())?;
        let verify_res = SutSnapshot::verify_directory_unchanged(dir.path(), &census);
        assert!(matches!(verify_res, Err(RigError::SutModifiedDuringRun { .. })));
        Ok(())
    }
}
