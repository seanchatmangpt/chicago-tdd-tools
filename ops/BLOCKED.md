# BLOCKED

Human-only blockers. One entry each.

## Populate WEAVER_SHA256_* pins

- Purpose: fill the empty `WEAVER_SHA256_*` keys in `weaver-toolkit/VERSIONS.env` so build.rs
  verifies the weaver archive; until then `.github/workflows/ci.yml` sets
  `CTT_WEAVER_ALLOW_UNPINNED: "1"` (CI downloads are UNPINNED).
- Command (per target triple: x86_64-unknown-linux-musl, aarch64-unknown-linux-musl,
  x86_64-apple-darwin, aarch64-apple-darwin; WEAVER_VERSION is 0.24.2 in VERSIONS.env):

  ```bash
  curl -fsSL https://github.com/open-telemetry/weaver/releases/download/v0.24.2/weaver-<arch>-<os>.tar.xz | shasum -a 256
  ```

  Compare each digest with the upstream release page (open-telemetry/weaver), set the matching
  `WEAVER_SHA256_<arch>_<os>=<digest>` keys in `weaver-toolkit/VERSIONS.env`, then delete the
  `CTT_WEAVER_ALLOW_UNPINNED` env line (and its comment) in `.github/workflows/ci.yml`.
- Expected result: build.rs downloads without `CTT_WEAVER_ALLOW_UNPINNED`; `--all-features` CI
  jobs (lint, test-unit, llvm-cov) pass with verified archives.
- Rollback: re-add `CTT_WEAVER_ALLOW_UNPINNED: "1"` to the workflow `env:` in ci.yml, or blank
  the offending key in VERSIONS.env.
- [ ] done

## S-04: `rig_compiler` N20/manifest parity (operator-owned)

- Boundary: built-in manifests in `src/rig_compiler/manifest.rs` select 12 courts including `N20` (`10` in `combat_systems_charlie_toml`), whereas `DossierCourt::control_default()` (`a459dca`) requires all `N01..N19` including the absent host receipt `target/nato_reproducible_receipt.json`.
- Observed (`a459dca`): `cargo clippy --locked --lib --bins --features all-assurance,rig-compiler,cli-proof -- -D warnings` exits `0`; `1132/1135` unit tests and `17/17` `nato::dossier_court` pass, while `3` `rig_compiler::pipeline::tests` and `18` `tests/rig_*.rs` (e.g. `rig_public_ontology_roundtrip`, `rig_armstrong_fault_isolation`, `rig_valim_*`) fail on this parity mismatch.
- Action needed: operator ruling on `S-04` manifest parity vs. `DossierCourt::control_default()` and host receipt provenance.
- [ ] done

## XW-07: `ctt:` / `ex:` private namespaces in pack ontology

- Boundary: `pack/chicago-tdd-tools.toml`, `pack/ontology/ctt.ttl`, and `pack/examples/sample-tickets.ttl` use `ctt:` / `ex:` private namespaces.
- Action needed: operator ruling on `XW-07` (`ctt:` / `ex:` private namespaces).
- [ ] done

## S-05: NATO STANAG 4107 dossier vs. minted TOML receipts (16 vs. 20)

- Boundary: `docs/nato/NATO_STANAG_4107_DOSSIER.toml` holds 20 dossier entries while `docs/receipts/N*.toml` has 16 minted receipts (`N08`/`N12`/`N14`/`N15` are filtered out by `dossier_court.rs`, and `spec-harness/tests/nato_rdf_gates.rs:167` pins `16`).
- Action needed: operator ruling on `S-05` alignment between the 20 dossier entries, `dossier_court.rs` filtering, and `spec-harness/tests/nato_rdf_gates.rs:167`.
- [ ] done

## Offline workspace crate dependencies (`crates/chicago-lints`, `crates/chicago-tdd-mcp`)

- Boundary: `crates/chicago-lints` (`anyhow v1.0.103` / `dylint*`) and `crates/chicago-tdd-mcp` (`62` uncached crates offline) are blocked from offline/full-workspace builds without cache/lock alignment.
- [ ] done
