//! Child-process transport helpers.
//!
//! Thin wrappers around `rmcp`'s `TokioChildProcess` used by `McpServerHarness`.

use std::time::Duration;

use rmcp::transport::child_process::TokioChildProcess;
use rmcp::{serve_client, service::RunningService, RoleClient};

use crate::error::McpTestError;

/// Spawn `cmd` as a child process and return a connected rmcp client service.
///
/// The child's stdin and stdout are piped, and the MCP `initialize` handshake IS
/// performed here: `serve_client` sends `initialize`, awaits the reply, and sends
/// `notifications/initialized` before returning. The returned service is ready for
/// requests; callers must not re-initialize it.
///
/// # Errors
///
/// Returns [`McpTestError::Io`] if the process cannot be spawned,
/// [`McpTestError::Rmcp`] if the rmcp layer fails, or
/// [`McpTestError::Timeout`] if `spawn_timeout` elapses before the service is ready.
pub async fn connect_child(
    cmd: tokio::process::Command,
    spawn_timeout: Duration,
) -> Result<RunningService<RoleClient, ()>, McpTestError> {
    let transport = TokioChildProcess::new(cmd).map_err(McpTestError::Io)?;
    let client = tokio::time::timeout(spawn_timeout, serve_client((), transport))
        .await
        .map_err(|_| McpTestError::Timeout(spawn_timeout))?
        .map_err(|e| McpTestError::Rmcp(e.to_string()))?;
    Ok(client)
}
