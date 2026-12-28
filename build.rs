//! Build script to download weaver CLI binary and clone registry during compilation
//!
//! This script downloads the weaver binary from GitHub releases and clones the OpenTelemetry
//! semantic conventions registry if the weaver feature is enabled.
//! The binary is placed in target/debug/weaver or target/release/weaver for use at runtime.
//! The registry is cloned to registry/ directory in the project root.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Write a fatal build-script error line to stderr without triggering `clippy::print_stderr`.
#[allow(unknown_lints)]
#[allow(unused_result_silenced)]
// JUSTIFICATION: build-script fatal-error diagnostics; a failed stderr write here is
// unactionable — both call sites `std::process::exit(1)` immediately after.
fn write_stderr_line(msg: &str) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(msg.as_bytes());
    let _ = err.write_all(b"\n");
}

/// Single source of truth for versions/checksums (shared with the shell tooling and Dockerfile).
const VERSIONS_FILE: &str = "weaver-toolkit/VERSIONS.env";

/// Parse plain `KEY=VALUE` lines (comments and blanks ignored).
fn read_versions(path: &Path) -> Result<HashMap<String, String>, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect())
}

/// True when `binary --version` reports exactly `version` as a whitespace-separated token.
fn binary_matches_version(binary: &Path, version: &str) -> bool {
    Command::new(binary)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .any(|t| t.trim_start_matches('v') == version)
        })
}

fn main() {
    // Rerun when the version pin or this script changes (set even when the feature is off).
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={VERSIONS_FILE}");

    // Only run if weaver feature is enabled
    if !cfg!(feature = "weaver") {
        return;
    }

    let profile = match env::var("PROFILE") {
        Ok(val) => val,
        Err(env::VarError::NotPresent) => "debug".to_string(),
        Err(env::VarError::NotUnicode(_)) => {
            panic!("PROFILE environment variable contains invalid Unicode");
        }
    };

    // Determine output path based on profile
    // Use CARGO_MANIFEST_DIR to get project root, then build target/<profile>/weaver
    #[allow(clippy::expect_used)] // Cargo guarantees CARGO_MANIFEST_DIR is set
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let versions = match read_versions(&manifest_dir.join(VERSIONS_FILE)) {
        Ok(v) => v,
        Err(e) => {
            // Consumers / offline builds may not ship VERSIONS.env: warn and continue.
            println!("cargo:warning=weaver setup skipped: {e}");
            return;
        }
    };
    let weaver_version = versions.get("WEAVER_VERSION").map_or("", String::as_str).to_string();
    let semconv_tag = versions.get("SEMCONV_TAG").map_or("", String::as_str).to_string();
    if weaver_version.is_empty() || semconv_tag.is_empty() {
        println!(
            "cargo:warning=weaver setup skipped: WEAVER_VERSION / SEMCONV_TAG missing in {VERSIONS_FILE}"
        );
        return;
    }

    let mut output_path = manifest_dir;
    output_path.push("target");
    output_path.push(&profile);
    // EXE_SUFFIX is ".exe" on Windows targets' hosts, so version matching finds the binary.
    output_path.push(format!("weaver{}", env::consts::EXE_SUFFIX));

    // Skip only if the existing binary reports the pinned version
    let mut binary_ok = false;
    if output_path.exists() {
        if binary_matches_version(&output_path, &weaver_version) {
            println!(
                "cargo:warning=Weaver {weaver_version} already present at {}, skipping download",
                output_path.display()
            );
            binary_ok = true;
        } else {
            println!(
                "cargo:warning=Weaver at {} does not report {weaver_version}; downloading replacement (old binary kept unless the download verifies)",
                output_path.display()
            );
        }
    }

    if !binary_ok {
        fetch_binary(&output_path, &weaver_version, &versions);
    }

    setup_registry(&semconv_tag);
}

/// Download, verify and install the pinned weaver binary at `output_path`.
/// Network failures are warnings; a checksum mismatch is fatal.
fn fetch_binary(output_path: &Path, weaver_version: &str, versions: &HashMap<String, String>) {
    // Detect platform
    let (arch, os) = detect_platform();

    // Construct download URL: Windows assets are .zip (UNVERIFIED upstream), others tar.xz
    let ext = if os.contains("windows") { "zip" } else { "tar.xz" };
    let download_url = format!(
        "https://github.com/open-telemetry/weaver/releases/download/v{weaver_version}/weaver-{arch}-{os}.{ext}"
    );
    let checksum_key = format!("WEAVER_SHA256_{arch}_{os}").replace('-', "_");
    let expected_sha = versions.get(&checksum_key).map_or("", String::as_str);

    // Refuse unpinned downloads unless explicitly opted in.
    if expected_sha.is_empty() && env::var("CTT_WEAVER_ALLOW_UNPINNED").as_deref() != Ok("1") {
        write_stderr_line(&format!(
            "error: {checksum_key} is empty in {VERSIONS_FILE}; refusing to download an unverified weaver archive.\n\
             Populate the pin: `curl -fsSL {download_url} | shasum -a 256` (compare against the upstream release page), \
             then set `{checksum_key}=<digest>` in {VERSIONS_FILE}.\n\
             Or opt in to an unverified download with CTT_WEAVER_ALLOW_UNPINNED=1."
        ));
        std::process::exit(1);
    }

    println!("cargo:warning=Downloading weaver from: {download_url}");
    if let Some(parent) = output_path.parent() {
        println!("cargo:warning=Target directory: {}", parent.display());
    }

    // Download weaver binary
    if let Err(e) = download_weaver(&download_url, output_path, &checksum_key, expected_sha) {
        if e.starts_with(CHECKSUM_ERR_PREFIX) || e.starts_with(REQUIREMENT_ERR_PREFIX) {
            write_stderr_line(&format!("error: {e}"));
            std::process::exit(1);
        }
        println!("cargo:warning=Failed to download weaver binary: {e}");
        println!("cargo:warning=Weaver will be downloaded at runtime if not found in PATH");
    } else {
        // Make binary executable (Unix-like systems)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(mut perms) = fs::metadata(output_path).map(|m| m.permissions()) {
                perms.set_mode(0o755);
                if let Err(e) = fs::set_permissions(output_path, perms) {
                    println!("cargo:warning=Failed to set executable permissions: {e}");
                }
            }
        }

        println!(
            "cargo:warning=Weaver binary downloaded successfully to {}",
            output_path.display()
        );
    }
}

/// Clone the OpenTelemetry semantic conventions registry at `semconv_tag` if absent.
/// An existing `registry/` is never modified or removed.
fn setup_registry(semconv_tag: &str) {
    #[allow(clippy::expect_used)] // Cargo guarantees CARGO_MANIFEST_DIR is set
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let registry_path = manifest_dir.join("registry");

    // Skip if registry already exists
    if registry_path.exists() {
        println!(
            "cargo:warning=Registry already exists at {}, skipping clone",
            registry_path.display()
        );
        return;
    }

    // Clone registry
    if let Err(e) = clone_registry(&registry_path, semconv_tag) {
        println!("cargo:warning=Failed to clone registry: {e}");
        println!("cargo:warning=Registry will be cloned at runtime if not found");
    } else {
        println!("cargo:warning=Registry cloned successfully to {}", registry_path.display());
    }
}

fn detect_platform() -> (&'static str, &'static str) {
    #[allow(clippy::expect_used)] // Cargo guarantees TARGET is set
    let target = env::var("TARGET").expect("TARGET environment variable must be set by Cargo");

    if target.contains("x86_64") {
        if target.contains("linux") {
            // musl: static; gnu assets fail on older glibc (see Dockerfile.weaver)
            ("x86_64", "unknown-linux-musl")
        } else if target.contains("darwin") || target.contains("macos") {
            ("x86_64", "apple-darwin")
        } else if target.contains("windows") {
            ("x86_64", "pc-windows-msvc")
        } else {
            ("x86_64", "unknown")
        }
    } else if target.contains("aarch64") || target.contains("arm64") {
        if target.contains("linux") {
            ("aarch64", "unknown-linux-musl")
        } else if target.contains("darwin") || target.contains("macos") {
            ("aarch64", "apple-darwin")
        } else {
            ("aarch64", "unknown")
        }
    } else {
        ("unknown", "unknown")
    }
}

/// Recursively search `dir` for a file named exactly `name`, returning the first match.
///
/// GitHub release archives for `weaver` extract into a versioned subdirectory
/// (e.g. `weaver-aarch64-apple-darwin/weaver`), not a flat file directly in the
/// extraction root, so callers cannot assume `dir.join(name)`.
fn find_file_recursive(dir: &Path, name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            subdirs.push(path);
        } else if path.file_name().is_some_and(|f| f == name) {
            return Some(path);
        }
    }
    for subdir in subdirs {
        if let Some(found) = find_file_recursive(&subdir, name) {
            return Some(found);
        }
    }
    None
}

/// Error prefix marking a fatal checksum failure (vs. a recoverable network error).
const CHECKSUM_ERR_PREFIX: &str = "checksum mismatch";

/// Error prefix marking a fatal missing host-tool requirement (e.g. `unzip`).
const REQUIREMENT_ERR_PREFIX: &str = "missing build requirement";

/// Verify `archive` against `expected` SHA256 via `sha256sum`/`shasum`.
/// Empty `expected` fails closed so unverified remote archives are never admitted.
fn verify_sha256(archive: &Path, key: &str, expected: &str) -> Result<(), String> {
    if expected.is_empty() {
        return Err(format!(
            "{key} is empty in {VERSIONS_FILE}: refusing unverified weaver archive"
        ));
    }
    let try_tool = |prog: &str, args: &[&str]| {
        Command::new(prog)
            .args(args)
            .arg(archive)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout).split_whitespace().next().map(str::to_string)
            })
    };
    let actual = try_tool("sha256sum", &[])
        .or_else(|| try_tool("shasum", &["-a", "256"]))
        .ok_or_else(|| "neither sha256sum nor shasum available to verify checksum".to_string())?;
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(format!("{CHECKSUM_ERR_PREFIX} for {key}: expected {expected}, got {actual}"))
    }
}

/// Download into a scratch directory and swap into `output_path` only after the
/// archive verified and extracted; an existing binary is never removed on failure.
fn download_weaver(
    url: &str,
    output_path: &Path,
    checksum_key: &str,
    expected_sha: &str,
) -> Result<(), String> {
    // Create parent directory if it doesn't exist
    let output_dir = output_path
        .parent()
        .ok_or_else(|| "Output path has no parent directory".to_string())?;
    fs::create_dir_all(output_dir).map_err(|e| format!("Failed to create directory: {e}"))?;

    // Fixed name: leftovers from a crashed run are removed at the next start.
    let tmp_dir = output_dir.join(".weaver-download-tmp");
    remove_dir_if_present(&tmp_dir)?;
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("Failed to create temp directory: {e}"))?;
    let result = download_weaver_in(url, output_path, &tmp_dir, checksum_key, expected_sha);
    if let Err(e) = remove_dir_if_present(&tmp_dir) {
        println!("cargo:warning={e}");
    }
    result
}

/// Remove `dir` recursively; an already-absent directory is success.
fn remove_dir_if_present(dir: &Path) -> Result<(), String> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed to remove temp dir {}: {e}", dir.display())),
    }
}

fn download_weaver_in(
    url: &str,
    output_path: &Path,
    tmp_dir: &Path,
    checksum_key: &str,
    expected_sha: &str,
) -> Result<(), String> {
    // Download to a distinct archive path — `output_path` is reserved for the
    // final extracted binary, and downloading the raw archive directly onto it
    // would make the later "does the binary exist yet" check vacuously true
    // (it'd be matching the still-unextracted archive, not extracted content).
    #[allow(clippy::case_sensitive_file_extension_comparisons)] // URL extensions are case-sensitive
    let archive_ext = if url.ends_with(".tar.xz") {
        "tar.xz"
    } else if url.ends_with(".tar.gz") {
        "tar.gz"
    } else if url.ends_with(".zip") {
        "zip"
    } else {
        "archive"
    };
    let archive_path = tmp_dir.join(format!("weaver-archive.{archive_ext}"));

    // Use curl if available (most Unix systems)
    if Command::new("curl").arg("--version").output().is_ok() {
        let archive_str = archive_path
            .to_str()
            .ok_or_else(|| "Archive path is not valid UTF-8".to_string())?;
        let status = Command::new("curl")
            .args(["-fL", "-o", archive_str, url])
            .status()
            .map_err(|e| format!("Failed to execute curl: {e}"))?;

        if !status.success() {
            return Err("curl download failed".to_string());
        }
    } else if Command::new("wget").arg("--version").output().is_ok() {
        // Fallback to wget
        let archive_str = archive_path
            .to_str()
            .ok_or_else(|| "Archive path is not valid UTF-8".to_string())?;
        let status = Command::new("wget")
            .args(["-O", archive_str, url])
            .status()
            .map_err(|e| format!("Failed to execute wget: {e}"))?;

        if !status.success() {
            return Err("wget download failed".to_string());
        }
    } else {
        return Err(
            "Neither curl nor wget found. Please install one to download weaver.".to_string()
        );
    }

    if let Err(e) = verify_sha256(&archive_path, checksum_key, expected_sha) {
        if let Err(rm) = fs::remove_file(&archive_path) {
            println!("cargo:warning=failed to remove unverified archive: {rm}");
        }
        return Err(e);
    }

    // Extract if archive (tar.xz, tar.gz, or zip)
    #[allow(clippy::case_sensitive_file_extension_comparisons)] // URL extensions are case-sensitive
    if url.ends_with(".tar.xz") {
        extract_tar_xz(&archive_path, output_path)?;
    } else if url.ends_with(".tar.gz") {
        extract_tar_gz(&archive_path, output_path)?;
    } else if url.ends_with(".zip") {
        extract_zip(&archive_path, output_path)?;
    }

    Ok(())
}

/// Extract `archive_path` (tar.xz) into its parent directory, locate the `weaver`
/// binary anywhere within the extracted tree, and move it to `final_path`.
fn extract_tar_xz(archive_path: &Path, final_path: &Path) -> Result<(), String> {
    let output_dir = archive_path
        .parent()
        .ok_or_else(|| "Archive path has no parent directory".to_string())?;

    let archive_str = archive_path
        .to_str()
        .ok_or_else(|| "Archive path is not valid UTF-8".to_string())?;
    let output_dir_str = output_dir
        .to_str()
        .ok_or_else(|| "Output directory path is not valid UTF-8".to_string())?;

    // Use tar with xz decompression
    let status = Command::new("tar")
        .args(["-xJf", archive_str, "-C", output_dir_str])
        .status()
        .map_err(|e| format!("Failed to extract tar.xz: {e}"))?;

    if !status.success() {
        return Err("tar extraction failed".to_string());
    }

    finish_extraction(output_dir, archive_path, final_path, "weaver")
}

/// Extract `archive_path` (tar.gz) into its parent directory, locate the `weaver`
/// binary anywhere within the extracted tree, and move it to `final_path`.
fn extract_tar_gz(archive_path: &Path, final_path: &Path) -> Result<(), String> {
    let output_dir = archive_path
        .parent()
        .ok_or_else(|| "Archive path has no parent directory".to_string())?;

    let archive_str = archive_path
        .to_str()
        .ok_or_else(|| "Archive path is not valid UTF-8".to_string())?;
    let output_dir_str = output_dir
        .to_str()
        .ok_or_else(|| "Output directory path is not valid UTF-8".to_string())?;

    let status = Command::new("tar")
        .args(["-xzf", archive_str, "-C", output_dir_str])
        .status()
        .map_err(|e| format!("Failed to extract tar.gz: {e}"))?;

    if !status.success() {
        return Err("tar extraction failed".to_string());
    }

    finish_extraction(output_dir, archive_path, final_path, "weaver")
}

/// Extract `archive_path` (zip) into its parent directory, locate the `weaver.exe`
/// binary anywhere within the extracted tree, and move it to `final_path`.
fn extract_zip(archive_path: &Path, final_path: &Path) -> Result<(), String> {
    let output_dir = archive_path
        .parent()
        .ok_or_else(|| "Archive path has no parent directory".to_string())?;

    let archive_str = archive_path
        .to_str()
        .ok_or_else(|| "Archive path is not valid UTF-8".to_string())?;
    let output_dir_str = output_dir
        .to_str()
        .ok_or_else(|| "Output directory path is not valid UTF-8".to_string())?;

    let status = Command::new("unzip")
        .args(["-o", archive_str, "-d", output_dir_str])
        .status()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "{REQUIREMENT_ERR_PREFIX}: `unzip` is required to extract the weaver .zip archive on this target but was not found on PATH; install unzip and rebuild"
                )
            } else {
                format!("Failed to extract zip: {e}")
            }
        })?;

    if !status.success() {
        return Err("unzip extraction failed".to_string());
    }

    finish_extraction(output_dir, archive_path, final_path, "weaver.exe")
}

/// Shared tail of the three extractors: find `binary_name` anywhere under
/// `output_dir`, move it to `final_path`, then clean up the archive and any
/// extracted scaffolding directory it came from.
fn finish_extraction(
    output_dir: &Path,
    archive_path: &Path,
    final_path: &Path,
    binary_name: &str,
) -> Result<(), String> {
    let found = find_file_recursive(output_dir, binary_name)
        .ok_or_else(|| format!("could not find `{binary_name}` in extracted archive"))?;

    // The versioned scaffolding directory the binary was found in (if any), so
    // it can be cleaned up after the binary is moved out of it.
    let scaffold_dir =
        found.parent().filter(|p| *p != output_dir).map(std::path::Path::to_path_buf);

    fs::rename(&found, final_path).map_err(|e| format!("Failed to move weaver binary: {e}"))?;

    // Clean up archive and any leftover extraction scaffolding (best-effort; a
    // leftover archive/directory is harmless).
    if let Err(e) = fs::remove_file(archive_path) {
        println!("cargo:warning=failed to remove archive {}: {e}", archive_path.display());
    }
    if let Some(dir) = scaffold_dir {
        if let Err(e) = fs::remove_dir_all(&dir) {
            println!("cargo:warning=failed to remove extraction directory {}: {e}", dir.display());
        }
    }

    Ok(())
}

/// Clone OpenTelemetry semantic conventions registry
///
/// Clones the registry repository to the specified path.
/// Uses git clone with shallow clone (--depth 1) for faster download.
fn clone_registry(registry_path: &Path, semconv_tag: &str) -> Result<(), String> {
    // Check if git is available
    if Command::new("git").arg("--version").output().is_err() {
        return Err("git not found. Please install git to clone registry.".to_string());
    }

    let registry_url = "https://github.com/open-telemetry/semantic-conventions.git";
    let registry_str = registry_path
        .to_str()
        .ok_or_else(|| "Registry path is not valid UTF-8".to_string())?;

    println!("cargo:warning=Cloning registry from: {registry_url}");
    println!("cargo:warning=Target directory: {}", registry_path.display());

    // Clone with shallow clone for faster download
    // Use --depth 1 to only clone the latest commit
    let status = Command::new("git")
        .args([
            "clone",
            "--depth",
            "1",
            "--branch",
            semconv_tag,
            "--single-branch",
            registry_url,
            registry_str,
        ])
        .status()
        .map_err(|e| format!("Failed to execute git clone: {e}"))?;

    if !status.success() {
        return Err("git clone failed".to_string());
    }

    Ok(())
}
