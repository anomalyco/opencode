//! Export Logs, as Desktop's `writeDebugArchive` (`desktop/src/main/native/logging.ts`): a zip
//! in the Downloads folder named `opencode-debug-<UTC stamp>.zip`, holding `manifest.json`,
//! the last day's files from this app's logs (`desktop/`) and the local server's
//! (`server-1/`), each cut to its last 50 MB, then shown selected in the file manager with
//! toast feedback.

#[cfg(target_arch = "wasm32")]
mod web {
    use opencode_kernel::Slot;

    use crate::App;

    #[derive(Default)]
    pub(crate) struct ExportLogs;

    pub(crate) static EXPORT_LOGS: Slot<ExportLogs> = Slot::new();

    pub(crate) fn poll(_: &mut App) -> bool {
        false
    }

    impl App {
        pub(crate) fn export_logs(&mut self) {}
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use web::{EXPORT_LOGS, poll};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::fs::File;
    use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, TryRecvError};

    use opencode_i18n::t;
    use opencode_kernel::Slot;
    use serde_json::{Value, json};

    use crate::App;
    use crate::status_toast;

    /// Files older than this stay out (`EXPORT_WINDOW`).
    const WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
    /// A larger file exports its tail (`MAX_EXPORT_FILE_SIZE`): server logs grow without rotation.
    const MAX_FILE: u64 = 50 * 1024 * 1024;

    /// Per-window export-logs state machine slot.
    pub(crate) static EXPORT_LOGS: Slot<ExportLogs> = Slot::new();

    #[derive(Default)]
    pub(crate) struct ExportLogs {
        next_attempt: u64,
        phase: Phase,
    }

    #[derive(Default)]
    enum Phase {
        #[default]
        Idle,
        Exporting {
            attempt: u64,
            waiting_toast: u64,
            rx: mpsc::Receiver<Outcome>,
        },
    }

    struct Outcome {
        attempt: u64,
        result: Result<PathBuf, String>,
    }

    enum Event {
        Request,
        Started {
            attempt: u64,
            waiting_toast: u64,
            rx: mpsc::Receiver<Outcome>,
        },
        WaitingToastUpdated {
            attempt: u64,
            waiting_toast: u64,
        },
        Finished(Outcome),
        ChannelClosed {
            attempt: u64,
        },
    }

    enum Effect {
        None,
        BeginExport {
            attempt: u64,
        },
        PulseWaiting {
            attempt: u64,
            waiting_toast: u64,
        },
        Complete {
            waiting_toast: u64,
            result: Result<PathBuf, String>,
        },
    }

    fn step(state: &mut ExportLogs, event: Event) -> Effect {
        match (&mut state.phase, event) {
            (Phase::Idle, Event::Request) => {
                state.next_attempt = state.next_attempt.wrapping_add(1);
                Effect::BeginExport { attempt: state.next_attempt }
            }
            (Phase::Exporting { attempt, waiting_toast, .. }, Event::Request) => {
                Effect::PulseWaiting { attempt: *attempt, waiting_toast: *waiting_toast }
            }
            (Phase::Idle, Event::Started { attempt, waiting_toast, rx }) => {
                state.phase = Phase::Exporting { attempt, waiting_toast, rx };
                Effect::None
            }
            (
                Phase::Exporting { attempt, waiting_toast, .. },
                Event::WaitingToastUpdated { attempt: a, waiting_toast: id },
            ) if a == *attempt => {
                *waiting_toast = id;
                Effect::None
            }
            (Phase::Exporting { attempt, waiting_toast, .. }, Event::Finished(outcome))
                if outcome.attempt == *attempt =>
            {
                let waiting_toast = *waiting_toast;
                state.phase = Phase::Idle;
                Effect::Complete { waiting_toast, result: outcome.result }
            }
            (Phase::Exporting { attempt, waiting_toast, .. }, Event::ChannelClosed { attempt: a })
                if a == *attempt =>
            {
                let waiting_toast = *waiting_toast;
                state.phase = Phase::Idle;
                Effect::Complete { waiting_toast, result: Err(worker_stopped()) }
            }
            _ => Effect::None,
        }
    }

    /// The worker's channel closed without an outcome; outlined off `step`'s common transitions.
    #[cold]
    #[inline(never)]
    fn worker_stopped() -> String {
        "The export worker stopped unexpectedly.".to_owned()
    }

    impl App {
        /// Writes the debug log archive off the app's thread, reveals it in the file manager,
        /// and surfaces progress and completion (or any error) via status toasts.
        pub(crate) fn export_logs(&mut self) {
            let effect = step(self.kernel.slots.get_mut(&EXPORT_LOGS), Event::Request);
            match effect {
                Effect::PulseWaiting { attempt, waiting_toast: previous_toast } => {
                    let waiting_toast =
                        status_toast::waiting(self, t!("rune.exportLogs.exporting"));
                    if waiting_toast != previous_toast {
                        status_toast::dismiss_id(self, previous_toast);
                        let _ = step(
                            self.kernel.slots.get_mut(&EXPORT_LOGS),
                            Event::WaitingToastUpdated { attempt, waiting_toast },
                        );
                    }
                }
                Effect::BeginExport { attempt } => {
                    let Some(downloads) = crate::dirs::downloads() else {
                        status_toast::fail(
                            self,
                            t!("rune.exportLogs.failed"),
                            t!("rune.exportLogs.noDownloads"),
                        );
                        return;
                    };
                    let now = *self.now_ms;
                    let logs = crate::dirs::logs();
                    let server_logs = server_log_roots();
                    let engine_profile = self.workspace_panes.browser.host.engine_profile_dir();
                    let waker = (*self.waker).clone();
                    let (tx, rx) = mpsc::channel();
                    let spawn = std::thread::Builder::new().name("export-logs".into()).spawn(move || {
                        let result = write_archive(
                            now,
                            attempt,
                            &downloads,
                            logs.as_deref(),
                            &server_logs,
                            engine_profile.as_deref(),
                        );
                        match &result {
                            Ok(path) => reveal(path),
                            Err(e) => eprintln!("export logs: {e}"),
                        }
                        drop(tx.send(Outcome {
                            attempt,
                            result: result.map_err(|e| e.to_string()),
                        }));
                        if let Some(waker) = waker {
                            waker();
                        }
                    });
                    match spawn {
                        Ok(_) => {
                            let waiting_toast =
                                status_toast::waiting(self, t!("rune.exportLogs.exporting"));
                            let _ = step(
                                self.kernel.slots.get_mut(&EXPORT_LOGS),
                                Event::Started { attempt, waiting_toast, rx },
                            );
                        }
                        Err(e) => {
                            eprintln!("export logs: {e}");
                            status_toast::fail(
                                self,
                                t!("rune.exportLogs.failed"),
                                status_toast::plain(&e.to_string()),
                            );
                        }
                    }
                }
                Effect::None | Effect::Complete { .. } => {}
            }
        }
    }

    /// Polls an in-flight log export; does zero work while idle.
    pub(crate) fn poll(s: &mut App) -> bool {
        let event = {
            let slot = s.kernel.slots.untracked(&EXPORT_LOGS);
            let Phase::Exporting { attempt, rx, .. } = &slot.phase else {
                return false;
            };
            match rx.try_recv() {
                Ok(outcome) => Event::Finished(outcome),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => Event::ChannelClosed { attempt: *attempt },
            }
        };
        let Effect::Complete { waiting_toast, result } =
            step(s.kernel.slots.get_mut(&EXPORT_LOGS), event)
        else {
            return false;
        };
        status_toast::dismiss_id(s, waiting_toast);
        match result {
            Ok(path) => {
                let (title, description) = status_toast::noted(
                    s,
                    t!("rune.exportLogs.done").to_owned(),
                    path.display().to_string(),
                );
                let entry = status_toast::Entry {
                    icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
                    action: Some(status_toast::ToastAction::Reveal(
                        reveal_label().to_owned(),
                        path,
                    )),
                    ..status_toast::Entry::new(title, description, false)
                };
                status_toast::show(s, entry, Some(status_toast::DURATION));
            }
            Err(why) => {
                status_toast::fail(s, t!("rune.exportLogs.failed"), status_toast::plain(&why));
            }
        }
        true
    }

    fn reveal_label() -> &'static str {
        #[cfg(target_os = "windows")]
        {
            t!("rune.image.revealExplorer")
        }
        #[cfg(target_os = "macos")]
        {
            t!("rune.image.revealFinder")
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            t!("rune.image.revealFolder")
        }
    }

    /// The local server's log folder (`serverLogRoots`): `~/.local/share/opencode/log`.
    fn server_log_roots() -> Vec<PathBuf> {
        let home = crate::dirs::home();
        if home.is_empty() {
            return Vec::new();
        }
        vec![Path::new(&home).join(".local").join("share").join("opencode").join("log")]
    }

    fn write_archive(
        now: i64,
        attempt: u64,
        downloads: &Path,
        logs: Option<&Path>,
        server_logs: &[PathBuf],
        engine_profile: Option<&Path>,
    ) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(downloads)?;
        let iso = crate::motion_log::iso(now as f64);
        let stamp_str = stamp(&iso);
        let output = unique_output(downloads, &stamp_str);
        let temp = downloads.join(format!(
            ".opencode-debug-{stamp_str}-{}-{attempt}.zip.part",
            std::process::id()
        ));
        let write_result = write_zip(&temp, now, &iso, logs, server_logs, engine_profile);
        if let Err(e) = write_result {
            drop(std::fs::remove_file(&temp));
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&temp, &output) {
            // If another export claimed `output` in the same instant, try one fresh suffix.
            let fallback = unique_output(downloads, &stamp_str);
            if fallback != output && std::fs::rename(&temp, &fallback).is_ok() {
                return Ok(fallback);
            }
            drop(std::fs::remove_file(&temp));
            return Err(e);
        }
        Ok(output)
    }

    fn unique_output(downloads: &Path, stamp_str: &str) -> PathBuf {
        let base = ["opencode-debug-", stamp_str].concat();
        let first = downloads.join([base.as_str(), ".zip"].concat());
        if !first.exists() {
            return first;
        }
        for n in 2..=999 {
            let candidate = downloads.join(format!("{base}-{n}.zip"));
            if !candidate.exists() {
                return candidate;
            }
        }
        downloads.join(format!("{base}-{}.zip", std::process::id()))
    }

    fn write_zip(
        dest: &Path,
        now: i64,
        iso: &str,
        logs: Option<&Path>,
        server_logs: &[PathBuf],
        engine_profile: Option<&Path>,
    ) -> std::io::Result<()> {
        let cutoff = now - WINDOW_MS;
        let mut files = Vec::new();
        if let Some(dir) = logs {
            collect(dir, "desktop", cutoff, &mut files);
        }
        for (i, dir) in server_logs.iter().enumerate() {
            collect(dir, &format!("server-{}", i + 1), cutoff, &mut files);
        }
        // Include only the host-side engine lifecycle logs (never Chromium debug.log / stderr, which can hold URLs).
        if let Some(profile) = engine_profile {
            collect_named(profile, "browser-engine", &["engine-host.log", "engine-host.prev.log"], cutoff, &mut files);
        }
        let mut zip = Zip::new(BufWriter::new(File::create(dest)?), dos_time(iso));
        let mut truncated: Vec<&str> = Vec::new();
        let mut skipped: Vec<Value> = Vec::new();
        // Reserve one slot for `manifest.json` so `Zip::count` (u16) never overflows.
        let max_files = usize::from(u16::MAX) - 1;
        for f in files.iter().take(max_files) {
            match read_tail(&f.path) {
                Ok((data, was_truncated)) => {
                    if was_truncated {
                        truncated.push(f.name.as_str());
                    }
                    zip.add(&f.name, &data)?;
                }
                Err(e) => {
                    skipped.push(json!({ "file": f.name, "error": e.to_string() }));
                }
            }
        }
        let manifest = json!({
            "generated": iso,
            "version": crate::updater::build_version(),
            "channel": crate::updater::build_channel(),
            "name": "OpenCode (Rune)",
            "packaged": !cfg!(debug_assertions),
            "platform": platform(),
            "arch": arch(),
            "userData": crate::dirs::data().map(|d| d.display().to_string()),
            "logs": logs.map(|d| d.display().to_string()),
            "serverLogs": server_logs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>(),
            "truncated": truncated,
            "skipped": skipped,
        });
        zip.add("manifest.json", serde_json::to_string_pretty(&manifest).unwrap_or_default().as_bytes())?;
        zip.finish()
    }

    /// Reads up to the last `MAX_FILE` bytes of `path`, returning `(bytes, truncated)`.
    fn read_tail(path: &Path) -> std::io::Result<(Vec<u8>, bool)> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let offset = len.saturating_sub(MAX_FILE);
        if offset > 0 {
            file.seek(SeekFrom::Start(offset))?;
        }
        let mut data = Vec::with_capacity((len.min(MAX_FILE) as usize).saturating_add(1));
        file.take(MAX_FILE).read_to_end(&mut data)?;
        Ok((data, offset > 0))
    }

    struct Entry {
        name: String,
        path: PathBuf,
    }

    /// Every regular file under `dir` changed in the last day, named `<prefix>/<path in dir>`.
    /// Skips symlinks, heap snapshots, and lock sentinels (e.g. historical `perf/.perf.lock`
    /// files or active Windows mandatory locks that fail reads with `ERROR_LOCK_VIOLATION`).
    fn collect(dir: &Path, prefix: &str, cutoff: i64, out: &mut Vec<Entry>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let file_name = e.file_name();
                let name = [prefix, "/", &*file_name.to_string_lossy()].concat();
                collect(&e.path(), &name, cutoff, out);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let file_name = e.file_name();
            let file_name = file_name.to_string_lossy();
            if should_skip(&file_name) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as i64);
            if modified < cutoff {
                continue;
            }
            out.push(Entry { name: [prefix, "/", &*file_name].concat(), path: e.path() });
        }
    }

    fn collect_named(dir: &Path, prefix: &str, names: &[&str], cutoff: i64, out: &mut Vec<Entry>) {
        for &file_name in names {
            let path = dir.join(file_name);
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                continue;
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as i64);
            if modified < cutoff {
                continue;
            }
            out.push(Entry { name: [prefix, "/", file_name].concat(), path });
        }
    }

    fn should_skip(file_name: &str) -> bool {
        file_name.ends_with(".heapsnapshot") || file_name.ends_with(".lock")
    }

    /// `20261108T031502`: the UTC time without separators (`stamp()`).
    fn stamp(iso: &str) -> String {
        let prefix = &iso[..iso.len().min(19)];
        let mut out = String::with_capacity(prefix.len());
        for b in prefix.bytes() {
            if b != b'-' && b != b':' {
                out.push(b as char);
            }
        }
        out
    }

    /// The UTC time `iso` as a zip entry's DOS time and date.
    fn dos_time(iso: &str) -> [u16; 2] {
        let n = |r: std::ops::Range<usize>| iso.get(r).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
        let (y, mo, d, h, mi, s) = (n(0..4).max(1980), n(5..7), n(8..10), n(11..13), n(14..16), n(17..19));
        [h << 11 | mi << 5 | (s / 2), (y - 1980) << 9 | mo << 5 | d]
    }

    /// Node's `process.platform` and `process.arch` names, as Desktop's manifest has them.
    fn platform() -> &'static str {
        match std::env::consts::OS {
            "windows" => "win32",
            "macos" => "darwin",
            other => other,
        }
    }

    fn arch() -> &'static str {
        match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            other => other,
        }
    }

    /// Shows `file` selected in the system's file manager (`shell.showItemInFolder`).
    fn reveal(file: &Path) {
        let path_str = file.to_string_lossy();
        if harness_log::record("reveal", &[("path", &path_str)]) {
            return;
        }
        if crate::headless() || crate::dirs::rooted() {
            eprintln!("export logs: wrote {}", file.display());
            return;
        }
        if let Err(e) = harness_log::reveal(&path_str) {
            eprintln!("export logs: shell reveal failed ({e}), trying fallback");
            reveal_fallback(file);
        }
    }

    /// Fallback reveal when `harness_log::reveal` declines a redirected/junction Downloads path.
    fn reveal_fallback(file: &Path) {
        #[cfg(target_os = "windows")]
        let spawned = {
            use std::os::windows::process::CommandExt;
            let s = file.to_string_lossy();
            if s.contains(['"', '\0', '\r', '\n']) {
                eprintln!("export logs: reveal fallback refused unsafe path");
                return;
            }
            // Explorer requires `/select,"<path>"` (quotes after the comma); `Command::arg` would
            // quote the entire token as `"/select,<path>"` and fail whenever `<path>` has spaces.
            std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{s}\"")).spawn()
        };
        #[cfg(target_os = "macos")]
        let spawned = std::process::Command::new("/usr/bin/open").args(["-R", "--"]).arg(file).spawn();
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let spawned = std::process::Command::new("xdg-open").arg(file.parent().unwrap_or(file)).spawn();
        if let Err(e) = spawned {
            eprintln!("export logs: reveal: {e}");
        }
    }

    /// A zip writer for deflated entries (PKZIP 2.0, no data descriptors, so every unzipper and
    /// macOS Archive Utility read it).
    struct Zip<W: Write> {
        out: W,
        /// Every entry's DOS time and date.
        time: [u16; 2],
        at: u64,
        central: Vec<u8>,
        count: u16,
    }

    impl<W: Write> Zip<W> {
        fn new(out: W, time: [u16; 2]) -> Self {
            Zip { out, time, at: 0, central: Vec::new(), count: 0 }
        }

        fn add(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(data)?;
            let packed = enc.finish()?;
            let crc = crc32fast::hash(data);
            let (name, offset) = (name.as_bytes(), u32::try_from(self.at).unwrap_or(u32::MAX));
            let sizes = [
                u32::try_from(packed.len()).unwrap_or(u32::MAX),
                u32::try_from(data.len()).unwrap_or(u32::MAX),
            ];
            let time = self.time;
            // Version 20, UTF-8 names (bit 11), deflate.
            // Fixed-size header fields copy as slices (`extend_from_slice` memcpy, not per-byte `extend`).
            let common = |h: &mut Vec<u8>| {
                h.extend_from_slice(&20u16.to_le_bytes());
                h.extend_from_slice(&(1u16 << 11).to_le_bytes());
                h.extend_from_slice(&8u16.to_le_bytes());
                h.extend_from_slice(&time[0].to_le_bytes());
                h.extend_from_slice(&time[1].to_le_bytes());
                h.extend_from_slice(&crc.to_le_bytes());
                h.extend_from_slice(&sizes[0].to_le_bytes());
                h.extend_from_slice(&sizes[1].to_le_bytes());
                h.extend_from_slice(&(name.len() as u16).to_le_bytes());
                h.extend_from_slice(&0u16.to_le_bytes());
            };
            let mut local = Vec::with_capacity(30 + name.len());
            local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            common(&mut local);
            local.extend_from_slice(name);
            self.out.write_all(&local)?;
            self.out.write_all(&packed)?;
            self.at += (local.len() + packed.len()) as u64;
            let c = &mut self.central;
            c.reserve(46 + name.len());
            c.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            c.extend_from_slice(&20u16.to_le_bytes());
            common(c);
            // Comment length, disk, internal and external attributes.
            c.extend_from_slice(&[0u8; 10]);
            c.extend_from_slice(&offset.to_le_bytes());
            c.extend_from_slice(name);
            self.count += 1;
            Ok(())
        }

        fn finish(mut self) -> std::io::Result<()> {
            let size = self.central.len() as u32;
            self.out.write_all(&self.central)?;
            let mut end = [0u8; 22];
            end[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
            end[8..10].copy_from_slice(&self.count.to_le_bytes());
            end[10..12].copy_from_slice(&self.count.to_le_bytes());
            end[12..16].copy_from_slice(&size.to_le_bytes());
            end[16..20].copy_from_slice(&u32::try_from(self.at).unwrap_or(u32::MAX).to_le_bytes());
            self.out.write_all(&end)?;
            self.out.flush()
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{EXPORT_LOGS, poll};
