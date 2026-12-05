#!/usr/bin/env python3
"""Idempotence law for emit-dossier (audit W6).

sealed_at is the only wall-clock input to the dossier wire: receipts,
merkle root, and the ML-DSA-65 signature are all deterministic. When a
re-emit differs from HEAD solely in sealed_at, restore the committed
bytes so a no-material-change re-seal never dirties the tree.
"""
import subprocess
import sys

try:
    import tomllib
except ModuleNotFoundError:
    print(
        "[emit-dossier] FAIL: Python 3.11+ (tomllib) is required",
        file=sys.stderr,
    )
    sys.exit(2)

FILE = "docs/nato/NATO_STANAG_4107_DOSSIER.toml"


def load_dossier_toml(raw: bytes, label: str) -> dict:
    """Parse and validate a CTT-DOSSIER-TOML-v1 document."""
    doc = tomllib.loads(raw.decode("utf-8"))
    if not isinstance(doc, dict):
        raise ValueError(f"{label}: expected TOML table")
    if doc.get("doc_format") != "CTT-DOSSIER-TOML-v1":
        raise ValueError(
            f"{label}: unexpected doc_format {doc.get('doc_format')!r}"
        )
    receipts = doc.get("receipts")
    if not isinstance(receipts, list) or not all(
        isinstance(r, dict) for r in receipts
    ):
        raise ValueError(f"{label}: 'receipts' must be an array of tables")
    receipt_count = doc.get("receipt_count")
    if receipt_count is not None and receipt_count != len(receipts):
        raise ValueError(
            f"{label}: receipt_count={receipt_count} != len(receipts)={len(receipts)}"
        )
    return doc


def material_fields(doc: dict) -> dict:
    """Return all top-level dossier fields except wall-clock sealed_at."""
    return {k: v for k, v in doc.items() if k != "sealed_at"}


def main() -> int:
    try:
        with open(FILE, "rb") as f:
            new = load_dossier_toml(f.read(), FILE)
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError, ValueError) as e:
        print(f"[emit-dossier] FAIL: invalid {FILE}: {e}", file=sys.stderr)
        return 2

    try:
        repo = subprocess.run(
            ["git", "rev-parse", "--is-inside-work-tree"],
            capture_output=True,
            text=True,
        )
    except OSError as e:
        print(f"[emit-dossier] FAIL: git unavailable: {e}", file=sys.stderr)
        return 2
    if repo.returncode != 0 or repo.stdout.strip() != "true":
        print("[emit-dossier] FAIL: not inside a git work tree", file=sys.stderr)
        return 2

    tracked = subprocess.run(
        ["git", "ls-files", "--error-unmatch", "--", FILE],
        capture_output=True,
    )
    if tracked.returncode != 0:
        print(
            f"[emit-dossier] {FILE} validated ({len(new['receipts'])} receipts); "
            "not yet tracked in git — keeping fresh dossier"
        )
        return 0

    dirty = subprocess.run(
        ["git", "diff", "--quiet", "--", FILE], capture_output=True
    )
    if dirty.returncode == 0:
        return 0
    if dirty.returncode != 1:
        print("[emit-dossier] FAIL: git diff errored", file=sys.stderr)
        return 2

    head = subprocess.run(
        ["git", "show", f"HEAD:{FILE}"], capture_output=True
    )
    if head.returncode != 0:
        print(
            f"[emit-dossier] {FILE} validated ({len(new['receipts'])} receipts); "
            f"no HEAD:{FILE} baseline yet — keeping fresh dossier"
        )
        return 0

    try:
        old = load_dossier_toml(head.stdout, f"HEAD:{FILE}")
    except (UnicodeDecodeError, tomllib.TOMLDecodeError, ValueError) as e:
        print(f"[emit-dossier] FAIL: invalid HEAD:{FILE}: {e}", file=sys.stderr)
        return 2

    if new.get("merkle_root") != old.get("merkle_root"):
        print("[emit-dossier] root moved: keeping the fresh dossier")
        return 0
    if (
        new.get("receipts") != old.get("receipts")
        or new.get("court_receipts") != old.get("court_receipts")
    ):
        print("[emit-dossier] receipts moved: keeping the fresh dossier")
        return 0
    if new.get("signature") != old.get("signature"):
        print("[emit-dossier] signature moved (key rotation): keeping fresh")
        return 0
    if material_fields(new) != material_fields(old):
        print("[emit-dossier] material fields moved: keeping the fresh dossier")
        return 0

    with open(FILE, "wb") as f:
        f.write(head.stdout)
    print("[emit-dossier] sealed_at-only drift: committed bytes restored")
    return 0


if __name__ == "__main__":
    sys.exit(main())
