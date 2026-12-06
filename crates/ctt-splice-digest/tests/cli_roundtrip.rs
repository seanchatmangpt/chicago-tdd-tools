//! End-to-end CLI courts: the real `ctt-splice-digest` binary spliced and
//! verified against real files on disk. Final state (exit code, stdout JSON,
//! artifact bytes) is the only thing asserted.

#![allow(clippy::unwrap_used)] // JUSTIFICATION: test code only

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const MARKER: &[u8; 8] = b"CTTDIGv1";
const SLOT_LEN: usize = 32;

/// Minimal wasm: header + one data section with one active segment whose
/// payload is `[0x11 x4] MARKER [0 x 32] [0x22 x4]`.
fn marker_wasm() -> Vec<u8> {
    let mut payload = vec![0x11u8; 4];
    payload.extend_from_slice(MARKER);
    payload.extend_from_slice(&[0u8; SLOT_LEN]);
    payload.extend_from_slice(&[0x22u8; 4]);

    let mut data = vec![0x01, 0x00, 0x41, 0x00, 0x0b, u8::try_from(payload.len()).unwrap()];
    data.extend_from_slice(&payload);

    let mut wasm = b"\0asm".to_vec();
    wasm.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
    wasm.push(11);
    wasm.push(u8::try_from(data.len()).unwrap());
    wasm.extend_from_slice(&data);
    wasm
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("ctt-splice-cli-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ctt-splice-digest"))
        .args(args)
        .output()
        .unwrap()
}

fn digest_of(out: &Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let key = "\"digest_hex\":\"";
    let start = stdout.find(key).unwrap() + key.len();
    stdout[start..start + 64].to_string()
}

#[test]
fn cli_splice_then_verify_roundtrip_and_tamper_refused() {
    let scratch = Scratch::new("roundtrip");
    let path = scratch.file("guest.wasm");
    let original = marker_wasm();
    fs::write(&path, &original).unwrap();
    let p = path.to_str().unwrap();

    // Unspliced artifact: verify refuses.
    assert!(!run(&["--verify", p]).status.success());

    let spliced = run(&[p]);
    assert!(
        spliced.status.success(),
        "splice failed: {}",
        String::from_utf8_lossy(&spliced.stderr)
    );
    let digest = digest_of(&spliced);
    assert_ne!(digest, "0".repeat(64));

    let on_disk = fs::read(&path).unwrap();
    assert_eq!(on_disk.len(), original.len(), "splice must be length-preserving");
    assert_ne!(on_disk, original, "slot must be filled");

    let verified = run(&["--verify", p]);
    assert!(verified.status.success());
    assert_eq!(digest_of(&verified), digest);

    // Tamper with a byte outside the slot: verify must refuse.
    let mut bad = on_disk;
    let last = bad.len() - 1;
    bad[last] ^= 0xff;
    fs::write(&path, &bad).unwrap();
    assert!(!run(&["--verify", p]).status.success());
}

#[test]
fn cli_refuses_bad_usage_missing_file_and_non_wasm() {
    let scratch = Scratch::new("refusals");
    assert!(!run(&[]).status.success());

    let missing = scratch.file("absent.wasm");
    assert!(!run(&[missing.to_str().unwrap()]).status.success());

    let junk = scratch.file("junk.wasm");
    fs::write(&junk, b"definitely not wasm").unwrap();
    let out = run(&[junk.to_str().unwrap()]);
    assert!(!out.status.success());
    assert_eq!(fs::read(&junk).unwrap(), b"definitely not wasm", "refusal must not modify input");
}
