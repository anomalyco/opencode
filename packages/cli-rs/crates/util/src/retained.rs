//! Holds a second hard link to the running executable on Windows so in-place upgrades and uninstalls can replace it.
//!
//! Windows refuses to unlink the last hard link of a running image (and Bun 1.4 spins when package replacement hits
//! one). Matches `packages/cli/src/services/retained-image.ts`.

use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

use crate::path::Flavor;

/// Names the kind of process holding a retained link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Client,
    Upgrade,
}

#[cfg(windows)]
impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Upgrade => "upgrade",
        }
    }
}

/// Removes the retained link when dropped. On non-Windows platforms this is a no-op.
#[derive(Default)]
pub struct Guard {
    #[cfg(windows)]
    path: Option<PathBuf>,
}

/// Parses `opencode-(service|upgrade|client)-<pid>-<hex>.exe`, returning its non-zero PID.
pub fn parse_retained_name(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("opencode-")?.strip_suffix(".exe")?;
    let rest = rest
        .strip_prefix("service-")
        .or_else(|| rest.strip_prefix("upgrade-"))
        .or_else(|| rest.strip_prefix("client-"))?;
    let (pid, hex) = rest.split_once('-')?;
    let digits = !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit());
    let lower_hex = !hex.is_empty() && hex.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if !digits || !lower_hex {
        return None;
    }
    pid.parse::<u32>().ok().filter(|&pid| pid != 0)
}

/// Whether `executable` lives inside a package-manager or curl install whose upgrades replace it in place.
pub fn is_installed_path(executable: &Path, home: &Path) -> bool {
    let (Some(exe), Some(home)) = (executable.to_str(), home.to_str()) else { return false };
    let file = exe.rsplit(['/', '\\']).next().unwrap_or(exe);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    if matches!(stem.to_ascii_lowercase().as_str(), "bun" | "node" | "nodejs") {
        return false;
    }
    let normalized = Flavor::Windows.join(&[exe]);
    let parts: Vec<&str> = normalized.split('\\').collect();
    if parts.contains(&"node_modules") {
        return true;
    }
    if parts
        .get(1..)
        .unwrap_or_default()
        .windows(3)
        .any(|w| w[0].eq_ignore_ascii_case("winget") && w[1].eq_ignore_ascii_case("packages") && !w[2].is_empty())
    {
        return true;
    }
    !home.is_empty()
        && ["opencode.exe", "opencode-native.exe"]
            .into_iter()
            .any(|name| normalized.eq_ignore_ascii_case(&Flavor::Windows.join(&[home, ".opencode", "bin", name])))
}

/// Sweeps stale retained links in `dir` and holds a new hard link to the current executable when installed.
/// Best-effort: failures return an empty guard so startup never aborts (for example across volumes).
#[must_use]
pub fn retain(dir: &Path, home: &Path, role: Role) -> Guard {
    #[cfg(not(windows))]
    {
        let _ = (dir, home, role);
        Guard {}
    }
    #[cfg(windows)]
    {
        use std::io::ErrorKind;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};

        let Some(executable) = crate::bundle::executable() else { return Guard::default() };
        if !is_installed_path(executable, home) {
            return Guard::default();
        }
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(pid) = name.to_str().and_then(parse_retained_name)
                    && !crate::win::process_alive(pid)
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_nanos()) as u64;
        let mut rng = crate::rng::SplitMix64(nanos ^ (u64::from(pid) << 32) ^ COUNT.fetch_add(1, Ordering::Relaxed));
        for _ in 0..4 {
            let suffix = rng.below(1 << 32) as u32;
            let target = dir.join(format!("opencode-{}-{pid}-{suffix:08x}.exe", role.as_str()));
            match std::fs::hard_link(executable, &target) {
                Ok(()) => return Guard { path: Some(target) },
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(_) => return Guard::default(),
            }
        }
        Guard::default()
    }
}

#[cfg(windows)]
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_retained_names() {
        let valid = [
            ("opencode-service-42-0a1f.exe", 42),
            ("opencode-upgrade-7-deadbeef.exe", 7),
            ("opencode-client-999-a.exe", 999),
        ];
        for (name, pid) in valid {
            assert_eq!(parse_retained_name(name), Some(pid), "{name}");
        }
        for bad in [
            "opencode-other-1-aa.exe",
            "opencode-client-0-aa.exe",
            "opencode-client-1-AA.exe",
            "opencode-client-1-a-b.exe",
            "opencode-client-1-.exe",
            "opencode-client--aa.exe",
            "opencode-client-1-aa",
            "unrelated.exe",
        ] {
            assert_eq!(parse_retained_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn detects_installed_paths() {
        let home = Path::new(r"C:\Users\me");
        let cases = [
            (r"C:\Users\me\.bun\install\global\node_modules\@opencode\cli\bin\opencode.exe", true),
            (r"C:\Users\me\AppData\Local\Microsoft\WinGet\Packages\Anomaly.OpenCode_x\opencode.exe", true),
            (r"C:\Users\me\.opencode\bin\opencode.exe", true),
            (r"C:\Users\me\.opencode\bin\opencode-native.exe", true),
            (r"C:\Users\me\.opencode\bin\opencode-other.exe", false),
            (r"C:\Users\me\node_modules\bun\bin\bun.exe", false),
            (r"C:\Users\me\src\target\debug\opencode-native.exe", false),
        ];
        for (exe, expected) in cases {
            assert_eq!(is_installed_path(Path::new(exe), home), expected, "{exe}");
        }
    }
}
