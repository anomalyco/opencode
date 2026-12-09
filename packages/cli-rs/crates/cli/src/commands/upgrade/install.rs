//! Unpacks a downloaded release beside the install and moves it in.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use opencode_util::bundle::SERVER;
use opencode_util::error::{self, Context as _};
use opencode_util::{bail, busy};
use tar::EntryType;

const CLIENT: &str = if cfg!(windows) { "opencode-native.exe" } else { "opencode-native" };

/// The server's version, which a release ships beside it.
const SERVER_VERSION: &str = "opencode.version";

/// More than a release unpacks to (about 400 MB), less than a gzip bomb would write.
const MAX_UNPACKED: u64 = 1 << 30;

/// Checks the downloaded `archive`'s `digest` against the `expected` one from the release's SHA256SUMS, then unpacks
/// its one folder, `name`, into `staging` and returns that. Only files and folders inside `name` unpack: a link,
/// a device or a path that leaves `name` fails the whole archive.
pub fn unpack(archive: &Path, digest: &str, expected: &str, staging: &Path, name: &str) -> error::Result<PathBuf> {
    if digest != expected {
        bail!("The download's SHA-256 is {digest}, but the release's SHA256SUMS lists {expected}");
    }
    let folder = staging.join(name);
    let mut left = MAX_UNPACKED;
    let mut archive = tar::Archive::new(GzDecoder::new(fs::File::open(archive)?));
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
                left = left.checked_sub(entry.size()).context("The archive unpacks to more than 1 GiB")?;
                fs::create_dir_all(target.parent().unwrap_or(staging))?;
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(
                    &mut options,
                    if inside == Path::new(CLIENT) || inside == Path::new(SERVER) { 0o755 } else { 0o644 },
                );
                io::copy(&mut entry, &mut options.open(&target)?)?;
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

/// Moves each entry of `unpacked` into `dir`, after the entry it replaces moves into `backup`. When a move fails, the
/// moves so far are undone, so `dir` holds the old files again. `unpacked` and `backup` are inside `dir`, so each move
/// is a rename on one file system: a running program keeps its file, and none is ever written in place.
pub fn swap(dir: &Path, unpacked: &Path, backup: &Path) -> error::Result<()> {
    fs::create_dir_all(backup)?;
    let mut names = fs::read_dir(unpacked)?.map(|entry| Ok(entry?.file_name())).collect::<io::Result<Vec<_>>>()?;
    names.sort();
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    for name in &names {
        let target = dir.join(name);
        let keep = fs::symlink_metadata(&target).is_ok().then(|| (target.clone(), backup.join(name)));
        for (from, to) in keep.into_iter().chain([(unpacked.join(name), target.clone())]) {
            // On Windows a scanner may hold a file for a moment.
            if let Err(error) = busy::rename(&from, &to) {
                let restored =
                    done.iter().rev().fold(true, |restored, (from, to)| busy::rename(to, from).is_ok() && restored);
                let fate = match restored {
                    true => "the previous files are back".to_owned(),
                    false => format!("the previous files are in {}", backup.display()),
                };
                bail!("Could not move {} into {}: {error}; {fate}", name.to_string_lossy(), dir.display());
            }
            done.push((from, to));
        }
    }
    Ok(())
}

/// Refuses an install `upgrade` must not replace: one a package manager owns, or one in a shared folder such as
/// `~/.local/bin`, where an `opencode` without the `opencode.version` of a release folder is a separate install.
pub fn check_dir(executable: &Path, dir: &Path) -> error::Result<()> {
    let text = executable.to_string_lossy();
    if text.contains("/Cellar/") || text.contains("/nix/store/") {
        bail!("{} belongs to a package manager; update it with that", executable.display());
    }
    let server = fs::symlink_metadata(dir.join(SERVER));
    if server.is_ok_and(|meta| meta.is_symlink() || !dir.join(SERVER_VERSION).is_file()) {
        bail!(
            "{} is not the opencode of an opencode-native release, so `upgrade` would replace another install. Unpack \
             a release into a folder of its own and link opencode-native from there",
            dir.join(SERVER).display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencode_util::hash::sha256_hex;
    use opencode_util::temp::tempdir;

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
    // archive's own.
    fn unpack_in(dir: &Path, entries: &[Entry], expected: Option<&str>) -> error::Result<PathBuf> {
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
        unpack(&archive, &digest, expected.unwrap_or(&digest), &dir.join("staging"), NAME)
    }

    #[test]
    fn unpacks_only_a_release_folder_of_files() {
        let dir = tempdir().unwrap();
        let folder = unpack_in(dir.path(), &release(), None).unwrap();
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
            assert!(unpack_in(dir.path(), &entries, None).is_err(), "{}", entry.0);
            assert!(!dir.path().join("staging/escaped").exists() && !dir.path().join("staging/other").exists());
        }
        let dir = tempdir().unwrap();
        let incomplete: Vec<Entry> = release().into_iter().filter(|entry| !entry.0.ends_with(SERVER_VERSION)).collect();
        let error = unpack_in(dir.path(), &incomplete, None).unwrap_err();
        assert!(error.to_string().contains("has no opencode.version"), "{error}");
    }

    #[test]
    fn a_wrong_checksum_unpacks_nothing() {
        let dir = tempdir().unwrap();
        let error = unpack_in(dir.path(), &release(), Some(&"0".repeat(64))).unwrap_err();
        assert!(error.to_string().contains("SHA256SUMS lists 0000"), "{error}");
        assert!(!dir.path().join("staging").exists());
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

    #[test]
    fn swaps_the_release_in_and_rolls_back_a_failed_swap() {
        let old =
            [(CLIENT, "old client"), (SERVER, "old server"), (SERVER_VERSION, "1.0.0"), ("licenses/LICENSE", "old")];
        let new =
            [(CLIENT, "new client"), (SERVER, "new server"), (SERVER_VERSION, "2.0.0"), ("licenses/LICENSE", "new")];
        let dir = tempdir().unwrap();
        let (unpacked, backup) = (dir.path().join(".staging/release"), dir.path().join(".staging/backup"));
        write(dir.path(), &old);
        write(dir.path(), &[("notes.txt", "the user's")]);
        write(&unpacked, &new);
        // A folder where the old server's backup goes makes that move fail after `licenses` moved.
        write(&backup, &[(&format!("{SERVER}/in-the-way"), "")]);
        let error = swap(dir.path(), &unpacked, &backup).unwrap_err();
        assert!(error.to_string().contains("the previous files are back"), "{error}");
        for (name, contents) in old {
            assert_eq!(read(dir.path(), name), contents, "{name} is restored");
        }
        for (name, contents) in new {
            assert_eq!(read(&unpacked, name), contents, "{name} is unpacked again");
        }

        fs::remove_dir_all(backup.join(SERVER)).unwrap();
        swap(dir.path(), &unpacked, &backup).unwrap();
        for ((name, old), (_, new)) in old.into_iter().zip(new) {
            assert_eq!((read(dir.path(), name), read(&backup, name)), (new.to_owned(), old.to_owned()), "{name}");
        }
        assert_eq!(read(dir.path(), "notes.txt"), "the user's");
    }

    #[test]
    fn refuses_a_folder_another_install_shares() {
        let dir = tempdir().unwrap();
        let client = dir.path().join(CLIENT);
        check_dir(&client, dir.path()).unwrap();
        write(dir.path(), &[(SERVER, "a separate TypeScript install")]);
        assert!(check_dir(&client, dir.path()).unwrap_err().to_string().contains("not the opencode of"));
        write(dir.path(), &[(SERVER_VERSION, "1.0.0")]);
        check_dir(&client, dir.path()).unwrap();
        #[cfg(unix)]
        {
            fs::remove_file(dir.path().join(SERVER)).unwrap();
            std::os::unix::fs::symlink("/usr/bin/opencode", dir.path().join(SERVER)).unwrap();
            assert!(check_dir(&client, dir.path()).is_err(), "a link to another install");
        }
        for owned in ["/opt/homebrew/Cellar/opencode-native/1.0/bin", "/nix/store/abc-opencode-native/bin"] {
            assert!(check_dir(&Path::new(owned).join(CLIENT), dir.path()).unwrap_err().to_string().contains("package"));
        }
    }
}
