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

/// Where Windows keeps the programs an upgrade replaced, in a staging folder's name, until they no longer run.
const OLD: &str = ".opencode-native-old";

/// More than a release's archive or its unpacked files (about 400 MB), less than a gzip bomb would write.
pub const MAX_SIZE: u64 = 1 << 30;

/// Checks the downloaded `archive`'s `digest` against the `expected` one from the release's SHA256SUMS, then unpacks
/// its one folder, `name`, into `staging` and returns that. Only files and folders inside `name` unpack: a link,
/// a device or a path that leaves `name` fails the whole archive. `stop` ends it between entries.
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
    let mut archive = tar::Archive::new(Capped { inner: GzDecoder::new(fs::File::open(archive)?), left: MAX_SIZE });
    for entry in archive.entries()? {
        if stop() {
            bail!(INTERRUPTED);
        }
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

/// Reads `inner` and fails past `left` bytes, which counts the archive's headers too, not only its files.
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.left = self.left.checked_sub(read as u64).ok_or_else(|| io::Error::other("The archive is over 1 GiB"))?;
        Ok(read)
    }
}

/// Moves each entry of `unpacked` into `dir` by `rename`, after the entry it replaces moves to a backup: in `staging`,
/// or on Windows, which cannot delete a running program, in `.opencode-native-old` until [`sweep`]. Each move is a
/// rename inside `dir`, so a running program keeps its file and none is written in place. A failed move undoes the
/// ones before it; what cannot be put back stays in an `opencode-native-backup-…` folder in `dir`, which outlives
/// `staging` and every sweep.
pub fn replace(
    dir: &Path,
    staging: &Path,
    unpacked: &Path,
    rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> error::Result<()> {
    let id = staging.file_name().unwrap_or_default();
    let backup = match cfg!(windows) {
        true => dir.join(OLD).join(id),
        false => staging.join("backup"),
    };
    fs::create_dir_all(&backup)?;
    let mut names = fs::read_dir(unpacked)?.map(|entry| Ok(entry?.file_name())).collect::<io::Result<Vec<_>>>()?;
    names.sort();
    let Err(mut failure) = swap(dir, unpacked, &backup, &names, rename) else {
        // The renames on disk before the old files go.
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        return Ok(());
    };
    if !failure.restored {
        let kept = dir.join(id.to_string_lossy().replacen(STAGING, "opencode-native-backup-", 1));
        if busy::rename(&backup, &kept).is_ok() {
            failure.kept = kept;
        }
    }
    Err(failure.into())
}

fn swap(
    dir: &Path,
    unpacked: &Path,
    backup: &Path,
    names: &[OsString],
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), Failure> {
    let paths = |name: &OsString| [dir, backup, unpacked].map(|parent| parent.join(name));
    let mut moved = Vec::new();
    for name in names {
        let [target, old, new] = paths(name);
        let had = fs::symlink_metadata(&target).is_ok();
        let (error, restored) = if had && let Err(error) = rename(&target, &old) {
            (error, true)
        } else if let Err(error) = rename(&new, &target) {
            (error, !had || rename(&old, &target).is_ok())
        } else {
            moved.push((name, had));
            continue;
        };
        // Newest first, and the old entry back only once the new one is out of its way, so that each stays whole.
        let restored = moved.iter().rev().fold(restored, |restored, (name, had)| {
            let [target, old, new] = paths(name);
            rename(&target, &new).is_ok() && (!had || rename(&old, &target).is_ok()) && restored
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

/// Deletes the staging folders of killed upgrades in `dir`, and the replaced programs in `.opencode-native-old` that no
/// longer run; nothing else. Only under [`lock`], so a running upgrade keeps its own.
pub fn sweep(dir: &Path) {
    let old = dir.join(OLD);
    for parent in [dir, &old] {
        let Ok(entries) = fs::read_dir(parent) else { continue };
        for entry in entries.flatten().filter(|entry| entry.file_name().to_string_lossy().starts_with(STAGING)) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    let _ = fs::remove_dir(&old);
}

/// [`sweep`] at a start on Windows, beside a release and while no upgrade runs. One failed lookup when an upgrade left
/// nothing.
#[cfg(any(windows, test))]
pub fn sweep_if_idle(dir: &Path, locks: &Path) {
    if !dir.join(OLD).exists() || !dir.join(SERVER_VERSION).is_file() {
        return;
    }
    if let Ok(_lock) = lock(locks) {
        sweep(dir);
    }
}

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
        let read = |left| io::copy(&mut Capped { inner: &[0u8; 8][..], left }, &mut io::sink());
        assert_eq!(read(8).unwrap(), 8);
        assert!(read(7).is_err());
    }

    fn write(dir: &Path, files: &[(&str, &str)]) {
        for (name, contents) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
    }

    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name)).unwrap()
    }

    const OLD_FILES: [(&str, &str); 4] =
        [(CLIENT, "old client"), (SERVER, "old server"), (SERVER_VERSION, "1.0.0"), ("licenses/LICENSE", "old")];
    const NEW_FILES: [(&str, &str); 4] =
        [(CLIENT, "new client"), (SERVER, "new server"), (SERVER_VERSION, "2.0.0"), ("licenses/LICENSE", "new")];

    // An install of the old files with a file of the user's, and a staging folder with the new ones unpacked.
    fn install() -> (TempDir, TempDir, PathBuf) {
        let dir = tempdir().unwrap();
        write(dir.path(), &OLD_FILES);
        write(dir.path(), &[("notes.txt", "the user's")]);
        let staging = TempDir::with_prefix(dir.path(), STAGING).unwrap();
        let unpacked = staging.path().join(NAME);
        write(&unpacked, &NEW_FILES);
        (dir, staging, unpacked)
    }

    // A rename that fails where `fails` says, as a scanner holding a file would.
    fn failing(fails: impl Fn(&Path, &Path) -> bool) -> impl FnMut(&Path, &Path) -> io::Result<()> {
        move |from, to| if fails(from, to) { Err(io::Error::other("held")) } else { busy::rename(from, to) }
    }

    #[test]
    fn a_failed_swap_is_undone_and_a_later_one_lands() {
        let (dir, staging, unpacked) = install();
        let held = dir.path().join(SERVER);
        // `licenses` sorts first and moves in; moving the old server out fails.
        let error = replace(dir.path(), staging.path(), &unpacked, failing(|from, _| from == held)).unwrap_err();
        let failure = error.downcast_ref::<Failure>().unwrap();
        assert!(failure.restored && failure.name == SERVER, "{error}");
        assert!(error.to_string().ends_with("the previous files are back"), "{error}");
        for ((name, old), (_, new)) in OLD_FILES.into_iter().zip(NEW_FILES) {
            assert_eq!((read(dir.path(), name), read(&unpacked, name)), (old.to_owned(), new.to_owned()), "{name}");
        }

        replace(dir.path(), staging.path(), &unpacked, busy::rename).unwrap();
        for (name, new) in NEW_FILES {
            assert_eq!(read(dir.path(), name), new, "{name}");
        }
        assert_eq!(read(dir.path(), "notes.txt"), "the user's");
    }

    #[test]
    fn what_a_failed_undo_leaves_outlives_staging() {
        let (dir, staging, unpacked) = install();
        let (held, stuck) = (dir.path().join(SERVER), unpacked.join("licenses"));
        // Moving the new `licenses` back fails too, so the old one stays in the backup.
        let fails = failing(|from, to| from == held || to == stuck);
        let error = replace(dir.path(), staging.path(), &unpacked, fails).unwrap_err();
        assert!(!error.downcast_ref::<Failure>().unwrap().restored, "{error}");
        drop(staging);
        let kept = PathBuf::from(error.to_string().rsplit_once(" are in ").unwrap().1);
        assert!(kept.file_name().unwrap().to_string_lossy().starts_with("opencode-native-backup-"), "{error}");
        assert_eq!(read(&kept, "licenses/LICENSE"), "old");
        assert_eq!(read(dir.path(), SERVER), "old server", "the entries after it never moved");
        sweep(dir.path());
        assert!(kept.exists(), "a sweep keeps it");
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

    #[test]
    fn a_sweep_deletes_only_staging_folders_and_waits_for_a_running_upgrade() {
        let (dir, locks) = (tempdir().unwrap(), tempdir().unwrap());
        let left = [".opencode-upgrade-1/archive", ".opencode-native-old/.opencode-upgrade-2/opencode.exe"];
        let kept = ["opencode-native-backup-3/opencode", ".opencode-native-old/other", ".tmp-4/x", SERVER_VERSION];
        write(dir.path(), &left.iter().chain(&kept).map(|name| (*name, "")).collect::<Vec<_>>());
        let upgrade = lock(locks.path()).unwrap();
        sweep_if_idle(dir.path(), locks.path());
        assert!(left.iter().all(|name| dir.path().join(name).exists()), "an upgrade runs");
        drop(upgrade);
        sweep_if_idle(dir.path(), locks.path());
        assert!(left.iter().all(|name| !dir.path().join(name).exists()));
        assert!(kept.iter().all(|name| dir.path().join(name).exists()));
    }
}
