//! Whether interface animations should hold still, as TypeScript's `util/reduced-motion.ts` decides it.

use std::sync::mpsc;
use std::time::Duration;

/// Starts asking on another thread, and returns a call that waits for the answer: `OPENCODE_REDUCE_MOTION` when it is
/// set, otherwise the operating system's reduced-motion setting. A system that cannot be asked, or does not answer in
/// time, counts as no preference.
pub fn detect() -> impl FnOnce() -> bool {
    let (sender, receiver) = mpsc::channel();
    let started = std::thread::Builder::new().name("reduced-motion".to_owned()).spawn(move || {
        let reduced = std::env::var("OPENCODE_REDUCE_MOTION").ok().as_deref().and_then(requested);
        let _ = sender.send(reduced.unwrap_or_else(system));
    });
    move || started.is_ok() && receiver.recv_timeout(Duration::from_millis(500)).unwrap_or(false)
}

/// What a value of `OPENCODE_REDUCE_MOTION` asks for; an empty one asks for nothing.
fn requested(value: &str) -> Option<bool> {
    (!value.is_empty()).then(|| value != "0" && !value.eq_ignore_ascii_case("false"))
}

#[cfg(windows)]
fn system() -> bool {
    !crate::win::client_area_animation()
}

#[cfg(target_os = "macos")]
fn system() -> bool {
    answer("/usr/bin/defaults", &["read", "com.apple.universalaccess", "reduceMotion"]).as_deref() == Some("1")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn system() -> bool {
    answer("gsettings", &["get", "org.gnome.desktop.interface", "enable-animations"]).as_deref() == Some("false")
}

#[cfg(not(windows))]
fn answer(command: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(command).args(args).stdin(std::process::Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::requested;

    #[test]
    fn the_environment_asks_either_way_or_not_at_all() {
        assert_eq!(
            ["1", "true", "0", "False", ""].map(requested),
            [Some(true), Some(true), Some(false), Some(false), None]
        );
    }
}
