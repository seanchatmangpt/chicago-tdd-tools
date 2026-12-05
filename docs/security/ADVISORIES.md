# Security Advisories Ledger

Standing: PARTIAL

Source: `docs/releases/CHANGELOG.md` [26.10.12] "Dependency changes (W50 security closure)" and
`docs/security/signing-key-rotation-v26.9.24.md`. No `cargo audit` run this session; current
state is UNVERIFIED.

## Open

| Advisory | Status | Note |
|----------|--------|------|
| RUSTSEC-2024-0449 (unsafe-libyaml, unmaintained) | open warning | Reached via serde_yaml_ng; yaml-driver migration is a registered work order |
| chacha20 (yanked) | open warning | Disclosed in CHANGELOG; no advisory ID recorded |

## Closed (as of 26.10.12)

| Advisory | Closed by |
|----------|-----------|
| RUSTSEC-2026-0194, RUSTSEC-2026-0195 | `wasm4pm-compat` 26.6.29 to 26.8.7 (quick-xml 0.41) |
| RUSTSEC-2026-0258 (h2 0.3.27) | removed dead `reqwest ^0.11` dependency |
| RUSTSEC-2025-0134 (rustls-pemfile) | removed dead `reqwest ^0.11` dependency |
| RUSTSEC-2026-0285 | `rustls` to 0.23.45 (`h2` 0.4.14 to 0.4.20 alongside) |
| RUSTSEC-2026-0183, RUSTSEC-2026-0184 | removed `git2`/`git-hooks` feature |

## Compromised key in history

Private signing keys under `.ggen/keys` were committed to this repository (record dated
2026-09-24, base `a34435145121`). They remain in git history because history was not rewritten.
Receipts or attestations signed with them carry no signing authority (REFUSED,
`R_missing_authority`). Removed private key sha256:
`3b0d42100fd41d181f4f702697ba5438c0515ae408bce1fa2847a41b9a5a2a79`. See
`signing-key-rotation-v26.9.24.md` for the replacement public key.
