#!/usr/bin/env bash
# N06 branchless disassembly audit (chicago-tdd-tools).
#
# Census over two tiers:
#   1. wasm tier: only when wasm-objdump is installed AND the
#      wasm32-unknown-unknown target is installed; otherwise the tier is
#      SKIPPED with a typed reason (never silently).
#   2. native tier: release asm of this crate's lib build, whose
#      #[inline(never)] kernel_step wrapper (src/nato/disasm.rs) contains
#      the fully-inlined conformance::pn64::step_branchless body. Zero
#      conditional branches (b.*, cbz/cbnz, tbz/tbnz) in that symbol.
#
# Emits a typed JSON receipt to $N06_OUT (default docs/lanes/N06_disasm.json),
# deserializable into src/nato/disasm.rs::N06Receipt.
#   status PASS  — every executed tier at census 0
#   status SKIPPED — a tier could not run (typed skip_reason); executed
#                    tiers still at 0
#   status FAIL  — an executed tier's census was nonzero, or the audit
#                  itself broke
set -u

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo_root" || exit 1

# Private lock space under the repo target/ dir: inherits rust-cache on CI
# (a /tmp default was cold every run — CI-cost audit 2026-10-12) while
# staying disjoint from the harness's own target lock.
tdir="${CARGO_TARGET_DIR:-$repo_root/target/n06-lanes}"
out="${N06_OUT:-docs/lanes/N06_disasm.json}"
symbol_fragment="kernel_step"

# ---------- tool availability (no hardcoded homebrew probes) ----------
wasm_objdump="$(command -v wasm-objdump || true)"

wasm_target_installed() {
  rustup target list --installed 2>/dev/null | grep -q '^wasm32-unknown-unknown$'
}

# ---------- receipt emission ----------
emit() { # $1=status  $2=python-dict-literal describing receipt extras
  python3 - "$out" "$1" "$2" <<'EOF'
import json, sys, datetime
out, status, extras = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])
receipt = {
    "lane": "N06",
    "status": status,
    "audit": "branchless disassembly census (wasm + native tiers)",
    "tiers": extras.get("tiers", {}),
    "finished_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
}
receipt.update({k: v for k, v in extras.items() if k != "tiers"})
open(out, "w").write(json.dumps(receipt, indent=2) + "\n")
print(json.dumps(receipt, indent=2))
EOF
}

exit_fail() { # $1 = reason
  mkdir -p "$(dirname "$out")"
  emit FAIL "{\"reason\": $(python3 -c 'import json,sys; print(json.dumps(sys.argv[1]))' "$1")}"
  echo "[n06] FAIL: $1" >&2
  exit 1
}

# ---------- Tier 1: wasm ----------
wasm_json='"wasm": null'
wasm_skip=0
if [ -z "$wasm_objdump" ]; then
  wasm_json='"wasm": {"count": 0, "bound": 0, "skip_reason": {"ToolchainUnavailable": {"tool": "wasm-objdump"}}}'
  wasm_skip=1
  echo "[n06] wasm tier SKIPPED: wasm-objdump not found on host" >&2
elif ! wasm_target_installed; then
  wasm_json='"wasm": {"count": 0, "bound": 0, "skip_reason": {"ArtifactMissing": {"path": "rustup target wasm32-unknown-unknown"}}}'
  wasm_skip=1
  echo "[n06] wasm tier SKIPPED: wasm32-unknown-unknown target not installed" >&2
else
  # Census over a purpose-built minimal wasm check crate generated from the
  # live step_branchless body (the same kernel the native tier censuses).
  wdir="$tdir/wasm-kernel-$$"
  rm -rf "$wdir"; mkdir -p "$wdir/src"
  trap 'rm -rf "$wdir"' EXIT
  {
    echo '#![no_std]'
    echo '#[panic_handler] fn ph(_: &core::panic::PanicInfo) -> ! { loop {} }'
    awk '/^pub const fn step_branchless/ { f = 1 } f { print } f && /^}/ { exit }' src/conformance/pn64.rs
    echo '#[no_mangle] #[inline(never)] pub extern "C" fn kernel_step(pn: u64, ocel: u64, m: u64) -> u64 { step_branchless(pn, ocel, m) }'
  } > "$wdir/src/lib.rs"
  printf '[package]\nname = "n06-wasm-kernel"\nversion = "0.0.0"\nedition = "2021"\n[lib]\ncrate-type = ["cdylib"]\n[profile.release]\npanic = "abort"\nopt-level = 3\n[workspace]\n' > "$wdir/Cargo.toml"
  if CARGO_TARGET_DIR="$wdir/target" cargo build --release --target wasm32-unknown-unknown \
       --manifest-path "$wdir/Cargo.toml" >/dev/null 2>&1; then
    wasm_file="$wdir/target/wasm32-unknown-unknown/release/n06_wasm_kernel.wasm"
    wdis="$("$wasm_objdump" -d "$wasm_file" 2>/dev/null || true)"
    wbody="$(printf '%s\n' "$wdis" | awk '/kernel_step.*:$/ { f = 1; next } f && /^[0-9a-f]+ func\[/ { exit } f { print }')"
    ctl="$(printf '%s\n' ' 000001: 0d 00 | br_if 0' | grep -cE '^ *[0-9a-f]+: [0-9a-f ]+\| +(br_if|br_table|if|br|loop|block)([^a-z_.]|$)' || true)"
    [ "$ctl" = "1" ] || exit_fail "wasm census regex positive control did not fire"
    winstr="$(printf '%s\n' "$wbody" | grep -cE '^ *[0-9a-f]+: ' || true)"
    wcond="$(printf '%s\n' "$wbody" | grep -cE '^ *[0-9a-f]+: [0-9a-f ]+\| +(br_if|br_table|if|br|loop|block)([^a-z_.]|$)' || true)"
    case "$winstr$wcond" in *[!0-9]*) exit_fail "wasm census counters are not integers" ;; esac
    [ "$winstr" -gt 0 ] || exit_fail "wasm census counted zero instructions in kernel_step"
    wasm_json="\"wasm\": {\"count\": $wcond, \"bound\": 0}"
    if [ "$wcond" -ne 0 ]; then
      exit_fail "wasm tier: $wcond control-flow instructions in kernel_step (bound 0)"
    fi
  else
    exit_fail "wasm32 kernel build failed with toolchain present (see cargo build in $wdir)"
  fi
fi

# ---------- Tier 2: native ----------
# Release lib asm. The #[inline(never)] kernel_step wrapper in
# src/nato/disasm.rs holds the inlined step_branchless body.
mkdir -p "$tdir"
CARGO_TARGET_DIR="$tdir" cargo rustc --lib \
  --features nato --release -- --emit=asm >/dev/null 2>&1 \
  || exit_fail "cargo rustc --emit=asm failed (lib, --features nato)"

sfile="$(python3 -c 'import glob, os, sys; fs = glob.glob(sys.argv[1]); print(max(fs, key=os.path.getmtime) if fs else "")' "$tdir/release/deps/chicago_tdd_tools-*.s")"
[ -n "$sfile" ] || exit_fail "no asm file emitted under $tdir/release/deps"

# Extract the kernel_step function body: from its label definition through
# .cfi_endproc (compiler-emitted .s text census — same codegen rendered as
# text, no object-file reader needed).
body="$(awk -v frag="$symbol_fragment" '
  $0 ~ "^[^ \\t].*" frag ".*:$" { in_fn = 1; print; next }
  in_fn { print; if ($0 ~ /\.cfi_endproc/) exit }
' "$sfile")"
[ -n "$body" ] || exit_fail "kernel_step symbol not found in $sfile"

host_arch="$(uname -m)"
case "$host_arch" in
  arm64|aarch64)
    arch_label="arm64"
    cond_re='^[[:space:]]*(b\.[a-z]{2}|cbz|cbnz|tbz|tbnz)[[:space:]]'
    uncond_re='^[[:space:]]*b[[:space:]]'
    ret_re='^[[:space:]]*ret[[:space:]]*$'
    ;;
  x86_64|amd64)
    arch_label="x86_64"
    # Every jcc mnemonic (j + cc) except jmp, plus loop*/jrcxz/jecxz.
    cond_re='^[[:space:]]*(j(a|ae|b|be|c|e|g|ge|l|le|na|nae|nb|nbe|nc|ne|ng|nge|nl|nle|no|np|ns|nz|o|p|pe|po|s|z)|loop|loope|loopne|loopz|loopnz|jrcxz|jecxz)[[:space:]]'
    uncond_re='^[[:space:]]*jmp[[:space:]]'
    ret_re='^[[:space:]]*retq?[[:space:]]*$'
    ;;
  *)
    exit_fail "unsupported host arch '$host_arch': no branch-mnemonic set for native census (supported: arm64/aarch64, x86_64)"
    ;;
esac

native_cond="$(printf '%s\n' "$body" | grep -cE "$cond_re" || true)"
case "$native_cond" in
  ''|*[!0-9]*) exit_fail "native census did not yield an integer count" ;;
esac
native_uncond="$(printf '%s\n' "$body" | grep -cE "$uncond_re" || true)"
native_ret="$(printf '%s\n' "$body" | grep -cE "$ret_re" || true)"
instr_total="$(printf '%s\n' "$body" | grep -cE '^[[:space:]]+[a-z][a-z0-9.]*' || true)"
case "$instr_total$native_uncond$native_ret" in
  *[!0-9]*) exit_fail "native census counters are not integers" ;;
esac
# A census over zero instructions (or a body with no return) counted nothing:
# a zero branch count from it is vacuous, not a pass.
[ "$instr_total" -gt 0 ] || exit_fail "native census counted zero instructions in kernel_step ($arch_label)"
[ "$native_ret" -gt 0 ] || exit_fail "native census found no return in kernel_step body ($arch_label): body extraction incomplete"

native_json="\"native\": {\"count\": $native_cond, \"bound\": 0}"

# ---------- status ----------
status=PASS
reason=''
if [ "$native_cond" -ne 0 ]; then
  status=FAIL
  reason="native tier: $native_cond conditional branches in kernel_step (bound 0)"
elif [ "$wasm_skip" -eq 1 ]; then
  status=SKIPPED
  reason='wasm tier skipped (typed skip_reason in receipt); native tier passed at 0'
fi

mkdir -p "$(dirname "$out")"
python3 - "$out" "$status" "$wasm_json" "$native_json" \
  "$native_uncond" "$native_ret" "$instr_total" "$sfile" "$reason" "$arch_label" <<'EOF'
import json, sys, datetime
out, status, wasm_json, native_json, nb, nr, ni, sfile, reason, arch = sys.argv[1:11]
tiers = {}
tiers["wasm"] = json.loads("{" + wasm_json + "}")["wasm"]
tiers["native"] = json.loads("{" + native_json + "}")["native"]
tiers["native"]["unconditional_b"] = int(nb)
tiers["native"]["ret"] = int(nr)
tiers["native"]["instruction_count"] = int(ni)
tiers["native"]["asm_source"] = sfile
tiers["native"]["tool"] = "compiler-emitted .s text census (" + arch + ")"
receipt = {
    "lane": "N06",
    "status": status,
    "audit": "branchless disassembly census (wasm + native tiers)",
    "assertion": "zero conditional branches in the state-execution path (kernel_step)",
    "tiers": tiers,
    "owned_files": [
        "src/nato/disasm.rs",
        "scripts/n06_disasm_audit.sh",
    ],
    "finished_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
}
if reason:
    receipt["reason"] = reason
# Hoist tier censuses to the top level (N06Receipt.wasm / .native).
for name in ("wasm", "native"):
    t = tiers.get(name)
    if isinstance(t, dict):
        receipt[name] = {k: t[k] for k in ("count", "bound", "skip_reason") if k in t}
if status == "SKIPPED":
    # Hoist the skipped tier's typed reason to the top level so the Rust
    # court (N06Receipt::accepted) sees a typed skip_reason.
    for tier in tiers.values():
        if isinstance(tier, dict) and tier.get("skip_reason"):
            receipt["skip_reason"] = tier["skip_reason"]
            break
open(out, "w").write(json.dumps(receipt, indent=2) + "\n")
print(json.dumps(receipt, indent=2))
EOF

case "$status" in
  PASS) echo "[n06] PASS: native conditional branches = $native_cond" ;;
  SKIPPED) echo "[n06] SKIPPED: $reason" ;;
  *) echo "[n06] FAIL: $reason" >&2; exit 1 ;;
esac
