//! Docs/examples drift court (lane 20).
//!
//! Round-trip: read the real `Cargo.toml`, `examples/`, and doc files from disk and assert that
//! the version claims and the example inventory agree. Each court is a pure function over text,
//! so the negative cases feed it deliberately broken input and require a refusal.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> Result<String, String> {
    fs::read_to_string(root().join(rel)).map_err(|e| format!("cannot read {rel}: {e}"))
}

/// Package version from the manifest text (first `version = "..."` in `[package]`).
fn manifest_version(manifest: &str) -> Result<String, String> {
    let parsed: toml::Table = manifest.parse().map_err(|e| format!("manifest parse: {e}"))?;
    parsed
        .get("package")
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .ok_or_else(|| "manifest has no package.version".to_owned())
}

/// Every `Version:` / `Version ` claim line in `doc` must carry exactly `version`.
fn version_claims_agree(doc_name: &str, doc: &str, version: &str) -> Result<usize, String> {
    let mut seen = 0usize;
    for line in doc.lines() {
        let t = line.trim_start_matches(['*', ' ']);
        if t.starts_with("Version:") || t.starts_with("Version ") {
            seen += 1;
            if !line.contains(version) {
                return Err(format!("{doc_name}: stale version claim: {line}"));
            }
        }
    }
    if seen == 0 {
        return Err(format!("{doc_name}: no version claim found"));
    }
    Ok(seen)
}

/// Every example stem must appear in `doc`; returns the missing stems.
fn undocumented_examples(stems: &[String], doc: &str) -> Vec<String> {
    stems.iter().filter(|s| !doc.contains(s.as_str())).cloned().collect()
}

fn example_stems(dir: &Path) -> Result<Vec<String>, String> {
    let mut stems = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("read_dir: {e}"))? {
        let path = entry.map_err(|e| format!("entry: {e}"))?.path();
        if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            if let Some(s) = path.file_stem().and_then(|s| s.to_str()) {
                stems.push(s.to_owned());
            }
        }
    }
    stems.sort();
    Ok(stems)
}

/// Every `path = "examples/..."` in a `[[example]]` table must exist on disk.
fn missing_example_paths(manifest: &str, base: &Path) -> Result<Vec<String>, String> {
    let parsed: toml::Table = manifest.parse().map_err(|e| format!("manifest parse: {e}"))?;
    let mut missing = Vec::new();
    if let Some(examples) = parsed.get("example").and_then(|e| e.as_array()) {
        for ex in examples {
            if let Some(p) = ex.get("path").and_then(|p| p.as_str()) {
                if !base.join(p).is_file() {
                    missing.push(p.to_owned());
                }
            }
        }
    }
    Ok(missing)
}

#[test]
fn doc_version_claims_match_manifest() -> Result<(), String> {
    let version = manifest_version(&read("Cargo.toml")?)?;
    for doc in ["CLAUDE.md", "EXAMPLES.md", "examples/README.md"] {
        version_claims_agree(doc, &read(doc)?, &version)?;
    }
    Ok(())
}

#[test]
fn stale_version_claim_is_refused() {
    let doc = "# T\n\n**Version:** 26.1.1 | **Updated:** x\n";
    assert!(version_claims_agree("fixture", doc, "26.11.30").is_err());
    assert!(version_claims_agree("fixture", "no claim here", "26.11.30").is_err());
}

#[test]
fn every_example_is_documented() -> Result<(), String> {
    let stems = example_stems(&root().join("examples"))?;
    assert!(!stems.is_empty(), "examples/ must contain .rs files");
    let doc = read("examples/README.md")?;
    let missing = undocumented_examples(&stems, &doc);
    assert!(missing.is_empty(), "examples missing from examples/README.md: {missing:?}");
    Ok(())
}

#[test]
fn undocumented_example_is_refused() {
    let stems = vec!["alpha".to_owned(), "beta".to_owned()];
    assert_eq!(undocumented_examples(&stems, "only alpha is mentioned"), vec!["beta".to_owned()]);
}

#[test]
fn manifest_example_paths_exist() -> Result<(), String> {
    let missing = missing_example_paths(&read("Cargo.toml")?, &root())?;
    assert!(missing.is_empty(), "[[example]] paths missing on disk: {missing:?}");
    Ok(())
}

#[test]
fn dangling_example_path_is_refused() -> Result<(), String> {
    let manifest = "[[example]]\nname = \"ghost\"\npath = \"examples/ghost_nope.rs\"\n";
    let missing = missing_example_paths(manifest, &root())?;
    assert_eq!(missing, vec!["examples/ghost_nope.rs".to_owned()]);
    Ok(())
}
