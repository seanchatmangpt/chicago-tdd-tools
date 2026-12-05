//! CLI Proof Testing — real boundary-crossing harness primitives
//!
//! Feature: `cli-proof`
//!
//! Provides four types for Chicago TDD boundary-crossing CLI tests:
//! - [`CliHarness`] — runs a real binary, returns [`CliOutput`]
//! - [`TempWorkspace`] — hermetic `TempDir` with write/assert helpers
//! - [`ReceiptAssertions`] — verifies receipt JSON field structure on disk (presence checks, not cryptographic verification)
//! - [`SabotageFixture`] — corrupts files to test fail-closed behavior

#[cfg(feature = "cli-proof")]
pub mod harness;
#[cfg(feature = "cli-proof")]
pub mod receipt;
#[cfg(feature = "cli-proof")]
pub mod sabotage;
#[cfg(feature = "cli-proof")]
pub mod workspace;

#[cfg(feature = "cli-proof")]
pub use harness::{CliHarness, CliHarnessError, CliOutput};
#[cfg(feature = "cli-proof")]
pub use receipt::ReceiptAssertions;
#[cfg(feature = "cli-proof")]
pub use sabotage::SabotageFixture;
#[cfg(feature = "cli-proof")]
pub use workspace::TempWorkspace;

#[cfg(all(test, feature = "cli-proof"))]
mod tests {
    use super::*;
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn workspace_write_read_roundtrip_and_escape_refused() -> TestResult {
        let ws = TempWorkspace::new()?;
        ws.write_file("a/b.txt", "hello")?;
        assert_eq!(ws.read_file("a/b.txt")?, "hello");
        let _ = ws.assert_file_contains("a/b.txt", "hell");

        // Negative: escapes are refused and nothing is written outside.
        let outside = TempWorkspace::new()?;
        let abs = outside.resolve("evil.txt");
        let abs_str = abs.to_str().ok_or("non-utf8 temp path")?;
        let err = ws.write_file(abs_str, "x").err().ok_or("absolute path accepted")?;
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!abs.exists());
        assert!(ws.write_file("../evil.txt", "x").is_err());
        assert!(ws.read_file("../evil.txt").is_err());
        Ok(())
    }

    #[test]
    fn workspace_fixture_required_fails_when_missing() {
        let err = TempWorkspace::with_fixture_required("definitely-no-such-fixture-xyz").err();
        assert_eq!(err.map(|e| e.kind()), Some(std::io::ErrorKind::NotFound));
    }

    #[test]
    fn sabotage_then_corrupt_json_roundtrip() -> TestResult {
        let ws = TempWorkspace::new()?;
        ws.write_file("r.json", r#"{"is_valid":true}"#)?;
        SabotageFixture::corrupt_json(ws.resolve("r.json"), |mut v| {
            v["is_valid"] = serde_json::Value::Bool(false);
            v
        })?;
        assert_eq!(ws.read_json("r.json")?["is_valid"], serde_json::Value::Bool(false));

        SabotageFixture::bit_flip(ws.resolve("r.json"))?;
        assert!(ws.read_json("r.json").is_err());

        SabotageFixture::truncate(ws.resolve("r.json"))?;
        assert_eq!(ws.read_file("r.json")?, "");
        SabotageFixture::write_garbage(ws.resolve("r.json"))?;
        assert!(ws.read_json("r.json").is_err());
        SabotageFixture::remove(ws.resolve("r.json"))?;
        let _ = ws.assert_file_absent("r.json");
        // Negative: removing again fails.
        assert!(SabotageFixture::remove(ws.resolve("r.json")).is_err());
        Ok(())
    }

    fn write_with_mtime(ws: &TempWorkspace, rel: &str, body: &str, age: u64) -> TestResult {
        ws.write_file(rel, body)?;
        let f = File::options().write(true).open(ws.resolve(rel))?;
        f.set_modified(SystemTime::now() - Duration::from_secs(age))?;
        Ok(())
    }

    #[test]
    fn receipts_chain_linked_and_broken_chain_detected() -> TestResult {
        let ws = TempWorkspace::new()?;
        write_with_mtime(&ws, "r/1.json", r#"{"hash":"h1","is_valid":true,"signature":"s"}"#, 20)?;
        write_with_mtime(
            &ws,
            "r/2.json",
            r#"{"hash":"h2","previous_receipt_hash":"h1","is_valid":true,"signature":"s2","input_hashes":["blake3:abc"]}"#,
            10,
        )?;
        let ra = ReceiptAssertions::from_dir(ws.resolve("r"))?;
        let _ = ra
            .assert_count(2)
            .assert_latest_is_valid()
            .assert_latest_signature_nonempty()
            .assert_latest_has_input(|h| h.starts_with("blake3:"))
            .assert_chain_linked()
            .assert_receipt_hash_changed();

        // Negative: corrupt the link; the assertion must panic.
        SabotageFixture::corrupt_json(ws.resolve("r/2.json"), |mut v| {
            v["previous_receipt_hash"] = serde_json::Value::String("bogus".into());
            v
        })?;
        write_with_mtime(&ws, "r/1.json", r#"{"hash":"h1"}"#, 20)?;
        write_with_mtime(&ws, "r/2.json", r#"{"hash":"h2","previous_receipt_hash":"bogus"}"#, 10)?;
        let broken = ReceiptAssertions::from_dir(ws.resolve("r"))?;
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = broken.assert_chain_linked();
        }));
        assert!(panicked.is_err());
        Ok(())
    }

    #[test]
    fn receipts_from_dir_rejects_unparseable_json() -> TestResult {
        let ws = TempWorkspace::new()?;
        ws.write_file("r/bad.json", "{not json")?;
        assert!(ReceiptAssertions::from_dir(ws.resolve("r")).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_runs_real_binary_and_reports_exit() -> TestResult {
        let ws = TempWorkspace::new()?;
        let out = CliHarness::from_path("/bin/sh")
            .args(["-c", "echo '{\"k\":\"v\"}'; echo oops >&2; exit 3"])
            .workspace(&ws)
            .env("X", "1")
            .run()?;
        let _ = out
            .assert_exit_code(3)
            .assert_failure()
            .assert_stdout_json_field("k", "v")
            .assert_stderr_contains("oops")
            .assert_stdout_not_contains("zzz");
        assert!(std::panic::catch_unwind(|| {
            let _ = out.assert_success();
        })
        .is_err());

        // Negative: missing binary is a typed error.
        let missing = CliHarness::from_path(ws.resolve("no-such-bin")).run();
        assert!(matches!(missing, Err(CliHarnessError::BinaryNotFound(_))));
        Ok(())
    }
}
