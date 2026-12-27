//! Runs `git clone` for the Add project dialog off the UI thread, with cancellation.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::add_project::Error;

#[derive(Debug, Default)]
struct ControlState {
    child: Option<Child>,
    cancelled: bool,
}

/// Kills an in-flight `git clone` when the dialog is cancelled or replaced.
#[derive(Debug, Default)]
pub struct CloneControl {
    inner: Mutex<ControlState>,
}

fn kill_tree(child: &mut Child) {
    let pid = child.id();
    #[cfg(unix)]
    {
        // The clone runs in its own process group, so this also stops git's remote helpers (ssh/https).
        let _ = Command::new("/bin/kill")
            .arg("-KILL")
            .arg(format!("-{pid}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .ok();
    }
    let _ = child.kill().ok();
}

impl CloneControl {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ControlState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn cancel(&self) {
        let mut state = self.lock();
        state.cancelled = true;
        if let Some(child) = state.child.as_mut() {
            kill_tree(child);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    fn attach(&self, mut child: Child) -> bool {
        let mut state = self.lock();
        if state.cancelled {
            drop(state);
            kill_tree(&mut child);
            let _ = child.wait().ok();
            return false;
        }
        state.child = Some(child);
        true
    }

    fn wait(&self) -> std::io::Result<Option<ExitStatus>> {
        loop {
            let mut state = self.lock();
            if state.cancelled
                && let Some(child) = state.child.as_mut()
            {
                kill_tree(child);
            }
            let polled = state.child.as_mut().map(|child| child.try_wait());
            match polled {
                Some(Ok(Some(status))) => {
                    state.child = None;
                    return Ok(Some(status));
                }
                Some(Ok(None)) => {}
                Some(Err(error)) => {
                    state.child = None;
                    return Err(error);
                }
                None => return Ok(None),
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn read_pipe(mut pipe: impl std::io::Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = pipe.read_to_end(&mut bytes).ok();
    bytes
}

/// Runs `git clone -- <url> <target>` off the UI thread. Destination existence is checked here
/// so a slow or unmounted folder never blocks the UI thread.
pub(crate) fn clone_repo(
    url: &str,
    target: &str,
    control: &CloneControl,
    env: Option<&BTreeMap<String, String>>,
) -> Result<(), Error> {
    let target_path = Path::new(target);
    let parent = target_path.parent().unwrap_or_else(|| Path::new(""));
    if parent.as_os_str().is_empty() || !parent.is_dir() {
        return Err(Error::DestinationNotFound);
    }
    let created = !target_path.exists();
    let mut cmd = Command::new("git");
    cmd.arg("clone").arg("--").arg(url).arg(target);
    if let Some(env) = env {
        cmd.envs(env);
    }
    // A GUI has no terminal to answer git's credential prompts; fail instead of hanging.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Error::GitNotFound,
        _ => Error::CloneFailed(e.to_string()),
    })?;
    let stderr = child.stderr.take().map(|pipe| std::thread::spawn(move || read_pipe(pipe)));
    let waited = if control.attach(child) { Some(control.wait()) } else { None };
    let stderr = stderr.and_then(|handle| handle.join().ok()).unwrap_or_default();
    if control.is_cancelled() {
        // shortcut: an existing empty target keeps partial output on cancel; only remove a folder
        // this clone created.
        if created {
            let _ = std::fs::remove_dir_all(target_path).ok();
        }
        return Err(Error::Cancelled);
    }
    let status = match waited {
        Some(Ok(Some(status))) => status,
        Some(Ok(None)) | None => return Err(Error::CloneFailed("git did not finish".into())),
        Some(Err(error)) => return Err(Error::CloneFailed(error.to_string())),
    };
    if status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&stderr);
    let lines = || stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let reason = lines()
        .clone()
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .or_else(|| lines().next());
    let message = reason.map_or_else(|| format!("git exited with {status}"), str::to_owned);
    Err(Error::CloneFailed(message))
}

