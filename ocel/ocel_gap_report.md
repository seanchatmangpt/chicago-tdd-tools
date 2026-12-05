# OCEL Gap Report

Standing: UNVERIFIED

Hand-written; no generator produces this file. It replaces an earlier 57-byte stub that
asserted a result without any check behind it.

## Gaps

1. **Foreign boundary.** `anti_llm_cheat_lsp_ocel.receipt.json` names boundary
   `crates/anti-llm-cheat-lsp/ocel` (repo_lsp_max). That path is not in this repo.
2. **No consumer.** No test, source file, or script in this repo reads
   `anti_llm_cheat_lsp_ocel.json`.
3. **Empty attribute lists.** Every `attributes` list on OCEL events in the fixture is empty,
   so the fixture carries no event-level data to validate.
4. **Digest not re-verified.** Checkpoint `OCEL-COMPAT-001` carries a BLAKE3 digest that
   no recipe or test recomputes.
5. **No generator.** Nothing regenerates this report, so it can drift from the fixture.
6. **Weaver artifact.** `weaver-reports/report.json` is a negative-test run (2 violations,
   4 improvements, registry coverage 0.667); see `weaver-reports/README.md`.

## Not checked

The fixture was not validated against the OCEL 2.0 schema in this pass.

## See Also

- `README.md`
