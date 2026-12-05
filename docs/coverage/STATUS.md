# Coverage Status

Standing: PARTIAL

## Measured facts

Source: `/Users/sac/chicago-tdd-tools/coverage.lcov` (repo root, not in `docs/coverage/`),
summed from its `LF:`/`LH:` records read on 2026-11-29.

| Metric | Value |
|--------|-------|
| Records (source files) | 16 |
| Lines found (sum LF) | 1505 |
| Lines hit (sum LH) | 660 |
| Line coverage | 43.9% (660/1505) |
| Files with 0 lines hit | 6 of 16 |

Age: described as about a year old; the file's mtime was not read (UNVERIFIED). It covers 16
files, a small fraction of the roughly 246 tracked files under `src/`, so it is not a
whole-crate measurement.

## Target enforcement

- `docs/coverage/v1.2.0-coverage-strategy.md` is labeled Planned, yet its table says "Hard
  requirement / Blocking" for 85%. Those two statements contradict; the Planned label is the
  accurate one.
- The `Justfile` coverage recipes (`coverage`, `coverage-report`, `coverage-tarpaulin`) are
  labeled "manual tasks, not part of commit/push verification" and contain no 85% threshold.
- Conclusion: the 85% target is unenforced.

## UNVERIFIED

- Current coverage (no run this session).
- Whether any CI workflow enforces a threshold (`.github/workflows` not read).
