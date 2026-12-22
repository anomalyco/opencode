//! `opencode-rune-setup.exe`: OpenCode (Rune)'s Windows setup. One click installs the app for
//! the user, with no administrator, where the updater expects it (`win_install`):
//!
//! 1. Install (with "Create a desktop shortcut") on the first page.
//! 2. Copies of the app running from the install are asked to close.
//! 3. The embedded release archive (the `.tar.zst` the updater downloads) unpacks beside the install
//!    folder and takes its place with a rename, the way the updater swaps versions, so a failed
//!    install leaves the previous version as it was.
//! 4. The Start menu shortcut (and the desktop one), the Apps & features entry, the app's URL
//!    scheme (`opencode://` on stable) and the toasts' name and icon are
//!    registered (`win_install::register`).
//! 5. A process is made from the installed exe and ended before it runs, while the last page
//!    shows: Windows Defender's check of the new file is over before the person's own first
//!    start (`install::first_start`).
//! 6. "Launch OpenCode (Rune)" on the last page starts it.
//!
//! The browser engine isn't in the setup: the app downloads it in the background once it's idle
//! (`browser_pane::prefetch`), into the engine folder every OpenCode (Rune) build shares.
//!
//! ```text
//! opencode-rune-setup.exe [--silent | /S] [--desktop-shortcut] [--launch] [--dir <install folder>] [--log <file>]
//! ```
//!
//! `--silent` installs without a window, with the desktop shortcut and launch only when asked.
//! `--dir` installs somewhere else (a test's scratch folder); the updater and the uninstaller
//! follow the install wherever it is.
//!
//! Electron's updater can invoke this same setup: `--stage` unpacks and warms the next build
//! beside the running app (exit 2 leaves extraction for restart). `--updated` waits for Electron
//! to quit, installs silently and relaunches unless explicitly silent. `--force-run` requests
//! a relaunch even with `/S`. NSIS's trailing `/D=<install folder>` overrides the destination.
//!
//! Release builds are Authenticode-signed (the release workflow's `sign-windows` and
//! `sign-windows-setup`): the setup, and the install folder in its payload before it's archived.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "windows")]
mod install;
#[cfg(target_os = "windows")]
mod pages;

fn main() {
    #[cfg(target_os = "windows")]
    std::process::exit(install::run());
    #[cfg(not(target_os = "windows"))]
    eprintln!("opencode-rune-setup installs OpenCode (Rune) on Windows; other systems use their own packages.");
}
