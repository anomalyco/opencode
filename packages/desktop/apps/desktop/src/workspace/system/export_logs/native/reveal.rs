//! Shows the finished archive selected in the system's file manager.

use std::path::Path;

/// Shows `file` selected in the system's file manager (`shell.showItemInFolder`).
pub(super) fn reveal(file: &Path) {
    let path_str = file.to_string_lossy();
    if harness_log::record("reveal", &[("path", &path_str)]) {
        return;
    }
    if crate::headless() || crate::dirs::rooted() {
        eprintln!("export logs: wrote {}", file.display());
        return;
    }
    if let Err(e) = harness_log::reveal(&path_str) {
        eprintln!("export logs: shell reveal failed ({e}), trying fallback");
        reveal_fallback(file);
    }
}

/// Fallback reveal when `harness_log::reveal` declines a redirected/junction Downloads path.
fn reveal_fallback(file: &Path) {
    #[cfg(target_os = "windows")]
    let spawned = {
        use std::os::windows::process::CommandExt;
        let s = file.to_string_lossy();
        if s.contains(['"', '\0', '\r', '\n']) {
            eprintln!("export logs: reveal fallback refused unsafe path");
            return;
        }
        // Explorer requires `/select,"<path>"` (quotes after the comma); `Command::arg` would
        // quote the entire token as `"/select,<path>"` and fail whenever `<path>` has spaces.
        std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{s}\"")).spawn()
    };
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("/usr/bin/open").args(["-R", "--"]).arg(file).spawn();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let spawned = std::process::Command::new("xdg-open").arg(file.parent().unwrap_or(file)).spawn();
    if let Err(e) = spawned {
        eprintln!("export logs: reveal: {e}");
    }
}