//! The installing itself, shared by the pages and `--silent`.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use win_install::{DLL, EXE, InstallLocation, Product};

mod prestage;

/// The app: a `.tar.zst` (or legacy `.zip`) of its install folder (see `build.rs`).
static PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.bin"));

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const DETACHED_PROCESS: u32 = 0x0000_0008;
/// How long a running copy has to close on its own before setup ends it.
const CLOSE_GRACE: Duration = Duration::from_secs(10);

pub fn product() -> Product {
    Product::from_build(
        option_env!("OPENCODE_RUNE_WINDOW_TITLE"),
        option_env!("OPENCODE_RUNE_BUNDLE_ID"),
        option_env!("OPENCODE_RUNE_BUILD_CHANNEL"),
        option_env!("OPENCODE_RUNE_URL_SCHEME"),
        option_env!("OPENCODE_RUNE_VERSION").filter(|v| !v.is_empty()).unwrap_or(env!("CARGO_PKG_VERSION")),
    )
}

/// What the command line asked for.
#[derive(Clone, Default)]
pub struct Args {
    pub stage: bool,
    pub updated: bool,
    pub force_run: bool,
    pub explicit_silent: bool,
    pub silent: bool,
    pub desktop_shortcut: bool,
    pub launch: bool,
    pub dir: Option<PathBuf>,
    pub log: Option<PathBuf>,
}

impl Args {
    fn parse() -> Args {
        let mut a = Args::default();
        let flags: Vec<OsString> = std::env::args_os().skip(1).collect();
        let mut it = flags.iter();
        let mut nsis_tail = None;
        while let Some(flag) = it.next() {
            match flag.to_str().unwrap_or_default() {
                "--stage" => a.stage = true,
                "--updated" => {
                    a.updated = true;
                    a.silent = true;
                }
                "--force-run" => a.force_run = true,
                "--silent" | "/S" => {
                    a.silent = true;
                    a.explicit_silent = true;
                }
                "--desktop-shortcut" => a.desktop_shortcut = true,
                "--launch" => a.launch = true,
                "--dir" => a.dir = it.next().map(PathBuf::from),
                "--log" => a.log = it.next().map(PathBuf::from),
                s if s.eq_ignore_ascii_case("/NCRC") => {}
                s if s.starts_with("--package-file=") => {}
                s if s.starts_with("/D=") || s.starts_with("/d=") => {
                    a.dir = Some(nsis_path(&s[3..]));
                    nsis_tail = Some((s, it.as_slice()));
                    continue;
                }
                _ => continue,
            }
            // A switch after /D= makes it a normal argv option, not an NSIS raw tail.
            nsis_tail = None;
        }
        if let Some(path) = nsis_tail.and_then(|(flag, rest)| raw_nsis_dir(flag, rest)) {
            a.dir = Some(path);
        }
        if a.updated {
            a.launch = a.force_run || !a.explicit_silent;
        }
        a
    }

    pub fn log(&self, line: &str) {
        if self.updated || self.stage {
            writeln!(std::io::stderr(), "{line}").ok();
        }
        let Some(path) = &self.log else { return };
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let msg = format!("[setup pid {}] {line}\n", std::process::id());
            f.write_all(msg.as_bytes()).ok();
        }
    }
}

/// Normal argv already handles a quoted /D=. For NSIS's unquoted trailing /D= recover the
/// original separator whitespace, which argv discards. Match from the end so a /D= string
/// inside some other quoted argument never becomes an install directory.
fn raw_nsis_dir(flag: &str, rest: &[OsString]) -> Option<PathBuf> {
    if rest.is_empty() {
        return None;
    }
    let raw = win_install::raw_command_line()?;
    let tail = raw.trim_end_matches([' ', '\t']);
    let before = rest.iter().rev().try_fold(tail, |line, arg| {
        let prefix = line.strip_suffix(arg.to_str()?)?;
        prefix.ends_with([' ', '\t']).then(|| prefix.trim_end_matches([' ', '\t']))
    })?;
    let prefix = before.strip_suffix(flag)?;
    prefix.ends_with([' ', '\t']).then(|| nsis_path(&tail[prefix.len() + 3..]))
}

fn nsis_path(value: &str) -> PathBuf {
    let unquoted = value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(value);
    PathBuf::from(unquoted)
}

pub fn run() -> i32 {
    let args = Args::parse();
    let p = product();
    if args.stage {
        return match prestage::prepare(&p, &args) {
            Ok(()) => 0,
            Err(e) => {
                args.log(&format!("update not unpacked before restart: {e}"));
                2
            }
        };
    }
    let location = match InstallLocation::resolve(&p, args.dir.as_deref(), args.updated) {
        Ok(Some(location)) => location,
        Ok(None) => {
            args.log("update skipped: no installed copy remains");
            return 0;
        }
        Err(e) => {
            args.log(&e);
            return 1;
        }
    };
    let root = location.root();
    if !args.silent {
        return crate::pages::run(&p, &location, &args);
    }
    match install(&p, &location, args.desktop_shortcut, args.updated, &|line| args.log(line)) {
        Ok(()) if args.launch => launch(root, &args),
        Ok(()) if args.updated => 0,
        Ok(()) => {
            // Nobody waits on a silent install's last moment: Windows' check of the new exe is paid here.
            first_start(root, &args.log).join().ok();
            0
        }
        Err(e) => {
            args.log(&format!("couldn't install: {e}"));
            1
        }
    }
}

/// Installs the payload at the selected location and registers it.
pub fn install(p: &Product, location: &InstallLocation, desktop_shortcut: bool, updated: bool, log: &dyn Fn(&str)) -> Result<(), String> {
    let root = location.root();
    if PAYLOAD.is_empty() {
        return Err("This setup was built without the app, so there's nothing to install.".into());
    }
    let started = std::time::Instant::now();
    log(&format!("installing {} {} into {}", p.name(), p.version(), root.display()));
    let parent = root.parent().ok_or("The install folder has no parent folder.")?;
    std::fs::create_dir_all(parent).map_err(|e| path_error(parent, &e))?;
    // Two installers must not interleave root swaps and registration. Preloading uses a
    // separate lock, so an unfinished stage never prevents a normal install.
    let _setup = prestage::exclusive(root, "setup.lock")?;
    location.revalidate(p)?;
    let staging = beside(root, &format!("setup-{}", std::process::id()));
    // Validate a cache hit or unpack the embedded archive while the running app closes.
    let has_prestage = prestage::present(root);
    let (closed, prepared) = std::thread::scope(|scope| {
        if has_prestage {
            let reader = scope.spawn(|| prestage::cached(root));
            let closed = location.close_running(CLOSE_GRACE, !updated);
            let prepared = match reader.join() {
                Ok(Ok(stage)) => Prepared::Preloaded(stage),
                Ok(Err(e)) => {
                    log(&format!("ignoring preloaded update: {e}"));
                    Prepared::Fallback
                }
                Err(_) => {
                    log("couldn't inspect preloaded update");
                    Prepared::Fallback
                }
            };
            (closed, prepared)
        } else {
            let unpacker = scope.spawn(|| unpack(&staging));
            let closed = location.close_running(CLOSE_GRACE, !updated);
            let app = match unpacker.join() {
                Ok(result) => result,
                Err(_) => Err("couldn't unpack the app".into()),
            };
            (closed, Prepared::Unpacked(app))
        }
    });
    if !closed {
        if matches!(prepared, Prepared::Unpacked(_)) {
            win_install::remove_dir(&staging);
        }
        return Err(format!("{} is still running. Close it and try again.", p.name()));
    }
    let replaces_electron = location.atomic_receipt();
    let (preloaded, unpacked_app) = match prepared {
        Prepared::Preloaded(stage) => (swap(root, Source::Preloaded(stage), replaces_electron, log)?, None),
        Prepared::Unpacked(app) => (false, Some(app)),
        Prepared::Fallback => (false, None),
    };
    if preloaded {
        log("installed the preloaded update");
    } else {
        let result = unpacked_app
            .unwrap_or_else(|| unpack(&staging))
            .and_then(|app| swap(root, Source::Unpacked(&app), replaces_electron, log));
        win_install::remove_dir(&staging);
        result?;
    }
    if let Err(e) = prestage::cleanup(root) {
        log(&format!("preload cleanup: {e}"));
    }
    // Conservatively sweep superseded updater stages beside `root` now that `p.version()` is installed.
    sweep_superseded_updater_bundles(root, p.version());
    // Other channels retain their best-effort receipt; the updater repairs it from registration.
    if !replaces_electron && let Err(e) = win_install::write_receipt(root) {
        log(&e);
    }
    let unpacked = started.elapsed();
    let changed = std::thread::scope(|scope| {
        let writing = (!preloaded).then(|| scope.spawn(|| flush(root)));
        let changed = win_install::register(p, root, desktop_shortcut);
        if let Some(worker) = writing {
            match worker.join() {
                Ok(Ok((n, elapsed))) => log(&format!("Windows wrote {n} programs to the disk in {} µs", elapsed.as_micros())),
                Ok(Err(e)) => log(&format!("couldn't flush all programs: {e}")),
                Err(_) => log("couldn't flush installed programs"),
            }
        }
        changed
    });
    let changed = changed?;
    location.finish(p, desktop_shortcut, log)?;
    log(&format!("registered {} (Start menu{}, Apps & features, {}://, notification identity)", p.name(), if desktop_shortcut { ", desktop" } else { "" }, p.scheme()));
    changed.iter().for_each(|line| log(line));
    log(&format!("installed in {} µs ({} µs to put the files in place, {} µs to register)", started.elapsed().as_micros(), unpacked.as_micros(), (started.elapsed() - unpacked).as_micros()));
    Ok(())
}

/// Unpacks the embedded payload into `staging` and returns the app's folder in it.
/// `.tar.zst` payloads stream directly from memory via libzstd; legacy `.zip` payloads fall back
/// to Windows' own bsdtar on standard input (no path in argv, avoiding ANSI code-page corruption).
fn unpack(staging: &Path) -> Result<PathBuf, String> {
    // Clear any leftover directory from an earlier crashed process that happened to share this PID.
    if !win_install::remove_dir(staging) {
        return Err(format!("couldn't clear {}", staging.display()));
    }
    std::fs::create_dir(staging).map_err(|e| path_error(staging, &e))?;
    if tar_zst::is_zstd(PAYLOAD) {
        tar_zst::unpack_slice(PAYLOAD, staging, tar_zst::Policy { symlinks: false, ..Default::default() })?;
    } else {
        let zip = staging.join("payload.zip");
        std::fs::write(&zip, PAYLOAD).map_err(|e| format!("couldn't write the app: {e}"))?;
        let archive = std::fs::File::open(&zip).map_err(|e| format!("couldn't read the app: {e}"))?;
        let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let out = Command::new(system.join("System32").join("tar.exe"))
            .args(["-xf", "-"])
            .current_dir(staging)
            .stdin(archive)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("couldn't run tar: {e}"))?;
        std::fs::remove_file(&zip).ok();
        if !out.status.success() {
            return Err(format!("couldn't unpack the app: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    if staging.join(EXE).is_file() {
        return Ok(staging.to_path_buf());
    }
    // Exactly one folder holding the exe: look at no more than two, with no list.
    let mut dirs = std::fs::read_dir(staging).map_err(|e| e.to_string())?.flatten().filter(entry_is_dir).map(|e| e.path());
    match (dirs.next(), dirs.next()) {
        (Some(one), None) if one.join(EXE).is_file() => Ok(one),
        _ => Err(format!("The app in this setup has no {EXE}.")),
    }
}

/// `<path>: <error>`, for a folder setup couldn't make; off the install's straight path.
#[cold]
#[inline(never)]
fn path_error(path: &Path, e: &std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

fn entry_is_dir(entry: &std::fs::DirEntry) -> bool {
    entry.file_type().is_ok_and(|ft| if ft.is_symlink() { entry.path().is_dir() } else { ft.is_dir() })
}

/// Has Windows write every program and library of the new install to the disk now, while the
/// Installing page still shows; returns how many and how long it took.
///
/// Windows doesn't map a file as an image while bytes of it are only in its file cache: the
/// first run of a build `tar` had just unpacked waited 775 to 1,481 ms for that (the 146 MiB
/// library, n = 8, a folder Windows Defender doesn't scan), against 26 to 29 ms once the files
/// were flushed, and it is per file, not per MiB. Left alone it takes Windows 20 to 60 s.
/// The setup's own first start (`first_start`) begins when the last page shows, so a Launch
/// within a second of that page waited with it: 1,030 to 1,454 ms, against 15 to 80 ms after
/// a flush. The flush takes 1 to 2 s of the Installing page instead.
fn flush(root: &Path) -> Result<(usize, Duration), String> {
    let started = std::time::Instant::now();
    let mut programs = 0;
    let mut error = None;
    prestage::walk(root, &mut |path, directory| {
        if !directory && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe") || x.eq_ignore_ascii_case("dll")) {
            match OpenOptions::new().write(true).open(path).and_then(|file| file.sync_all()) {
                Ok(()) => programs += 1,
                Err(e) => error = Some(path_error(path, &e)),
            }
        }
        Ok(())
    })?;
    match error {
        Some(e) => Err(e),
        None => Ok((programs, started.elapsed())),
    }
}

enum Prepared {
    Preloaded(prestage::Cached),
    Unpacked(Result<PathBuf, String>),
    Fallback,
}

enum Source<'a> {
    Unpacked(&'a Path),
    Preloaded(prestage::Cached),
}

/// Put the bundle in place on the same volume. `false` means a cache donor couldn't move;
/// the old install has been restored and it is safe to retry from the embedded archive.
fn swap(root: &Path, mut source: Source<'_>, replaces_electron: bool, log: &dyn Fn(&str)) -> Result<bool, String> {
    // Keep the installed version available during the final inspection. Only the two renames
    // need the install path to change; the source files stay pinned until the second rename.
    if let Source::Preloaded(stage) = &source && let Err(e) = stage.check_pins() {
        log(&format!("ignoring preloaded update: {e}"));
        return Ok(false);
    }
    // Share `.{root_name}.install.lock` with `rune-update`'s `--apply-update` supervisor across
    // the entire swap, receipt check, and rollback critical section.
    let _install_lock = win_install::acquire_install_lock(root, true)
        .map_err(|e| format!("couldn't lock {} for installation: {e}", root.display()))?;
    // Use the exact canonical `.{folder}.old-<pid>` path expected by `rune-update`'s startup
    // crash recovery (`repair_interrupted`) and sweep logic.
    let old = beside(root, &format!("old-{}", std::process::id()));
    prepare_old_dir(root, &old)?;
    let (replaced, in_place) = match rename_if_present(root, &old) {
        Ok(replaced) => {
            let placed = match &mut source {
                Source::Unpacked(app) => rename(app, root).map_err(|e| path_error(app, &e)),
                Source::Preloaded(stage) => stage.publish(root),
            };
            if let Err(e) = placed {
                if replaced {
                    rename(&old, root).map_err(|why| format!("{e}; couldn't restore {}: {why}", root.display()))?;
                }
                if matches!(source, Source::Preloaded(_)) {
                    log(&format!("couldn't use the preloaded update: {e}; unpacking the embedded archive"));
                    return Ok(false);
                }
                return Err(format!("couldn't put the app in {}: {e}", root.display()));
            }
            (replaced, false)
        }
        Err(e) if win_install::is_dir_hold_error(&e) && root.is_dir() => {
            // An open directory handle (Explorer, Defender, or a watcher) pins `root` against
            // whole-directory rename; swap child entries in place instead.
            let staged = match &mut source {
                Source::Unpacked(app) => *app,
                Source::Preloaded(stage) => {
                    stage.release_pins();
                    stage.path.as_path()
                }
            };
            let created_old_here = matches!(
                std::fs::symlink_metadata(&old),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound
            );
            if let Err((diag, restored)) = win_install::replace_root_dir(root, staged, &old, EXE, Some(DLL)) {
                if restored {
                    // Only remove an empty `.old-<pid>` shell created by this attempt; never
                    // delete a pre-existing or non-empty backup directory.
                    if created_old_here {
                        std::fs::remove_dir(&old).ok();
                    }
                    if matches!(source, Source::Preloaded(_)) {
                        log(&format!("couldn't use the preloaded update: {diag}; unpacking the embedded archive"));
                        return Ok(false);
                    }
                }
                return Err(format!("couldn't put the app in {}: {diag}", root.display()));
            }
            (true, true)
        }
        Err(e) => return Err(format!("couldn't move the installed version aside: {e}")),
    };
    // Keep Electron's files (including its registered uninstaller) until the new install
    // has a receipt. A failed receipt can then be retried from the same NSIS invocation.
    if replaces_electron && let Err(e) = win_install::write_receipt(root) {
        if in_place {
            let discard = beside(root, &format!("revert-{}", std::process::id()));
            let created_discard_here = matches!(
                std::fs::symlink_metadata(&discard),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound
            );
            if let Err((why, restored)) = win_install::replace_root_dir(root, &old, &discard, EXE, Some(DLL)) {
                if restored && created_discard_here {
                    std::fs::remove_dir(&discard).ok();
                }
                return Err(format!("{e}; couldn't restore {} from {}: {why}", root.display(), old.display()));
            }
            win_install::remove_dir(&discard);
        } else {
            let app = match &source {
                Source::Unpacked(app) => *app,
                Source::Preloaded(stage) => stage.path.as_path(),
            };
            rename(root, app).map_err(|why| format!("{e}; couldn't move the new app back to staging: {why}"))?;
            if replaced {
                rename(&old, root).map_err(|why| format!("{e}; couldn't restore {} from {}: {why}", root.display(), old.display()))?;
            }
        }
        return Err(e);
    }
    if replaced {
        log(if in_place { "replaced the installed version in place" } else { "replaced the installed version" });
        win_install::remove_dir(&old);
    }
    Ok(true)
}

/// Like [`rename`], returning `Ok(false)` immediately when `from` does not exist.
/// Retries for 10 s total (50 × 10 ms = 500 ms fast polling for quick exits, then 38 × 250 ms =
/// 9.5 s for slower exit or Defender holds) so normal transient holds still take the whole-folder
/// rename path and only persistent open directory handles fall back to in-place replacement.
fn rename_if_present(from: &Path, to: &Path) -> std::io::Result<bool> {
    const FAST_SLEEPS: usize = 50;
    const SLOW_SLEEPS: usize = 38;
    const TOTAL_SLEEPS: usize = FAST_SLEEPS + SLOW_SLEEPS;
    for attempt in 0..=TOTAL_SLEEPS {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) if attempt == TOTAL_SLEEPS => return Err(e),
            Err(_) => {
                let delay = if attempt < FAST_SLEEPS { 10 } else { 250 };
                std::thread::sleep(Duration::from_millis(delay));
            }
        }
    }
    Err(std::io::Error::other("rename failed"))
}

fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last = None;
    for _ in 0..40 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

/// Conservatively removes superseded `.<folder>.ready-*` and legacy `.<folder>.staged` updater
/// bundles beside `root` using `win_install`'s shared ownership and version checks.
fn sweep_superseded_updater_bundles(root: &Path, installed_version: &str) {
    let Some(parent) = root.parent() else { return };
    let folder = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if folder.is_empty() {
        return;
    }
    // Respect any active staged-update receipt beside `root` rather than bypassing receipt protection.
    let active_receipt = win_install::read_stage_receipt(root);
    let ctx = win_install::ReadySweepContext {
        current_version: installed_version,
        exe: win_install::EXE,
        companion_dll: Some(win_install::DLL),
        keep_ready: active_receipt.as_ref().map(|r| (r.dir.as_str(), r.version.as_str())),
        self_pid: std::process::id(),
    };
    let staged = format!(".{folder}.staged");
    let ready_prefix = format!(".{folder}.ready-");
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let retire = if let Some(rest) = win_install::strip_prefix_ci(&name, &ready_prefix) {
            win_install::should_retire_ready(&name, &path, rest, &ctx)
        } else if name.eq_ignore_ascii_case(&staged) {
            win_install::should_retire_legacy_staged(&name, &path, &ctx)
        } else {
            false
        };
        if retire {
            win_install::remove_dir(&path);
        }
    }
}

/// Ensures the canonical `.{folder}.old-<pid>` slot is vacant before swapping `root`, while
/// holding the shared `InstallLock`.
///
/// If a prior crashed process happened to share this PID:
/// - Only removes `old` when `root` is intact (`<root>\<EXE>` exists) AND `old` is an empty,
///   plain (non-reparse) directory via non-recursive `std::fs::remove_dir`.
/// - Fails closed with an actionable error if `old` is non-empty, not a plain directory, or
///   `root` is not intact so a pre-existing backup is never deleted before publication succeeds
///   and startup crash recovery (`repair_interrupted`) can still restore from `.old-<pid>`.
fn prepare_old_dir(root: &Path, old: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    let meta = match std::fs::symlink_metadata(old) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) => meta,
        Err(e) => return Err(path_error(old, &e)),
    };
    if !root.join(EXE).is_file() {
        return Err(format!(
            "previous backup {} already exists while {} is missing; launch the app or inspect the backup before retrying setup",
            old.display(),
            root.join(EXE).display(),
        ));
    }
    if meta.file_type().is_symlink()
        || !meta.is_dir()
        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Err(format!(
            "backup path {} already exists and is not a plain directory",
            old.display(),
        ));
    }
    if let Err(e) = std::fs::remove_dir(old) {
        return Err(format!(
            "previous backup {} already exists and is not empty ({e}); move or inspect it before retrying setup",
            old.display(),
        ));
    }
    Ok(())
}

/// `<parent>\.<folder>.<what>`, beside the install as the updater keeps its folders.
///
/// Built as an `OsString` sized once, so a folder name that isn't valid Unicode stays the same
/// name (`to_string_lossy` would put U+FFFD in it and stage beside a folder that isn't there).
fn beside(root: &Path, what: &str) -> PathBuf {
    let folder = root.file_name().unwrap_or_default();
    let mut name = OsString::with_capacity(folder.len() + what.len() + 2);
    name.push(".");
    name.push(folder);
    name.push(".");
    name.push(what);
    root.parent().unwrap_or(root).join(name)
}

/// Makes a process from the installed exe and ends it before a line of it runs, on a thread of
/// its own (as the updater does for a staged update: `features/updater/src/windows.rs`).
///
/// Windows Defender checks a new executable the first time a process is made from it, inside
/// `CreateProcess`, before that process exists; opening, reading or mapping the file does not
/// get the answer early. For this exe, unpacked as here into a folder Defender scans, that is
/// 372,854 to 704,455 µs of the person's first start (the signed build of 23 Nov, n = 3; an
/// unsigned one 900,000 µs). Windows keeps the answer for the file, so paid here, while the last
/// page shows, their own first start (its Launch box, or the Start menu later) has its process
/// after 2,000 to 3,500 µs (the updater's measure of the same call).
pub fn first_start(root: &Path, log: &Option<PathBuf>) -> std::thread::JoinHandle<()> {
    let (exe, args) = (root.join(EXE), Args { log: log.clone(), ..Args::default() });
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        match warm_image(&exe) {
            Ok(()) => args.log(&format!("Windows checked {} in {} µs", exe.display(), started.elapsed().as_micros())),
            Err(e) => args.log(&format!("couldn't check {} ahead: {e}", exe.display())),
        }
        // The GPU's cache for this exe, made now in a process nobody waits for (`--warm-gpu`):
        // Direct3D keeps it per user and per exe path, so the first launch finds its pipelines
        // compiled and its cache databases made. Below normal, so the last page stays smooth.
        let warm = Command::new(&exe)
            .arg("--warm-gpu")
            .env_remove("__COMPAT_LAYER")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .spawn();
        if let Err(e) = warm {
            args.log(&format!("couldn't warm the GPU's cache for {}: {e}", exe.display()));
        }
    })
}

fn warm_image(exe: &Path) -> std::io::Result<()> {
    let mut child = Command::new(exe).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW).spawn()?;
    child.kill()?;
    child.wait().map(drop)
}

/// Starts the installed app, in the user's home folder, as its Start menu shortcut does.
///
/// Without `__COMPAT_LAYER`: Windows starts a setup program with its Program Compatibility
/// Assistant's layer (`DetectorsAppHealth`) in the environment, and a process created with that
/// variable runs with ntdll's shim engine (`apphelp.dll` hooking every module before `main`):
/// the app's first start would take 6,320 µs longer than the Start menu's, and so would every
/// start the app itself made afterwards (an update's relaunch).
pub fn launch(root: &Path, args: &Args) -> i32 {
    let exe = root.join(EXE);
    let home = std::env::var_os("USERPROFILE").map_or_else(|| root.to_path_buf(), PathBuf::from);
    match Command::new(&exe)
        .current_dir(home)
        .env_remove("__COMPAT_LAYER")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS)
        .spawn()
    {
        Ok(child) => {
            args.log(&format!("started {} (pid {})", exe.display(), child.id()));
            0
        }
        Err(e) => {
            args.log(&format!("couldn't start {}: {e}", exe.display()));
            1
        }
    }
}
