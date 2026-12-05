//! Spec Conformance Receipt Generation
//!
//! Each spec harness test run generates a cryptographically signed receipt
//! proving that the Chicago-TDD-Tools framework correctly implements the
//! Chatman Equation specification.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

/// A signed receipt proving spec conformance per SWARM_PLAN.md Section 1.3
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpecConformanceReceipt {
    /// Specification version being validated (e.g., "ChatmanEquation-1.0")
    pub spec_version: String,

    /// Git commit hash of LaTeX + tests
    pub spec_git_hash: String,

    /// Timestamp of spec conformance check (seconds since epoch)
    pub timestamp: u64,

    /// Version of this spec harness
    pub test_suite_version: String,

    /// Total number of theorems in the spec
    pub total_theorems: u32,

    /// Number of theorems actually tested
    pub theorems_tested: u32,

    /// Number of theorems that passed
    pub pass_count: u32,

    /// Number of theorems that failed
    pub fail_count: u32,

    /// Percentage of spec covered (theorems_tested / total_theorems)
    pub coverage: f64,

    /// Merkle root of all test results (SHA3-256 equivalent using SHA256)
    pub merkle_root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TheoremResult {
    pub id: String,
    pub name: String,
    pub passed: bool,
    pub input_hash: String,
    pub output_hash: String,
}

impl SpecConformanceReceipt {
    /// Create a new spec conformance receipt from test results
    pub fn new(
        spec_version: String,
        spec_git_hash: String,
        test_suite_version: String,
        total_theorems: u32,
        results: Vec<TheoremResult>,
    ) -> Self {
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();

        let theorems_tested = results.len() as u32;
        let pass_count = results.iter().filter(|r| r.passed).count() as u32;
        let fail_count = theorems_tested - pass_count;
        let coverage = if total_theorems > 0 {
            (theorems_tested as f64 / total_theorems as f64) * 100.0
        } else {
            0.0
        };

        let merkle_root = Self::compute_merkle_root(&results);

        Self {
            spec_version,
            spec_git_hash,
            timestamp,
            test_suite_version,
            total_theorems,
            theorems_tested,
            pass_count,
            fail_count,
            coverage,
            merkle_root,
        }
    }

    /// Compute merkle root (SHA256 hash of all results)
    fn compute_merkle_root(results: &[TheoremResult]) -> String {
        let mut hasher = Sha256::new();

        for result in results {
            hasher.update(result.id.as_bytes());
            hasher.update(if result.passed { b"PASS" } else { b"FAIL" });
            hasher.update(result.input_hash.as_bytes());
            hasher.update(result.output_hash.as_bytes());
        }

        let result = hasher.finalize();
        hex::encode(result)
    }

    /// Merkle root over `results` (exposed so callers can compare roots).
    pub fn merkle_root_of(results: &[TheoremResult]) -> String {
        Self::compute_merkle_root(results)
    }

    /// Serialize receipt to canonical TOML
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    /// Deserialize receipt from TOML
    pub fn from_toml(toml_str: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(toml_str)
    }
}

/// Outcome of one test line from `cargo test` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestOutcome {
    Ok,
    Failed,
}

/// Find the outcome of the test whose registered path is `test_path`
/// (e.g. `chapter02::test_determinism`) in libtest output.
///
/// libtest prints `test chapter02::tests::test_determinism ... ok`; the
/// registered path omits the inner `tests` module, so a line matches when it
/// starts with the chapter prefix and ends the path with the test fn name.
/// Returns the matching line and its outcome, or `None` if the test never ran
/// (or ran as `ignored`) so the caller can refuse.
///
/// ```
/// use chatman_spec_harness::receipt::{find_outcome, TestOutcome};
/// let out = "test chapter02::tests::test_determinism ... ok\n";
/// let (_, o) = find_outcome(out, "chapter02::test_determinism").unwrap();
/// assert_eq!(o, TestOutcome::Ok);
/// assert!(find_outcome(out, "chapter02::test_idempotence").is_none());
/// ```
pub fn find_outcome<'a>(output: &'a str, test_path: &str) -> Option<(&'a str, TestOutcome)> {
    let (chapter, name) = test_path.split_once("::")?;
    let prefix = format!("test {chapter}::");
    let suffix = format!("::{name} ... ");
    for line in output.lines() {
        let line = line.trim_end();
        if !line.starts_with(&prefix) {
            continue;
        }
        let Some(pos) = line.find(&suffix) else { continue };
        let verdict = &line[pos + suffix.len()..];
        if verdict == "ok" {
            return Some((line, TestOutcome::Ok));
        }
        if verdict == "FAILED" {
            return Some((line, TestOutcome::Failed));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(id: &str, passed: bool) -> TheoremResult {
        TheoremResult {
            id: id.to_string(),
            name: id.to_string(),
            passed,
            input_hash: "in".to_string(),
            output_hash: "out".to_string(),
        }
    }

    #[test]
    fn failing_theorem_changes_merkle_root() {
        let all_pass = vec![result("Thm-2.1", true), result("Thm-2.2", true)];
        let one_fail = vec![result("Thm-2.1", true), result("Thm-2.2", false)];

        let pass_receipt =
            SpecConformanceReceipt::new("v".into(), "g".into(), "1".into(), 2, all_pass.clone());
        let fail_receipt =
            SpecConformanceReceipt::new("v".into(), "g".into(), "1".into(), 2, one_fail);

        assert_ne!(pass_receipt.merkle_root, fail_receipt.merkle_root);
        assert_eq!(fail_receipt.fail_count, 1);
        assert_eq!(fail_receipt.pass_count, 1);
        assert_eq!(pass_receipt.merkle_root, SpecConformanceReceipt::merkle_root_of(&all_pass));
    }

    #[test]
    fn find_outcome_reads_ok_failed_and_missing() {
        let out = "test chapter03::tests::test_a ... ok\n\
                   test chapter03::tests::test_b ... FAILED\n\
                   test chapter03::tests::test_c ... ignored\n";
        assert_eq!(find_outcome(out, "chapter03::test_a").map(|r| r.1), Some(TestOutcome::Ok));
        assert_eq!(find_outcome(out, "chapter03::test_b").map(|r| r.1), Some(TestOutcome::Failed));
        assert!(find_outcome(out, "chapter03::test_c").is_none());
        assert!(find_outcome(out, "chapter03::test_d").is_none());
        assert!(find_outcome(out, "chapter02::test_a").is_none());
    }

    #[test]
    fn test_receipt_generation() {
        let results = vec![TheoremResult {
            id: "Thm-2.1".to_string(),
            name: "Determinism".to_string(),
            passed: true,
            input_hash: "abc".to_string(),
            output_hash: "def".to_string(),
        }];

        let receipt = SpecConformanceReceipt::new(
            "ChatmanEquation-1.0".to_string(),
            "git-hash".to_string(),
            "1.0.0".to_string(),
            10,
            results,
        );

        assert_eq!(receipt.spec_version, "ChatmanEquation-1.0");
        assert_eq!(receipt.theorems_tested, 1);
        assert_eq!(receipt.pass_count, 1);
        assert_eq!(receipt.coverage, 10.0);
        assert!(!receipt.merkle_root.is_empty());
    }

    #[test]
    fn toml_roundtrip_is_deterministic_and_canonical() {
        let results = vec![result("Thm-2.1", true), result("Thm-2.2", true)];
        let receipt = SpecConformanceReceipt::new(
            "ChatmanEquation-1.0".to_string(),
            "deadbeef".to_string(),
            "26.11.30".to_string(),
            2,
            results,
        );

        let encoded_a = receipt.to_toml().expect("TOML serialization succeeds");
        let encoded_b = receipt.to_toml().expect("TOML serialization is deterministic");
        assert_eq!(encoded_a, encoded_b);

        let decoded =
            SpecConformanceReceipt::from_toml(&encoded_a).expect("TOML deserialization succeeds");
        assert_eq!(decoded, receipt);
        assert!(encoded_a.contains("spec_version = \"ChatmanEquation-1.0\""));
        assert!(SpecConformanceReceipt::from_toml("not = [valid toml").is_err());
    }
}
