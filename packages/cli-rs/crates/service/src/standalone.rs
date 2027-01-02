//! A private server holds a stdin lease: EOF ends the server even if its client is killed.

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

use crate::probe::Endpoint;
#[cfg(unix)]
use crate::stop::{self, Signal};

/// How long the server gets to shut down before it is killed (`STOP_TIMEOUT`).
const FORCE_KILL_AFTER: Duration = Duration::from_secs(3);

/// Poll interval while `Drop` waits for a ready server to exit after its stdin lease closes.
const DROP_POLL: Duration = Duration::from_millis(20);

/// How long `start` waits for the server's ready line before giving up (`readyTimeout`).
const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// A running standalone server. Dropping it ends the lease and lets it shut down before killing it.
#[derive(Debug)]
pub struct Server {
    pub endpoint: Endpoint,
    pub pid: u32,
    child: Child,
    lease: Option<ChildStdin>,
    ready: bool,
}

impl PartialEq for Server {
    fn eq(&self, other: &Self) -> bool {
        self.pid == other.pid
    }
}

impl Eq for Server {}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(pub String);

/// Starts `command` (program first, `TsCommand::standalone`) in `cwd` and waits for its ready line.
pub async fn start(command: &[OsString], cwd: &Path, print_logs: bool) -> Result<Server, Error> {
    let (program, args) =
        command.split_first().ok_or_else(|| Error("Failed to resolve standalone server command".to_owned()))?;
    let password = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let mut command = Command::new(program);
    // `detached: true`: its own session (PGID == PID), as libuv's `setsid`, so it has no controlling terminal and
    // Ctrl+Z, which stops this client's group, leaves it running. It still ends with its lease, and `shutdown` signals
    // its process group if it hangs.
    #[cfg(unix)]
    #[allow(unsafe_code)]
    // SAFETY: `setsid` is async-signal-safe and the only call between fork and exec.
    unsafe {
        command.pre_exec(crate::spawn::own_session);
    }
    // On Windows it shares the console, as `detached: false` does. libuv's `windowsHide` adds `CREATE_NO_WINDOW` only
    // when the child inherits no stdio.
    #[cfg(windows)]
    if !print_logs {
        command.creation_flags(crate::spawn::CREATE_NO_WINDOW);
    }
    let failed = |error: std::io::Error| {
        Error(format!("Failed to start standalone server: {}: {error}", program.to_string_lossy()))
    };
    let (stdout_read, stdout_write) = std::io::pipe().map_err(failed)?;
    let mut child = command
        .args(args)
        .current_dir(cwd)
        // An explicit entry wins over anything inherited, so an exported OPENCODE_PASSWORD cannot
        // shadow the lease credential.
        .env("OPENCODE_PASSWORD", &password)
        .stdin(Stdio::piped())
        .stdout(stdout_write)
        .stderr(if print_logs { Stdio::inherit() } else { Stdio::null() })
        .spawn()
        .map_err(failed)?;
    // Close the parent's copy of the write end so the reader sees EOF when the server exits.
    drop(command);
    let pid = child.id().unwrap_or_default();
    let lease = child.stdin.take();
    let mut server = Server { endpoint: Endpoint::new(String::new(), Some(password)), pid, child, lease, ready: false };
    let (ready_tx, ready_rx) = oneshot::channel();
    // Drain stdout on a plain OS thread so later writes neither hit EPIPE nor stall shutdown while `Drop` blocks a
    // `current_thread` runtime (or after the runtime stops).
    std::thread::Builder::new()
        .name("opencode-standalone-stdout".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout_read);
            let mut line = String::new();
            let first = match reader.read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => {
                    if line.ends_with('\n') {
                        line.pop();
                        if line.ends_with('\r') {
                            line.pop();
                        }
                    }
                    Some(line)
                }
            };
            let _ = ready_tx.send(first);
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        })
        .map_err(failed)?;
    // A child that stalls without exiting would otherwise leave the caller waiting forever.
    let Ok(ready) = tokio::time::timeout(READY_TIMEOUT, ready_rx).await else {
        server.terminate().await;
        return Err(Error(
            "Standalone server did not report readiness within 1m; set OPENCODE_PRINT_LOGS=1 to see its logs"
                .to_owned(),
        ));
    };
    // An early return drops `server`, which ends the lease and stops the child.
    let Some(ready) = ready.ok().flatten() else {
        return Err(Error("Standalone server exited before reporting readiness".to_owned()));
    };
    server.endpoint.url = serde_json::from_str::<serde_json::Value>(&ready)
        .ok()
        .and_then(|value| value.get("url")?.as_str().map(str::to_owned))
        .ok_or_else(|| Error(format!("Invalid standalone server ready line: {ready}")))?;
    server.ready = true;
    Ok(server)
}

impl Server {
    /// Waits until the server exits on its own (`endpoint.exited`).
    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    /// Ends the lease and lets the server shut down by itself, so it can save an OAuth token it is refreshing.
    /// Signaling it instead kills it at once on Windows. After 3 s its process group is killed (`SIGKILL` on Unix;
    /// `taskkill /T /F` on Windows), which also ends a wrapped server and the LSP and MCP servers it started.
    pub async fn shutdown(mut self) {
        self.lease.take();
        self.wait_or_kill().await;
    }

    /// Stops a server that never reported readiness: signals its process group at once, then kills it after 3 s.
    async fn terminate(mut self) {
        self.lease.take();
        #[cfg(unix)]
        stop::signal_group(self.pid, Signal::Term);
        #[cfg(windows)]
        self.kill_tree().await;
        self.wait_or_kill().await;
    }

    async fn wait_or_kill(&mut self) {
        if tokio::time::timeout(FORCE_KILL_AFTER, self.child.wait()).await.is_err() {
            #[cfg(unix)]
            stop::signal_group(self.pid, Signal::Kill);
            #[cfg(windows)]
            self.kill_tree().await;
            let _ = self.child.kill().await;
        }
    }

    /// TS's `killGroup` on Windows, `taskkill /pid <pid> /T /F`; when that fails, the server alone (`killOne`).
    #[cfg(windows)]
    async fn kill_tree(&mut self) {
        let status = Command::from(taskkill(self.pid)).status().await;
        if !status.is_ok_and(|status| status.success()) {
            let _ = self.child.start_kill();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.lease.take();
        if self.ready {
            // Callers dropping a standalone `Connection` cannot await `shutdown`; let the server exit on stdin EOF
            // before killing it (on Windows, `taskkill /T /F` would kill it at once).
            let deadline = std::time::Instant::now() + FORCE_KILL_AFTER;
            while matches!(self.child.try_wait(), Ok(None)) {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::sleep(remaining.min(DROP_POLL));
            }
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            #[cfg(unix)]
            stop::signal_group(self.pid, if self.ready { Signal::Kill } else { Signal::Term });
            // Not waited for: a drop cannot await, and the tree ends either way.
            #[cfg(windows)]
            if taskkill(self.pid).spawn().is_err() {
                let _ = self.child.start_kill();
            }
        }
    }
}

#[cfg(windows)]
fn taskkill(pid: u32) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("taskkill");
    command
        .args(["/pid", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(crate::spawn::CREATE_NO_WINDOW);
    command
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    // The PID of the `ping` that process `parent` started, once it runs. Other tests run `ping` too, so it is found
    // by its parent.
    fn child_ping(parent: u32) -> Option<u32> {
        let script = format!(
            "Get-CimInstance Win32_Process | Where-Object {{ $_.ParentProcessId -eq {parent} -and $_.Name -eq 'ping.exe' }} | ForEach-Object ProcessId"
        );
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }

    #[tokio::test]
    async fn shutdown_ends_the_server_and_its_children() {
        // `ping` waits a second between echoes; `timeout` needs a console on stdin.
        let script = "Write-Output '{\"url\":\"http://127.0.0.1:1\"}'; ping -n 60 127.0.0.1 | Out-Null";
        let command = ["powershell", "-NoProfile", "-NonInteractive", "-Command", script].map(OsString::from);
        let server = start(&command, &std::env::temp_dir(), false).await.unwrap();
        assert_eq!(server.endpoint.url, "http://127.0.0.1:1");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let ping = loop {
            if let Some(ping) = child_ping(server.pid) {
                break ping;
            }
            assert!(std::time::Instant::now() < deadline, "the server's ping did not start");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let started = std::time::Instant::now();
        server.shutdown().await;
        let elapsed = started.elapsed();
        assert!(elapsed >= FORCE_KILL_AFTER, "shutdown killed the server before its grace period ({elapsed:?})");
        assert!(elapsed < Duration::from_secs(30), "taskkill did not end the server in time ({elapsed:?})");
        // `TerminateProcess` returns before the process has exited.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while opencode_util::win::process_alive(ping) {
            assert!(std::time::Instant::now() < deadline, "the server's child survived");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
