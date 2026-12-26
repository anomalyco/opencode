//! Verifies the unpacked office engine bundle against the build's trust rule before it moves into
//! place or executes. Mirrors `crates/browser-pane/src/trust.rs`.

use std::path::Path;

#[cfg(any(windows, target_os = "macos"))]
use super::installer::ENGINE_BUNDLE_NAME;
use super::installer::{Distrust, Fault};
use super::source::Trust;

pub(crate) fn verify_bundle(trust: &Trust, bundle: &Path) -> Result<(), Fault> {
    match trust {
        Trust::Local | Trust::Sha256(_) => Ok(()),
        Trust::Publisher(name) if cfg!(windows) => verify_windows(bundle, name),
        Trust::Publisher(team) if cfg!(target_os = "macos") => verify_macos(bundle, team),
        Trust::Publisher(_) => Err(Fault::Untrusted(Distrust::Rule)),
    }
}

#[cfg(windows)]
fn verify_windows(bundle: &Path, expected_publisher: &str) -> Result<(), Fault> {
    let mut stack = vec![bundle.to_path_buf()];
    let mut checked = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Err(Fault::Untrusted(Distrust::Rule));
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let is_pe = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("dll"));
            if !is_pe {
                continue;
            }
            checked += 1;
            let shown = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            match authenticode::signer(&path) {
                Ok(signer) if authenticode::publisher_matches(&signer, expected_publisher) => {}
                Ok(signer) => return Err(Fault::Untrusted(Distrust::Signer { file: shown, signer })),
                Err(reason) => return Err(Fault::Untrusted(Distrust::VerifyFailed { file: shown, reason })),
            }
        }
    }
    if checked == 0 {
        return Err(Fault::Untrusted(Distrust::Unsigned { file: ENGINE_BUNDLE_NAME.to_owned() }));
    }
    Ok(())
}

#[cfg(not(windows))]
fn verify_windows(_bundle: &Path, _expected_publisher: &str) -> Result<(), Fault> {
    Err(Fault::Untrusted(Distrust::Rule))
}

#[cfg(target_os = "macos")]
fn verify_macos(bundle: &Path, team: &str) -> Result<(), Fault> {
    use std::process::{Command, Stdio};
    let requirement = format!(
        "=anchor apple generic and identifier \"co.anomaly.opencode.office-engine\" and certificate leaf[subject.OU] = \"{team}\""
    );
    let ok = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "-R"])
        .arg(requirement)
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        Ok(())
    } else {
        Err(Fault::Untrusted(Distrust::Unsigned { file: ENGINE_BUNDLE_NAME.to_owned() }))
    }
}

#[cfg(not(target_os = "macos"))]
fn verify_macos(_bundle: &Path, _team: &str) -> Result<(), Fault> {
    Err(Fault::Untrusted(Distrust::Rule))
}
