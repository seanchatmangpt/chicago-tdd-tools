# CTQ-SOTA-PRD-ARD-2026-12-20 Conformance Map — `chicago-tdd-tools`

> **Standing**: `PARTIAL_ALIVE` | **GA Eligibility**: `ga_eligible=false` | **Chain Profile**: `SHA-512-CHAIN-PHASE0`
> **Directive**: `CTQ-SOTA-PRD-ARD-2026-12-20` (work item `S086 [P05|W]`)
> **Repository Snapshot**: `chicago-tdd-tools` `v26.11.30`, HEAD `d13e8cdbb254f0a181334f088e6efad6cdf6fb4c`
> **Registry Snapshot**: `sjira/rules/graphlaw/refusal_registry.toml`, HEAD `8153d1767e3085addaeb632e5826c2de047b102a`, SHA-512 `d38705bbaf241f4eaa10dc31cff154c39719e4335a682781858d9080dc07512ac61fa0a3f19f209c2286ac0eb47516b38250012a11d3adbca62b1699e5966a63`

## 1. Honest Standing & Non-Claims

Under `CTQ-SOTA-PRD-ARD-2026-12-20` and `STD-016` (Gall state discipline, `standards/chicago-tdd/generated/STANDARDS.md`), this conformance document records **observed code surfaces only** and carries standing **`PARTIAL_ALIVE`**.

- **`ga_eligible=false`**: General availability is not established and not claimed.
- **Chain profile `SHA-512-CHAIN-PHASE0`**: Note that in-crate receipt chaining in `chicago-tdd-tools` currently uses `BLAKE3` (`src/ledger/receipt.rs`, `src/observability/receipt.rs`, `docs/standards/v26.7.30.md:44`), with `ML-DSA-65` dossier envelopes (`docs/diataxis/attestation/03-reference.md:56`); Phase-0 SHA-512 chain alignment is declared at the governance/conformance layer and not yet unified across all binary receipt paths.
- **Explicit non-claims**: This document makes zero claims of absolute logical safety, nine-nines availability/SLA, general availability, FIPS validation, or linear scaling across 12 cores. No SLA numbers or test pass counts are asserted here beyond what is directly inspected in source.
- **Operational quiet-window law (`0xE550`)**: The Sat–Sun PT blackout window is **human-only**; automated LLM execution runs every day. `0xE550` (`REFUSAL_SYSTEM5_EXPLORE_HOLD_VIOLATION`) suspends System-5 explore/broadcast traffic during quiet windows and never blocks autonomous hardening.
- **Quarantine / read-only boundaries**: This mapping is documentation-only. It does not alter runtime Rust code, `GENESIS.ttl`, `GALL.ttl`, `refusal_registry.toml`, sealed receipts, or quarantined trees.

## 2. `chicago-tdd-tools` Numeric & Structured Error Surface

Direct inspection of `/Users/sac/chicago-tdd-tools/src/` and `/Users/sac/chicago-tdd-tools/crates/` shows **zero `0xE*` hex refusal codes emitted by `chicago-tdd-tools` Rust code** (the only `0xE...` hex literal in code is the CRC-32/IEEE polynomial `0xEDB8_8320` in `src/rig_compiler/copper_bird/codec.rs:286,295`). The crate's actual numeric and symbolic error surfaces are four disjoint namespaces:

### 2.1 Numeric Process Exit Codes — `LedgerExitCode` (`src/ledger/mod.rs:197-221`)

`#[repr(u8)]` exit classes consumed by the external `affi` sovereign ledger (the in-repo ledger CLI was excised, per `docs/diataxis/attestation/03-reference.md:152`). `exit_code(&LedgerError)` (`src/ledger/mod.rs:245-258`) is total over `LedgerError`:

| Code | Variant | Mapped `LedgerError` / Source |
|---:|---|---|
| `0` | `Ok` | Verification succeeded |
| `10` | `MalformedReceipt` | `TooShort`, `BadMagic`, `InvalidLength`, `BodyLenMismatch`, `ReservedNonzero`, `InvalidEnum`, `InvalidName`, `ZeroTrailerViolation`, `ControlFlagMismatch` |
| `11` | `SchemaVersionMismatch` | `UnsupportedVersion` |
| `12` | `ChainBroken` | `ChainLinkMismatch`, `ChainDiscontinuity` |
| `13` | `Tampered` | `DigestMismatch` |
| `14` | `AdmissionRefused` | `SealError` (`KeyCustody`, `EntropyRefused`) — mapped by CLI outside `exit_code()` |
| `15` | `DanglingObject` | Reserved class (external consumer) |
| `16` | `NonMonotonic` | `CrossCourtAppend`, `EmptyChain` |
| `17` | `EmptyDossier` | Reserved class (external consumer) |
| `18` | `DigestMismatch` | Reserved class (distinct from `Tampered` = 13 in enum; `exit_code()` maps `LedgerError::DigestMismatch` to `13`) |
| `19` | `DossierInvalid` | Reserved class (external consumer) |

> **Observed code note**: `src/ledger/mod.rs:251` maps `LedgerError::DigestMismatch` to `13` (`Tampered`) rather than `18` (`DigestMismatch`). Callers matching exit codes must follow `exit_code()` as implemented, not assume variant name equality.

### 2.2 Numeric Standing Exit Codes — `Standing::exit_code` (`crates/chicago-claims/src/reconcile.rs:127-134`)

Used by `chicago-claims-verify` (`crates/chicago-claims/src/bin/chicago-claims-verify.rs:97`):

| Code | Standing | Meaning |
|---:|---|---|
| `0` | `Alive` | Structural scan clean and mutant evidence establishes closure |
| `1` | `Blocked(_)` | Structural gap (also used for usage, claim-load, and scan errors) |
| `2` | `Unknown(NoMutantEvidence)` | Structural scan clean, no mutant evidence recorded |
| `3` | `PartialAlive(_)` | Partial execution evidence; full closure not established |

### 2.3 Symbolic Refusal Codes — `CTDD-*` Families

1. **Rig Compiler (`src/rig_compiler/error.rs:361-418`)**: 24 stable codes `CTDD-RIG-001` through `CTDD-RIG-024`, each mapped to one of seven Chatman-equation `broken_term`s:
   - `mu_on_O`: `CTDD-RIG-001` (`ManifestParse`), `002` (`UnsupportedSchemaVersion`), `005` (`DuplicateEnvelopeId`), `006` (`InvalidEnvelopeBounds`), `007` (`InvalidBudget`), `008` (`InvalidCombinatorialStrength`), `010` (`UnknownNatoCourt`), `012` (`IoFailure`), `020` (`WasmBinaryInvalid`), `022` (`WasmCompileFailed`).
   - `admission_vacuous`: `CTDD-RIG-003` (`SutModificationForbidden`), `004` (`EmptyEnvelopes`), `009` (`InvalidSealingContract`), `011` (`EmptyNatoCourts`), `023` (`PositiveControlMutantSurvived`).
   - `mu_unlawful`: `CTDD-RIG-013` (`SutModifiedDuringRun`), `014` (`NonDeterministicRigPlan`), `021` (`WasmExecutionFault`).
   - `R_missing_consequence`: `CTDD-RIG-016` (`LedgerFailure`), `019` (`SerializationFailure`).
   - `R_missing_replay`: `CTDD-RIG-015` (`CassetteReplayMismatch`).
   - `R_missing_standing`: `CTDD-RIG-017` (`SealFailure`), `018` (`VerificationFailed`).
   - `R_missing_authority`: `CTDD-RIG-024` (`KeyCustodyViolation`).
2. **Dissimilar Voter (`src/rig_compiler/voter/mod.rs:79-81`)**: `CTDD-VOTER-001` (`TickOrderViolation`), `CTDD-VOTER-002` (`DissimilarVoterDivergence`), `CTDD-VOTER-003` (`StreamLengthMismatch`).
3. **Constitutional Cell v26.7.30 (`standards/chicago-tdd/generated/src/refusals.rs:12-31`, projected from `standards/chicago-tdd/ontology.ttl:56-73`)**: 18 typed refusals:
   - `CTDD-ADM-001` (`OBSERVATION_NOT_ADMITTED`)
   - `CTDD-GEN-001` (`GENERATED_OUTPUT_DRIFT`), `CTDD-GEN-002` (`HAND_EDITED_GENERATED_OUTPUT`), `CTDD-GEN-003` (`SECOND_SYNC_DRIFT`)
   - `CTDD-RCP-001` (`MISSING_RECEIPT_COMPONENT`), `CTDD-RCP-002` (`RECEIPT_CHAIN_MISMATCH`), `CTDD-RCP-003` (`RECEIPT_REPLAY_DRIFT`)
   - `CTDD-ACT-001` (`DIRECT_ACTUATION_REFUSED`), `CTDD-ACT-002` (`UNRECEIPTED_ACTUATION_REFUSED`)
   - `CTDD-HOOK-001` (`HOOK_DIRECT_ACTUATION_REFUSED`)
   - `CTDD-STD-001` (`PREMATURE_STANDING`)
   - `CTDD-VAL-001` (`FAIL_OPEN_VALIDATION`), `CTDD-VAL-002` (`EXACT_HEAD_MISMATCH`)
   - `CTDD-CHK-001` (`CHECKPOINT_SET_INCOMPLETE`), `CTDD-CHK-002` (`CHECKPOINT_DEPENDENCY_DRIFT`), `CTDD-CHK-003` (`CHECKPOINT_STANDING_OVERCLAIM`)
   - `CTDD-PIN-001` (`TOOLCHAIN_PIN_DRIFT`)
   - `CTDD-OCL-001` (`OCEL_CHECKPOINT_DRIFT`)
4. **Typed Rust enums without numeric codes**: `ConformanceError` (`src/conformance/error.rs`), `LedgerError` / `DossierError` / `SealError` / `NameError` (`src/ledger/error.rs`).
5. **CLI string codes**: `run_court` (`src/bin/run_court.rs:76-85`: `bad-args`, `unknown-court`, `prebaked-receipts`, `receipt-integrity`, `serialize`, `io`) and `ctdd_rig_compile` (`src/bin/ctdd_rig_compile.rs:114-119`: `usage` or `RigError::code()`).

### 2.4 Dual-Rail Verdict Codewords (`src/rig_compiler/error.rs:128-134`)

Non-refusal Hamming-spaced 64-bit verdict codewords (`d_H >= 32`, minimum `>= 16` enforced at compile time):
- `Pass`: `0x5555_5555_5555_5555`
- `Fail`: `0x3333_3333_3333_3333`
- `Refused`: `0x0F0F_0F0F_0F0F_0F0F`
- `SCRAM_TOMBSTONED`: `0x00FF_00FF_00FF_00FF`

## 3. Locked `sjira` Refusal Codes & Boundary Alignment

The authoritative refusal lattice is `/Users/sac/sjira/rules/graphlaw/refusal_registry.toml` (schema `sjira-refusal-registry/26.12.12`, operator ruling `D-i` ratified `2026-12-13`, W0 hex-band fencing `2026-12-15`). `chicago-tdd-tools` does **not** emit these hex codes directly; the table maps them to their closest local `chicago-tdd-tools` surfaces and notes any discrepancy honestly.

| Hex Code | Registry Name (`refusal_registry.toml`) | Registry Status / Owner | POSIX Exit | Closest `chicago-tdd-tools` Surface | Conformance Status |
|---|---|---|---:|---|---|
| `0xE101` | `ERR_WIRE_GRAMMAR_INVALID` | `active` / `sjira` (`CAP-WIRE`, `RW-01`) | `101` | `LedgerExitCode::MalformedReceipt` (`10`); `CTDD-RIG-019` | **Doc collision**: `docs/diataxis/attestation/03-reference.md:98` lists `affidavit` `ReplayDetected` at `0xE101` |
| `0xE301` | `ONTOLOGY_HYGIENE` | `active` / `sjira` (re-homed from `0xE801`) | — | `CTDD-PIN-001` / `CTDD-ADM-001` (semantic/admission hygiene) | **Doc collision**: `docs/diataxis/attestation/03-reference.md:123` lists `affidavit` PQC/Deontic signing errors at `0xE301` |
| `0xE302` | `SHACL_CLOSED_WORLD_VIOLATION` | `active` / `sjira` (`01_ingest_quarantine.shacl.ttl` G1–G8) | — | `CTDD-OCL-001` / `ConformanceError` validation variants | **Doc collision**: `docs/diataxis/attestation/03-reference.md:124` lists `affidavit` ML-KEM decapsulation/key errors at `0xE302` |
| `0xE502` | `BAD_SLICE` | `foreign_do_not_emit` / `planlaw` (`moved_to = "0xE51x"`) | — | None (foreign `planlaw-abi` tombstone) | Fenced; never emit from `chicago-tdd-tools` or `sjira` |
| `0xE541` | `AVEC_FOREIGN` (directive alias: `MANUAL_PUSH_ACK`) | `foreign_do_not_emit` / `avec` | — | None (foreign `avec` band `0xE540-0xE545`) | **Label delta flagged**: registry names `0xE541` as `AVEC_FOREIGN`; `CTQ-SOTA-PRD-ARD-2026-12-20` brief refers to `MANUAL_PUSH_ACK` — fenced pending operator reconciliation |
| `0xE550` | `REFUSAL_SYSTEM5_EXPLORE_HOLD_VIOLATION` | `active` / `sjira` (RFC-SJIRA-26.12.11 L12) | `4` | None in crate (governance-plane hold; human-only quiet window) | Active at governance plane; never blocks autonomous hardening |
| `0xE605` | `PROOF_BEFORE_NARRATIVE_HOLD` | `foreign_do_not_emit` / `planlaw` (fenced 2026-12-15 Option A) | — | `CTDD-STD-001` / `CTDD-CHK-003` (standing discipline) | Fenced; `sjira` core equivalent is `0xE620` (`CORE_PROOF_HOLD_VACUITY`) |
| `0xE811` | `SEAL_TAMPER` | `active` / `sjira` (RFC-SJIRA-26.12.11 L9) | — | `LedgerExitCode::Tampered` (`13`), `CTDD-RCP-002`, `CTDD-GEN-001`, `CTDD-RIG-017` | Semantic alignment only; no hex emission in crate |
| `0xE812` | `VACUOUS_TEST` | `active` / `sjira` (RFC-SJIRA-26.12.11 L2) | — | `CTDD-RIG-023` (`PositiveControlMutantSurvived`), `RigRefusalReason::PositiveControl` | Semantic alignment only; no hex emission in crate |
| `0xE820` | `CRYPTO_ALGORITHM_DOWNGRADE_OR_SIG_INVALID` (brief shorthand: `CRYPTO_DOWNGRADE`) | `active` / `sjira` (RFC-SJIRA-26.12.11 §4) | — | `CTDD-RIG-017` (`SealFailure`), `CTDD-RIG-024` (`KeyCustodyViolation`), `LedgerExitCode::AdmissionRefused` (`14`) | Semantic alignment only; no hex emission in crate |

## 4. HFP2 Proposed Free Slots vs. Documented `affidavit` Machine Codes

Verified by searching `/Users/sac/sjira/rules/graphlaw/refusal_registry.toml`: none of the HFP2 proposed free slots (`0xE201–0xE208`, `0xE20A`, `0xE20B`, `0xE20D`, `0xE401`, `0xE402`, `0xE601`) are currently registered in `refusal_registry.toml`. However, **cross-repo collisions exist** against the sibling `affidavit` `machine_code()` table reproduced in `docs/diataxis/attestation/03-reference.md:102-140`:

| HFP2 Proposed Free Slot | In `sjira` `refusal_registry.toml`? | In `docs/diataxis/attestation/03-reference.md` (`affidavit`)? | Action Required Before Allocation |
|---|---|---|---|
| `0xE201`–`0xE208` | Unallocated (free) | Occupied by `TrajectoryFoldError` (`ParentLinkageMismatch` .. `InvalidEnum`) | Re-home or formally fence `affidavit` `0xE2xx` before emitting HFP2 codes on shared wire |
| `0xE20A` | Unallocated (free) | Occupied by `TrajectoryFoldError::DigestMismatch` | Same as above |
| `0xE20B` | Unallocated (free) | Occupied by `TrajectoryFoldError::ZeroTrailerViolation` | Same as above |
| `0xE20D` (`REASONER_TIMEOUT`, replacing `0xE2A5`) | Unallocated (free; `0xE2A5` absent) | Unoccupied (`affidavit` stops at `0xE20C`) | Clean slot in both repos; preferred target replacing `0xE2A5` |
| `0xE401` | Unallocated (free) | Occupied by `GitMerkleError::ObjectNotFound` | Re-home or fence `affidavit` `0xE4xx` before shared-wire allocation |
| `0xE402` (`LEASE_TOKEN_MISSING`) | Unallocated (free) | Occupied by `GitMerkleError::TreeCorruptOrUnparseable` | Re-home or fence `affidavit` `0xE4xx` before shared-wire allocation |
| `0xE601` | Unallocated (free) | Unoccupied | Clean slot in both repos |

## 5. Known Structural Divergences Blocking `ALIVE` / GA

1. **`CTRT` 352-byte magic collision** (`docs/diataxis/attestation/03-reference.md:78`): Layout A (`chicago-tdd-tools` `src/ledger/receipt.rs`) and Layout B (`affidavit` `src/wire_ctrt.rs`) both claim `b"CTRT"` and 352 bytes but are **not wire-compatible** and have no cross-layout decoder.
2. **Legacy `affidavit` `0xE001–0xE409` vs. `sjira` `refusal_registry.toml` collisions**: `0xE101`, `0xE102`, `0xE103`, `0xE301`, `0xE302`, `0xE201–0xE208`, `0xE20A`, `0xE20B`, `0xE401`, and `0xE402` carry conflicting meanings across the two documentation/code bases.
3. **No in-crate `0xE*` hex emission**: `chicago-tdd-tools` uses `u8` exit codes (`LedgerExitCode`, `Standing::exit_code`) and `CTDD-*` string codes. Any unified hex refusal emitter requires a separate ratified mapping module.
4. **`LedgerExitCode::DigestMismatch` (`18`) vs. `exit_code()`**: `LedgerError::DigestMismatch` maps to `13` (`Tampered`), leaving `15`, `17`, `18`, `19` unemitted inside `src/ledger/mod.rs`.
5. **Digest profile transition**: In-crate receipts use `BLAKE3` (`src/ledger/receipt.rs`, `docs/standards/v26.7.30.md:44`), while the directive's Phase-0 chain profile is `SHA-512-CHAIN-PHASE0`.
6. **`0xE541` label delta**: `sjira/rules/graphlaw/refusal_registry.toml:513-517` registers `0xE541` as `AVEC_FOREIGN` (`foreign_do_not_emit`), whereas the directive prompt names `MANUAL_PUSH_ACK`. Operator ratification is required before any consumer binds to `0xE541`.

## 6. Provenance & Verification Commands

All facts above were derived from read-only inspection executed in this session (exit codes recorded verbatim, un-piped):

- `git -C /Users/sac/chicago-tdd-tools rev-parse HEAD` → exit `0` (`d13e8cdbb254f0a181334f088e6efad6cdf6fb4c`)
- `git -C /Users/sac/sjira rev-parse HEAD` → exit `0` (`8153d1767e3085addaeb632e5826c2de047b102a`)
- `shasum -a 512 /Users/sac/sjira/rules/graphlaw/refusal_registry.toml` → exit `0` (`d38705bb...5966a63`)
- `rg -n "0xE[0-9A-Fa-f]{3}" /Users/sac/chicago-tdd-tools/src /Users/sac/chicago-tdd-tools/crates /Users/sac/chicago-tdd-tools/standards` → exit `0` (matched only CRC-32 polynomial `0xEDB8_8320`)
- `rg -n "0xE20[0-9A-F]|0xE2A5|0xE40[0-9A-F]|0xE60[0-9A-F]" /Users/sac/sjira/rules/graphlaw/refusal_registry.toml` → exit `0` (matched only `0xE605` references)

No Rust build or test suite was executed for this documentation-only work item (`W` scope limited to this single Markdown file). Runtime conformance therefore remains **`PARTIAL_ALIVE`** and **`ga_eligible=false`**.
