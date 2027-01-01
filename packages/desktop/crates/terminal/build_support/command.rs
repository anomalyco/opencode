use std::io::Read;
use std::process::{Command, Output, Stdio};

use super::{Duration, Instant};

/// Runs `cmd` while draining stdout/stderr on helper threads so pipes never stall, killing the
/// child process if it exceeds `timeout`.
pub fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
    label: &str,
) -> Result<Output, String> {
    let started = Instant::now();
    let deadline = started + timeout;
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("terminal build: failed to spawn {label} ({e})"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            pipe.read_to_end(&mut buf).ok();
        }
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            pipe.read_to_end(&mut buf).ok();
        }
        buf
    });

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    child.kill().ok();
                    child.wait().ok();
                    return Err(format!(
                        "terminal build: {label} timed out after {:.1}s (limit {}s)",
                        started.elapsed().as_secs_f64(),
                        timeout.as_secs()
                    ));
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(25).min(rem));
            }
            Err(e) => {
                child.kill().ok();
                child.wait().ok();
                return Err(format!("terminal build: failed waiting on {label} ({e})"));
            }
        }
    };

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}
