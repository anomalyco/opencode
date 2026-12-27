//! macOS `Install CLI…` app-menu action: links `/usr/local/bin/opencode` (with native macOS
//! privilege escalation via `osascript` when needed, falling back to `~/.opencode/bin/opencode`
//! if admin elevation is unavailable) to the app bundle's `Contents/Resources/opencode-cli`.

#[cfg(not(target_os = "macos"))]
mod stub {
    use opencode_kernel::Slot;

    use crate::App;

    #[derive(Default)]
    pub(crate) struct InstallCli;

    pub(crate) static INSTALL_CLI: Slot<InstallCli> = Slot::new();

    pub(crate) fn poll(_: &mut App) -> bool {
        false
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl App {
        pub(crate) fn install_cli(&mut self) {}
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) use stub::{INSTALL_CLI, poll};

#[cfg(target_os = "macos")]
mod macos {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::mpsc::{self, TryRecvError};

    use opencode_i18n::t;
    use opencode_kernel::Slot;

    use crate::App;
    use crate::status_toast;

    const SYSTEM_TARGET: &str = "/usr/local/bin/opencode";

    /// Per-window CLI installer state slot.
    pub(crate) static INSTALL_CLI: Slot<InstallCli> = Slot::new();

    #[derive(Default)]
    pub(crate) struct InstallCli {
        next_attempt: u64,
        phase: Phase,
    }

    #[derive(Default)]
    enum Phase {
        #[default]
        Idle,
        Installing {
            attempt: u64,
            rx: mpsc::Receiver<Outcome>,
        },
    }

    enum InstallResult {
        Installed(PathBuf),
        Cancelled,
        Failed(String),
    }

    struct Outcome {
        attempt: u64,
        result: InstallResult,
    }

    #[cold]
    #[inline(never)]
    fn worker_stopped() -> String {
        "The CLI installer stopped unexpectedly.".to_owned()
    }

    impl App {
        /// Installs the bundled `opencode-cli` binary onto `PATH` off the UI thread and reports
        /// completion or errors via status toasts.
        pub(crate) fn install_cli(&mut self) {
            let attempt = {
                let slot = self.kernel.slots.get_mut(&INSTALL_CLI);
                if matches!(slot.phase, Phase::Installing { .. }) {
                    return;
                }
                slot.next_attempt = slot.next_attempt.wrapping_add(1);
                slot.next_attempt
            };
            let waker = (*self.waker).clone();
            let (tx, rx) = mpsc::channel();
            let spawn = std::thread::Builder::new().name("install-cli".into()).spawn(move || {
                let result = install_bundled_cli();
                drop(tx.send(Outcome { attempt, result }));
                if let Some(waker) = waker {
                    waker();
                }
            });
            match spawn {
                Ok(_) => {
                    self.kernel.slots.get_mut(&INSTALL_CLI).phase = Phase::Installing { attempt, rx };
                }
                Err(err) => {
                    let error = status_toast::plain(&err.to_string());
                    status_toast::fail(
                        self,
                        t!("desktop.cli.failed.title"),
                        t!("desktop.cli.failed.message", error = error),
                    );
                }
            }
        }
    }

    /// Polls an in-flight macOS CLI installation; does zero work while idle.
    pub(crate) fn poll(s: &mut App) -> bool {
        let result = {
            let slot = s.kernel.slots.untracked(&INSTALL_CLI);
            let Phase::Installing { attempt, rx } = &slot.phase else {
                return false;
            };
            match rx.try_recv() {
                Ok(outcome) if outcome.attempt == *attempt => outcome.result,
                Ok(_) => return false,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => InstallResult::Failed(worker_stopped()),
            }
        };
        s.kernel.slots.get_mut(&INSTALL_CLI).phase = Phase::Idle;
        match result {
            InstallResult::Installed(path) => {
                let path_str = path.display().to_string();
                status_toast::succeed(
                    s,
                    t!("desktop.cli.installed.title"),
                    t!("desktop.cli.installed.message", path = path_str),
                );
            }
            InstallResult::Cancelled => {}
            InstallResult::Failed(why) => {
                let error = status_toast::plain(&why);
                status_toast::fail(
                    s,
                    t!("desktop.cli.failed.title"),
                    t!("desktop.cli.failed.message", error = error),
                );
            }
        }
        true
    }

    fn install_bundled_cli() -> InstallResult {
        if crate::headless() || crate::dirs::rooted() {
            return InstallResult::Failed("CLI installation is unavailable in headless mode.".into());
        }
        let Some(source) = find_bundled_cli() else {
            return InstallResult::Failed(
                "Bundled opencode-cli was not found in this build. Install from a packaged macOS app bundle."
                    .into(),
            );
        };
        let Some(source_str) = source.to_str() else {
            return InstallResult::Failed("Bundled opencode-cli path is not valid UTF-8.".into());
        };
        if source_str.contains(['\0', '\r', '\n']) {
            return InstallResult::Failed("Bundled opencode-cli path contains invalid characters.".into());
        }
        let target = Path::new(SYSTEM_TARGET);
        if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_dir()) {
            return InstallResult::Failed(format!("{} is a directory", target.display()));
        }
        match install_symlink_direct(&source, target) {
            Ok(()) => InstallResult::Installed(target.to_path_buf()),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                match install_via_osascript(source_str, target) {
                    InstallResult::Installed(path) => InstallResult::Installed(path),
                    InstallResult::Cancelled => InstallResult::Cancelled,
                    InstallResult::Failed(osascript_err) => match install_user_fallback(&source) {
                        Ok(user_path) => InstallResult::Installed(user_path),
                        Err(_) => InstallResult::Failed(osascript_err),
                    },
                }
            }
            Err(err) => match install_user_fallback(&source) {
                Ok(user_path) => InstallResult::Installed(user_path),
                Err(_) => InstallResult::Failed(err.to_string()),
            },
        }
    }

    fn find_bundled_cli() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
        let candidate = exe.parent()?.parent()?.join("Resources").join("opencode-cli");
        let meta = std::fs::metadata(&candidate).ok()?;
        if !meta.is_file() || (meta.permissions().mode() & 0o111 == 0) {
            return None;
        }
        Some(std::fs::canonicalize(&candidate).unwrap_or(candidate))
    }

    fn install_symlink_direct(source: &Path, target: &Path) -> std::io::Result<()> {
        let dir = target.parent().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "Missing target parent directory")
        })?;
        std::fs::create_dir_all(dir)?;
        if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_dir()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} is a directory", target.display()),
            ));
        }
        let tmp = dir.join(format!(".opencode-install-{}.tmp", std::process::id()));
        drop(std::fs::remove_file(&tmp));
        symlink(source, &tmp)?;
        if let Err(err) = std::fs::rename(&tmp, target) {
            drop(std::fs::remove_file(&tmp));
            return Err(err);
        }
        Ok(())
    }

    fn install_via_osascript(source: &str, target: &Path) -> InstallResult {
        let Some(target_str) = target.to_str() else {
            return InstallResult::Failed("Invalid install target path.".into());
        };
        let Some(dir_str) = target.parent().and_then(Path::to_str) else {
            return InstallResult::Failed("Invalid install target directory.".into());
        };
        // Pass paths via argv and quote them with AppleScript's built-in `quoted form of` so
        // no user or bundle path is ever interpolated into script source. Stage the symlink inside
        // a private `0700` staging directory in the target's parent directory (cleaned up via
        // `EXIT` trap) so no temporary name is ever unreserved in a shared writable directory, then
        // atomically rename it into place.
        const SCRIPT: &str = r#"on run argv
  set src to quoted form of (item 1 of argv)
  set dst to quoted form of (item 2 of argv)
  set dir to quoted form of (item 3 of argv)
  do shell script "src=" & src & "; dest=" & dst & "; dest_dir=" & dir & "; mkdir -p -- \"$dest_dir\" && [ ! -d \"$dest\" ] && tmp_dir=\"$(mktemp -d \"${dest_dir}/.opencode-cli.XXXXXX\")\" && trap 'rm -rf -- \"$tmp_dir\"' EXIT && chmod -- 700 \"$tmp_dir\" && ln -s -- \"$src\" \"$tmp_dir/opencode\" && mv -f -- \"$tmp_dir/opencode\" \"$dest\"" with administrator privileges
end run"#;
        let out = Command::new("/usr/bin/osascript")
            .args(["-e", SCRIPT, "--", source, target_str, dir_str])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        match out {
            Ok(output) if output.status.success() => InstallResult::Installed(target.to_path_buf()),
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                if stderr.contains("(-128)") || stderr.contains("User canceled") {
                    InstallResult::Cancelled
                } else if stderr.is_empty() {
                    InstallResult::Failed(format!("osascript exited with {}", output.status))
                } else {
                    InstallResult::Failed(stderr)
                }
            }
            Err(err) => InstallResult::Failed(err.to_string()),
        }
    }

    fn install_user_fallback(source: &Path) -> std::io::Result<PathBuf> {
        let home = rune::dirs::home_from(|k| std::env::var_os(k)).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "Home directory unavailable")
        })?;
        let target = home.join(".opencode").join("bin").join("opencode");
        install_symlink_direct(source, &target)?;
        Ok(target)
    }
}

#[cfg(target_os = "macos")]
pub(crate) use macos::{INSTALL_CLI, poll};
