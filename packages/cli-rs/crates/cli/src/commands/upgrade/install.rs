//! Unpacks a downloaded release beside the install and moves it in.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use flate2::read::GzDecoder;
use opencode_local::lock;
use opencode_util::bundle::SERVER;
use opencode_util::error;
use opencode_util::{bail, busy};
use tar::EntryType;

use super::INTERRUPTED;

const CLIENT: &str = if cfg!(windows) { "opencode-native.exe" } else { "opencode-native" };

/// The server's version, which a release ships beside it.
const SERVER_VERSION: &str = "opencode.version";

/// How a staging folder's name starts. Only an upgrade makes these, so [`sweep`] deletes any it finds.
pub const STAGING: &str = ".opencode-upgrade-";

/// Where a swap moves the files it replaces, in a folder named like its staging folder.
const OLD: &str = ".opencode-native-old";

/// Written into a backup once its swap is done: only then may [`sweep`] delete it, never mid-swap, after a crash or
/// after an undo that failed.
const SWEEP: &str = ".sweep";

/// More than a release's archive or its unpacked files (about 400 MB), less than a gzip bomb would write.
pub const MAX_SIZE: u64 = 1 << 30;

/// Checks the downloaded `archive`'s `digest` against the `expected` one from the release's SHA256SUMS, then unpacks
/// its one folder, `name`, into `staging` and returns that. Only files and folders inside `name` unpack: a link,
/// a device or a path that leaves `name` fails the whole archive. `stop` ends it at the next read.
pub fn unpack(
    archive: &Path,
    digest: &str,
    expected: &str,
    staging: &Path,
    name: &str,
    stop: impl Fn() -> bool,
) -> error::Result<PathBuf> {
    if digest != expected {
        bail!("The download's SHA-256 is {digest}, but the release's SHA256SUMS lists {expected}");
    }
    let folder = staging.join(name);
    let gzip = Capped { inner: GzDecoder::new(fs::File::open(archive)?), left: MAX_SIZE, stop };
    let mut archive = tar::Archive::new(gzip);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let inside =
            path.strip_prefix(name).ok().filter(|rest| rest.components().all(|c| matches!(c, Component::Normal(_))));
        let Some(inside) = inside else { bail!("The archive has {}, outside {name}", path.display()) };
        let target = folder.join(inside);
        match entry.header().entry_type() {
            EntryType::Directory => fs::create_dir_all(&target)?,
            EntryType::Regular => {
                fs::create_dir_all(target.parent().unwrap_or(staging))?;
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(
                    &mut options,
                    if inside == Path::new(CLIENT) || inside == Path::new(SERVER) { 0o755 } else { 0o644 },
                );
                let mut file = options.open(&target)?;
                io::copy(&mut entry, &mut file)?;
                // On disk before the swap lets the files it replaces go.
                file.sync_all()?;
            }
            kind => bail!("The archive has {} as {kind:?}; a release has only files and folders", path.display()),
        }
    }
    for file in [CLIENT, SERVER, SERVER_VERSION] {
        if !fs::symlink_metadata(folder.join(file)).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
            bail!("The archive has no {file} in {name}");
        }
    }
    Ok(folder)
}

/// Reads `inner` and fails past `left` bytes, which counts the archive's headers too, not only its files, or once
/// `stop` says so.
struct Capped<R, S> {
    inner: R,
    left: u64,
    stop: S,
}

impl<R: Read, S: Fn() -> bool> Read for Capped<R, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            return Err(io::Error::other(INTERRUPTED));
        }
        let read = self.inner.read(buf)?;
        self.left = self.left.checked_sub(read as u64).ok_or_else(|| io::Error::other("The archive is over 1 GiB"))?;
        Ok(read)
    }
}

/// The file operations of [`replace`] and [`sweep`], which a simulation fails one by one in the tests.
pub trait Fs {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn exists(&self, path: &Path) -> bool;
    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>>;
    fn create_dir(&self, dir: &Path) -> io::Result<()>;
    /// Deletes a file, or a folder with everything in it.
    fn remove(&self, path: &Path) -> io::Result<()>;
    fn touch(&self, file: &Path) -> io::Result<()>;
    /// Makes the renames in `dir` durable where the platform can.
    fn sync(&self, _dir: &Path) {}
}

/// The file system, with Windows' retries while a file is busy.
pub struct RealFs;

impl Fs for RealFs {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        busy::rename(from, to)
    }

    fn exists(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok()
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        fs::read_dir(dir)?.map(|entry| Ok(entry?.file_name())).collect()
    }

    fn create_dir(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        match fs::symlink_metadata(path)?.is_dir() {
            true => fs::remove_dir_all(path),
            false => fs::remove_file(path),
        }
    }

    fn touch(&self, file: &Path) -> io::Result<()> {
        fs::write(file, "")
    }

    // A failed sync, such as on a network file system, does not undo a swap that is done. Windows has no directory
    // sync through `File::open`, and NTFS journals renames.
    fn sync(&self, dir: &Path) {
        if cfg!(unix)
            && let Ok(dir) = fs::File::open(dir)
        {
            let _ = dir.sync_all();
        }
    }
}

/// Moves each entry of `unpacked` into `dir`, after the entry it replaces moves to a backup in `.opencode-native-old`.
/// Each move is a rename inside `dir`, so a running program keeps its file and none is written in place. A failed move
/// undoes the ones before it; what cannot be put back stays in an `opencode-native-backup-…` folder in `dir`, or in
/// the backup when that cannot move, and no sweep deletes either.
pub fn replace(fs: &impl Fs, dir: &Path, staging: &Path, unpacked: &Path) -> error::Result<()> {
    let mut names = fs.list(unpacked)?;
    names.sort();
    let id = staging.file_name().unwrap_or_default();
    let backup = dir.join(OLD).join(id);
    fs.create_dir(&backup)?;
    let Err(mut failure) = swap(fs, dir, unpacked, &backup, &names) else {
        fs.sync(dir);
        // A backup that is never marked is only never swept.
        let _ = fs.touch(&backup.join(SWEEP));
        return Ok(());
    };
    if !failure.restored {
        let kept = dir.join(id.to_string_lossy().replacen(STAGING, "opencode-native-backup-", 1));
        if fs.rename(&backup, &kept).is_ok() {
            failure.kept = kept;
        }
    } else if fs.list(&backup).is_ok_and(|names| names.is_empty()) {
        let _ = fs.remove(&backup);
    }
    Err(failure.into())
}

fn swap(fs: &impl Fs, dir: &Path, unpacked: &Path, backup: &Path, names: &[OsString]) -> Result<(), Failure> {
    let paths = |name: &OsString| [dir, backup, unpacked].map(|parent| parent.join(name));
    let mut moved = Vec::new();
    for name in names {
        let [target, old, new] = paths(name);
        let had = fs.exists(&target);
        let (error, restored) = if had && let Err(error) = fs.rename(&target, &old) {
            (error, true)
        } else if let Err(error) = fs.rename(&new, &target) {
            (error, !had || fs.rename(&old, &target).is_ok())
        } else {
            moved.push((name, had));
            continue;
        };
        // Newest first, and the old entry back only once the new one is out of its way, so that each stays whole.
        let restored = moved.iter().rev().fold(restored, |restored, (name, had)| {
            let [target, old, new] = paths(name);
            fs.rename(&target, &new).is_ok() && (!had || fs.rename(&old, &target).is_ok()) && restored
        });
        return Err(Failure { name: name.clone(), error, restored, dir: dir.to_owned(), kept: backup.to_owned() });
    }
    Ok(())
}

/// Why [`replace`] failed: the entry it could not move, and whether `dir` holds the old files again.
#[derive(Debug)]
pub struct Failure {
    pub name: OsString,
    pub error: io::Error,
    pub restored: bool,
    dir: PathBuf,
    /// Where the old files that are not back are.
    kept: PathBuf,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Could not move {} into {}: {}; ", self.name.to_string_lossy(), self.dir.display(), self.error)?;
        match self.restored {
            true => f.write_str("the previous files are back"),
            false => write!(f, "the previous files that are not back are in {}", self.kept.display()),
        }
    }
}

impl std::error::Error for Failure {}

/// Refuses an install `upgrade` must not replace: one a package manager owns, or any folder but a release's, such as
/// `~/.local/bin`, where the `opencode` the upgrade adds could hide another install.
pub fn check_dir(executable: &Path, dir: &Path) -> error::Result<()> {
    let text = executable.to_string_lossy();
    if text.contains("/Cellar/") || text.contains("/nix/store/") {
        bail!("{} belongs to a package manager; update it with that", executable.display());
    }
    let server = fs::symlink_metadata(dir.join(SERVER)).is_ok_and(|meta| meta.is_file());
    if !server || !dir.join(SERVER_VERSION).is_file() {
        bail!(
            "{} is not an opencode-native release folder, which has its own opencode and opencode.version beside \
             opencode-native. Unpack a release into a folder of its own and link opencode-native from there",
            dir.display()
        );
    }
    Ok(())
}

/// The lock one upgrade holds, taken without waiting.
pub fn lock(locks: &Path) -> Result<lock::Lock, lock::Error> {
    lock::acquire(locks, "native-upgrade", &lock::Options { timeout: Duration::ZERO, ..Default::default() })
}

/// Deletes the staging folders in `dir`, which hold only downloads, and the backups in `.opencode-native-old` whose swap
/// marked them done: all but programs that still run, and the marker until nothing else is left. Nothing else; only
/// under [`lock`], so a running upgrade keeps its own.
pub fn sweep(fs: &impl Fs, dir: &Path) {
    let old = dir.join(OLD);
    for parent in [dir, old.as_path()] {
        let Ok(names) = fs.list(parent) else { continue };
        for entry in
            names.iter().filter(|name| name.to_string_lossy().starts_with(STAGING)).map(|name| parent.join(name))
        {
            if parent == dir || fs.exists(&entry.join(SWEEP)) {
                // Each one tried, past a running program that stays.
                let mut emptied = true;
                for name in fs.list(&entry).unwrap_or_default().iter().filter(|name| name.as_os_str() != SWEEP) {
                    emptied &= fs.remove(&entry.join(name)).is_ok();
                }
                if emptied {
                    let _ = fs.remove(&entry);
                }
            }
        }
    }
    if fs.list(&old).is_ok_and(|names| names.is_empty()) {
        let _ = fs.remove(&old);
    }
}

/// [`sweep`] at a start on Windows, beside a release and while no upgrade runs. One failed lookup when an upgrade left
/// nothing.
#[cfg(any(windows, test))]
pub fn sweep_if_idle(fs: &impl Fs, dir: &Path, locks: &Path) {
    if !fs.exists(&dir.join(OLD)) || !fs.exists(&dir.join(SERVER_VERSION)) {
        return;
    }
    if let Ok(_lock) = lock(locks) {
        sweep(fs, dir);
    }
}

#[cfg(test)]
mod simulation;

#[cfg(test)]
mod tests {
    use super::*;
    use opencode_util::hash::sha256_hex;
    use opencode_util::temp::{TempDir, tempdir};

    const NAME: &str = "opencode-native-1.2.3-test";

    type Entry = (String, &'static str, EntryType);

    fn file(path: &str, contents: &'static str) -> Entry {
        (format!("{NAME}/{path}"), contents, EntryType::Regular)
    }

    fn release() -> Vec<Entry> {
        vec![
            (NAME.to_owned(), "", EntryType::Directory),
            file(CLIENT, "new client"),
            file(SERVER, "new server"),
            file(SERVER_VERSION, "2.0.0"),
            file("licenses/LICENSE", "MIT"),
        ]
    }

    // Writes `entries` as a gzipped tar in `dir` and unpacks it there, with `expected` as the checksum, or the
    // archive's own, and `stop` as the interruption.
    fn unpack_in(dir: &Path, entries: &[Entry], expected: Option<&str>, stop: bool) -> error::Result<PathBuf> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (path, contents, kind) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_size(contents.len() as u64);
            // `set_path` refuses the `..` and absolute paths of a hostile archive.
            header.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_cksum();
            builder.append(&header, contents.as_bytes()).unwrap();
        }
        let bytes = builder.into_inner().unwrap().finish().unwrap();
        let archive = dir.join("archive.tar.gz");
        fs::write(&archive, &bytes).unwrap();
        let digest = sha256_hex(&bytes);
        unpack(&archive, &digest, expected.unwrap_or(&digest), &dir.join("staging"), NAME, || stop)
    }

    #[test]
    fn unpacks_only_a_release_folder_of_files() {
        let dir = tempdir().unwrap();
        let folder = unpack_in(dir.path(), &release(), None, false).unwrap();
        assert_eq!(fs::read_to_string(folder.join(CLIENT)).unwrap(), "new client");
        assert_eq!(fs::read_to_string(folder.join("licenses/LICENSE")).unwrap(), "MIT");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |file: &str| fs::metadata(folder.join(file)).unwrap().permissions().mode() & 0o777;
            assert_eq!([mode(CLIENT), mode(SERVER), mode(SERVER_VERSION)], [0o755, 0o755, 0o644]);
        }

        let hostile = [
            file("../escaped", "x"),
            ("other/file".to_owned(), "x", EntryType::Regular),
            (format!("/{NAME}/rooted"), "x", EntryType::Regular),
            (format!("{NAME}/link"), "", EntryType::Symlink),
            (format!("{NAME}/hard"), "", EntryType::Link),
            (format!("{NAME}/fifo"), "", EntryType::Fifo),
        ];
        for entry in hostile {
            let dir = tempdir().unwrap();
            let entries: Vec<Entry> = release().into_iter().chain([entry.clone()]).collect();
            assert!(unpack_in(dir.path(), &entries, None, false).is_err(), "{}", entry.0);
            assert!(!dir.path().join("staging/escaped").exists() && !dir.path().join("staging/other").exists());
        }
        let dir = tempdir().unwrap();
        let incomplete: Vec<Entry> = release().into_iter().filter(|entry| !entry.0.ends_with(SERVER_VERSION)).collect();
        let error = unpack_in(dir.path(), &incomplete, None, false).unwrap_err();
        assert!(error.to_string().contains("has no opencode.version"), "{error}");
    }

    #[test]
    fn a_wrong_checksum_or_an_interruption_unpacks_nothing() {
        let dir = tempdir().unwrap();
        let error = unpack_in(dir.path(), &release(), Some(&"0".repeat(64)), false).unwrap_err();
        assert!(error.to_string().contains("SHA256SUMS lists 0000"), "{error}");
        assert_eq!(unpack_in(dir.path(), &release(), None, true).unwrap_err().to_string(), INTERRUPTED);
        assert!(!dir.path().join("staging").exists());
    }

    #[test]
    fn the_unpacked_size_is_capped() {
        let read = |left, stop| io::copy(&mut Capped { inner: &[0u8; 8][..], left, stop: || stop }, &mut io::sink());
        assert_eq!(read(8, false).unwrap(), 8);
        assert!(read(7, false).is_err());
        assert_eq!(read(8, true).unwrap_err().to_string(), INTERRUPTED);
    }

    fn write(dir: &Path, files: &[(&str, &str)]) {
        for (name, contents) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
    }

    // The simulation's file system, on disk: version 2 lands, and the sweep takes only the backup its swap marked.
    #[test]
    fn real_files_swap_in_and_only_a_marked_backup_is_swept() {
        let dir = tempdir().unwrap();
        let old = [(CLIENT, "1"), (SERVER, "1"), (SERVER_VERSION, "1"), ("licenses/a.txt", "1"), ("notes.txt", "mine")];
        write(dir.path(), &old);
        let unmarked = dir.path().join(OLD).join(".opencode-upgrade-unmarked");
        write(&unmarked, &[(SERVER, "a crashed upgrade's")]);
        let staging = TempDir::with_prefix(dir.path(), STAGING).unwrap();
        let new =
            [(CLIENT, "2"), (SERVER, "2"), (SERVER_VERSION, "2"), ("licenses/a.txt", "2"), ("licenses/b.txt", "2")];
        write(&staging.path().join("release"), &new);
        replace(&RealFs, dir.path(), staging.path(), &staging.path().join("release")).unwrap();
        sweep(&RealFs, dir.path());
        let read = |path: &Path| fs::read_to_string(path).unwrap();
        assert!(new.iter().all(|(name, _)| read(&dir.path().join(name)) == "2"));
        assert_eq!(read(&dir.path().join("notes.txt")), "mine");
        assert!(!dir.path().join(OLD).join(staging.path().file_name().unwrap()).exists(), "the marked backup went");
        assert_eq!(read(&unmarked.join(SERVER)), "a crashed upgrade's");
    }

    #[test]
    fn only_a_release_folder_is_replaced() {
        let dir = tempdir().unwrap();
        let client = dir.path().join(CLIENT);
        let refused = |dir: &Path| check_dir(&client, dir).unwrap_err().to_string().contains("not an opencode-native");
        assert!(refused(dir.path()), "a lone opencode-native, as in ~/.local/bin");
        write(dir.path(), &[(SERVER, "a separate TypeScript install")]);
        assert!(refused(dir.path()), "no opencode.version");
        write(dir.path(), &[(SERVER_VERSION, "1.0.0")]);
        check_dir(&client, dir.path()).unwrap();
        #[cfg(unix)]
        {
            fs::remove_file(dir.path().join(SERVER)).unwrap();
            std::os::unix::fs::symlink("/usr/bin/opencode", dir.path().join(SERVER)).unwrap();
            assert!(refused(dir.path()), "a link to another install");
        }
        for owned in ["/opt/homebrew/Cellar/opencode-native/1.0/bin", "/nix/store/abc-opencode-native/bin"] {
            assert!(check_dir(&Path::new(owned).join(CLIENT), dir.path()).unwrap_err().to_string().contains("package"));
        }
    }
}
