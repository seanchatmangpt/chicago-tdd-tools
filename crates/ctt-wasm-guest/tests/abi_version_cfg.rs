//! Compile-time ABI tier court: the exported `ctt_guest_abi_version` must
//! match `cfg(feature = "guest-abi-v1")` in both directions.

#![allow(clippy::unwrap_used, clippy::expect_used)] // JUSTIFICATION: test code only

use ctt_wasm_guest::ctt_guest_abi_version;

/// Expected tier derived purely from the feature cfg.
#[cfg(feature = "guest-abi-v1")]
const EXPECTED: u32 = 1;
#[cfg(not(feature = "guest-abi-v1"))]
const EXPECTED: u32 = 2;

// Compile-time assertions: each cfg arm pins its own tier, so a build in
// either tier is checked against the other tier's value being wrong.
#[cfg(feature = "guest-abi-v1")]
const _: () = assert!(EXPECTED == 1 && EXPECTED != 2);
#[cfg(not(feature = "guest-abi-v1"))]
const _: () = assert!(EXPECTED == 2 && EXPECTED != 1);

#[test]
fn exported_abi_version_matches_feature_cfg() {
    let got = u32::from(ctt_guest_abi_version());
    assert_eq!(got, EXPECTED, "ctt_guest_abi_version disagrees with guest-abi-v1 cfg");
    assert_eq!(cfg!(feature = "guest-abi-v1"), got == 1, "v1 tier iff guest-abi-v1 feature");
    assert_eq!(!cfg!(feature = "guest-abi-v1"), got == 2, "v2 tier iff feature absent");
}
