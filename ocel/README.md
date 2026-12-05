# ocel

Standing: UNVERIFIED

## Provenance

The files in this directory were not produced by this repository.

| File | Origin evidence |
|------|-----------------|
| `anti_llm_cheat_lsp_ocel.json` | OCEL 2.0 JSON fixture for the anti-llm-cheat-lsp component |
| `anti_llm_cheat_lsp_ocel.receipt.json` | Digest receipt: BLAKE3 `73c203fb...fe9e2`, checkpoint `OCEL-COMPAT-001`, boundary `crates/anti-llm-cheat-lsp/ocel` |
| `ocel_gap_report.md` | Gap statement for this directory (see that file) |

The receipt boundary `crates/anti-llm-cheat-lsp/ocel` belongs to the `repo_lsp_max`
repository. No crate at that path exists in this repository.

## Production and consumption

- This repo does not produce these files: no generator or Justfile recipe writes them.
- This repo does not consume them: no test, source file, or script reads
  `ocel/anti_llm_cheat_lsp_ocel.json`.
- The OCEL code that this repo does own lives in `src/observability/ocel/` (feature
  `ocel-generation`) and is exercised by `tests/ocel_tests.rs`. It does not read this directory.

## Receipt digest

The `digest` field is not re-verified by any gate in this repo. Treat the receipt as an
unchecked claim until a recipe recomputes BLAKE3 over the fixture and compares it.

## See Also

- `ocel_gap_report.md`
- `docs/observability/`
