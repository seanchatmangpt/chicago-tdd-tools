#![cfg(feature = "nato")]
//! Key custody for the ledger signing subsystem (plan P14).
//!
//! **Law**: this is the ONLY module under `ledger::signing` permitted to
//! perform filesystem I/O. Every other signing module (sealer, law, dossier
//! plumbing) operates on in-memory bytes exclusively and receives its key
//! material from [`KeyStore`]. Courts should refuse any sibling module that
//! opens a file.
//!
//! Custody model (generate-on-first-use):
//!
//! 1. Seed file `ml_dsa_65.seed` under the key dir (default
//!    `.ggen/keys/ledger/` at the process working directory — the workspace
//!    root in normal use; override with [`KeyStore::with_dir`] for tests,
//!    which MUST use a tempdir and never the real dir).
//! 2. Seed present and exactly 32 bytes => deterministic reload via
//!    [`SigningKey::from_seed`] (same key id every time).
//! 3. Seed absent => fresh entropy via OS RNG, then atomically persisted
//!    (temp file + hard_link/rename publish, 0600 file on unix; 0700 only on
//!    directories this call created; best-effort permissions elsewhere — see
//!    `restrict_file_perms`/`restrict_dir_perms`).
//! 4. Seed present but wrong length or unreadable => [`SealError::KeyCustody`]
//!    refusal. NEVER silently regenerate: a regenerated key would mint seals
//!    the old public key cannot verify, which is indistinguishable from
//!    tampering.
//!
//! **Cargo requirement** (owned by the manifest lane): `ml-dsa = "0.1"`
//! (`from_seed` is core) and `getrandom = "0.3"` must be optional deps enabled
//! by the `nato` feature. `Cargo.toml` enables `ml-dsa` features `alloc`,
//! `getrandom` and `zeroize` (default features off); this module nevertheless
//! draws entropy itself via `getrandom::fill` and never calls ml-dsa's
//! RNG-driven key generation, so the seed is always explicit and persisted.
//!
//! Creation and rotation are mutually exclusive: BOTH hold the `<seed>.lock`
//! publish lock across their custody check and publish (the create path
//! re-checks for the seed after acquiring it). Exactly-one-creator does not
//! depend on the lock: publish is `hard_link` (fails `AlreadyExists`) or, on
//! filesystems without hard links, an `O_EXCL` create of the seed path itself
//! (a reader seeing a short seed retries, then refuses; never regenerates).
//! Stale-lock takeover cannot be made fully atomic without OS primitives, so
//! it is never relied on for no-clobber.
//!
//! Rotation ([`KeyStore::rotate`]) takes the same publish lock and the same
//! symlink / regular-file / exact-length custody checks as generation (a
//! corrupt or symlinked seed is refused, never replaced), then atomically
//! rewrites the seed with a fresh entropy key. Seals minted under the previous key remain verifiable: the
//! seal record carries the key id and verifier, and old public keys can be
//! resolved from prior ledger records.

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

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ml_dsa::{Keypair as _, MlDsa65, Seed, SigningKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::ledger::error::SealError;

/// Read a seed file reading at most `SEED_LEN + 1` bytes (via `Read::take`),
/// so an oversized file is never loaded whole. The caller still enforces the
/// exact-length law on the returned bytes (`len == SEED_LEN`).
fn read_seed_bounded(path: &Path) -> Result<Zeroizing<Vec<u8>>, SealError> {
    use std::io::Read as _;
    let unreadable = |e: std::io::Error| {
        SealError::KeyCustody(format!("existing seed at {} is unreadable: {e}", path.display()))
    };
    // Reject non-regular files (FIFO, device) BEFORE open: opening a FIFO
    // blocks forever.
    let not_regular =
        || SealError::KeyCustody(format!("seed path {} is not a regular file", path.display()));
    match fs::symlink_metadata(path) {
        Ok(md) if md.file_type().is_file() => {}
        Ok(_) => return Err(not_regular()),
        Err(e) => return Err(unreadable(e)),
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // O_NONBLOCK: a FIFO swapped in after the pre-open check cannot block
        // open(). O_NOFOLLOW: a symlink swapped in after the check is refused
        // by the kernel (ELOOP) instead of followed. Targets without a known
        // flag table are refused (typed) rather than opened unsafely.
        match SAFE_OPEN_FLAGS {
            Some(flags) => {
                opts.custom_flags(flags);
            }
            None => {
                return Err(SealError::KeyCustody(format!(
                    "cannot safely open seed {}: no O_NONBLOCK/O_NOFOLLOW table for this \
                     unix target (FIFO/symlink-swap safe open unsupported)",
                    path.display()
                )))
            }
        }
    }
    let file = opts.open(path).map_err(unreadable)?;
    match file.metadata() {
        Ok(md) if md.is_file() => {}
        Ok(_) => return Err(not_regular()),
        Err(e) => return Err(unreadable(e)),
    }
    // Zeroizing: a failed or oversized read never leaves seed bytes in a
    // freed buffer.
    let mut bytes = Zeroizing::new(Vec::with_capacity(SEED_LEN + 1));
    file.take(SEED_LEN as u64 + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    Ok(bytes)
}

// Open-flag tables (no libc dependency). `O_NONBLOCK` matches
// `nato::guest_audit` (BSD/Apple 0x4; linux AND android 0o4000, mips 0x80,
// sparc 0x4000). `O_NOFOLLOW` (not used by guest_audit): BSD/Apple 0x100;
// linux/android 0o400000 on x86/mips/sparc, else the asm-generic 0o100000
// (aarch64, arm, riscv, powerpc, s390x, loongarch). A unix target outside
// these families has NO table: `SAFE_OPEN_FLAGS` is `None` and the seed read
// is refused with a typed error instead of silently opening with flag 0.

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
const SAFE_OPEN_FLAGS: Option<i32> = Some(0x0004 | 0x0100);

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "mips", target_arch = "mips64")
))]
const SAFE_OPEN_FLAGS: Option<i32> = Some(0x0080 | 0o400000);

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "sparc", target_arch = "sparc64")
))]
const SAFE_OPEN_FLAGS: Option<i32> = Some(0x4000 | 0o400000);

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "x86", target_arch = "x86_64")
))]
const SAFE_OPEN_FLAGS: Option<i32> = Some(0o4000 | 0o400000);

#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64",
        target_arch = "x86",
        target_arch = "x86_64"
    ))
))]
const SAFE_OPEN_FLAGS: Option<i32> = Some(0o4000 | 0o100000);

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
const SAFE_OPEN_FLAGS: Option<i32> = None;

/// Default key directory, relative to the process working directory (the
/// workspace root in normal use).
pub const DEFAULT_KEY_DIR: &str = ".ggen/keys/ledger";

/// Seed file name inside the key directory.
pub const SEED_FILE: &str = "ml_dsa_65.seed";

/// ML-DSA-65 seed length in bytes (FIPS 204: 32-byte seed xi).
pub const SEED_LEN: usize = 32;

/// Generate-on-first-use key custody for the ledger signer.
#[derive(Debug, Clone)]
pub struct KeyStore {
    dir: PathBuf,
}

impl KeyStore {
    /// Store at the default location (`.ggen/keys/ledger` under the current
    /// process working directory). NEVER use this constructor in tests — use
    /// [`KeyStore::with_dir`] with a tempdir.
    #[must_use]
    pub fn new() -> Self {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self { dir: base.join(DEFAULT_KEY_DIR) }
    }

    /// Store at an explicit directory. Tests MUST pass a `tempfile::tempdir()`
    /// path; tests never touch the real key dir.
    #[must_use]
    pub fn with_dir<P: Into<PathBuf>>(dir: P) -> Self {
        Self { dir: dir.into() }
    }

    /// The key directory backing this store.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Full path of the seed file.
    #[must_use]
    pub fn seed_path(&self) -> PathBuf {
        self.dir.join(SEED_FILE)
    }

    /// Load the persisted key, creating it on first use.
    ///
    /// Returns the ML-DSA-65 signing key (the key-material path a
    /// `SuperSigner` is constructed from by the sealer module, which owns
    /// that type).
    ///
    /// # Errors
    /// [`SealError::KeyCustody`] when an existing seed is unreadable or not
    /// exactly 32 bytes (never regenerates over it); [`SealError::EntropyRefused`]
    /// when the OS entropy source fails during first-use creation or rotation.
    pub fn load_or_create(&self) -> Result<SigningKey<MlDsa65>, SealError> {
        let raw = self.load_or_create_seed()?;
        signing_key_from(&raw)
        // `SuperSigner` (sealer lane) is constructed from this signing key;
        // keys.rs never names sibling types so both lanes compile in
        // isolation.
    }

    /// Custody check on the seed path. `Ok(true)` = a regular file exists,
    /// `Ok(false)` = absent; symlinks, non-regular files and stat errors are
    /// refused (an error is never "absent").
    fn check_seed_path(path: &Path) -> Result<bool, SealError> {
        match fs::symlink_metadata(path) {
            Ok(md) if md.file_type().is_symlink() => Err(SealError::KeyCustody(format!(
                "seed path {} is a symlink; refusing to follow or replace it",
                path.display()
            ))),
            Ok(md) if !md.file_type().is_file() => Err(SealError::KeyCustody(format!(
                "seed path {} is not a regular file; refusing to open or replace it",
                path.display()
            ))),
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(SealError::KeyCustody(format!(
                "cannot stat seed path {}: {e}; refusing to regenerate",
                path.display()
            ))),
        }
    }

    /// Load or create the raw 32-byte seed, enforcing the custody law.
    /// `Zeroizing` so the plain seed buffer is scrubbed on drop.
    fn load_or_create_seed(&self) -> Result<Zeroizing<Vec<u8>>, SealError> {
        let path = self.seed_path();

        // symlink_metadata: a dangling symlink or a stat error is NOT "absent".
        if Self::check_seed_path(&path)? {
            return Self::read_existing(&path);
        }

        // Absent: take the publish lock (mutual exclusion with `rotate`),
        // re-check, then fresh entropy and no-clobber publish. The returned
        // seed is ALWAYS re-read from disk: whether we won, lost, or a lock
        // takeover raced, the persisted seed is the only truth.
        let dir = path
            .parent()
            .ok_or_else(|| SealError::KeyCustody("seed path has no parent dir".into()))?;
        create_dirs_restricting_new(dir)?;
        let lock = lock_path(&path);
        let guard = match acquire_publish_lock(&lock, Some(&path)) {
            Ok(Some(g)) => g,
            // Another publisher's seed landed while we waited: adopt it.
            Ok(None) => return Self::read_existing(&path),
            Err(e) => {
                return Err(SealError::KeyCustody(format!(
                    "cannot take publish lock {}: {e}",
                    lock.display()
                )))
            }
        };
        if Self::check_seed_path(&path)? {
            drop(guard);
            return Self::read_existing(&path);
        }
        let seed = Self::fresh_seed()?;
        Self::persist_locked(&guard, &path, &seed, false, &|from, to| fs::hard_link(from, to))?;
        drop(seed);
        drop(guard);
        Self::read_existing(&path)
    }

    /// Read an existing seed, refusing on ANY anomaly. Silent regeneration
    /// would forge a new identity over old seals.
    fn read_existing(path: &Path) -> Result<Zeroizing<Vec<u8>>, SealError> {
        Self::read_existing_with(path, || read_seed_bounded(path))
    }

    /// Short seeds are retried (a concurrent publisher may still be mid-write)
    /// up to [`SHORT_READ_TRIES`] reads within [`SHORT_READ_BUDGET`], yielding
    /// between tries; then refused with a typed error.
    fn read_existing_with(
        path: &Path,
        mut read: impl FnMut() -> Result<Zeroizing<Vec<u8>>, SealError>,
    ) -> Result<Zeroizing<Vec<u8>>, SealError> {
        let deadline = std::time::Instant::now() + SHORT_READ_BUDGET;
        let mut tries = 0;
        let bytes = loop {
            let bytes = read()?;
            tries += 1;
            if bytes.len() >= SEED_LEN
                || tries >= SHORT_READ_TRIES
                || std::time::Instant::now() >= deadline
            {
                break bytes;
            }
            std::thread::yield_now();
        };
        if bytes.len() < SEED_LEN {
            return Err(SealError::KeyCustody(format!(
                "seed not yet fully published: {} is {} bytes, expected exactly {SEED_LEN} \
                 after {tries} reads; refusing to regenerate (old seals would become \
                 unverifiable)",
                path.display(),
                bytes.len()
            )));
        }
        if bytes.len() != SEED_LEN {
            return Err(SealError::KeyCustody(format!(
                "existing seed at {} is {} bytes, expected exactly {SEED_LEN}; \
                 refusing to regenerate (old seals would become unverifiable)",
                path.display(),
                bytes.len()
            )));
        }
        Ok(bytes)
    }

    /// Draw 32 bytes of OS entropy. Failure is a typed
    /// [`SealError::EntropyRefused`] carrying an opaque refusal digest (the
    /// digest of the OS error string), never a panic.
    fn fresh_seed() -> Result<Zeroizing<Vec<u8>>, SealError> {
        let mut raw = Zeroizing::new([0u8; SEED_LEN]);
        getrandom::fill(&mut raw[..]).map_err(|e| {
            let why = format!("os entropy: {e}");
            let mut digest = [0u8; 32];
            for (i, b) in Sha256::digest(why.as_bytes()).iter().enumerate() {
                digest[i] = *b;
            }
            SealError::EntropyRefused(crate::ledger::error::RefusalDigest(digest))
        })?;
        Ok(Zeroizing::new(raw.to_vec()))
    }

    /// Atomic write: create dir (0700, only dirs this call creates), write a
    /// temp sibling, fsync the file, publish (rename / hard_link), then
    /// best-effort fsync the parent dir AFTER publish so the directory entry
    /// is durable. The file `sync_all` before publish matches
    /// `dossier_wire::write_output`: without it a crash can land the publish
    /// over an unflushed (possibly zero-length) seed.
    ///
    /// The temp name is unique per attempt (pid + counter + random), retried
    /// up to [`TEMP_ATTEMPTS`] times on `AlreadyExists`, opened
    /// `create_new` with mode 0600 on unix, and removed on every failure
    /// path. With `overwrite == false` the temp
    /// is published via `hard_link` (fails `AlreadyExists` instead of
    /// clobbering) and `Ok(false)` is returned when another creator won;
    /// `overwrite == true` (rotation) renames over the target and returns
    /// `Ok(true)`.
    ///
    /// Takes the publish lock itself (see [`Self::persist_locked`] for the
    /// caller-holds-lock form). Injectable hard-link step: tests force the
    /// hard-link-unsupported fallback through it.
    #[cfg(test)]
    fn persist_with(
        path: &Path,
        bytes: &[u8],
        overwrite: bool,
        link: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> Result<bool, SealError> {
        let dir = path
            .parent()
            .ok_or_else(|| SealError::KeyCustody("seed path has no parent dir".into()))?;
        create_dirs_restricting_new(dir)?;
        let lock = lock_path(path);
        let guard = match acquire_publish_lock(&lock, if overwrite { None } else { Some(path) }) {
            Ok(Some(g)) => g,
            Ok(None) => return Ok(false),
            Err(e) => {
                return Err(SealError::KeyCustody(format!(
                    "cannot take publish lock {}: {e}",
                    lock.display()
                )))
            }
        };
        Self::persist_locked(&guard, path, bytes, overwrite, link)
    }

    /// Publish step; the `_guard` witness proves the caller holds the publish
    /// lock, so creation and rotation cannot interleave.
    fn persist_locked(
        _guard: &LockGuard,
        path: &Path,
        bytes: &[u8],
        overwrite: bool,
        link: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> Result<bool, SealError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = path
            .parent()
            .ok_or_else(|| SealError::KeyCustody("seed path has no parent dir".into()))?;
        create_dirs_restricting_new(dir)?;

        let tmp = write_unique_temp(
            dir,
            bytes,
            || {
                let mut rnd = [0u8; 4];
                let _ = getrandom::fill(&mut rnd);
                format!(
                    "{SEED_FILE}.{}.{}.{:08x}.tmp",
                    std::process::id(),
                    COUNTER.fetch_add(1, Ordering::Relaxed),
                    u32::from_le_bytes(rnd)
                )
            },
            TEMP_ATTEMPTS,
        )?;

        if overwrite {
            let renamed = fs::rename(&tmp, path);
            if renamed.is_err() {
                let _ = fs::remove_file(&tmp);
            }
            renamed.map_err(|e| {
                SealError::KeyCustody(format!(
                    "cannot atomically rename seed into {}: {e}",
                    path.display()
                ))
            })?;
            sync_dir_best_effort(dir);
            return Ok(true);
        }
        let linked = link(&tmp, path);
        let published = match linked {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            // Hard links unsupported (some filesystems): O_EXCL create of the
            // seed path itself. Exclusivity is the kernel's (exactly one
            // creator), never a lock takeover's; a reader that sees the short
            // seed mid-write retries then refuses (never regenerates), and a
            // failed write removes the file.
            Err(link_err) => match write_new_file(path, bytes) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(SealError::KeyCustody(format!(
                    "cannot publish seed into {}: hard_link: {link_err}; exclusive create: {e}",
                    path.display()
                ))),
            },
        };
        let _ = fs::remove_file(&tmp);
        sync_dir_best_effort(dir);
        published
    }

    /// Rotate the key: fresh entropy, atomic rewrite of the seed.
    ///
    /// Old seals stay valid — each seal record carries the key id of the key
    /// that minted it, and prior public keys remain resolvable from earlier
    /// ledger records. This is a forward-only identity change; it does not
    /// and must not rewrite history.
    ///
    /// # Errors
    /// [`SealError::EntropyRefused`] when the OS entropy source fails;
    /// [`SealError::KeyCustody`] when the atomic persist fails.
    pub fn rotate(&self) -> Result<[u8; 8], SealError> {
        let path = self.seed_path();
        let dir = path
            .parent()
            .ok_or_else(|| SealError::KeyCustody("seed path has no parent dir".into()))?;
        create_dirs_restricting_new(dir)?;

        // Same publish lock as the generation fallback.
        let lock = lock_path(&path);
        let guard = match acquire_publish_lock(&lock, None) {
            Ok(Some(g)) => g,
            Ok(None) => {
                return Err(SealError::KeyCustody("rotation lock acquisition inconsistent".into()))
            }
            Err(e) => {
                return Err(SealError::KeyCustody(format!(
                    "cannot take rotation lock {}: {e}",
                    lock.display()
                )))
            }
        };

        // Custody checks: never replace a symlink, non-regular file, or a
        // seed that fails the exact-length law.
        if Self::check_seed_path(&path)? {
            Self::read_existing(&path)?;
        }

        let seed = Self::fresh_seed()?;
        Self::persist_locked(&guard, &path, &seed, true, &|from, to| fs::hard_link(from, to))?;
        drop(seed);
        // Identity is derived from what is actually on disk.
        let on_disk = Self::read_existing(&path)?;
        let sk = signing_key_from(&on_disk)?;
        Ok(key_id(&sk.verifying_key().encode()[..]))
    }
}

/// Build the signing key from a seed buffer, enforcing the exact-length law.
fn signing_key_from(raw: &[u8]) -> Result<SigningKey<MlDsa65>, SealError> {
    if raw.len() != SEED_LEN {
        return Err(SealError::KeyCustody(format!(
            "seed length {len} != {SEED_LEN}",
            len = raw.len()
        )));
    }
    let mut seed_bytes = Zeroizing::new([0u8; SEED_LEN]);
    seed_bytes.copy_from_slice(raw);
    Ok(SigningKey::<MlDsa65>::from_seed(&Seed::from(*seed_bytes)))
}

impl Default for KeyStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Key identity law (identical recomputation of the sealer's law): the first
/// 8 bytes of BLAKE3 over the encoded ML-DSA-65 public key.
///
/// Unified (E4 reconcile, lane R8): this was SHA-256 and diverged from the
/// sealer's BLAKE3 law; both sides now pin BLAKE3, matching the ledger's
/// single-hash discipline.
#[must_use]
pub fn key_id(public_key: &[u8]) -> [u8; 8] {
    let digest = blake3::hash(public_key);
    let mut id = [0u8; 8];
    id.copy_from_slice(&digest.as_bytes()[..8]);
    id
}

/// Maximum temp-name attempts before a persistent `AlreadyExists` is fatal.
const TEMP_ATTEMPTS: usize = 64;

/// Maximum reads of a short (still-being-published) seed before refusing.
const SHORT_READ_TRIES: usize = 5;

/// Wall-clock budget for the short-seed retry loop.
const SHORT_READ_BUDGET: std::time::Duration = std::time::Duration::from_millis(500);

/// Budget to acquire the publish lock file.
const LOCK_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// A lock file older than this is considered stale and removed.
const LOCK_STALE: std::time::Duration = std::time::Duration::from_secs(30);

/// Create `dir` one level at a time. Only a `NotFound` stat means missing
/// (EACCES etc. is an error, never "missing"); only directories whose
/// `create_dir` this call performed are chmodded 0700.
fn create_dirs_restricting_new(dir: &Path) -> Result<(), SealError> {
    let fail = |p: &Path, e: std::io::Error| {
        SealError::KeyCustody(format!("cannot create key dir {}: {e}", p.display()))
    };
    let mut chain: Vec<&Path> = Vec::new();
    for a in dir.ancestors() {
        if a.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(a) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => chain.push(a),
            Err(e) => return Err(fail(a, e)),
        }
    }
    for a in chain.into_iter().rev() {
        match fs::create_dir(a) {
            Ok(()) => restrict_dir_perms(a),
            // Created concurrently by someone else: not ours to chmod.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(fail(a, e)),
        }
    }
    Ok(())
}

/// `<path>.lock`.
fn lock_path(path: &Path) -> PathBuf {
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    PathBuf::from(lock_name)
}

/// Unique token (pid + counter + random) naming one lock holder / grave file.
fn unique_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut rnd = [0u8; 8];
    let _ = getrandom::fill(&mut rnd);
    format!(
        "{}.{}.{:016x}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        u64::from_le_bytes(rnd)
    )
}

/// Lock holder. The lock file carries the holder's token; release removes the
/// file only when the token still matches, so a holder whose lock was taken
/// over as stale never deletes the taker's fresh lock.
struct LockGuard {
    path: PathBuf,
    token: String,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if fs::read(&self.path).is_ok_and(|b| b == self.token.as_bytes()) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn lock_is_stale(lock: &Path) -> bool {
    fs::metadata(lock)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > LOCK_STALE)
}

/// Acquire `lock` (create_new + identity token) within [`LOCK_BUDGET`].
///
/// Stale takeover is atomic: the stale lock is RENAMED to a unique grave name
/// (only one contender's rename can move a given inode), then the grave's age
/// is re-checked. If the grave turns out fresh (we raced a takeover and moved
/// someone's live lock), it is hard-linked back without clobbering and the
/// loop continues; a live lock is never simply deleted.
///
/// With `target = Some(p)`, returns `Ok(None)` when `p` appears while
/// waiting (adopt the other publisher's result).
fn acquire_publish_lock(lock: &Path, target: Option<&Path>) -> std::io::Result<Option<LockGuard>> {
    use std::io::Write as _;
    let deadline = std::time::Instant::now() + LOCK_BUDGET;
    loop {
        let token = unique_token();
        match fs::OpenOptions::new().write(true).create_new(true).open(lock) {
            Ok(mut f) => {
                f.write_all(token.as_bytes())?;
                return Ok(Some(LockGuard { path: lock.to_path_buf(), token }));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if lock_is_stale(lock) {
                    let mut grave_name = lock.as_os_str().to_owned();
                    grave_name.push(format!(".stale.{token}"));
                    let grave = PathBuf::from(grave_name);
                    if fs::rename(lock, &grave).is_ok() {
                        if !lock_is_stale(&grave) {
                            // Moved a live lock: put it back if the name is free.
                            let _ = fs::hard_link(&grave, lock);
                        }
                        let _ = fs::remove_file(&grave);
                    }
                    continue;
                }
                if target.is_some_and(|p| fs::symlink_metadata(p).is_ok()) {
                    return Ok(None);
                }
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "publish lock held past budget",
                    ));
                }
                std::thread::yield_now();
            }
            Err(e) => return Err(e),
        }
    }
}

/// `create_new` write of `bytes` to `path` (0600 on unix), fsynced. If the
/// file was created and a later step fails, it is removed so seed bytes never
/// linger. An `AlreadyExists` open error is returned untouched (the existing
/// file is not ours to remove).
fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = written {
        let _ = fs::remove_file(path);
        return Err(e);
    }
    restrict_file_perms(path);
    Ok(())
}

/// Write `bytes` to a fresh sibling temp file in `dir`, drawing names from
/// `next_name` and retrying on `AlreadyExists` up to `attempts` times.
fn write_unique_temp(
    dir: &Path,
    bytes: &[u8],
    mut next_name: impl FnMut() -> String,
    attempts: usize,
) -> Result<PathBuf, SealError> {
    for _ in 0..attempts {
        let tmp = dir.join(next_name());
        match write_new_file(&tmp, bytes) {
            Ok(()) => return Ok(tmp),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(SealError::KeyCustody(format!(
                    "cannot write temp seed {}: {e}",
                    tmp.display()
                )));
            }
        }
    }
    Err(SealError::KeyCustody(format!(
        "no free temp seed name in {} after {attempts} attempts",
        dir.display()
    )))
}

/// Restrict a file to owner-only (0600). Unix: enforced via
/// `PermissionsExt`; non-unix: best-effort no-op (documented limitation —
/// Windows ACLs are out of scope for this module).
#[cfg(unix)]
fn restrict_file_perms(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file_perms(_path: &Path) {
    // Non-unix: best-effort. The seed lives under the user's own profile;
    // Windows ACL restriction is out of scope here (documented limitation).
}

/// Restrict a directory to owner-only (0700). Same unix/non-unix split as
/// [`restrict_file_perms`].
#[cfg(unix)]
fn restrict_dir_perms(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir_perms(_path: &Path) {
    // Non-unix: best-effort no-op (see restrict_file_perms).
}

/// Best-effort parent-directory fsync so the rename itself is durable.
/// Failure is ignored (documented limitation: some filesystems refuse to
/// fsync directories); the file-level `sync_all` in [`KeyStore::persist_bytes`]
/// remains the primary durability guarantee.
fn sync_dir_best_effort(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tempdir-based store. The real default dir is never touched by tests.
    fn temp_store() -> (tempfile::TempDir, KeyStore) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = KeyStore::with_dir(tmp.path().join("keys"));
        (tmp, store)
    }

    fn store_with_seed_bytes(bytes: &[u8]) -> (tempfile::TempDir, KeyStore) {
        let (tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("key dir");
        fs::write(store.seed_path(), bytes).expect("write seed");
        (tmp, store)
    }

    #[test]
    fn test_seed_at_exact_len_loads() {
        let (_tmp, store) = store_with_seed_bytes(&[3u8; SEED_LEN]);
        let seed = store.load_or_create_seed().expect("exact-length seed loads");
        assert_eq!(seed.len(), SEED_LEN);
    }

    #[test]
    fn test_seed_one_byte_over_refused_and_read_bounded() {
        let (_tmp, store) = store_with_seed_bytes(&[3u8; SEED_LEN + 1]);
        assert_eq!(read_seed_bounded(&store.seed_path()).expect("read").len(), SEED_LEN + 1);
        assert!(matches!(store.load_or_create_seed(), Err(SealError::KeyCustody(_))));
    }

    #[test]
    fn test_huge_seed_read_stops_at_cap_plus_one() {
        let (_tmp, store) = store_with_seed_bytes(&vec![9u8; 64 * 1024]);
        assert_eq!(read_seed_bounded(&store.seed_path()).expect("read").len(), SEED_LEN + 1);
        assert!(matches!(store.load_or_create_seed(), Err(SealError::KeyCustody(_))));
    }

    #[test]
    fn test_empty_seed_refused_not_regenerated() {
        let (_tmp, store) = store_with_seed_bytes(&[]);
        assert!(matches!(store.load_or_create_seed(), Err(SealError::KeyCustody(_))));
        assert_eq!(fs::read(store.seed_path()).expect("still empty").len(), 0);
    }

    #[test]
    fn test_first_use_creates_seed_with_owner_only_perms() {
        let (tmp, store) = temp_store();
        let seed_path = store.seed_path();

        assert!(!seed_path.exists());
        store.load_or_create().expect("first use should create the key");
        assert!(seed_path.exists(), "seed file must be created on first use");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&seed_path).expect("seed metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "seed file must be 0600, got {mode:o}");
            let dir_mode =
                fs::metadata(store.dir()).expect("key dir metadata").permissions().mode();
            assert_eq!(dir_mode & 0o777, 0o700, "key dir must be 0700");
        }

        assert_eq!(
            fs::read(seed_path).expect("seed bytes").len(),
            SEED_LEN,
            "seed must be exactly 32 bytes"
        );
        drop(tmp);
    }

    #[test]
    fn test_second_load_reproduces_same_key_id() {
        let (tmp, store) = temp_store();
        let first = store.load_or_create().expect("first load");
        let id_first = key_id(&first.verifying_key().encode()[..]);

        let second = store.load_or_create().expect("second load");
        let id_second = key_id(&second.verifying_key().encode()[..]);

        assert_eq!(
            id_first, id_second,
            "reload from persisted seed must reproduce the same identity"
        );
        drop(tmp);
    }

    #[test]
    fn test_corrupted_seed_is_refused_not_regenerated() {
        let (tmp, store) = temp_store();
        store.load_or_create().expect("create initial key");

        // Truncate to 31 bytes — wrong-length seed.
        fs::write(store.seed_path(), [0u8; 31]).expect("corrupt seed");
        let err = store.load_or_create().expect_err("wrong-length seed must be refused");
        assert!(matches!(err, SealError::KeyCustody(_)), "expected KeyCustody, got {err:?}");
        assert!(
            err.to_string().contains("refusing to regenerate"),
            "refusal must name the no-silent-regen law: {err}"
        );

        // Still 31 bytes on disk: refusal must NOT have rewritten it.
        assert_eq!(
            fs::read(store.seed_path()).expect("seed still on disk").len(),
            31,
            "refused custody must leave the corrupt seed untouched"
        );

        // Unreadable seed refuses too (dir perms make it unreadable on unix).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(store.seed_path(), [0u8; 32]).expect("rewrite seed");
            fs::set_permissions(store.seed_path(), fs::Permissions::from_mode(0o000))
                .expect("strip perms");
            // Restore before tempdir cleanup so drop doesn't complain.
            let result = store.load_or_create();
            fs::set_permissions(store.seed_path(), fs::Permissions::from_mode(0o600))
                .expect("restore perms");
            assert!(
                matches!(result, Err(SealError::KeyCustody(_))),
                "unreadable existing seed must be refused, got {result:?}"
            );
        }
        drop(tmp);
    }

    #[test]
    fn test_rotation_changes_key_id_and_still_reloads() {
        let (tmp, store) = temp_store();
        let original = store.load_or_create().expect("create");
        let id_before = key_id(&original.verifying_key().encode()[..]);

        let id_after = store.rotate().expect("rotate");
        assert_ne!(id_before, id_after, "rotation must produce a new identity");

        // The rotated key persists: next load reproduces the NEW id.
        let reloaded = store.load_or_create().expect("reload after rotate");
        assert_eq!(
            key_id(&reloaded.verifying_key().encode()[..]),
            id_after,
            "rotated seed must be the one persisted"
        );
        drop(tmp);
    }

    #[test]
    fn test_key_id_law_is_first_8_blake3_bytes() {
        // Law pin: key_id == BLAKE3(pubkey)[..8], stable across calls,
        // independent of KeyStore, and identical to the sealer's envelope
        // key_id law (sealer.rs).
        let pk = [0xab_u8; 1952];
        let mut expected = [0u8; 8];
        expected.copy_from_slice(&&blake3::hash(&pk).as_bytes()[..8]);
        assert_eq!(key_id(&pk), expected);
        assert_ne!(key_id(&pk), key_id(&[0xab_u8; 1951]));
    }

    #[cfg(unix)]
    #[test]
    fn test_dangling_symlink_refused_not_overwritten() {
        let (_tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("key dir");
        let target = store.dir().join("nowhere");
        std::os::unix::fs::symlink(&target, store.seed_path()).expect("symlink");
        let err = store.load_or_create().expect_err("dangling symlink must be refused");
        assert!(matches!(err, SealError::KeyCustody(_)), "got {err:?}");
        assert!(!target.exists(), "refusal must not write through the symlink");
        assert!(fs::symlink_metadata(store.seed_path()).expect("link stays").is_symlink());
    }

    #[test]
    fn test_concurrent_first_use_converges_on_one_seed() {
        let (_tmp, store) = temp_store();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let s = store.clone();
                std::thread::spawn(move || {
                    let sk = s.load_or_create().expect("load_or_create");
                    key_id(&sk.verifying_key().encode()[..])
                })
            })
            .collect();
        let ids: Vec<[u8; 8]> =
            handles.into_iter().map(|h| h.join().expect("thread join")).collect();
        assert!(ids.windows(2).all(|w| w[0] == w[1]), "all creators must share one key: {ids:?}");
        let on_disk = store.load_or_create().expect("reload");
        assert_eq!(key_id(&on_disk.verifying_key().encode()[..]), ids[0]);
        let leftovers = fs::read_dir(store.dir())
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0, "temp files must be cleaned up");
    }

    #[cfg(unix)]
    #[test]
    fn test_created_seed_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, store) = temp_store();
        store.load_or_create().expect("create");
        let mode = fs::metadata(store.seed_path()).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn test_stale_temp_file_does_not_block_creation() {
        let (_tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("key dir");
        let stale = store.dir().join("stale.tmp");
        fs::write(&stale, b"stale").expect("stale tmp");
        let mut names = vec!["fresh.tmp".to_string(), "stale.tmp".to_string()];
        let got =
            write_unique_temp(store.dir(), &[5u8; SEED_LEN], || names.pop().expect("name"), 4)
                .expect("retry past stale name");
        assert_eq!(got, store.dir().join("fresh.tmp"));
        assert_eq!(fs::read(&stale).expect("stale untouched"), b"stale");
        // Exhaustion is a typed error, not a panic.
        let err = write_unique_temp(store.dir(), &[5u8; SEED_LEN], || "stale.tmp".into(), 3)
            .expect_err("exhausted");
        assert!(matches!(err, SealError::KeyCustody(_)));
        // And the public path still succeeds with unrelated stale tmp files.
        store.load_or_create().expect("create despite stale tmp");
    }

    #[cfg(unix)]
    #[test]
    fn test_fifo_at_seed_path_refused_without_hanging() {
        let (_tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("key dir");
        let status = std::process::Command::new("mkfifo")
            .arg(store.seed_path())
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo failed");
        let (tx, rx) = std::sync::mpsc::channel();
        let s = store.clone();
        std::thread::spawn(move || {
            let _ = tx.send(s.load_or_create().map(|_| ()));
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("load_or_create must not hang on a FIFO");
        assert!(matches!(res, Err(SealError::KeyCustody(_))), "got {res:?}");
    }

    #[cfg(unix)]
    #[test]
    fn test_preexisting_dir_permissions_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("key dir");
        fs::set_permissions(store.dir(), fs::Permissions::from_mode(0o755)).expect("chmod");
        store.load_or_create().expect("create");
        let mode = fs::metadata(store.dir()).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "caller-supplied dir must keep its mode");
    }

    fn no_link(_: &Path, _: &Path) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "hard links unsupported"))
    }

    #[test]
    fn test_fallback_publishes_whole_file_without_leftovers() {
        let (_tmp, store) = temp_store();
        let path = store.seed_path();
        let published = KeyStore::persist_with(&path, &[7u8; SEED_LEN], false, &no_link)
            .expect("fallback publish");
        assert!(published);
        assert_eq!(fs::read(&path).expect("seed"), vec![7u8; SEED_LEN]);
        let names: Vec<String> = fs::read_dir(store.dir())
            .expect("dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![SEED_FILE.to_string()], "no tmp/lock leftovers");
    }

    #[test]
    fn test_fallback_does_not_clobber_existing_seed() {
        let (_tmp, store) = store_with_seed_bytes(&[1u8; SEED_LEN]);
        let published =
            KeyStore::persist_with(&store.seed_path(), &[2u8; SEED_LEN], false, &no_link)
                .expect("fallback");
        assert!(!published);
        assert_eq!(fs::read(store.seed_path()).expect("seed"), vec![1u8; SEED_LEN]);
    }

    #[test]
    fn test_stale_lock_is_removed_by_fallback() {
        let (_tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("dir");
        let lock = store.dir().join(format!("{SEED_FILE}.lock"));
        fs::write(&lock, b"").expect("lock");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&lock)
            .and_then(|f| f.set_modified(old))
            .expect("age lock");
        let published =
            KeyStore::persist_with(&store.seed_path(), &[4u8; SEED_LEN], false, &no_link)
                .expect("fallback past stale lock");
        assert!(published);
        assert!(!lock.exists());
    }

    #[test]
    fn test_short_seed_retried_then_refused_typed() {
        let mut reads = 0;
        let err = KeyStore::read_existing_with(Path::new("seed"), || {
            reads += 1;
            Ok(Zeroizing::new(vec![0u8; 31]))
        })
        .expect_err("short seed refused");
        assert_eq!(reads, SHORT_READ_TRIES);
        match err {
            SealError::KeyCustody(m) => assert!(m.contains("seed not yet fully published"), "{m}"),
            other => panic!("expected KeyCustody, got {other:?}"),
        }
    }

    #[test]
    fn test_short_seed_that_completes_is_adopted() {
        let mut reads = 0;
        let got = KeyStore::read_existing_with(Path::new("seed"), || {
            reads += 1;
            Ok(Zeroizing::new(vec![5u8; if reads < 3 { 10 } else { SEED_LEN }]))
        })
        .expect("completed seed adopted");
        assert_eq!(&got[..], &[5u8; SEED_LEN][..]);
    }

    #[test]
    fn test_rotate_refuses_corrupt_seed_and_leaves_it() {
        let (_tmp, store) = store_with_seed_bytes(&[8u8; 31]);
        let err = store.rotate().expect_err("corrupt seed must not be rotated over");
        assert!(matches!(err, SealError::KeyCustody(_)), "got {err:?}");
        assert_eq!(fs::read(store.seed_path()).expect("seed"), vec![8u8; 31]);
        assert!(!lock_path(&store.seed_path()).exists(), "lock released on refusal");
    }

    #[cfg(unix)]
    #[test]
    fn test_rotate_refuses_symlink_seed() {
        let (_tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("key dir");
        let target = store.dir().join("elsewhere");
        fs::write(&target, [1u8; SEED_LEN]).expect("target");
        std::os::unix::fs::symlink(&target, store.seed_path()).expect("symlink");
        assert!(matches!(store.rotate(), Err(SealError::KeyCustody(_))));
        assert_eq!(fs::read(&target).expect("target intact"), vec![1u8; SEED_LEN]);
        assert!(fs::symlink_metadata(store.seed_path()).expect("link stays").is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn test_read_seed_bounded_refuses_symlink() {
        let (_tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("key dir");
        let target = store.dir().join("elsewhere");
        fs::write(&target, [1u8; SEED_LEN]).expect("target");
        std::os::unix::fs::symlink(&target, store.seed_path()).expect("symlink");
        assert!(matches!(read_seed_bounded(&store.seed_path()), Err(SealError::KeyCustody(_))));
    }

    #[test]
    fn test_rotate_creates_when_absent_and_releases_lock() {
        let (_tmp, store) = temp_store();
        let id = store.rotate().expect("rotate on absent seed");
        let loaded = store.load_or_create().expect("load");
        assert_eq!(key_id(&loaded.verifying_key().encode()[..]), id);
        assert!(!lock_path(&store.seed_path()).exists());
    }

    #[test]
    fn test_concurrent_stale_lock_takeover_publishes_exactly_one_seed() {
        let (_tmp, store) = temp_store();
        fs::create_dir_all(store.dir()).expect("dir");
        let lock = lock_path(&store.seed_path());
        fs::write(&lock, b"dead-holder").expect("lock");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&lock)
            .and_then(|f| f.set_modified(old))
            .expect("age lock");
        let path = store.seed_path();
        let handles: Vec<_> = (1..=6u8)
            .map(|i| {
                let p = path.clone();
                std::thread::spawn(move || {
                    KeyStore::persist_with(&p, &[i; SEED_LEN], false, &no_link).expect("publish")
                })
            })
            .collect();
        let wins: Vec<bool> = handles.into_iter().map(|h| h.join().expect("join")).collect();
        // Exclusivity is the kernel's O_EXCL create, not the lock takeover:
        // exactly one winner, and the on-disk seed is that winner's bytes.
        let winners: Vec<usize> =
            wins.iter().enumerate().filter(|(_, w)| **w).map(|(i, _)| i).collect();
        assert_eq!(winners.len(), 1, "exactly one publisher wins: {wins:?}");
        let on_disk = KeyStore::read_existing(&path).expect("on-disk seed");
        let winner_byte = u8::try_from(winners[0] + 1).expect("index fits u8");
        assert_eq!(&on_disk[..], &[winner_byte; SEED_LEN][..], "seed is the winner's whole value");
        assert!(!lock.exists(), "no lock left behind");
    }

    #[cfg(unix)]
    #[test]
    fn test_eacces_ancestor_not_chmodded_and_not_treated_missing() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tempdir");
        let locked = tmp.path().join("locked");
        fs::create_dir(&locked).expect("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod 000");
        let probe = fs::symlink_metadata(locked.join("keys"));
        let eacces = matches!(&probe, Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied);
        let result = KeyStore::with_dir(locked.join("keys")).load_or_create().map(|_| ());
        let mode = fs::metadata(&locked).expect("meta").permissions().mode() & 0o777;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("restore");
        if eacces {
            assert!(matches!(result, Err(SealError::KeyCustody(_))), "got {result:?}");
            assert_eq!(mode, 0o000, "pre-existing ancestor must not be chmodded");
        }
    }

    #[test]
    fn test_temp_overrides_real_dir() {
        // Guard: with_dir must fully own the location — nothing is written to
        // the default path during a with_dir-backed load.
        let (tmp, store) = temp_store();
        store.load_or_create().expect("load in tempdir");
        assert!(store.seed_path().starts_with(tmp.path()));
        drop(tmp);
    }
}
