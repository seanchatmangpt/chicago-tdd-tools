//! Cryptographic dependency lock inventory.
//!
//! Parses the pinned dependency lock graph via canonical TOML (`Cargo.lock`
//! v1/v2/v3/v4, including `[root]` and `[metadata]` checksums and
//! multi-version disambiguation) into typed
//! `(package, exact_version, checksum, dependency_edges)` records with SPDX
//! lifecycle scopes (`build` / `test` / `runtime`) extracted via `toml::Value`
//! across `[dependencies]`, `[dependencies.*]`, `[dev-dependencies]`,
//! `[build-dependencies]`, `[target.*]`, `[workspace.dependencies]`, and
//! renamed `package = "..."` entries.

use std::collections::{BTreeMap, BTreeSet};

use crate::rig_compiler::error::RigError;

use super::{hash_str, usize_to_u64, LockedPackage};

/// Domain-separation prefix for the lock-inventory digest.
const LOCK_INVENTORY_DOMAIN: &[u8] = b"ctdd-lock-inventory-v1";

/// SPDX `LifecycleScopeType` classification of a resolved package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LifecycleScope {
    /// Resolved from a `[build-dependencies]` section.
    Build,
    /// Resolved only from a `[dev-dependencies]` section.
    Test,
    /// Resolved from a `[dependencies]` or `[workspace.dependencies]` runtime section.
    Runtime,
}

impl LifecycleScope {
    /// Stable single-byte tag used in the digest preimage.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Build => 1,
            Self::Test => 2,
            Self::Runtime => 3,
        }
    }

    /// Lowercase SPDX lifecycle label (`build`, `test`, or `runtime`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Test => "test",
            Self::Runtime => "runtime",
        }
    }

    /// Strongest scope when a package appears in several sections
    /// (`Runtime > Build > Test`).
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        if self.tag() > other.tag() {
            self
        } else {
            other
        }
    }
}

/// One directed dependency edge inside the lock graph.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct DependencyEdge {
    /// Name (or `name@version` when multi-versioned) of the depending package.
    pub from: String,
    /// Name (or `name@version` when multi-versioned) of the depended-on package.
    pub to: String,
}

/// A package with its SPDX lifecycle scope (`LifecycleScopedRelationship`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ScopedDependency {
    /// Crate package name (the `spdx-core:externalIdentifier` subject).
    pub package: String,
    /// Lifecycle scope assigned to the package.
    pub scope: LifecycleScope,
}

/// Complete typed lock inventory for a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockInventory {
    /// Locked packages with exact versions and checksums.
    pub packages: Vec<LockedPackage>,
    /// Directed dependency edges parsed from each package's dependency list.
    pub edges: Vec<DependencyEdge>,
    /// Packages with lifecycle scopes classified from `Cargo.toml` sections.
    pub scoped_packages: Vec<ScopedDependency>,
    /// 32-byte domain-separated BLAKE3 inventory digest.
    pub inventory_digest: [u8; 32],
    /// Lowercase hex representation of `inventory_digest`.
    pub inventory_digest_hex: String,
}

struct ParsedLockEntry {
    package: LockedPackage,
    raw_deps: Vec<String>,
}

/// Parses [`LockedPackage`] records from a `Cargo.lock` v1/v2/v3/v4 TOML document,
/// refusing malformed TOML or invalid package entries.
///
/// # Errors
/// Returns [`RigError::VerificationFailed`] if `lock_toml` is non-empty and
/// fails TOML parsing or contains malformed `[root]`/`[[package]]` tables.
pub fn parse_cargo_lock_packages_checked(lock_toml: &str) -> Result<Vec<LockedPackage>, RigError> {
    let entries = parse_lock_entries(lock_toml, true)?;
    Ok(entries.into_iter().map(|entry| entry.package).collect())
}

/// Parses [`LockedPackage`] records from a `Cargo.lock` v1/v2/v3/v4 TOML document
/// in fail-safe infallible mode (ignoring malformed inputs).
#[must_use]
pub(super) fn parse_cargo_lock_packages_lossless(lock_toml: &str) -> Vec<LockedPackage> {
    parse_lock_entries(lock_toml, false)
        .map(|entries| entries.into_iter().map(|entry| entry.package).collect())
        .unwrap_or_default()
}

/// Parses directed dependency edges from a `Cargo.lock` v1/v2/v3/v4 TOML
/// document, disambiguating multi-version packages as `name@version` and
/// refusing malformed TOML.
///
/// # Errors
/// Returns [`RigError::VerificationFailed`] if `lock_toml` is non-empty and
/// fails TOML parsing or contains malformed `[root]`/`[[package]]` tables.
pub fn parse_cargo_lock_edges_checked(lock_toml: &str) -> Result<Vec<DependencyEdge>, RigError> {
    let entries = parse_lock_entries(lock_toml, true)?;
    Ok(build_disambiguated_edges(&entries))
}

/// Parses directed dependency edges from a `Cargo.lock` TOML document.
///
/// Every `[root]` and `[[package]]` entry contributes edges from its
/// `dependencies` array, disambiguating multi-version packages as
/// `name@version`. Invalid TOML inputs are ignored fail-safe without panicking.
#[must_use]
pub fn parse_cargo_lock_edges(lock_toml: &str) -> Vec<DependencyEdge> {
    parse_lock_entries(lock_toml, false)
        .map(|entries| build_disambiguated_edges(&entries))
        .unwrap_or_default()
}

/// Classifies lifecycle scopes for dependency names declared in `Cargo.toml`
/// manifest texts via `toml::Value`, refusing malformed TOML.
///
/// # Errors
/// Returns [`RigError::VerificationFailed`] if any manifest fails TOML parsing.
pub fn classify_lifecycle_scopes_checked(
    manifest_tomls: &[&str],
) -> Result<Vec<ScopedDependency>, RigError> {
    classify_scopes_inner(manifest_tomls, true)
}

/// Classifies lifecycle scopes for dependency names declared in `Cargo.toml`
/// manifest texts via `toml::Value`.
///
/// `[dependencies]`, `[dependencies.*]`, `[target.*.dependencies]`, and
/// `[workspace.dependencies]` map to [`LifecycleScope::Runtime`],
/// `[build-dependencies]` and target/workspace equivalents to
/// [`LifecycleScope::Build`], and `[dev-dependencies]` and target/workspace
/// equivalents to [`LifecycleScope::Test`]. Renamed dependencies
/// (`alias = { package = "real", ... }`) resolve to their real crate name.
#[must_use]
pub fn classify_lifecycle_scopes(manifest_tomls: &[&str]) -> Vec<ScopedDependency> {
    classify_scopes_inner(manifest_tomls, false).unwrap_or_default()
}

/// Computes the complete lock inventory with fail-closed TOML validation.
///
/// Collects packages, version-disambiguated dependency edges, lifecycle
/// scopes, and the domain-separated BLAKE3 digest, failing closed on
/// malformed `Cargo.lock` or `Cargo.toml` TOML.
///
/// # Errors
/// Returns [`RigError::VerificationFailed`] if `lock_toml` or any manifest in
/// `manifest_tomls` is malformed TOML.
pub fn compute_lock_inventory_checked(
    lock_toml: &str,
    manifest_tomls: &[&str],
) -> Result<LockInventory, RigError> {
    let entries = parse_lock_entries(lock_toml, true)?;
    let edges = build_disambiguated_edges(&entries);
    let packages: Vec<LockedPackage> = entries.into_iter().map(|entry| entry.package).collect();
    let scoped_packages = classify_lifecycle_scopes_checked(manifest_tomls)?;
    Ok(finalize_inventory(packages, edges, scoped_packages))
}

/// Computes the complete lock inventory: packages, dependency edges,
/// lifecycle scopes, and the domain-separated BLAKE3 inventory digest.
///
/// `lock_toml` is the `Cargo.lock` document; `manifest_tomls` are the
/// `Cargo.toml` documents used for lifecycle classification.
#[must_use]
pub fn compute_lock_inventory(lock_toml: &str, manifest_tomls: &[&str]) -> LockInventory {
    let entries = parse_lock_entries(lock_toml, false).unwrap_or_default();
    let edges = build_disambiguated_edges(&entries);
    let packages: Vec<LockedPackage> = entries.into_iter().map(|entry| entry.package).collect();
    let scoped_packages = classify_lifecycle_scopes(manifest_tomls);
    finalize_inventory(packages, edges, scoped_packages)
}

fn finalize_inventory(
    packages: Vec<LockedPackage>,
    edges: Vec<DependencyEdge>,
    scoped_packages: Vec<ScopedDependency>,
) -> LockInventory {
    let mut hasher = blake3::Hasher::new();
    hasher.update(LOCK_INVENTORY_DOMAIN);
    hasher.update(&usize_to_u64(packages.len()).to_le_bytes());
    for pkg in &packages {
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
    hasher.update(&usize_to_u64(edges.len()).to_le_bytes());
    for edge in &edges {
        hash_str(&mut hasher, &edge.from);
        hash_str(&mut hasher, &edge.to);
    }
    hasher.update(&usize_to_u64(scoped_packages.len()).to_le_bytes());
    for scoped in &scoped_packages {
        hash_str(&mut hasher, &scoped.package);
        hasher.update(&[scoped.scope.tag()]);
    }

    let digest = *hasher.finalize().as_bytes();
    let inventory_digest_hex = blake3::Hash::from(digest).to_hex().as_str().to_owned();
    LockInventory {
        packages,
        edges,
        scoped_packages,
        inventory_digest: digest,
        inventory_digest_hex,
    }
}

fn parse_lock_entries(lock_toml: &str, strict: bool) -> Result<Vec<ParsedLockEntry>, RigError> {
    if lock_toml.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed = match toml::from_str::<toml::Value>(lock_toml) {
        Ok(val) => val,
        Err(err) => {
            if strict {
                return Err(RigError::VerificationFailed(format!(
                    "malformed Cargo.lock TOML: {err}"
                )));
            }
            return Ok(Vec::new());
        }
    };

    let metadata_checksums = parse_metadata_checksums(&parsed, strict)?;
    let mut out = Vec::new();

    if let Some(root_val) = parsed.get("root") {
        let Some(root_table) = root_val.as_table() else {
            if strict {
                return Err(RigError::VerificationFailed(String::from(
                    "Cargo.lock [root] must be a table",
                )));
            }
            return Ok(Vec::new());
        };
        if let Some(entry) = parse_lock_package_table(root_table, &metadata_checksums, strict)? {
            out.push(entry);
        }
    }

    if let Some(packages_val) = parsed.get("package") {
        let Some(packages) = packages_val.as_array() else {
            if strict {
                return Err(RigError::VerificationFailed(String::from(
                    "Cargo.lock [[package]] must be an array",
                )));
            }
            return Ok(out);
        };
        for item in packages {
            let Some(table) = item.as_table() else {
                if strict {
                    return Err(RigError::VerificationFailed(String::from(
                        "Cargo.lock [[package]] entry must be a table",
                    )));
                }
                continue;
            };
            if let Some(entry) = parse_lock_package_table(table, &metadata_checksums, strict)? {
                out.push(entry);
            }
        }
    }

    Ok(out)
}

fn parse_metadata_checksums(
    parsed: &toml::Value,
    strict: bool,
) -> Result<BTreeMap<(String, String), String>, RigError> {
    let mut checksums = BTreeMap::new();
    let Some(meta_val) = parsed.get("metadata") else {
        return Ok(checksums);
    };
    let Some(meta_table) = meta_val.as_table() else {
        if strict {
            return Err(RigError::VerificationFailed(String::from(
                "Cargo.lock [metadata] must be a table",
            )));
        }
        return Ok(checksums);
    };
    for (key, val) in meta_table {
        let Some(rest) = key.strip_prefix("checksum ") else {
            continue;
        };
        let Some(sum) = val.as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut parts = rest.split_ascii_whitespace();
        let (Some(name), Some(version)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !name.is_empty() && !version.is_empty() {
            checksums.insert((name.to_owned(), version.to_owned()), sum.to_owned());
        }
    }
    Ok(checksums)
}

fn parse_lock_package_table(
    table: &toml::map::Map<String, toml::Value>,
    metadata_checksums: &BTreeMap<(String, String), String>,
    strict: bool,
) -> Result<Option<ParsedLockEntry>, RigError> {
    let Some(name) = table.get("name").and_then(toml::Value::as_str).filter(|s| !s.is_empty())
    else {
        if strict {
            return Err(RigError::VerificationFailed(String::from(
                "Cargo.lock package entry missing non-empty string `name`",
            )));
        }
        return Ok(None);
    };
    let Some(version) =
        table.get("version").and_then(toml::Value::as_str).filter(|s| !s.is_empty())
    else {
        if strict {
            return Err(RigError::VerificationFailed(format!(
                "Cargo.lock package `{name}` missing non-empty string `version`"
            )));
        }
        return Ok(None);
    };

    let checksum = table
        .get("checksum")
        .and_then(toml::Value::as_str)
        .filter(|sum| !sum.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| metadata_checksums.get(&(name.to_owned(), version.to_owned())).cloned());

    let mut raw_deps = Vec::new();
    if let Some(deps_val) = table.get("dependencies") {
        let Some(deps_arr) = deps_val.as_array() else {
            if strict {
                return Err(RigError::VerificationFailed(format!(
                    "Cargo.lock package `{name}` `dependencies` must be an array"
                )));
            }
            return Ok(Some(ParsedLockEntry {
                package: LockedPackage {
                    name: name.to_owned(),
                    version: version.to_owned(),
                    checksum,
                },
                raw_deps,
            }));
        };
        for dep in deps_arr {
            if let Some(dep_str) = dep.as_str() {
                raw_deps.push(dep_str.to_owned());
            }
        }
    }

    Ok(Some(ParsedLockEntry {
        package: LockedPackage { name: name.to_owned(), version: version.to_owned(), checksum },
        raw_deps,
    }))
}

fn build_disambiguated_edges(entries: &[ParsedLockEntry]) -> Vec<DependencyEdge> {
    let mut versions_by_name: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for entry in entries {
        versions_by_name
            .entry(entry.package.name.as_str())
            .or_default()
            .insert(entry.package.version.as_str());
    }

    let format_node = |name: &str, version: &str| -> String {
        if versions_by_name.get(name).is_some_and(|vers| vers.len() > 1) {
            format!("{name}@{version}")
        } else {
            name.to_owned()
        }
    };

    let mut seen: BTreeSet<DependencyEdge> = BTreeSet::new();
    let mut out = Vec::new();

    for entry in entries {
        let from = format_node(&entry.package.name, &entry.package.version);
        for raw_dep in &entry.raw_deps {
            let mut parts = raw_dep.split_ascii_whitespace();
            let Some(dep_name) = parts.next() else {
                continue;
            };
            if dep_name.is_empty() {
                continue;
            }
            let dep_ver = parts.next().filter(|seg| !seg.starts_with('('));

            if let Some(vers) = versions_by_name.get(dep_name) {
                if vers.len() > 1 {
                    if let Some(ver) = dep_ver {
                        let edge =
                            DependencyEdge { from: from.clone(), to: format!("{dep_name}@{ver}") };
                        if seen.insert(edge.clone()) {
                            out.push(edge);
                        }
                    } else {
                        for ver in vers {
                            let edge = DependencyEdge {
                                from: from.clone(),
                                to: format!("{dep_name}@{ver}"),
                            };
                            if seen.insert(edge.clone()) {
                                out.push(edge);
                            }
                        }
                    }
                    continue;
                }
            }

            let edge = DependencyEdge { from: from.clone(), to: dep_name.to_owned() };
            if seen.insert(edge.clone()) {
                out.push(edge);
            }
        }
    }

    out
}

fn classify_scopes_inner(
    manifest_tomls: &[&str],
    strict: bool,
) -> Result<Vec<ScopedDependency>, RigError> {
    let mut scopes: BTreeMap<String, LifecycleScope> = BTreeMap::new();

    for manifest in manifest_tomls {
        if manifest.trim().is_empty() {
            continue;
        }
        let parsed = match toml::from_str::<toml::Value>(manifest) {
            Ok(val) => val,
            Err(err) => {
                if strict {
                    return Err(RigError::VerificationFailed(format!(
                        "malformed Cargo.toml manifest: {err}"
                    )));
                }
                continue;
            }
        };

        let Some(root_table) = parsed.as_table() else {
            continue;
        };

        collect_section_scopes(root_table, &mut scopes);

        if let Some(workspace_table) = root_table.get("workspace").and_then(toml::Value::as_table) {
            collect_section_scopes(workspace_table, &mut scopes);
        }

        if let Some(target_table) = root_table.get("target").and_then(toml::Value::as_table) {
            for target_spec in target_table.values() {
                if let Some(spec_table) = target_spec.as_table() {
                    collect_section_scopes(spec_table, &mut scopes);
                }
            }
        }
    }

    Ok(scopes
        .into_iter()
        .map(|(package, scope)| ScopedDependency { package, scope })
        .collect())
}

fn collect_section_scopes(
    container: &toml::map::Map<String, toml::Value>,
    scopes: &mut BTreeMap<String, LifecycleScope>,
) {
    for (section, scope) in [
        ("dependencies", LifecycleScope::Runtime),
        ("build-dependencies", LifecycleScope::Build),
        ("dev-dependencies", LifecycleScope::Test),
    ] {
        let Some(dep_table) = container.get(section).and_then(toml::Value::as_table) else {
            continue;
        };
        for (alias_key, spec_val) in dep_table {
            let real_name = spec_val
                .as_table()
                .and_then(|tbl| tbl.get("package"))
                .and_then(toml::Value::as_str)
                .filter(|pkg| !pkg.is_empty())
                .unwrap_or(alias_key.as_str());
            if real_name.is_empty() {
                continue;
            }
            scopes
                .entry(real_name.to_owned())
                .and_modify(|existing| *existing = existing.merge(scope))
                .or_insert(scope);
        }
    }
}
