//! The verified archive is staged, not installed. A process with the database promotes the
//! record only when that same tree is observed at the install path. Profiles from older builds
//! that wrote `rune.installedRelease` at staging without `rune.stagedBundle` keep working: when
//! the newly installed version runs, `engine::read_installed_sha` matches `rune.installedRelease`
//! as before without reporting a false `Installed`, and if the old build never swapped, the
//! running old version mismatches `rune.installedRelease` and stages cleanly.
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::super::engine::NAMESPACE;
use super::bundle::{self, BundleId};

const STAGE: &str = "rune.stagedBundle";
const INSTALL: &str = "rune.installedBundle";
const APPLY_FAILED: &str = "apply-failed.json";

#[derive(Serialize, Deserialize)]
pub(crate) struct Release {
    pub version: String,
    pub sha256: String,
    pub bundle: BundleId,
    /// Sibling folder name beside `root` when routed around an obstructed `.ready-<sha256>`.
    #[serde(default)]
    pub dir: Option<String>,
}

impl Release {
    /// Returns the staged directory path beside `root`, validating any recorded sibling name.
    pub(super) fn staged_path(&self, root: &Path) -> PathBuf {
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let base = format!(".{name}.ready-{}", self.sha256);
        if let Some(dir) = self.dir.as_deref()
            && dir.strip_prefix(base.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
            && !dir.contains(['/', '\\', '\0', ':'])
            && !dir.contains("..")
        {
            return root.parent().unwrap_or(root).join(dir);
        }
        super::beside(root, &format!("ready-{}", self.sha256))
    }

    fn staged_dir_name(&self, root: &Path) -> Option<String> {
        self.staged_path(root).file_name().map(|n| n.to_string_lossy().into_owned())
    }
}

#[derive(Serialize)]
struct ReleaseRef<'a> {
    version: &'a str,
    sha256: &'a str,
    bundle: &'a BundleId,
    dir: Option<&'a str>,
}

#[derive(Deserialize)]
struct ApplyFailure {
    version: String,
    error: String,
}

#[derive(Serialize)]
struct ApplyFailureRef<'a> {
    version: &'a str,
    error: &'a str,
}

pub(super) fn staged() -> Option<Release> {
    read(STAGE)
}

pub(super) fn clear_stage(root: &Path) {
    let prev_dir = read(STAGE).and_then(|r| r.staged_dir_name(root));
    opencode_platform::storage::delete(NAMESPACE, STAGE);
    if let Some(dir) = prev_dir.as_deref() {
        win_install::clear_stage_receipt(root, Some(dir));
    }
}

fn read(key: &str) -> Option<Release> {
    serde_json::from_value(opencode_platform::storage::read_json(NAMESPACE, key)?).ok()
}

pub(super) fn stage(root: &Path, path: &Path, version: &str, sha256: &str) -> Result<(), String> {
    let bundle = bundle::identify(path).map_err(|e| format!("could not identify staged bundle: {e}"))?;
    let dir = path.file_name().map(|n| n.to_string_lossy().into_owned());
    if let Ok(value) = serde_json::to_value(ReleaseRef { version, sha256, bundle: &bundle, dir: dir.as_deref() }) {
        opencode_platform::storage::write_json(NAMESPACE, STAGE, &value);
    }
    if let Some(dir) = dir.as_deref() {
        win_install::write_stage_receipt(root, dir, version);
    }
    Ok(())
}

pub(super) fn staged_dir_if_matches(root: &Path, version: &str, sha256: &str) -> Option<PathBuf> {
    let r = read(STAGE)?;
    if r.version != version || r.sha256 != sha256 {
        return None;
    }
    let path = r.staged_path(root);
    bundle::matches_id_for_version(&path, &r.bundle, &r.version).then_some(path)
}

pub(super) fn at(root: &Path) -> Option<Release> {
    if let Some(mut r) = read(STAGE).filter(|r| bundle::matches_id_for_version(root, &r.bundle, &r.version)) {
        // Upgrade legacy pre-DLL receipts to full DLL identity on promotion; otherwise refresh
        // `file_id` at `root` so even on filesystems (FAT32/exFAT) whose synthetic IDs move across
        // a directory rename, later launches match `file_id` without re-hashing.
        if r.bundle.dll_len.is_none() && r.bundle.dll_sha256.is_none() {
            let Ok(full) = bundle::identify(root) else { return None };
            r.bundle = full;
        } else {
            r.bundle.file_id = bundle::current_file_id(root);
        }
        if let Ok(value) = serde_json::to_value(&r) {
            opencode_platform::storage::write_json(NAMESPACE, INSTALL, &value);
        }
        super::super::engine::record_installed(&r.version, &r.sha256);
        opencode_platform::storage::delete(NAMESPACE, STAGE);
        if let Some(dir) = r.staged_dir_name(root) {
            win_install::clear_stage_receipt(root, Some(&dir));
        }
        return Some(r);
    }
    read(INSTALL).filter(|r| bundle::matches_id_for_version(root, &r.bundle, &r.version))
}

fn write_apply_failure(path: &Path, version: &str, error: &str) -> std::io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut writer = std::io::BufWriter::new(file);
    serde_json::to_writer(&mut writer, &ApplyFailureRef { version, error })
        .map_err(std::io::Error::other)?;
    writer.flush()?;
    Ok(())
}

pub(crate) fn record_apply_failure(updates: &Path, version: &str, error: &str) {
    std::fs::create_dir_all(updates).ok();
    write_apply_failure(&updates.join(APPLY_FAILED), version, error).ok();
}

pub(crate) fn clear_apply_failure(updates: &Path) {
    std::fs::remove_file(updates.join(APPLY_FAILED)).ok();
}

pub(super) fn take_apply_failure(updates: &Path, running_version: &str, installed_version: Option<&str>) -> Option<String> {
    let path = updates.join(APPLY_FAILED);
    let raw = std::fs::read(&path).ok()?;
    std::fs::remove_file(&path).ok();
    let f: ApplyFailure = serde_json::from_slice(&raw).ok()?;
    if f.version == running_version || installed_version == Some(f.version.as_str()) {
        return None;
    }
    eprintln!("updater: previous helper couldn't install {}: {}", f.version, f.error);
    Some(opencode_i18n::t!("rune.updater.applyFailed", version = &f.version, why = crate::plain_error(&f.error)).to_string())
}
