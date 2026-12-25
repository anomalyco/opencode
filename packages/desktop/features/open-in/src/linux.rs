//! Linux: finding and starting the apps Open in lists (`code`, `cursor`, `zed`/`zeditor`,
//! `antigravity`, terminals, `ghostty`, `android-studio`, `subl`), plus `xdg-open` for folders.
//!
//! Apps are found by checking executable files across `PATH`, standard user/system/Snap bin
//! folders (`~/.local/bin`, `/usr/local/bin`, `/usr/bin`, `/snap/bin`), fixed install paths, and
//! Flatpak exported wrapper binaries (`~/.local/share/flatpak/exports/bin`,
//! `/var/lib/flatpak/exports/bin`) — with pure filesystem metadata checks and zero subprocesses.
//! Launches spawn detached with null stdio and a background reaper thread so short-lived wrappers
//! never turn into zombies and long-lived editors or terminals never block the UI.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{APPS, Launcher};

/// Known Linux terminal emulators checked in preference order when resolving `"terminal"`.
const TERMINALS: &[&str] = &[
    "gnome-terminal",
    "konsole",
    "ptyxis",
    "alacritty",
    "kitty",
    "wezterm",
    "xfce4-terminal",
    "foot",
    "tilix",
    "x-terminal-emulator",
];

struct LinuxSpec {
    commands: &'static [&'static str],
    fixed: &'static [&'static str],
    flatpak: &'static [&'static str],
}

fn spec_for(app: &str) -> Option<LinuxSpec> {
    Some(match app {
        "code" => LinuxSpec {
            commands: &["code", "code-insiders", "codium"],
            fixed: &["/usr/share/code/bin/code", "/opt/visual-studio-code/bin/code"],
            flatpak: &["com.visualstudio.code", "com.visualstudio.code-insiders", "com.vscodium.codium"],
        },
        "cursor" => LinuxSpec {
            commands: &["cursor"],
            fixed: &["/opt/Cursor/cursor", "/usr/share/cursor/bin/cursor"],
            flatpak: &[],
        },
        "zed" => LinuxSpec {
            commands: &["zed", "zeditor"],
            fixed: &[],
            flatpak: &["dev.zed.Zed"],
        },
        "antigravity" => LinuxSpec {
            commands: &["antigravity"],
            fixed: &[],
            flatpak: &[],
        },
        "ghostty" => LinuxSpec {
            commands: &["ghostty"],
            fixed: &[],
            flatpak: &["com.mitchellh.ghostty"],
        },
        "android-studio" => LinuxSpec {
            commands: &["android-studio", "studio", "studio.sh"],
            fixed: &["/opt/android-studio/bin/studio.sh", "/usr/local/android-studio/bin/studio.sh"],
            flatpak: &["com.google.AndroidStudio"],
        },
        "idea" => LinuxSpec {
            commands: &["idea", "idea.sh", "intellij-idea"],
            fixed: &[],
            flatpak: &["com.jetbrains.IntelliJ-IDEA-Ultimate"],
        },
        "pycharm" => LinuxSpec {
            commands: &["pycharm", "pycharm.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.PyCharm-Professional"],
        },
        "webstorm" => LinuxSpec {
            commands: &["webstorm", "webstorm.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.WebStorm"],
        },
        "phpstorm" => LinuxSpec {
            commands: &["phpstorm", "phpstorm.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.PhpStorm"],
        },
        "goland" => LinuxSpec {
            commands: &["goland", "goland.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.GoLand"],
        },
        "rustrover" => LinuxSpec {
            commands: &["rustrover", "rustrover.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.RustRover"],
        },
        "clion" => LinuxSpec {
            commands: &["clion", "clion.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.CLion"],
        },
        "rider" => LinuxSpec {
            commands: &["rider", "rider.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.Rider"],
        },
        "rubymine" => LinuxSpec {
            commands: &["rubymine", "rubymine.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.RubyMine"],
        },
        "datagrip" => LinuxSpec {
            commands: &["datagrip", "datagrip.sh"],
            fixed: &[],
            flatpak: &["com.jetbrains.DataGrip"],
        },
        "dataspell" => LinuxSpec {
            commands: &["dataspell", "dataspell.sh"],
            fixed: &[],
            flatpak: &[],
        },
        "subl" => LinuxSpec {
            commands: &["subl", "sublime_text"],
            fixed: &["/opt/sublime_text/sublime_text"],
            flatpak: &["com.sublimetext.four", "com.sublimetext.three"],
        },
        _ => return None,
    })
}

#[derive(Default)]
pub struct Linux;

impl Launcher for Linux {
    fn installed(&self, apps: &[&'static str]) -> Vec<&'static str> {
        let search = search_dirs();
        let flatpaks = flatpak_dirs();
        apps.iter()
            .copied()
            .filter(|app| resolve_in(app, &search, &flatpaks).is_some())
            .collect()
    }

    fn open(&self, path: &str, root: Option<&str>, app: Option<&str>) -> Result<(), String> {
        let verified = browser_policy::verify_local_path(path).map_err(|e| e.to_string())?;
        let dir = if verified.is_dir {
            PathBuf::from(&verified.path)
        } else {
            Path::new(&verified.path)
                .parent()
                .unwrap_or_else(|| Path::new(&verified.path))
                .to_path_buf()
        };
        match app {
            None => {
                // Only open a verified local directory directly in the file manager; files fall
                // back to safe reveal (opening their parent folder, never executing `.desktop`
                // files or scripts via `xdg-open`).
                if !verified.is_dir {
                    return self.reveal(&verified.path);
                }
                if harness_log::record("openIn", &[("path", &verified.path)]) {
                    return Ok(());
                }
                if rune::is_headless() {
                    return Ok(());
                }
                start(Command::new("xdg-open").arg(&verified.path))
            }
            Some(app) => {
                if !APPS.iter().any(|a| a.open_with == app) {
                    return Err("Unknown external application".into());
                }
                let exe = resolve(app).ok_or_else(|| format!("{app} isn't installed"))?;
                let root = crate::verified_root(root, &verified.path);
                if crate::record_open(&verified.path, root.as_deref(), app) {
                    return Ok(());
                }
                if rune::is_headless() {
                    return Ok(());
                }
                if matches!(app, "terminal" | "ghostty") {
                    return launch_terminal(&exe, &dir);
                }
                // `verified.path` and `root` are canonical absolute (begin with `/`, never `-`).
                start(Command::new(&exe).args(root.as_deref()).arg(&verified.path).current_dir(&dir))
            }
        }
    }

    fn reveal(&self, path: &str) -> Result<(), String> {
        let verified = browser_policy::verify_local_path(path).map_err(|e| e.to_string())?;
        if harness_log::record("reveal", &[("path", &verified.path)]) {
            return Ok(());
        }
        if rune::is_headless() {
            return Ok(());
        }
        harness_log::reveal(&verified.path).map(|_| ()).map_err(|e| e.to_string())
    }
}

/// Starts `cmd` detached with null stdio and reaps it in a background thread so launcher wrappers
/// (`code`, `subl`, `xdg-open`) never leave zombie processes behind.
fn start(cmd: &mut Command) -> Result<(), String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if child.try_wait().ok().flatten().is_none() {
        drop(std::thread::Builder::new().name("open-in-reap".into()).spawn(move || {
            drop(child.wait());
        }));
    }
    Ok(())
}

/// Starts a Linux terminal emulator opened in `dir`.
fn launch_terminal(exe: &Path, dir: &Path) -> Result<(), String> {
    let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let mut cmd = Command::new(exe);
    cmd.current_dir(dir);
    match name {
        "ghostty" | "com.mitchellh.ghostty" => {
            let mut arg = OsString::from("--working-directory=");
            arg.push(dir.as_os_str());
            cmd.arg(arg);
        }
        "gnome-terminal" | "alacritty" | "xfce4-terminal" | "foot" | "tilix" | "ptyxis" => {
            cmd.arg("--working-directory").arg(dir);
        }
        "konsole" => {
            cmd.arg("--workdir").arg(dir);
        }
        "kitty" => {
            cmd.arg("--directory").arg(dir);
        }
        "wezterm" => {
            cmd.args(["start", "--cwd"]).arg(dir);
        }
        _ => {}
    }
    start(&mut cmd)
}

fn resolve(app: &str) -> Option<PathBuf> {
    let search = search_dirs();
    let flatpaks = flatpak_dirs();
    resolve_in(app, &search, &flatpaks)
}

fn resolve_in(app: &str, search: &[PathBuf], flatpaks: &[PathBuf]) -> Option<PathBuf> {
    if app == "terminal" {
        if let Some(pref) = preferred_terminal()
            && let Some(path) = find_in_dirs(pref, search)
        {
            return Some(path);
        }
        return TERMINALS.iter().find_map(|name| find_in_dirs(name, search));
    }
    let spec = spec_for(app)?;
    if let Some(path) = spec.commands.iter().find_map(|cmd| find_in_dirs(cmd, search)) {
        return Some(path);
    }
    if let Some(path) = spec.fixed.iter().map(Path::new).find(|p| is_executable_file(p)) {
        return Some(path.to_path_buf());
    }
    spec.flatpak.iter().find_map(|id| find_in_dirs(id, flatpaks))
}

/// Checks `$TERMINAL` against the allowlisted [`TERMINALS`] basenames (never executes arbitrary
/// environment values).
fn preferred_terminal() -> Option<&'static str> {
    let raw = std::env::var_os("TERMINAL")?;
    let name = Path::new(&raw).file_name().and_then(|n| n.to_str())?;
    TERMINALS.iter().copied().find(|&known| known == name)
}

fn find_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().map(|dir| dir.join(name)).find(|p| is_executable_file(p))
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && !dirs.iter().any(|existing| existing == &dir) {
            dirs.push(dir);
        }
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            push_unique(dir);
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        push_unique(PathBuf::from(home).join(".local").join("bin"));
    }
    for fallback in ["/usr/local/bin", "/usr/bin", "/snap/bin"] {
        push_unique(PathBuf::from(fallback));
    }
    dirs
}

fn flatpak_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(xdg).join("flatpak").join("exports").join("bin"));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        dirs.push(
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("flatpak")
                .join("exports")
                .join("bin"),
        );
    }
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/bin"));
    dirs
}
