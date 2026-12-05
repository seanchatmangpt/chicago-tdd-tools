#!/usr/bin/env bash
# bin/nato_reproducible_build.sh — N19-adjacent reproducible-build receipt
# generator (lane N6, plan P11 structure port).
#
# Runs TWO clean-target builds of the crate into isolated target roots and
# compares the primary library artifacts byte-wise (cmp + sha256). Emits a
# JSON receipt recording both artifact digests, the byte comparison verdict,
# the toolchain identity, and a MANDATORY not_run disclosure listing the
# exact commands for the 3-host (macOS-arm64 / Linux-x86_64 / Linux-arm64)
# cross-host reproduction that this script does NOT perform.
#
# Delivered scope (honest): macOS, same-host, clean-target double build.
# Cross-host byte-reproducibility is disclosed as not_run.
#
# Usage: bin/nato_reproducible_build.sh [output-receipt.json]
# Receipt defaults to target/nato_reproducible_receipt.json.

set -euo pipefail

RECEIPT_OUT="${1:-target/nato_reproducible_receipt.json}"
CRATE_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUILD_ROOT_A="$CRATE_ROOT/target/nato-repro-a"
BUILD_ROOT_B="$CRATE_ROOT/target/nato-repro-b"

cd "$CRATE_ROOT"

json_escape() {
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' | tr -d '\n\r\t'
}

# Dirty-tree refusal: a receipt bound to HEAD is meaningless over uncommitted edits.
DIRTY_JSON="null"
if git -C "$CRATE_ROOT" rev-parse --git-dir >/dev/null 2>&1; then
  if [[ -n "$(git -C "$CRATE_ROOT" status --porcelain)" ]]; then
    if [[ "${CTT_REPRO_ALLOW_DIRTY:-0}" != "1" ]]; then
      echo "[nato-repro] REFUSED: working tree is dirty; commit or set CTT_REPRO_ALLOW_DIRTY=1" >&2
      exit 3
    fi
    DIRTY_JSON="true"
  else
    DIRTY_JSON="false"
  fi
fi

rm -rf "$BUILD_ROOT_A" "$BUILD_ROOT_B"

# Per-root CARGO_ENCODED_RUSTFLAGS (0x1f-separated): appends to any ambient
# flags and remaps the source root and this build's target root to fixed
# prefixes so embedded absolute paths do not differ between roots. Later
# --remap-path-prefix wins, so the (nested) target root comes last.
encoded_flags_for() {
  local troot="$1" sep=$'\x1f' base="" f
  if [[ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]]; then
    base="$CARGO_ENCODED_RUSTFLAGS"
  elif [[ -n "${RUSTFLAGS:-}" ]]; then
    for f in $RUSTFLAGS; do base+="${base:+$sep}$f"; done
  fi
  printf '%s' "${base:+$base$sep}--remap-path-prefix=$CRATE_ROOT=/build${sep}--remap-path-prefix=$troot=/build/target"
}

build_in() {
  local troot="$1"
  CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$troot" CARGO_ENCODED_RUSTFLAGS="$(encoded_flags_for "$troot")" \
    cargo build --locked --features nato >/dev/null
}

echo "[nato-repro] build A (clean target root)"
build_in "$BUILD_ROOT_A"
echo "[nato-repro] build B (clean target root, independent)"
build_in "$BUILD_ROOT_B"

# Primary artifact: the rlib of this crate (same profile in both roots).
ART_A="$(find "$BUILD_ROOT_A/debug" -maxdepth 1 -name 'libchicago_tdd_tools*.rlib' 2>/dev/null | sort | head -n 1 || true)"
ART_B="$(find "$BUILD_ROOT_B/debug" -maxdepth 1 -name 'libchicago_tdd_tools*.rlib' 2>/dev/null | sort | head -n 1 || true)"

if [[ -z "$ART_A" || -z "$ART_B" ]]; then
  echo "[nato-repro] FATAL: primary rlib not found in one of the build roots" >&2
  exit 2
fi

if cmp -s "$ART_A" "$ART_B"; then
  BYTE_IDENTICAL="true"
else
  BYTE_IDENTICAL="false"
fi

SHA_A="$(shasum -a 256 "$ART_A" | awk '{print $1}')"
SHA_B="$(shasum -a 256 "$ART_B" | awk '{print $1}')"
RUSTC_VER="$(json_escape "$(rustc --version)")"
CARGO_VER="$(json_escape "$(cargo --version)")"

mkdir -p "$(dirname "$RECEIPT_OUT")"

# Bind the receipt to the git HEAD it was built from (N19 check_binding).
# Outside a git repo (or no resolvable HEAD) emit JSON null.
if HEAD_SHA_RAW="$(git -C "$CRATE_ROOT" rev-parse HEAD 2>/dev/null)" && [[ -n "$HEAD_SHA_RAW" ]]; then
  HEAD_SHA_JSON="\"$HEAD_SHA_RAW\""
else
  HEAD_SHA_JSON="null"
fi

cat > "$RECEIPT_OUT" <<EOF
{
  "receipt_kind": "nato_reproducible_build",
  "head_sha": $HEAD_SHA_JSON,
  "dirty": $DIRTY_JSON,
  "artifact_a": "$(basename "$ART_A")",
  "artifact_b": "$(basename "$ART_B")",
  "sha256_a": "$SHA_A",
  "sha256_b": "$SHA_B",
  "byte_identical": $BYTE_IDENTICAL,
  "comparison_method": "cmp + sha256 (both roots clean, --locked, --remap-path-prefix per root)",
  "toolchain": {
    "rustc": "$RUSTC_VER",
    "cargo": "$CARGO_VER",
    "host_os": "$(uname -s)",
    "host_arch": "$(uname -m)"
  },
  "scope": {
    "delivered": "macOS same-host double clean-target build, byte-wise cmp",
    "is_full_spec_scale": false
  },
  "not_run": {
    "reason": "cross-host reproducibility requires hosts this lane does not have",
    "hosts": [
      {
        "platform": "linux-x86_64",
        "commands": "docker run --rm -v \$(pwd):/work -w /work rust:1 bash bin/nato_reproducible_build.sh /tmp/receipt-linux-x86_64.json && docker cp \$(docker ps -ql):/tmp/receipt-linux-x86_64.json ."
      },
      {
        "platform": "linux-aarch64",
        "commands": "docker run --rm --platform linux/arm64 -v \$(pwd):/work -w /work rust:1 bash bin/nato_reproducible_build.sh /tmp/receipt-linux-aarch64.json && docker cp \$(docker ps -ql):/tmp/receipt-linux-aarch64.json ."
      },
      {
        "platform": "macos-x86_64",
        "commands": "rustup target add x86_64-apple-darwin && bin/nato_reproducible_build.sh /tmp/receipt-macos-x86_64.json"
      }
    ]
  }
}
EOF

echo "[nato-repro] receipt written to $RECEIPT_OUT (byte_identical=$BYTE_IDENTICAL)"
if [[ "$BYTE_IDENTICAL" != "true" ]]; then
  echo "[nato-repro] WARNING: artifacts differ; see sha256_a/sha256_b in the receipt" >&2
  exit 1
fi
