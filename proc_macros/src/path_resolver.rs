// proc-macro code runs at compile time; unwrap_or/unwrap_or_else are correct fallback patterns here
#![allow(clippy::unwrap_used)]

use std::path::{Component, Path, PathBuf};

/// True when `toml` contains a line-anchored `[workspace]` table header.
///
/// A substring match is wrong: `[workspace.package]`, `# [workspace]` comments
/// and string values containing the text must not count. Trailing comments
/// after the header (`[workspace] # root`) are accepted.
pub fn has_workspace_table(toml: &str) -> bool {
    toml.lines().any(|line| {
        line.trim().strip_prefix("[workspace]").is_some_and(|rest| {
            let rest = rest.trim_start();
            rest.is_empty() || rest.starts_with('#')
        })
    })
}

/// Walk ancestor dirs from `manifest_dir` to find the workspace root.
///
/// The workspace root is the first ancestor whose `Cargo.toml` has a
/// line-anchored `[workspace]` table header (see [`has_workspace_table`]).
pub fn workspace_root(manifest_dir: &Path) -> Option<PathBuf> {
    manifest_dir
        .ancestors()
        .find(|p| {
            let cargo = p.join("Cargo.toml");
            std::fs::read_to_string(&cargo).is_ok_and(|s| has_workspace_table(&s))
        })
        .map(Path::to_owned)
}

/// Reject paths that could escape the workspace root: absolute paths (or any
/// rooted/prefixed path) and any `..` component.
pub fn validate_workspace_relative(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    if p.is_absolute() || p.has_root() {
        return Err(format!("path must be workspace-relative, got absolute path \"{path}\""));
    }
    for c in p.components() {
        match c {
            Component::ParentDir => {
                return Err(format!("path must not contain `..` components: \"{path}\""));
            }
            Component::Prefix(_) | Component::RootDir => {
                return Err(format!("path must be workspace-relative: \"{path}\""));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

/// Extract ticket ID (e.g. "CC-001") from a filename stem.
/// Matches CC-\d+ pattern.
pub fn extract_ticket_id(filename: &str) -> Option<String> {
    let stem = Path::new(filename).file_stem()?.to_str()?;
    // Find "CC-" then take only the digits immediately after it (not the full suffix)
    let start = stem.find("CC-")?;
    let after_prefix = start + 3;
    if after_prefix >= stem.len() {
        return None;
    }
    let digits_rest = &stem[after_prefix..];
    let end = digits_rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits_rest.len());
    let digits = &digits_rest[..end];
    if digits.is_empty() {
        None
    } else {
        Some(format!("CC-{digits}"))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn extract_ticket_id_takes_digits_only() {
        assert_eq!(extract_ticket_id("tickets/CC-001-login.md"), Some("CC-001".to_string()));
        assert_eq!(extract_ticket_id("CC-42.md"), Some("CC-42".to_string()));
    }

    #[test]
    fn extract_ticket_id_rejects_missing_or_empty() {
        assert_eq!(extract_ticket_id("tickets/notes.md"), None);
        assert_eq!(extract_ticket_id("CC-.md"), None);
        assert_eq!(extract_ticket_id("CC-abc.md"), None);
    }

    #[test]
    fn workspace_table_is_line_anchored() {
        assert!(has_workspace_table("[workspace]\nmembers = []\n"));
        assert!(has_workspace_table("[package]\nname = \"x\"\n\n  [workspace]  # root\n"));
        assert!(!has_workspace_table("[package]\n# see [workspace] docs\n"));
        assert!(!has_workspace_table("description = \"uses [workspace] tables\"\n"));
        assert!(!has_workspace_table("[workspace.package]\nversion = \"1\"\n"));
        assert!(!has_workspace_table("[workspace-hack]\n"));
    }

    #[test]
    fn workspace_root_finds_real_ancestor() {
        let base = std::env::temp_dir().join(format!("ctt-ws-root-{}", std::process::id()));
        let member = base.join("crates").join("member");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(base.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/member\"]\n")
            .unwrap();
        std::fs::write(
            member.join("Cargo.toml"),
            "[package]\nname = \"m\"\ndescription = \"mentions [workspace] inline\"\n",
        )
        .unwrap();

        let found = workspace_root(&member);
        std::fs::remove_dir_all(&base).unwrap();

        assert_eq!(found, Some(base));
    }

    #[test]
    fn validate_rejects_absolute_and_parent() {
        assert!(validate_workspace_relative("docs/tickets/CC-1.md").is_ok());
        assert!(validate_workspace_relative("./docs/CC-1.md").is_ok());
        assert!(validate_workspace_relative("/etc/passwd").is_err());
        assert!(validate_workspace_relative("../outside.md").is_err());
        assert!(validate_workspace_relative("docs/../../outside.md").is_err());
    }
}
