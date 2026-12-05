# Court Receipts

Standing: PARTIAL

Canonical TOML receipts (`N01.toml` .. `N20.toml`) hold serialized `CourtReceipt` values for the 20 NATO assurance courts (see `src/nato/receipts.rs`). Legacy `.json` receipts (`N01.json` .. `N20.json` and `cr-control-*` stubs) are abolished; `src/nato/receipts.rs` (`PersistError::JsonForbidden`) and `tests/nato_courts_tests.rs::receipts_dir_holds_no_json_stub_receipts` refuse any `.json` file in this directory.

## On-disk inventory (16 of 20 present)

- **Present (16 files)**: `N01.toml`..`N07.toml`, `N09.toml`..`N11.toml`, `N13.toml`, `N16.toml`..`N20.toml` (all minted with `subject_sha = "emit-dossier-v261130"` and `timestamp_ms = 0`).
  - `Pass` (12): `N01`, `N02`, `N03`, `N04`, `N05`, `N07`, `N09`, `N10`, `N11`, `N13`, `N16`, `N18`.
  - `Fail` (3): `N06` (`N06 branchless_disasm`, `accepted = false` audit probe failure), `N17` (`N17 pipeline_kat`, self-pinning PIPELINE-KAT rather than official NIST ACVP vectors), `N20` (`N20 dossier_aggregate`, aggregate over 19 sub-courts with non-Pass sub-courts and `crate::ledger::dossier` bound).
  - `Refused` (1): `N19` (`N19 reproducible_build`, typed skip: `target/nato_reproducible_receipt.json` absent).
- **Missing (4 files)**: `N08.toml`, `N12.toml`, `N14.toml`, `N15.toml` are absent from `docs/receipts/`.
  - `src/nato/dossier_court.rs::emit_dossier_receipts_when_opted_in` intentionally skips persisting `N08`, `N12`, `N14`, and `N15` so it does not clobber their dedicated module emitters (`src/nato/hamming.rs`, `src/nato/tick.rs`, `src/nato/thrash.rs`, `src/nato/liveness.rs`), while those four module emitters still write `.json` paths in source and have not yet been migrated to `.toml` (tracked in `docs/jira/v26.11.30/RESOLUTIONS.md` as `S-05`).
  - All 20 court entries (`N01`..`N20`) are recorded in `docs/nato/NATO_STANAG_4107_DOSSIER.toml` from the in-process `emit_dossier_receipts_when_opted_in` campaign, but only 16 individual receipt TOML files are currently persisted on disk here.

## ReceiptToml schema (from `src/nato/receipts.rs` and the 16 `N*.toml` files)

| Field / Table | Type | Meaning |
|---------------|------|---------|
| `receipt_id` | string | `cr-<court>-<digest16>` (embeds first 16 hex chars of `digest`) |
| `court_id` | string | `N01`..`N20` |
| `pillar` | string | `Security` \| `Timing` \| `Resilience` \| `Proof` \| `Dossier` |
| `name` | string | canonical court name prefixed by `court_id` (e.g. `N01 mils_separation`) |
| `subject_sha` | string | subject identity (`"emit-dossier-v261130"` in all 16 present files) |
| `verdict` | string | `Pass` \| `Fail` \| `Refused` |
| `digest` | string | 64-hex SHA-256 over the canonical receipt string |
| `timestamp_ms` | integer | epoch-less ordering slot (`0` in all 16 present files) |
| `[[metrics]]` | array of tables | each entry has `name`, `kind` (`"u64"` \| `"f64"` \| `"bool"` \| `"str"`), and matching `value_u64` / `value_f64` / `value_bool` / `value_str` (omitted when empty, as in `N07.toml`) |
| `[positive_control.<variant>]` | table | exactly one of `mutant_caught` (`mutant_id`, `detection_channel`), `mutant_survived` (`mutant_id`), or `gate_refused` (`reason`); all 16 present files record `positive_control.mutant_caught` |
| `[scoping]` | table | `spec_mandate`, `delivered_evidence`, `is_full_spec_scale` (bool), `bound` |

Scoping status in the 16 present files: `N02.toml` and `N03.toml` record `is_full_spec_scale = true`; the other 14 present files record `is_full_spec_scale = false` with explicit `scoping.bound` disclosures.

## Standing vocabulary

Closed set: `ALIVE`, `PARTIAL_ALIVE`, `PASS`, `BLOCKED`, `UNVERIFIED`, `PARTIAL`. The receipt TOML `verdict` field (`Pass` | `Fail` | `Refused`) is a separate court verdict and is not a Standing value.
