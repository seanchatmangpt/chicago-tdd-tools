//! Real child-process LSP round trip: spawn the `chicago-tdd-lsp` binary, speak
//! Content-Length framed JSON-RPC over its stdio, and assert on the published diagnostics.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(30);

struct Session {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_frame<R: BufRead>(r: &mut R) -> Option<Value> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            len = v.trim().parse().ok();
        }
    }
    let mut buf = vec![0u8; len?];
    r.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

impl Session {
    fn start() -> Result<Self, String> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_chicago-tdd-lsp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn failed: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            while let Some(v) = read_frame(&mut r) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        let mut s = Self { child, stdin, rx };
        s.send(&json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"processId":null,"rootUri":null,"capabilities":{}}}))?;
        s.wait_for(|m| m.get("id") == Some(&json!(1)) && m.get("result").is_some())?;
        s.send(&json!({"jsonrpc":"2.0","method":"initialized","params":{}}))?;
        Ok(s)
    }

    fn send(&mut self, msg: &Value) -> Result<(), String> {
        let body = msg.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body)
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("write failed: {e}"))
    }

    fn wait_for(&self, pred: impl Fn(&Value) -> bool) -> Result<Value, String> {
        loop {
            let m = self
                .rx
                .recv_timeout(BUDGET)
                .map_err(|e| format!("no matching message within budget: {e}"))?;
            if pred(&m) {
                return Ok(m);
            }
        }
    }

    fn open(&mut self, uri: &str, text: &str) -> Result<(), String> {
        self.send(&json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{
            "textDocument":{"uri":uri,"languageId":"toml","version":1,"text":text}}}))
    }

    fn diagnostics_for(&self, uri: &str) -> Result<Vec<Value>, String> {
        let m = self.wait_for(|m| {
            m.get("method") == Some(&json!("textDocument/publishDiagnostics"))
                && m["params"]["uri"] == json!(uri)
        })?;
        // The lsp-max runtime layers its own `lsp-max-andon` diagnostics on top of this
        // server's; scope assertions to the diagnostics `chicago-tdd-lsp` itself publishes.
        Ok(m["params"]["diagnostics"]
            .as_array()
            .map(|all| {
                all.iter()
                    .filter(|d| d["source"] == json!("chicago-tdd-lsp"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }
}

#[test]
fn bad_dependency_publishes_ctdd_dev_001_then_close_clears() -> Result<(), String> {
    let mut s = Session::start()?;
    let uri = "file:///proj/Cargo.toml";
    s.open(uri, "[dependencies]\nchicago-tdd-tools = \"1\"\n")?;
    let diags = s.diagnostics_for(uri)?;
    assert_eq!(diags.len(), 1, "expected exactly one diagnostic: {diags:?}");
    assert_eq!(diags[0]["code"], json!("CTDD-DEV-001"));
    assert_eq!(diags[0]["range"]["start"]["line"], json!(1));
    assert_eq!(diags[0]["severity"], json!(1));

    s.send(&json!({"jsonrpc":"2.0","method":"textDocument/didClose",
        "params":{"textDocument":{"uri":uri}}}))?;
    assert!(s.diagnostics_for(uri)?.is_empty(), "close must clear diagnostics");
    Ok(())
}

#[test]
fn dev_dependency_publishes_no_diagnostics() -> Result<(), String> {
    let mut s = Session::start()?;
    let uri = "file:///ok/Cargo.toml";
    s.open(uri, "[dev-dependencies]\nchicago-tdd-tools = \"1\"\n")?;
    assert!(s.diagnostics_for(uri)?.is_empty());
    Ok(())
}

#[test]
fn change_from_bad_to_good_clears_diagnostic() -> Result<(), String> {
    let mut s = Session::start()?;
    let uri = "file:///chg/Cargo.toml";
    s.open(uri, "[dependencies]\nchicago-tdd-tools = \"1\"\n")?;
    assert_eq!(s.diagnostics_for(uri)?.len(), 1);
    s.send(&json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{
        "textDocument":{"uri":uri,"version":2},
        "contentChanges":[{"text":"[dev-dependencies]\nchicago-tdd-tools = \"1\"\n"}]}}))?;
    assert!(s.diagnostics_for(uri)?.is_empty());
    Ok(())
}
