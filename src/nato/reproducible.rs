#![cfg(feature = "nato")]
//! Reproducible-build contract court (lane N6, plan P11).
//!
//! Contract under audit: `bin/nato_reproducible_build.sh` emits a JSON
//! receipt recording a double clean-target build compared byte-wise
//! (cmp + sha256), with toolchain identity, honest scope, and a MANDATORY
//! `not_run` disclosure naming the 3-host cross-host reproduction commands
//! that this macOS same-host lane does not perform.
//!
//! Delivered scope (honest): the Rust court validates the receipt SCHEMA
//! when the receipt file exists. It does not run the two-build pipeline
//! itself (a 2x full build inside `cargo test` would wreck iteration time
//! and re-enter cargo); the script is the actor, this court is its
//! admission gate. When the receipt is absent the court returns typed SKIP
//! (a passing, explicitly-labeled no-op), never a silent pass.
//!
//! Binding: a receipt is admitted as `Validated` only when it records a
//! `head_sha` (or `git_sha`) equal to the current git HEAD. A receipt with no
//! recorded sha, or one that cannot be compared (no git repo), is typed
//! `UnboundReceipt`, never a pass. An empty-artifact digest (SHA-256 of the
//! empty string) is refused as typed `EmptyArtifact`.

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

use serde_json::Value;

use crate::nato::court::{
    CandidateRef, ControlProbe, Court, CourtId, CourtOutcome, MetricValue, Pillar, Verdict,
};
use crate::nato::disclosure::ScopingRecord;

/// Where the script writes its receipt by default (crate-root relative).
const RECEIPT_PATH: &str = "target/nato_reproducible_receipt.json";

/// SHA-256 of the empty string: the digest of an empty artifact.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Typed outcome of the court: Validated with findings, or Skipped.
enum ReproVerdict {
    Validated {
        byte_identical: bool,
    },
    Skipped {
        reason: &'static str,
    },
    /// Receipt present but unreadable, not JSON, or schema-invalid.
    Failed {
        reason: String,
    },
    /// Both/either digest is the SHA-256 of the empty artifact.
    EmptyArtifact,
    /// Schema-valid receipt that is not bound to the current git HEAD.
    UnboundReceipt {
        reason: String,
    },
}

fn locate_receipt() -> Option<PathBuf> {
    // CWD is the crate root when run via cargo test; also tolerate the
    // workspace-root case by probing both spellings.
    for base in [".", ".."] {
        let p = Path::new(base).join(RECEIPT_PATH);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Resolve the current git HEAD sha under `root` by reading `.git` directly
/// (no subprocess). `None` when `root` is not a plain git checkout or HEAD
/// cannot be resolved.
fn git_head(root: &Path) -> Option<String> {
    let dot_git = root.join(".git");
    // `.git` is a directory (plain checkout) or a file `gitdir: <path>`
    // (worktree/submodule).
    let git = if dot_git.is_file() {
        let raw = fs::read_to_string(&dot_git).ok()?;
        let target = raw.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?.trim();
        let p = Path::new(target);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        }
    } else {
        dot_git
    };
    // Shared refs live in the common dir when a `commondir` file is present.
    let common = fs::read_to_string(git.join("commondir")).ok().map(|c| {
        let p = Path::new(c.trim());
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            git.join(p)
        }
    });
    let head = fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    let Some(refname) = head.strip_prefix("ref: ") else {
        let valid =
            (head.len() == 40 || head.len() == 64) && head.bytes().all(|b| b.is_ascii_hexdigit());
        return valid.then(|| head.to_string());
    };
    for dir in std::iter::once(&git).chain(common.as_ref()) {
        if let Ok(s) = fs::read_to_string(dir.join(refname)) {
            return Some(s.trim().to_string());
        }
    }
    for dir in std::iter::once(&git).chain(common.as_ref()) {
        if let Ok(packed) = fs::read_to_string(dir.join("packed-refs")) {
            let found = packed.lines().find_map(|l| {
                if l.starts_with('#') || l.starts_with('^') {
                    return None;
                }
                let (sha, name) = l.split_once(' ')?;
                (name == refname).then(|| sha.to_string())
            });
            if found.is_some() {
                return found;
            }
        }
    }
    None
}

/// Typed schema violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SchemaViolation {
    /// A digest equals the SHA-256 of the empty artifact.
    EmptyArtifactDigest,
    /// Any other schema violation, with its message.
    Invalid(String),
}

impl std::fmt::Display for SchemaViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SchemaViolation::EmptyArtifactDigest => {
                write!(f, "digest is the SHA-256 of the empty artifact")
            }
            SchemaViolation::Invalid(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for SchemaViolation {}

macro_rules! ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err(SchemaViolation::Invalid(format!($($arg)+)));
        }
    };
}

/// Schema check: required fields present, types correct, disclosure
/// mandatory. Returns a typed `Err` on violation; never panics.
fn validate_schema(receipt: &Value) -> Result<(), SchemaViolation> {
    let Some(obj) = receipt.as_object() else {
        return Err(SchemaViolation::Invalid("receipt must be a JSON object".into()));
    };

    for field in [
        "receipt_kind",
        "artifact_a",
        "artifact_b",
        "sha256_a",
        "sha256_b",
        "byte_identical",
        "comparison_method",
        "toolchain",
        "scope",
        "not_run",
    ] {
        ensure!(obj.contains_key(field), "receipt missing required field '{field}'");
    }

    let kind = obj.get("receipt_kind").and_then(Value::as_str).unwrap_or_default();
    ensure!(kind == "nato_reproducible_build", "receipt_kind must be nato_reproducible_build");

    for f in ["sha256_a", "sha256_b"] {
        let sha = obj.get(f).and_then(Value::as_str).unwrap_or_default();
        ensure!(sha.len() == 64, "{f} must be a 64-hex-char SHA-256 digest");
        ensure!(sha.bytes().all(|b| b.is_ascii_hexdigit()), "{f} must be hex");
    }

    let Some(claimed) = obj.get("byte_identical").and_then(Value::as_bool) else {
        return Err(SchemaViolation::Invalid("byte_identical must be a JSON boolean".into()));
    };

    let sha_a = obj.get("sha256_a").and_then(Value::as_str).unwrap_or_default();
    let sha_b = obj.get("sha256_b").and_then(Value::as_str).unwrap_or_default();

    // Cross-check: the boolean claim must agree with the digests.
    let digests_equal = sha_a.eq_ignore_ascii_case(sha_b);
    ensure!(
        claimed == digests_equal,
        "byte_identical ({claimed}) contradicts sha256_a/sha256_b equality ({digests_equal})"
    );

    // Empty-artifact digests are not a reproducible build.
    if sha_a.eq_ignore_ascii_case(EMPTY_SHA256) || sha_b.eq_ignore_ascii_case(EMPTY_SHA256) {
        return Err(SchemaViolation::EmptyArtifactDigest);
    }

    let Some(toolchain) = obj.get("toolchain").and_then(Value::as_object) else {
        return Err(SchemaViolation::Invalid("toolchain must be an object".into()));
    };
    for f in ["rustc", "cargo", "host_os", "host_arch"] {
        ensure!(toolchain.contains_key(f), "toolchain missing required field '{f}'");
    }

    // Scope honesty: the delivered scope must be stated and must not claim
    // full spec scale while the 3-host disclosure is not_run.
    let Some(scope) = obj.get("scope").and_then(Value::as_object) else {
        return Err(SchemaViolation::Invalid("scope must be an object".into()));
    };
    ensure!(scope.contains_key("delivered"), "scope must state what was delivered");
    ensure!(
        scope.contains_key("is_full_spec_scale"),
        "scope must state whether it is full spec scale"
    );

    // MANDATORY 3-host not_run disclosure: three platforms, each with a
    // non-empty exact-command string.
    let Some(not_run) = obj.get("not_run").and_then(Value::as_object) else {
        return Err(SchemaViolation::Invalid("not_run must be an object".into()));
    };
    ensure!(
        not_run.get("reason").and_then(Value::as_str).map_or(false, |s| !s.is_empty()),
        "not_run must carry a non-empty reason"
    );
    let Some(hosts) = not_run.get("hosts").and_then(Value::as_array) else {
        return Err(SchemaViolation::Invalid("not_run.hosts must be an array".into()));
    };
    ensure!(
        hosts.len() == 3,
        "not_run must disclose exactly 3 hosts (linux-x86_64, linux-aarch64, macos-x86_64)"
    );
    for host in hosts {
        let platform = host.get("platform").and_then(Value::as_str).unwrap_or_default();
        let commands = host.get("commands").and_then(Value::as_str).unwrap_or_default();
        ensure!(!platform.is_empty(), "each not_run host must name its platform");
        ensure!(!commands.is_empty(), "each not_run host must carry exact reproduction commands");
    }
    let platforms: Vec<&str> =
        hosts.iter().filter_map(|h| h.get("platform").and_then(Value::as_str)).collect();
    for required in ["linux-x86_64", "linux-aarch64", "macos-x86_64"] {
        ensure!(platforms.contains(&required), "not_run must disclose the '{required}' host");
    }

    // If scope claims full scale, the not_run disclosure must be absent or
    // empty — consistency check.
    let full_scale = scope.get("is_full_spec_scale").and_then(Value::as_bool).unwrap_or(false);
    ensure!(
        !(full_scale && !hosts.is_empty()),
        "scope cannot claim full spec scale while 3-host reproduction is disclosed not_run"
    );
    Ok(())
}

/// Bind a schema-valid receipt to the checkout HEAD. `Ok(())` only when the
/// receipt records a sha equal to the current git HEAD under `root`.
fn check_binding(receipt: &Value, root: &Path) -> Result<(), String> {
    let recorded = ["head_sha", "git_sha"]
        .iter()
        .find_map(|k| receipt.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty());
    let Some(recorded) = recorded else {
        return Err("receipt records no head_sha/git_sha; not bound to any commit".into());
    };
    let Some(head) = git_head(root) else {
        return Err("no resolvable git HEAD to compare the receipt sha against".into());
    };
    if recorded.eq_ignore_ascii_case(&head) {
        Ok(())
    } else {
        Err(format!("receipt sha {recorded} != current HEAD {head}"))
    }
}

fn run_court() -> ReproVerdict {
    let Some(path) = locate_receipt() else {
        return ReproVerdict::Skipped {
            reason: "no receipt at target/nato_reproducible_receipt.json; run bin/nato_reproducible_build.sh to produce one",
        };
    };
    let raw = match fs::read_to_string(&path) {
        Ok(r) => r,
        Err(e) => {
            return ReproVerdict::Failed {
                reason: format!("receipt at {} unreadable: {e}", path.display()),
            }
        }
    };
    let receipt: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            return ReproVerdict::Failed {
                reason: format!("receipt at {} is not valid JSON: {e}", path.display()),
            }
        }
    };
    judge(&receipt, path.parent().and_then(Path::parent).unwrap_or_else(|| Path::new(".")))
}

/// Pure-ish judgement of a parsed receipt against the checkout at `root`.
fn judge(receipt: &Value, root: &Path) -> ReproVerdict {
    match validate_schema(receipt) {
        Ok(()) => {}
        Err(SchemaViolation::EmptyArtifactDigest) => return ReproVerdict::EmptyArtifact,
        Err(e) => return ReproVerdict::Failed { reason: format!("receipt schema violation: {e}") },
    }
    if let Err(reason) = check_binding(receipt, root) {
        return ReproVerdict::UnboundReceipt { reason };
    }
    ReproVerdict::Validated {
        byte_identical: receipt.get("byte_identical").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// `Result`-returning schema validation (no panic, no `catch_unwind`).
fn schema_result(receipt: &Value) -> Result<(), SchemaViolation> {
    validate_schema(receipt)
}

/// Hoisted body of [`tampered_receipts_are_refused`] (also the positive
/// control of the N19 court adapter): the honest baseline receipt validates,
/// and every injected mutation is refused by the same validator the real
/// receipt goes through. `Ok(())` on a firing control; `Err(label)` names
/// the surviving mutation (the caller asserts, so the diagnostic reaches
/// the test output without stderr writes in library code).
fn tampered_mutations_refused() -> Result<(), String> {
    let base = honest_base_receipt();
    if schema_result(&base).is_err() {
        return Err("honest baseline receipt must validate".to_string());
    }
    let mutations: Vec<(Value, &str)> = tamper_mutations(base);
    for (m, label) in &mutations {
        if schema_result(m).is_ok() {
            return Err(format!("mutation NOT refused: {label}"));
        }
    }
    Ok(())
}

/// The honest baseline receipt used by the tamper control.
fn honest_base_receipt() -> Value {
    let digest = "1".repeat(64);
    serde_json::json!({
        "receipt_kind": "nato_reproducible_build",
        "artifact_a": "libchicago_tdd_tools.rlib",
        "artifact_b": "libchicago_tdd_tools.rlib",
        "sha256_a": digest,
        "sha256_b": digest,
        "byte_identical": true,
        "comparison_method": "cmp + sha256",
        "toolchain": {"rustc": "r", "cargo": "c", "host_os": "Darwin", "host_arch": "arm64"},
        "scope": {"delivered": "macOS same-host", "is_full_spec_scale": false},
        "not_run": {
            "reason": "cross-host reproduction not performed",
            "hosts": [
                {"platform": "linux-x86_64", "commands": "docker run ..."},
                {"platform": "linux-aarch64", "commands": "docker run --platform linux/arm64 ..."},
                {"platform": "macos-x86_64", "commands": "rustup target add x86_64-apple-darwin && ..."}
            ]
        }
    })
}

/// The tamper mutations (each `(mutated_receipt, label)`); the count is
/// `tamper_mutations(..).len()`, never a literal.
fn tamper_mutations(base: Value) -> Vec<(Value, &'static str)> {
    // Mutation 1: drop the not_run disclosure entirely.
    let mut m1 = base.clone();
    if let Some(o) = m1.as_object_mut() {
        o.remove("not_run");
    }
    // Mutation 2: truncate the disclosure to 2 hosts.
    let mut m2 = base.clone();
    if let Some(a) = m2["not_run"]["hosts"].as_array_mut() {
        a.truncate(2);
    }
    // Mutation 3: empty command strings (disclosure theater).
    let mut m3 = base.clone();
    if let Some(a) = m3["not_run"]["hosts"].as_array_mut() {
        for h in a {
            h["commands"] = Value::String(String::new());
        }
    }
    // Mutation 4: short sha digest.
    let mut m4 = base.clone();
    m4["sha256_a"] = Value::String("abcd".into());
    // Mutation 5: wrong receipt kind.
    let mut m5 = base.clone();
    m5["receipt_kind"] = Value::String("other".into());
    // Mutation 6: claim full spec scale while 3-host is not_run.
    let mut m6 = base.clone();
    m6["scope"]["is_full_spec_scale"] = Value::Bool(true);
    // Mutation 7: differing digests while claiming byte_identical true.
    let mut m7 = base.clone();
    m7["sha256_b"] = Value::String("b".repeat(64));
    // Mutation 8: equal digests while claiming byte_identical false.
    let mut m8 = base.clone();
    m8["byte_identical"] = Value::Bool(false);
    // Mutation 9: both digests are the empty-artifact digest.
    let mut m9 = base;
    m9["sha256_a"] = Value::String(EMPTY_SHA256.into());
    m9["sha256_b"] = Value::String(EMPTY_SHA256.into());
    vec![
        (m7, "differing digests with byte_identical true"),
        (m8, "equal digests with byte_identical false"),
        (m1, "missing not_run"),
        (m2, "2-host disclosure"),
        (m3, "empty commands"),
        (m4, "short digest"),
        (m5, "wrong kind"),
        (m6, "full-scale claim alongside not_run"),
        (m9, "empty-artifact digests"),
    ]
}

#[cfg(test)]
// JUSTIFICATION: test-only module; expect/println on in-fixture shapes.
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// Scratch checkout dir with a `.git/HEAD` holding a detached sha.
    fn fake_checkout(tag: &str, sha: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("repro12-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/HEAD"), format!("{sha}\n")).unwrap();
        dir
    }

    /// The court: validate the receipt schema when present; typed SKIP when
    /// absent.
    #[test]
    fn reproducible_build_receipt_schema_court() {
        match run_court() {
            ReproVerdict::Validated { byte_identical } => {
                println!("[nato-repro-court] receipt validated (byte_identical={byte_identical})");
                assert!(
                    byte_identical,
                    "receipt present and schema-valid but byte_identical=false: the two clean builds differ"
                );
            }
            ReproVerdict::Skipped { reason } => {
                println!("[nato-repro-court] TYPED SKIP: {reason}");
            }
            ReproVerdict::UnboundReceipt { reason } => {
                println!("[nato-repro-court] UNBOUND: {reason}");
            }
            ReproVerdict::EmptyArtifact => panic!("receipt court failed: empty-artifact digest"),
            ReproVerdict::Failed { reason } => panic!("receipt court failed: {reason}"),
        }
    }

    #[test]
    fn tampered_receipts_are_refused() {
        assert!(
            schema_result(&honest_base_receipt()).is_ok(),
            "honest baseline receipt must validate"
        );
        for (m, label) in tamper_mutations(honest_base_receipt()) {
            assert!(schema_result(&m).is_err(), "{label} must be refused");
        }
    }

    #[test]
    fn digest_compare_is_case_insensitive() {
        let mut r = honest_base_receipt();
        let upper = r["sha256_a"].as_str().unwrap_or_default().to_ascii_uppercase();
        r["sha256_b"] = Value::String(upper);
        assert!(schema_result(&r).is_ok());
    }

    #[test]
    fn consistent_mismatch_with_false_validates() {
        let mut r = honest_base_receipt();
        r["sha256_b"] = Value::String("b".repeat(64));
        r["byte_identical"] = Value::Bool(false);
        assert!(schema_result(&r).is_ok());
    }

    #[test]
    fn digest_mismatch_with_true_is_refused_with_reason() {
        let mut r = honest_base_receipt();
        r["sha256_b"] = Value::String("b".repeat(64));
        let err = schema_result(&r).unwrap_err();
        assert!(err.to_string().contains("contradicts"), "got: {err}");
    }

    #[test]
    fn malformed_shapes_return_err_without_panicking() {
        assert!(schema_result(&Value::Null).is_err());
        let mut r = honest_base_receipt();
        r["byte_identical"] = Value::String("yes".into());
        assert!(schema_result(&r).is_err());
        let mut r = honest_base_receipt();
        r["toolchain"] = Value::Null;
        assert!(schema_result(&r).is_err());
    }

    #[test]
    fn empty_artifact_digests_are_typed_refusal_even_uppercase() {
        let mut r = honest_base_receipt();
        r["sha256_a"] = Value::String(EMPTY_SHA256.into());
        r["sha256_b"] = Value::String(EMPTY_SHA256.to_ascii_uppercase());
        assert_eq!(schema_result(&r).unwrap_err(), SchemaViolation::EmptyArtifactDigest);
        let dir = fake_checkout("empty", SHA_A);
        r["head_sha"] = Value::String(SHA_A.into());
        assert!(matches!(judge(&r, &dir), ReproVerdict::EmptyArtifact));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(outcome_for(ReproVerdict::EmptyArtifact).verdict, Verdict::Fail);
    }

    #[test]
    fn receipt_without_sha_is_unbound() {
        let dir = fake_checkout("nosha", SHA_A);
        let v = judge(&honest_base_receipt(), &dir);
        assert!(matches!(v, ReproVerdict::UnboundReceipt { .. }));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            outcome_for(ReproVerdict::UnboundReceipt { reason: "r".into() }).verdict,
            Verdict::Refused
        );
    }

    #[test]
    fn receipt_sha_must_equal_head() {
        let dir = fake_checkout("bind", SHA_A);
        let mut r = honest_base_receipt();
        r["head_sha"] = Value::String(SHA_A.to_ascii_uppercase());
        assert!(matches!(judge(&r, &dir), ReproVerdict::Validated { byte_identical: true }));
        r["head_sha"] = Value::String(SHA_B.into());
        match judge(&r, &dir) {
            ReproVerdict::UnboundReceipt { reason } => {
                assert!(reason.contains(SHA_B) && reason.contains(SHA_A), "got: {reason}");
            }
            _ => panic!("sha mismatch must be typed UnboundReceipt"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_git_repo_is_unbound_even_with_recorded_sha() {
        let dir = std::env::temp_dir().join(format!("repro12-nogit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut r = honest_base_receipt();
        r["head_sha"] = Value::String(SHA_A.into());
        assert!(matches!(judge(&r, &dir), ReproVerdict::UnboundReceipt { .. }));
        let _ = fs::remove_dir_all(&dir);
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("repro14-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn gitdir_file_layout_resolves_head() {
        let dir = scratch("gitdirfile");
        let real = dir.join("real-git");
        fs::create_dir_all(real.join("refs/heads")).unwrap();
        fs::write(real.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(real.join("refs/heads/main"), format!("{SHA_A}\n")).unwrap();
        fs::write(dir.join(".git"), "gitdir: real-git\n").unwrap();
        assert_eq!(git_head(&dir).as_deref(), Some(SHA_A));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn commondir_resolves_refs_and_packed_refs() {
        let dir = scratch("commondir");
        let common = dir.join("common");
        let wt = dir.join("common-wt");
        fs::create_dir_all(common.join("refs/heads")).unwrap();
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join("HEAD"), "ref: refs/heads/feat\n").unwrap();
        fs::write(wt.join("commondir"), "../common\n").unwrap();
        fs::write(common.join("refs/heads/feat"), format!("{SHA_B}\n")).unwrap();
        fs::write(dir.join(".git"), format!("gitdir: {}\n", wt.display())).unwrap();
        assert_eq!(git_head(&dir).as_deref(), Some(SHA_B));
        // Loose ref removed: packed-refs in the common dir, with # and ^ lines.
        fs::remove_file(common.join("refs/heads/feat")).unwrap();
        fs::write(
            common.join("packed-refs"),
            format!("# pack-refs with: peeled\n{SHA_A} refs/heads/feat\n^{SHA_B}\n"),
        )
        .unwrap();
        assert_eq!(git_head(&dir).as_deref(), Some(SHA_A));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_detached_head_is_none() {
        for (tag, garbage) in
            [("short", "abc123"), ("nonhex", &"z".repeat(40)[..]), ("len41", &"a".repeat(41)[..])]
        {
            let dir = fake_checkout(&format!("garbage-{tag}"), garbage);
            assert_eq!(git_head(&dir), None, "{garbage}");
            let _ = fs::remove_dir_all(&dir);
        }
        let dir = fake_checkout("sha256", &"c".repeat(64));
        assert_eq!(git_head(&dir), Some("c".repeat(64)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delivered_string_derives_mutation_count() {
        let n = tamper_mutations(honest_base_receipt()).len();
        let out = outcome_for(ReproVerdict::Validated { byte_identical: true });
        assert!(
            out.scoping.delivered_evidence.contains(&format!("({n} mutations)")),
            "got: {}",
            out.scoping.delivered_evidence
        );
    }

    #[test]
    fn failed_receipt_maps_to_fail_verdict_with_reason() {
        let out = outcome_for(ReproVerdict::Failed { reason: "boom".into() });
        assert_eq!(out.verdict, Verdict::Fail);
        assert!(out.scoping.bound.contains("boom"));
    }

    #[test]
    fn validated_false_maps_to_fail_and_true_to_pass() {
        assert_eq!(
            outcome_for(ReproVerdict::Validated { byte_identical: false }).verdict,
            Verdict::Fail
        );
        assert_eq!(
            outcome_for(ReproVerdict::Validated { byte_identical: true }).verdict,
            Verdict::Pass
        );
    }

    #[test]
    fn skipped_maps_to_refused() {
        assert_eq!(outcome_for(ReproVerdict::Skipped { reason: "x" }).verdict, Verdict::Refused);
    }
}

// ---------------------------------------------------------------------------
// N19 court adapter (W-NTW): trait wiring per the mils.rs N01 template
// ---------------------------------------------------------------------------

/// N19 reproducible-build contract court. The adapter maps the existing
/// `run_court` verdict: `Validated { true }` -> Pass, `Validated { false }`
/// -> Fail, `Skipped`/`UnboundReceipt` -> `Verdict::Refused` with the reason
/// carried in the run's [`ScopingRecord`], `EmptyArtifact` -> Fail (a skip or
/// unbound receipt is NEVER fabricated into a Pass).
pub struct ReproducibleCourt;

/// Court identity constants (the `Court` trait exposes them
/// dyn-safely via `id()`/`pillar()`).
impl ReproducibleCourt {
    /// Court identifier.
    pub const ID: CourtId = CourtId::N19;
    /// Capability pillar.
    pub const PILLAR: Pillar = Pillar::Proof;
}

/// Positive control: the tamper-mutation court — the honest baseline
/// validates and every injected tamper mutation is refused by the same
/// validator the real receipt goes through. Returns false if vacuous.
pub(crate) fn reproducible_positive_control() -> bool {
    tampered_mutations_refused().is_ok()
}

/// Hoisted court run: the existing `run_court` packaged as a
/// [`CourtOutcome`]. A broken subject maps to `Verdict::Fail`, it never
/// passes by accident.
pub(crate) fn reproducible_run_court_probe() -> CourtOutcome {
    outcome_for(run_court())
}

/// Pure mapping from a [`ReproVerdict`] to the court outcome.
fn outcome_for(repro: ReproVerdict) -> CourtOutcome {
    let mut fail_reason: Option<String> = None;
    let mut unbound_reason: Option<String> = None;
    let (verdict, skip_reason): (Verdict, Option<&'static str>) = match repro {
        ReproVerdict::Validated { byte_identical: true } => (Verdict::Pass, None),
        ReproVerdict::Validated { byte_identical: false } => (Verdict::Fail, None),
        // Unreadable, JSON-invalid, or schema-invalid receipts are a FAIL,
        // never a pass by accident.
        ReproVerdict::Failed { reason } => {
            fail_reason = Some(reason);
            (Verdict::Fail, None)
        }
        ReproVerdict::EmptyArtifact => {
            fail_reason = Some(
                "empty-artifact digest (SHA-256 of the empty string): not a reproducible build"
                    .into(),
            );
            (Verdict::Fail, None)
        }
        ReproVerdict::UnboundReceipt { reason } => {
            unbound_reason = Some(reason);
            (Verdict::Refused, None)
        }
        ReproVerdict::Skipped { reason } => (Verdict::Refused, Some(reason)),
    };
    let receipt_present = skip_reason.is_none();
    let (delivered, bound): (String, String) = if skip_reason.is_some() {
        (
            "typed skip: no receipt present — the court did not evaluate the candidate".into(),
            "receipt absent at target/nato_reproducible_receipt.json; run \
             bin/nato_reproducible_build.sh to produce one"
                .into(),
        )
    } else {
        let n = tamper_mutations(honest_base_receipt()).len();
        (
            format!(
                "receipt schema validation via the shared run_court validator; \
                 tamper-mutation positive control ({n} mutations)"
            ),
            "macOS same-host only; the 3-host cross-host reproduction is the \
             script's mandatory not_run disclosure, not run by this court"
                .into(),
        )
    };
    // A Skipped reason must survive verbatim into the disclosure record.
    let bound = skip_reason
        .map_or(bound.clone(), |reason| format!("{bound} [typed skip reason: {reason}]"));
    let bound =
        fail_reason.map_or(bound.clone(), |reason| format!("{bound} [receipt failure: {reason}]"));
    let bound = unbound_reason
        .map_or(bound.clone(), |reason| format!("{bound} [UnboundReceipt: {reason}]"));
    let byte_identical = matches!(verdict, Verdict::Pass);
    CourtOutcome {
        verdict,
        metrics: vec![
            ("receipt_present", MetricValue::Bool(receipt_present)),
            ("byte_identical", MetricValue::Bool(byte_identical)),
        ],
        scoping: ScopingRecord {
            spec_mandate: "reproducible-build contract: double clean-target build compared \
                           byte-wise with toolchain identity and a mandatory 3-host not_run \
                           disclosure, admitted against the receipt schema"
                .into(),
            delivered_evidence: delivered,
            is_full_spec_scale: false,
            bound,
        },
    }
}

impl Court for ReproducibleCourt {
    fn id(&self) -> CourtId {
        Self::ID
    }

    fn pillar(&self) -> Pillar {
        Self::PILLAR
    }

    fn name(&self) -> &'static str {
        "N19 reproducible_build"
    }

    fn positive_control(&self) -> ControlProbe {
        reproducible_positive_control
    }

    fn run(&self, _candidate: &CandidateRef) -> CourtOutcome {
        reproducible_run_court_probe()
    }
}
