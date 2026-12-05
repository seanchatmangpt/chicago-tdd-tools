# SLA Reference - SPR

Comprehensive reference for all timeout SLAs in chicago-tdd-tools project.

## Overview

All tasks have explicit timeout SLAs to prevent hangs and ensure fast feedback. Timeouts are enforced at multiple layers: task-level (Unix `timeout` command), test-level (ntest crate, tokio::time::timeout), and test-runner (cargo-nextest profiles).

## Source of Truth

The `Justfile` is the source of truth for every task timeout; this page and the CLAUDE.md timeout table are derived from it. Values re-read from `Justfile` on 2026-11-29: `check` 30s (:37), `build` 5s, `build-release` 30s, `clean` 5s, `fmt` 30s, `lint-clippy` 300s + `lint-dylint` 300s, `test` 300s, `test-unit` 300s + 300s (two commands: workspace minus chicago-claims, then chicago-claims), `test-integration` 60s, `test-doc` 60s, `audit`/`audit-outdated` 15s, `docs` 20s, `docs-build` 180s, `docs-check` 10s, `docs-coverage` 90s, `coverage`/`coverage-report` 600s, `coverage-tarpaulin` 900s, `test-conformance`/`test-ledger`/`test-ocel-ingest` 120s, `test-rig` 300s + 600s, `test-nato` 300s, `test-assurance-integration` 600s per command, `check-feature-matrix` 300s per command, `verify-hermetic` 600s per command, `check-mutation-gate` 3600s, `weaver-smoke` 30s, `weaver-bootstrap` 60s.

Recipe composition (Justfile): `pre-commit` = timeout-check, fmt, lint, test-unit, dead-code-check; `ci` = timeout-check, fmt, lint, test-unit, docs-check, audit-all, check-feature-matrix; `dev` = timeout-check, check, fmt, test-unit; `all` = timeout-check, build, test, lint; `release` = release-validate, ci, docs-build. The "expected total" figures in the Workflow SLAs section below predate these compositions and are UNVERIFIED estimates; sum the recipe timeouts above for the real ceilings.

Tick budget: `HOT_PATH_TICK_BUDGET = 8` (src/validation/performance.rs:53). Per src/validation/performance.rs module docs, a tick is platform-dependent (on aarch64 ~1 ns wall time from the generic timer, not a CPU cycle).

Nextest (`.config/nextest.toml`): default profile slow-timeout 5s (terminate-after 1) with overrides of 120s, 60s, 120s, 60s on selected tests (overrides' filters not re-read: UNVERIFIED); `integration` profile 30s.

## Test SLAs

**Unit Tests**: 5s per test (nextest default profile) execution. Actual: ~0.05s (well under SLA). Profile: `default` in `.config/nextest.toml`. Tasks: `test`, `test-unit`. Note: Excludes testcontainers integration tests (too slow, require Docker).

**Integration Tests**: 30s per test (nextest integration profile); 60s task-level timeout on the `test-integration` recipe. Profile: `integration` in `.config/nextest.toml`. Tasks: `test-integration`. Note: Requires Docker, only run when needed. Breakdown: Docker check (5s) + Container creation (1-2s per container) + Test execution (10-20s) + Slow daemon buffer (30s).

**Integration Test Dependencies**:
- **Docker Check**: 5s timeout with 2 retries (100ms, 200ms backoff) to prevent hanging on Docker unavailability
- **Container Startup**: Exponential backoff retry loop (100ms → 200ms → 400ms = 700ms total) with health check, replacing fixed 100ms delay
- **Weaver Registry Check**: 5s timeout with multiple validation steps (exists, readable, contains content)
- **Weaver Binary Check**: Verifies weaver --version succeeds, with runtime download fallback

## Build SLAs

**Check**: 30s SLA, ~0.8s actual. Task: `check`. **Build (Debug)**: 5s SLA. Task: `build`. **Build (Release)**: 30s SLA (release builds slower). Task: `build-release`. **Clean**: 5s SLA. Task: `clean`.

## Code Quality SLAs

**Formatting**: 30s SLA, ~0.6s actual. Task: `fmt`. Applied via just recipes and CI pipelines.

**Linting (Clippy)**: 300s SLA (clippy 300s + dylint 300s), ~1.2s actual. Task: `lint`. Executed by `just pre-commit`, `just ci`, and CI workflows.

## Coverage SLAs

**Note**: Coverage tasks are manual only, NOT part of commit/push verification.

**Coverage (cargo-llvm-cov)**: 600s SLA (Justfile). **Coverage Report (HTML)**: 600s SLA. **Coverage (cargo-tarpaulin)**: 900s SLA. Task: `coverage`.  Task: `coverage-tarpaulin`.

## Security SLAs

**Audit**: 15s SLA (network operations can take longer). Task: `audit`. Note: Fetches advisory database from network.

**Audit Outdated**: 15s SLA (network operations can take longer). Task: `audit-outdated`. Note: Queries crates.io index.

## Documentation SLAs

**Docs (with open)**: 20s SLA (documentation generation can take longer). Task: `docs`. **Docs Build**: 180s SLA. Task: `docs-build`.

## Workflow SLAs

**Pre-Commit**: ~10s expected total (fmt: 5s, lint: 5s, test-unit: 300s (timeout SLA; actual run ~1s)). Task: `pre-commit`.

**Pre-Push**: ~60s expected total (check: 5s, lint: 5s, TODO/error handling: <1s, fmt: 5s, test-unit: 300s (timeout SLA; actual run ~1s), audit: 15s). Recommended task sequence: `pre-commit`, `check`, `lint`, `audit`.

**CI Pipeline**: ~120s expected total (fmt: 5s, lint: 5s, test-unit: 300s (timeout SLA; actual run ~1s), audit-all: 30s). Task: `ci`. Note: Does not include integration tests (use `test-all` for full suite including 60s integration tests).

**Release**: ~180s expected total (ci: 120s, docs-build: 180s). Task: `release`.

**Development Workflow**: ~15s expected total (check: 5s, fmt: 5s, test-unit: 300s (timeout SLA; actual run ~1s)). Task: `dev`.

**Full Validation**: ~20s expected total (build: 5s, test: 300s (timeout SLA; actual run ~1s), lint: 5s). Task: `all`.

## Git Hook SLAs

_Correction (W27 probe)_: the hook installer is NOT retired — `scripts/install-hooks.sh` is live via the `install-hooks` recipe and `setup-dev` dependency. Original text claimed removal.

## Rationale

**300s timeout for Unit Tests** (`just test-unit`/`just test` recipes): fast feedback in practice (~1s actual run under nextest); the 300s number is the recipe timeout SLA, not a per-test budget. The per-test slow-timeout is 5s (`.config/nextest.toml`). Forces test optimization; prevents slow tests from accumulating.

**30s for Integration Tests**: Docker container startup takes 5-10s, network operations can take time, integration tests excluded from normal iteration, only run when needed.

**5s for General Tasks**: Fast enough for normal operations, actual times 0.6-1.2s (well under SLA), prevents hangs without being too restrictive.

**15s for Security Audit**: Network operations (fetching advisories, querying crates.io), can take 5-10s on slow networks, non-blocking in pre-push (warning only).

**180s for Documentation (docs-build)**: Documentation generation can take 10-20s, not part of normal iteration, only run for releases.

**600s/900s for Coverage** (Justfile; the earlier "30s" figure was stale): Coverage analysis computationally expensive, manual task only, not part of commit/push verification.

## Fail-Fast Hardening Patterns

**OTEL Testing**: No timeout changes needed (unit tests, <100ms each, no dependencies).

**Weaver Testing**:
- Registry health check with 5s timeout (prevents hangs on missing registry)
- Binary availability check with version verification
- Graceful skip with `WEAVER_ALLOW_SKIP=1` environment variable for non-blocking integration tests

**Testcontainers Testing**:
- Docker daemon check with 5s timeout + 2 retries (exponential backoff: 100ms, 200ms)
- Container startup with retry loop and health check (100ms → 200ms → 400ms = 700ms max)
- Clear error messages distinguishing Docker unavailable from container creation failures
- Automatic cleanup in Drop trait (non-fatal failures logged as warnings)

**Prevention Mechanisms**:
1. **Timeout protection at all external operations** - No naked `docker` or `weaver` commands without timeout
2. **Health checks with timeout** - Registry and container readiness verified before proceeding
3. **Exponential backoff on retries** - Adapts to system load (100ms minimum, exponential growth, max 700ms)
4. **Fast-fail for blocking dependencies** - Fail immediately if registry missing, binary unavailable, Docker stopped
5. **Graceful skip option** - Tests can skip (not fail) if `WEAVER_ALLOW_SKIP=1` set

## Monitoring

**Verify SLAs**: `time just test-unit`, `time just check`, `time just lint`, `time just pre-commit`, `time just ci`, `time just test-integration`.

## Summary

**Key Associations**: Unit Tests = 300s recipe timeout = Fast Feedback in practice (~1s actual; 5s per-test nextest slow-timeout). Integration Tests = 60s = Docker Operations (increased from 30s for fail-fast hardening). Build Tasks = 5s = Normal Operations. Security Audit = 15s = Network Operations. Documentation = 20s = Generation Time. Coverage = 600s/900s = Analysis Time.

**Pattern**: All tasks have explicit timeout SLAs. Timeouts enforced at multiple layers (task-level, test-level, runner-level). Actual times well under SLA. Timeouts prevent hangs and ensure fast feedback.

## See Also

- **[Timeout Enforcement](../features/TIMEOUT_ENFORCEMENT.md)** - Timeout handling and enforcement patterns
- **[Architecture](ARCHITECTURE.md)** - Design principles and patterns
- **[API Reference](API_REFERENCE.md)** - Complete API documentation
- **[Getting Started](../getting-started/GETTING_STARTED.md)** - Quick start guide
- **[Development Workflows](../DEVELOPMENT_WORKFLOWS.md)** - Development standards and workflows
