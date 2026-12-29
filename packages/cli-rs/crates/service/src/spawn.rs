//! Starts a detached `opencode` service with closed stdin and stdout and a bounded stderr tail.

use std::ffi::OsString;
use std::io::Read;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// How much of a contender's stderr is kept (`stderrLimit`).
pub const STDERR_LIMIT: usize = 8 * 1024;

// A process the server started can inherit its stderr and keep it open after the server exits, so stderr may never
// close. Wait this long after exit for the last output, then stop waiting for EOF (`stderrDrain`).
const STDERR_DRAIN: Duration = Duration::from_millis(100);

// Set by the AppImage runtime for Desktop itself. Tools that inherit them can mistake Desktop's AppImage for their own.
const APPIMAGE_ENV: [&str; 4] = ["APPIMAGE", "APPDIR", "ARGV0", "OWD"];

// Process creation flags (`winbase.h`).
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A started service process.
#[derive(Clone)]
pub struct Contender {
    pub pid: u32,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// Set once the process has exited and stderr is closed or [`STDERR_DRAIN`] has passed.
    status: Option<ExitStatus>,
    stderr: Vec<u8>,
    released: bool,
}

impl Contender {
    /// Starts `command` (program first) with `env` added to the inherited environment, minus
    /// AppImage runtime variables. A variable with no value is removed, as `undefined` is in a Node
    /// `env`.
    pub fn spawn(command: &[OsString], env: &[(String, Option<String>)]) -> std::io::Result<Self> {
        let mut child = build_command(command, env)?.spawn()?;
        let mut stderr = child.stderr.take().expect("stderr is piped");
        let contender = Self { pid: child.id(), state: Arc::default() };
        let (state, reaped) = (contender.state.clone(), contender.state.clone());
        // Dropped at stderr's end, which wakes the reaper.
        let (eof, closed) = mpsc::channel::<()>();
        // One thread drains stderr. A detached thread keeps draining after release, so the service never blocks on a
        // full pipe.
        std::thread::spawn(move || {
            let _eof = eof;
            let mut buffer = [0; 4096];
            while let Ok(read) = stderr.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                let mut state = state.lock().unwrap();
                if !state.released {
                    state.stderr.extend_from_slice(&buffer[..read]);
                    let excess = state.stderr.len().saturating_sub(STDERR_LIMIT);
                    state.stderr.drain(..excess);
                }
            }
        });
        // Another reaps the process, then waits for the last of stderr.
        std::thread::spawn(move || {
            let status = child.wait();
            let _ = closed.recv_timeout(STDERR_DRAIN);
            reaped.lock().unwrap().status = Some(status.unwrap_or_else(|_| exit_failure()));
        });
        Ok(contender)
    }

    /// The exit status, once the process has exited and its stderr has closed or stopped being waited for.
    pub fn status(&self) -> Option<ExitStatus> {
        self.state.lock().unwrap().status
    }

    /// The stderr tail, trimmed.
    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.state.lock().unwrap().stderr).trim().to_owned()
    }

    /// Stops keeping stderr; it is still drained.
    pub fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.released = true;
        state.stderr = Vec::new();
    }
}

fn build_command(command: &[OsString], env: &[(String, Option<String>)]) -> std::io::Result<Command> {
    let (program, args) = command.split_first().ok_or_else(|| std::io::Error::other("Missing service command"))?;
    let mut process = Command::new(program);
    process.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    for name in APPIMAGE_ENV {
        process.env_remove(name);
    }
    for (name, value) in env {
        match value {
            Some(value) => process.env(name, value),
            None => process.env_remove(name),
        };
    }
    // `detached: true`: its own session, as libuv's `setsid`, so it has no controlling terminal and a terminal's
    // Ctrl+C does not reach it. The session is also a new process group. `process_group(0)` cannot come with it: std
    // calls `setpgid` before `pre_exec`, and `setsid` fails for a group leader.
    #[cfg(unix)]
    #[allow(unsafe_code)]
    // SAFETY: `setsid` is async-signal-safe and the only call between fork and exec.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut process, own_session);
    }
    // On Windows, give the service its own private windowless console and process group (matching Desktop's
    // trampoline). Omit DETACHED_PROCESS so unhidden children inherit the hidden console instead of flashing a
    // window, and so AttachConsole + CTRL_BREAK_EVENT still work; closing the parent terminal does not end it.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut process, CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    Ok(process)
}

/// Makes the child the leader of a new session and process group; run between fork and exec.
#[cfg(unix)]
pub(crate) fn own_session() -> std::io::Result<()> {
    rustix::process::setsid().map(drop).map_err(Into::into)
}

fn exit_failure() -> ExitStatus {
    #[cfg(unix)]
    return std::os::unix::process::ExitStatusExt::from_raw(1 << 8);
    #[cfg(not(unix))]
    return std::os::windows::process::ExitStatusExt::from_raw(1);
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_detached_contender_keeps_its_stderr_and_exit_code() {
        let command = ["cmd", "/d", "/c", "echo actionable failure 1>&2& exit /b 3"].map(OsString::from);
        let contender = Contender::spawn(&command, &[]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = contender.status() {
                break status;
            }
            assert!(Instant::now() < deadline, "contender did not finish");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(status.code(), Some(3));
        assert_eq!(contender.stderr(), "actionable failure");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sh(script: &str, env: &[(String, Option<String>)]) -> Contender {
        Contender::spawn(&["sh".into(), "-c".into(), script.into()], env).unwrap()
    }

    fn finished(contender: &Contender) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = contender.status() {
                return status;
            }
            assert!(Instant::now() < deadline, "contender did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn keeps_a_bounded_stderr_tail_and_the_exit_code() {
        let contender =
            sh("head -c 16384 /dev/zero | tr '\\0' x >&2; echo; echo 'actionable failure' >&2; exit 3", &[]);
        assert_eq!(finished(&contender).code(), Some(3));
        let stderr = contender.stderr();
        assert!(stderr.ends_with("actionable failure"), "{stderr}");
        assert!(stderr.len() <= STDERR_LIMIT);
    }

    // A process the service started inherits its stderr and outlives it: the exit and its message still arrive.
    #[test]
    fn reports_the_exit_while_a_descendant_keeps_stderr_open() {
        let contender = sh("sleep 30 & echo \"descendant $!\" >&2; echo 'storage denied' >&2; exit 17", &[]);
        let status = finished(&contender);
        let stderr = contender.stderr();
        let descendant = stderr.lines().find_map(|line| line.strip_prefix("descendant ")).map(str::to_owned);
        if let Some(pid) = &descendant {
            let _ = Command::new("kill").arg(pid).status();
        }
        assert_eq!(status.code(), Some(17));
        assert!(stderr.ends_with("storage denied"), "{stderr}");
        assert!(descendant.is_some(), "{stderr}");
    }

    #[test]
    fn adds_and_removes_environment_variables_in_its_own_group() {
        let contender = sh(
            "echo \"$OPENCODE_A-${HOME:-unset}\" >&2; ps -o pgid= -p $$ >&2",
            &[("OPENCODE_A".to_owned(), Some("set".to_owned())), ("HOME".to_owned(), None)],
        );
        assert!(finished(&contender).success());
        let stderr = contender.stderr();
        let mut lines = stderr.lines();
        assert_eq!(lines.next(), Some("set-unset"));
        assert_eq!(lines.next().map(str::trim), Some(contender.pid.to_string().as_str()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn starts_in_a_session_of_its_own() {
        let contender = sh("ps -o sid= -p $$ >&2", &[]);
        assert!(finished(&contender).success());
        assert_eq!(contender.stderr(), contender.pid.to_string());
    }

    #[test]
    fn strips_inherited_appimage_env_unless_explicitly_set() {
        let stripped = build_command(&["opencode".into()], &[]).unwrap();
        let envs: Vec<_> = stripped.get_envs().collect();
        for name in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
            assert!(envs.contains(&(name.as_ref(), None)), "missing removal for {name}: {envs:?}");
        }
        let explicit =
            build_command(&["opencode".into()], &[("APPIMAGE".to_owned(), Some("explicit".to_owned()))]).unwrap();
        let envs: Vec<_> = explicit.get_envs().collect();
        assert!(envs.contains(&("APPIMAGE".as_ref(), Some("explicit".as_ref()))), "{envs:?}");
        assert!(!envs.contains(&("APPIMAGE".as_ref(), None)), "{envs:?}");
    }

    #[test]
    fn a_missing_program_fails_to_spawn() {
        assert!(Contender::spawn(&["/nonexistent/opencode".into()], &[]).is_err());
        assert!(Contender::spawn(&[], &[]).is_err());
    }

    #[test]
    fn release_drops_the_tail() {
        let contender = sh("echo early >&2; sleep 0.2; echo late >&2", &[]);
        std::thread::sleep(Duration::from_millis(100));
        contender.release();
        finished(&contender);
        assert_eq!(contender.stderr(), "");
    }
}
