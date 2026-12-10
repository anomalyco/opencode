//! The running and staged `.app` bundles: reading their identity, checking the code signature,
//! unpacking an archive, and swapping a staged bundle in.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;

use super::STAGE_SEQ;
use crate::engine;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleInfo {
    pub path: PathBuf,
    pub id: String,
    pub version: String,
    pub team: Option<String>,
}

/// A rejection message, outlined so the verify path keeps only a call on each error edge.
#[cold]
#[inline(never)]
fn rejected(args: fmt::Arguments<'_>) -> String {
    fmt::format(args)
}

/// The code requirement every update must satisfy (`codesign --verify -R`): Apple's anchor, the
/// bundle id, a Developer ID certificate of Anomaly's team, and Apple's notarization, as Hex's
/// `app/update-requirement.txt`.
fn update_requirement(bundle_id: &str, team: &str, notarized: bool) -> String {
    let base = format!("anchor apple generic and identifier \"{bundle_id}\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{team}\"");
    if notarized { format!("{base} and notarized") } else { base }
}

pub fn bundle_root_from_exe(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let app = contents.parent()?;
    (app.extension().and_then(|e| e.to_str()) == Some("app")).then(|| app.to_path_buf())
}

fn plist_field(plist: &Path, key: &str) -> Result<String, String> {
    let out = Command::new("/usr/libexec/PlistBuddy").args(["-c", &format!("Print :{key}")]).arg(plist).output().map_err(|e| format!("failed to run PlistBuddy: {e}"))?;
    if !out.status.success() {
        return Err(format!("Info.plist has no {key}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn team_of(app: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/codesign").args(["--display", "--verbose=4"]).arg(app).output().ok()?;
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    stdout.lines().chain(stderr.lines()).find_map(|line| {
        let team = line.strip_prefix("TeamIdentifier=")?.trim();
        (team != "not set" && !team.is_empty()).then(|| team.to_owned())
    })
}

pub fn bundle_info(app: &Path) -> Result<BundleInfo, String> {
    let plist = app.join("Contents/Info.plist");
    let id = plist_field(&plist, "CFBundleIdentifier")?;
    let version = plist_field(&plist, "CFBundleShortVersionString")?;
    Ok(BundleInfo { path: app.to_path_buf(), id, version, team: team_of(app) })
}

pub(super) fn check_replaceable(app: &Path) -> Result<(), String> {
    if app.components().any(|c| c.as_os_str() == "AppTranslocation") {
        return Err(format!("Move {} to Applications so it can update itself.", crate::build_info().product_name));
    }
    let parent = app.parent().ok_or_else(|| "App bundle has no parent folder.".to_owned())?;
    engine::probe_writable_dir(parent).map_err(|_| format!("{} is not writable.", parent.display()))?;
    // Moving the bundle aside renames it, which needs write access to the bundle folder itself
    // (an administrator's copy in /Applications is often root's).
    if !Command::new("/bin/test").arg("-w").arg(app).status().is_ok_and(|s| s.success()) {
        return Err(format!("{} is not writable.", app.display()));
    }
    Ok(())
}

/// macOS checks a new executable file the first time a process is made from it, before that
/// process's `main`: 1,074,000 to 1,097,000 µs for the 179 MB bundles of dev-473 and dev-474 on
/// an M4, and more for a larger bundle. It is once per file, not per signature (a second unpack
/// of the same build pays it again), and `codesign --verify` and `spctl --assess` don't take it.
/// The swap renames the staged files into place, so the staged executable runs once here
/// (`--version` prints and exits before anything else starts), and the version the app
/// restarts into is one macOS has checked: its `main` came 27,273 µs after its start instead of
/// 1,095,137. A run that fails, or is ended after 20 s, changes nothing: the update is staged
/// either way.
pub(super) fn first_run(exe: &Path) {
    use std::time::{Duration, Instant};
    let Ok(mut child) = Command::new(exe).arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return };
    let deadline = Instant::now() + Duration::from_secs(20);
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            child.kill().ok();
            child.wait().ok();
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn unpack_zip(zip: &Path, into: &Path) -> Result<(), String> {
    let out = Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(zip).arg(into).output().map_err(|e| format!("failed to run ditto: {e}"))?;
    if !out.status.success() {
        return Err(format!("could not unpack update archive: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

pub(super) fn find_app_bundle(into: &Path) -> Result<PathBuf, String> {
    let entries = std::fs::read_dir(into).map_err(|e| format!("could not read unpacked dir: {e}"))?;
    // DirEntry::file_type() does not follow symlinks, refusing symlinked top-level .app entries.
    let apps: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink())
                && Path::new(&e.file_name()).extension().and_then(|ext| ext.to_str()) == Some("app")
        })
        .map(|e| e.path())
        .collect();
    if apps.len() != 1 {
        return Err(rejected(format_args!("expected 1 .app in update archive, found {}", apps.len())));
    }
    apps.into_iter()
        .next()
        .ok_or_else(|| "expected 1 .app in update archive, found 0".to_owned())
}

pub fn verify_bundle(app: &Path, expected_id: &str, expected_team: Option<&str>, check_gatekeeper: bool) -> Result<(), String> {
    let info = bundle_info(app)?;
    if info.id != expected_id {
        return Err(rejected(format_args!("update bundle ID {} did not match {expected_id}", info.id)));
    }
    let mut codesign = Command::new("/usr/bin/codesign");
    codesign.args(["--verify", "--strict", "--deep"]);
    // On quit (`check_gatekeeper` false) the notarization was already checked at staging, and an
    // online notarization lookup could stall the exit.
    if let Some(team) = expected_team {
        codesign.arg(format!("-R={}", update_requirement(expected_id, team, check_gatekeeper)));
    }
    let cs = codesign.arg(app).output().map_err(|e| format!("failed to run codesign: {e}"))?;
    if !cs.status.success() {
        return Err(rejected(format_args!("the update's code signature is not Anomaly's notarized Developer ID: {}", String::from_utf8_lossy(&cs.stderr).trim())));
    }
    let Some(expected_team) = expected_team else { return Ok(()) };
    if info.team.as_deref() != Some(expected_team) {
        return Err(rejected(format_args!("update signing team {:?} did not match {expected_team}", info.team)));
    }
    if check_gatekeeper {
        let gk = Command::new("/usr/sbin/spctl").args(["--assess", "--type", "execute"]).arg(app).output().map_err(|e| format!("failed to run spctl: {e}"))?;
        if !gk.status.success() {
            return Err(rejected(format_args!("Gatekeeper rejected update: {}", String::from_utf8_lossy(&gk.stderr).trim())));
        }
    }
    Ok(())
}

/// Atomically swaps `staged` into `dest`, restoring `dest` if the final move fails.
/// Uses per-process unique sibling names so a leftover file, dangling symlink, or locked directory
/// at legacy `.{name}.update` / `.{name}.previous` never permanently blocks updates (`ENOTDIR`),
/// and never follows or removes symlinks.
pub(super) fn swap(staged: &Path, dest: &Path) -> Result<(), String> {
    let parent = dest.parent().ok_or_else(|| "app has no parent directory".to_owned())?;
    let name = dest.file_name().ok_or_else(|| "app has no file name".to_owned())?.to_string_lossy();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let incoming = parent.join(format!(".{name}.update-{pid}-{seq}"));
    let outgoing = parent.join(format!(".{name}.previous-{pid}-{seq}"));
    for path in [&incoming, &outgoing] {
        if std::fs::symlink_metadata(path).is_ok() {
            return Err(format!("unexpected path already exists at {}", path.display()));
        }
    }
    move_bundle(staged, &incoming).map_err(|e| format!("could not stage update in {}: {e}", parent.display()))?;
    if let Err(e) = move_bundle(dest, &outgoing) {
        std::fs::remove_dir_all(&incoming).ok();
        return Err(format!("could not move current app aside: {e}"));
    }
    if let Err(e) = move_bundle(&incoming, dest) {
        move_bundle(&outgoing, dest).ok();
        std::fs::remove_dir_all(&incoming).ok();
        return Err(format!("could not move update into place: {e}"));
    }
    std::fs::remove_dir_all(&outgoing).ok();
    Ok(())
}

fn move_bundle(from: &Path, to: &Path) -> io::Result<()> {
    match std::fs::rename(from, to) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            let st = Command::new("/usr/bin/ditto").arg(from).arg(to).status()?;
            if !st.success() {
                std::fs::remove_dir_all(to).ok();
                return Err(io::Error::other("ditto failed across volumes"));
            }
            std::fs::remove_dir_all(from)
        }
        other => other,
    }
}
