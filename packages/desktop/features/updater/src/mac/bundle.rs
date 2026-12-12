//! The running and staged `.app` bundles: reading their identity, checking the code signature,
//! unpacking an archive, and swapping a staged bundle in atomically.

use std::ffi::CString;
use std::fmt;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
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

/// Outcome of an atomic bundle swap; `old_bundle` holds the displaced previous `.app` until the
/// replacement has launched (enabling an instant rollback if relaunch fails, and deferring
/// `remove_dir_all` until after launch).
pub(super) struct Swapped {
    pub(super) old_bundle: PathBuf,
    pub(super) method: &'static str,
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

/// Reads `(CFBundleIdentifier, CFBundleShortVersionString)` directly from an XML `Info.plist`
/// without spawning `/usr/libexec/PlistBuddy`. Returns `Err` for binary plists or missing keys so
/// callers can fall back to `PlistBuddy` / full verification.
pub(super) fn read_plist_identity(app: &Path) -> Result<(String, String), String> {
    let plist = app.join("Contents/Info.plist");
    let bytes = std::fs::read(&plist).map_err(|e| format!("could not read Info.plist: {e}"))?;
    let text = xml_plist_text(&bytes)?;
    let id = extract_xml_plist_string(text, "CFBundleIdentifier")
        .ok_or_else(|| "Info.plist has no CFBundleIdentifier".to_owned())?;
    let version = extract_xml_plist_string(text, "CFBundleShortVersionString")
        .ok_or_else(|| "Info.plist has no CFBundleShortVersionString".to_owned())?;
    Ok((id, version))
}

fn read_plist_string(plist: &Path, key: &str) -> Result<String, String> {
    let bytes = std::fs::read(plist).map_err(|e| format!("could not read Info.plist: {e}"))?;
    let text = xml_plist_text(&bytes)?;
    extract_xml_plist_string(text, key).ok_or_else(|| format!("Info.plist has no {key}"))
}

fn xml_plist_text(bytes: &[u8]) -> Result<&str, String> {
    if bytes.starts_with(b"bplist") {
        return Err("binary Info.plist requires PlistBuddy".to_owned());
    }
    std::str::from_utf8(bytes).map_err(|_| "Info.plist is not valid UTF-8 XML".to_owned())
}

/// Minimal top-level `<dict>` string reader for Apple XML property lists.
fn extract_xml_plist_string(xml: &str, wanted_key: &str) -> Option<String> {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    let mut dict_depth = 0usize;
    let mut container_depth = 0usize;
    let mut matched_key = false;

    while i < bytes.len() {
        let Some(rel_lt) = xml[i..].find('<') else { break };
        i += rel_lt;
        if xml[i..].starts_with("<!--") {
            let end = xml[i + 4..].find("-->")?;
            i += 4 + end + 3;
            continue;
        }
        if xml[i..].starts_with("<?") || xml[i..].starts_with("<!") {
            let end = xml[i + 2..].find('>')?;
            i += 2 + end + 1;
            continue;
        }
        let close_gt = xml[i + 1..].find('>')?;
        let tag_raw = xml[i + 1..i + 1 + close_gt].trim();
        let after_tag = i + 1 + close_gt + 1;
        let self_closing = tag_raw.ends_with('/');
        let closing = tag_raw.starts_with('/');
        let tag_name = tag_raw
            .trim_start_matches('/')
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");

        if closing {
            match tag_name {
                "dict" => {
                    dict_depth = dict_depth.saturating_sub(1);
                    container_depth = container_depth.saturating_sub(1);
                }
                "array" => container_depth = container_depth.saturating_sub(1),
                _ => {}
            }
            i = after_tag;
            continue;
        }

        if !self_closing && (tag_name == "dict" || tag_name == "array") {
            if container_depth == 1 && matched_key {
                matched_key = false;
            }
            if tag_name == "dict" {
                dict_depth += 1;
            }
            container_depth += 1;
            i = after_tag;
            continue;
        }

        if dict_depth == 1 && container_depth == 1 {
            if tag_name == "key" && !self_closing {
                let end_rel = xml[after_tag..].find("</key>")?;
                let key_text = unescape_xml(xml[after_tag..after_tag + end_rel].trim());
                matched_key = key_text == wanted_key;
                i = after_tag + end_rel + "</key>".len();
                continue;
            }
            if matched_key {
                if tag_name == "string" {
                    if self_closing {
                        return Some(String::new());
                    }
                    let end_rel = xml[after_tag..].find("</string>")?;
                    let val = unescape_xml(&xml[after_tag..after_tag + end_rel]);
                    return Some(val.trim().to_owned());
                }
                matched_key = false;
            }
        }
        i = after_tag;
    }
    None
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp + 1..];
        let Some(semi) = tail.find(';') else {
            out.push_str(&rest[amp..]);
            return out;
        };
        let entity = &tail[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ if entity.starts_with('#') => {
                if let Some(ch) = entity[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn plist_field(plist: &Path, key: &str) -> Result<String, String> {
    if let Ok(val) = read_plist_string(plist, key) {
        return Ok(val);
    }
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
    let (id, version) = match read_plist_identity(app) {
        Ok(pair) => pair,
        Err(_) => {
            let plist = app.join("Contents/Info.plist");
            (plist_field(&plist, "CFBundleIdentifier")?, plist_field(&plist, "CFBundleShortVersionString")?)
        }
    };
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
/// (`--stage-warm` prints version, clears AMFI/syspolicyd, pre-compiles Rune's `Bgra8Unorm`
/// Metal PSO cache keyed to the new Mach-O's `LC_UUID`, and exits before `NSApplication` or
/// WindowServer initialize), and the version the app restarts into is one macOS has checked:
/// its `main` came 27,273 µs after its start instead of 1,095,137. A run that fails, or is
/// ended after 20 s, changes nothing: the update is staged either way.
pub(super) fn first_run(exe: &Path) {
    first_run_arg(exe, "--stage-warm");
}

/// Clears AMFI/syspolicyd for the bundled `opencode-cli` binary (when present) during staging
/// so a CLI version bump does not stall `content.live` by 500–650 ms on the first launch after
/// update.
pub(super) fn first_run_cli(cli: &Path) {
    if cli.is_file() {
        first_run_arg(cli, "--version");
    }
}

#[allow(unsafe_code)]
fn removexattr_quarantine(path: &Path) {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else { return };
    // SAFETY: `c_path` and the static C string literal are valid NUL-terminated strings;
    // `removexattr` ignores missing attributes (`ENOATTR`) and never follows symlinks.
    unsafe {
        libc::removexattr(c_path.as_ptr(), c"com.apple.quarantine".as_ptr(), libc::XATTR_NOFOLLOW);
    }
}

/// Best-effort removal of any stray `com.apple.quarantine` xattr on the staged bundle root,
/// main executable, and bundled CLI so fallback or Finder launches never trigger AppTranslocation.
fn strip_quarantine(app: &Path, exe_rel: &Path) {
    removexattr_quarantine(app);
    removexattr_quarantine(&app.join(exe_rel));
    let cli = app.join("Contents/Resources/opencode-cli");
    if cli.is_file() {
        removexattr_quarantine(&cli);
    }
}

/// Runs `first_run` on the staged app executable and `--version` on bundled `opencode-cli` in
/// parallel so both clear AMFI/syspolicyd (and Metal shader caching for the app) before swap.
/// Uses fallible thread creation so thread-spawn failure never panics background staging.
pub(super) fn warm_staged_bundle(app: &Path, exe_rel: &Path) {
    strip_quarantine(app, exe_rel);
    let exe = app.join(exe_rel);
    let cli = app.join("Contents/Resources/opencode-cli");
    if !cli.is_file() {
        first_run(&exe);
        return;
    }
    let cli_path = cli.clone();
    match std::thread::Builder::new()
        .name("updater-cli-warm".into())
        .spawn(move || first_run_cli(&cli_path))
    {
        Ok(handle) => {
            first_run(&exe);
            handle.join().ok();
        }
        Err(_) => {
            first_run(&exe);
            first_run_cli(&cli);
        }
    }
}

fn first_run_arg(exe: &Path, arg: &str) {
    use std::time::{Duration, Instant};
    let Ok(mut child) = Command::new(exe)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            child.kill().ok();
            child.wait().ok();
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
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

#[allow(unsafe_code)]
fn renamex_swap(from: &Path, to: &Path) -> io::Result<()> {
    let from_c = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let to_c = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "destination path contains NUL"))?;
    // SAFETY: `from_c` and `to_c` are valid NUL-terminated POSIX paths for the duration of this syscall.
    if unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn is_swap_unsupported(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS))
}

/// Atomically swaps `staged` into `dest` using a single `renamex_np(RENAME_SWAP)` syscall on APFS
/// (falling back to a 3-step sibling rename only when the volume returns `ENOTSUP`/`EINVAL`).
/// Leaves the displaced previous bundle at `Swapped::old_bundle` so callers can roll back on a
/// failed launch or delete it after the new process has started.
pub(super) fn swap_atomic(staged: &Path, dest: &Path) -> Result<Swapped, String> {
    let parent = dest.parent().ok_or_else(|| "app has no parent directory".to_owned())?;
    let name = dest.file_name().ok_or_else(|| "app has no file name".to_owned())?.to_string_lossy();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let incoming = parent.join(format!(".{name}.incoming-{pid}-{seq}"));
    if std::fs::symlink_metadata(&incoming).is_ok() {
        return Err(format!("unexpected path already exists at {}", incoming.display()));
    }
    move_bundle(staged, &incoming).map_err(|e| format!("could not stage update in {}: {e}", parent.display()))?;
    match renamex_swap(&incoming, dest) {
        Ok(()) => Ok(Swapped { old_bundle: incoming, method: "rename_swap" }),
        Err(e) if is_swap_unsupported(&e) => {
            let outgoing = parent.join(format!(".{name}.previous-{pid}-{seq}"));
            if std::fs::symlink_metadata(&outgoing).is_ok() {
                move_bundle(&incoming, staged).ok();
                return Err(format!("unexpected path already exists at {}", outgoing.display()));
            }
            if let Err(err) = move_bundle(dest, &outgoing) {
                move_bundle(&incoming, staged).ok();
                return Err(format!("could not move current app aside: {err}"));
            }
            if let Err(err) = move_bundle(&incoming, dest) {
                move_bundle(&outgoing, dest).ok();
                std::fs::remove_dir_all(&incoming).ok();
                return Err(format!("could not move update into place: {err}"));
            }
            Ok(Swapped { old_bundle: outgoing, method: "rename_fallback" })
        }
        Err(e) => {
            move_bundle(&incoming, staged).ok();
            Err(format!("could not atomically swap update into place: {e}"))
        }
    }
}

/// Restores the displaced bundle from `swapped.old_bundle` back to `dest` via a second
/// `renamex_np(RENAME_SWAP)` (or 3-step rename fallback), then removes the failed replacement.
pub(super) fn rollback_swap(swapped: &Swapped, dest: &Path) -> Result<(), String> {
    match renamex_swap(&swapped.old_bundle, dest) {
        Ok(()) => {
            std::fs::remove_dir_all(&swapped.old_bundle).ok();
            Ok(())
        }
        Err(e) if is_swap_unsupported(&e) => {
            let parent = dest.parent().ok_or_else(|| "app has no parent directory".to_owned())?;
            let name = dest.file_name().ok_or_else(|| "app has no file name".to_owned())?.to_string_lossy();
            let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
            let failed = parent.join(format!(".{name}.failed-{}-{seq}", std::process::id()));
            move_bundle(dest, &failed).map_err(|err| format!("rollback could not move failed bundle aside: {err}"))?;
            if let Err(err) = move_bundle(&swapped.old_bundle, dest) {
                move_bundle(&failed, dest).ok();
                return Err(format!("rollback could not restore previous bundle: {err}"));
            }
            std::fs::remove_dir_all(&failed).ok();
            Ok(())
        }
        Err(e) => Err(format!("rollback swap failed: {e}")),
    }
}

/// Synchronous atomic swap + immediate cleanup of the previous bundle.
pub(super) fn swap(staged: &Path, dest: &Path) -> Result<(), String> {
    let swapped = swap_atomic(staged, dest)?;
    std::fs::remove_dir_all(&swapped.old_bundle).ok();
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