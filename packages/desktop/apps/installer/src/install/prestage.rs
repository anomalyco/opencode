//! Electron calls --stage before showing its restart button (packages/gui-plugins/src/updater/platform.ts).
//! Publish only fully flushed bundles. The tag selects a candidate; the setup's catalog verifies it.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use super::{Args, EXE, InstallLocation, PAYLOAD, Product, beside, flush, path_error, unpack, warm_image};

type Entry = (&'static str, Option<(u64, [u8; 32])>);
static CATALOG: &[Entry] = include!(concat!(env!("OUT_DIR"), "/prestage-files.rs"));
const NAME: &str = concat!("prestage-", env!("SETUP_PAYLOAD_TAG"));
const REPARSE: u32 = 0x400;
const DIRECTORY: u32 = 0x10;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const DELETE_ON_CLOSE: u32 = 0x0400_0000;

/// Keep publication, consumption, and retirement mutually exclusive for this install root.
/// A killed setup releases its handle. A busy cache never blocks the embedded-payload path.
pub(super) fn exclusive(root: &Path, name: &str) -> Result<File, String> {
    let path = beside(root, name);
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(DELETE_ON_CLOSE | OPEN_REPARSE_POINT)
        .open(&path)
        .map_err(|e| path_error(&path, &e))
}

pub(super) fn present(root: &Path) -> bool {
    !matches!(fs::symlink_metadata(beside(root, NAME)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Remove a misplaced file or reparse point itself without traversing it; recurse only into a real directory.
fn remove_entry(path: &Path, meta: &fs::Metadata) -> Result<(), String> {
    if meta.file_attributes() & DIRECTORY == 0 {
        fs::remove_file(path)
    } else if meta.file_attributes() & REPARSE != 0 {
        fs::remove_dir(path)
    } else {
        fs::remove_dir_all(path)
    }
    .map_err(|e| path_error(path, &e))
}

pub(super) fn prepare(p: &Product, args: &Args) -> Result<(), String> {
    let location = InstallLocation::resolve(p, args.dir.as_deref(), true)?.ok_or("no installed copy remains")?;
    if PAYLOAD.is_empty() || CATALOG.is_empty() {
        return Err("setup has no payload to preload or no file catalog".into());
    }
    let root = location.root();
    let parent = root.parent().ok_or("no install parent")?;
    fs::create_dir_all(parent).map_err(|e| path_error(parent, &e))?;
    let _guard = exclusive(root, "prestage.lock")?;
    let dest = beside(root, NAME);
    match fs::symlink_metadata(&dest) {
        Ok(meta) => {
            match verify_and_pin(&dest) {
                Ok(_) => return Ok(()),
                Err(e) => args.log(&format!("rebuilding preloaded update: {e}")),
            }
            // The cache name is ours. Remove a misplaced file or junction itself, without
            // traversing it; recurse only into a real stage directory.
            remove_entry(&dest, &meta)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(path_error(&dest, &e)),
    }
    let tmp = beside(root, &format!("stage-{}", std::process::id()));
    let result = unpack(&tmp).and_then(|app| {
        flush(&app)?;
        let exe = app.join(EXE);
        warm_image(&exe).map_err(|e| path_error(&exe, &e))?;
        sweep(root, Some(&tmp))?;
        super::rename(&app, &dest).map_err(|e| path_error(&dest, &e))
    });
    let cleaned = win_install::remove_dir(&tmp);
    result?;
    if !cleaned {
        return Err(format!("couldn't clear {}", tmp.display()));
    }
    args.log(&format!("preloaded update into {}", dest.display()));
    Ok(())
}

pub(super) struct Cached {
    pub(super) path: PathBuf,
    _guard: File,
    pins: Vec<File>,
}

impl Cached {
    /// Keep verified files and directories open against write/rename throughout Electron's
    /// quit grace period. Check for new entries before releasing the handles for the rename.
    pub(super) fn check_pins(&self) -> Result<(), String> {
        let mut count = 0;
        walk(&self.path, &mut |_, _| {
            count += 1;
            if count > self.pins.len() {
                Err("new entry in preloaded update".into())
            } else {
                Ok(())
            }
        })?;
        if count != self.pins.len() {
            return Err("preloaded update changed before restart".into());
        }
        Ok(())
    }

    pub(super) fn release_pins(&mut self) {
        self.pins.clear();
    }

    pub(super) fn publish(&mut self, root: &Path) -> Result<(), String> {
        self.pins.clear();
        super::rename(&self.path, root).map_err(|e| path_error(&self.path, &e))
    }
}

/// Check every file against the embedded archive before trusting a persistent disk cache.
/// Missing/extra files, links and mismatched contents all take the normal unpack path.
pub(super) fn cached(root: &Path) -> Result<Cached, String> {
    let guard = exclusive(root, "prestage.lock")?;
    let dir = beside(root, NAME);
    let pins = verify_and_pin(&dir)?;
    Ok(Cached {
        path: dir,
        _guard: guard,
        pins,
    })
}

/// Both callers hold the cache lock. On error all pins drop before a rebuild can start.
fn verify_and_pin(dir: &Path) -> Result<Vec<File>, String> {
    if CATALOG.is_empty() {
        return Err("preloaded update is unavailable".into());
    }
    let mut expected: BTreeMap<_, _> = CATALOG.iter().copied().collect();
    let mut pins = Vec::with_capacity(expected.len() + 1);
    let mut buffer = [0; 65536];
    walk(dir, &mut |path, directory| {
        let name = path
            .strip_prefix(dir)
            .map_err(|e| e.to_string())?
            .to_str()
            .ok_or("invalid staged filename")?
            .replace('\\', "/");
        let entry = if path == dir {
            None
        } else {
            expected
                .remove(name.as_str())
                .ok_or_else(|| format!("unexpected staged entry: {name}"))?
        };
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(path)
            .map_err(|e| path_error(path, &e))?;
        let meta = file.metadata().map_err(|e| path_error(path, &e))?;
        if meta.file_attributes() & REPARSE != 0 || meta.is_dir() != directory || entry.is_none() != directory {
            return Err(format!("staged entry changed: {name}"));
        }
        if let Some((size, hash)) = entry
            && (!meta.is_file()
                || meta.len() != size
                || win_install::file_sha256(&mut file, &mut buffer).map_err(|e| path_error(path, &e))? != hash)
        {
            return Err(format!("staged file differs from the payload: {name}"));
        }
        pins.push(file);
        Ok(())
    })?;
    if !expected.is_empty() {
        return Err("preloaded update is incomplete".into());
    }
    Ok(pins)
}

/// Walk real directories and regular files only, including libraries in subdirectories.
pub(super) fn walk(root: &Path, visit: &mut dyn FnMut(&Path, bool) -> Result<(), String>) -> Result<(), String> {
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let meta = fs::symlink_metadata(&dir).map_err(|e| path_error(&dir, &e))?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE != 0 {
            return Err(format!("not a regular bundle directory: {}", dir.display()));
        }
        visit(&dir, true)?;
        for entry in fs::read_dir(&dir).map_err(|e| path_error(&dir, &e))? {
            let entry = entry.map_err(|e| path_error(&dir, &e))?;
            let path = entry.path();
            let meta = entry.metadata().map_err(|e| path_error(&path, &e))?;
            if meta.file_attributes() & REPARSE != 0 {
                return Err(format!("reparse point in bundle: {}", path.display()));
            }
            if meta.is_dir() {
                dirs.push(path);
            } else if meta.is_file() {
                visit(&path, false)?;
            } else {
                return Err(format!("unexpected bundle entry: {}", path.display()));
            }
        }
    }
    Ok(())
}

pub(super) fn cleanup(root: &Path) -> Result<(), String> {
    let _guard = exclusive(root, "prestage.lock")?;
    sweep(root, None)
}

/// Called with the cache lock held. Do not follow junctions or remove lookalike names.
fn sweep(root: &Path, active_tmp: Option<&Path>) -> Result<(), String> {
    let parent = root.parent().ok_or("no install parent")?;
    let prefix = beside(root, "");
    let prefix = prefix.file_name().ok_or("no install name")?.to_string_lossy().to_lowercase();
    for entry in fs::read_dir(parent).map_err(|e| path_error(parent, &e))? {
        let entry = entry.map_err(|e| path_error(parent, &e))?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let Some(suffix) = name.strip_prefix(&prefix) else { continue };
        let published = suffix
            .strip_prefix("prestage-")
            .is_some_and(|tag| tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit()));
        // Electron may have timed out and killed setup during unpack. Holding the same lock
        // proves no other setup is still writing its stage-PID directory.
        let interrupted = suffix
            .strip_prefix("stage-")
            .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && pid.parse::<u32>().is_ok());
        if !published && !interrupted {
            continue;
        }
        let path = entry.path();
        if active_tmp == Some(path.as_path()) {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) => remove_entry(&path, &meta)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(path_error(&path, &e)),
        }
    }
    Ok(())
}
