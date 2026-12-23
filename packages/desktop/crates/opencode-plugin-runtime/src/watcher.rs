//! App-independent workspace-confined filesystem watcher (`Workspace.WatchPath`) and strict
//! pre-syscall path confinement with an explicit lifecycle state machine, deduplicated change
//! queue, off-thread watch setup, and automatic teardown on reload/stop.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod web {
    use std::rc::Rc;
    use rune_psychoscript::bridge::{HostCtx, Val};
    use rune_psychoscript::{Data, JsError, JsFn, JsResult, JsVal};
    /// Zero-sized placeholder on `wasm32`, where browsers cannot watch the local filesystem.
    #[derive(Default)]
    pub struct Watchers;
    impl Watchers {
        #[inline] pub fn has_pending(&self) -> bool { false }
        #[inline] pub fn is_busy(&self) -> bool { false }
        #[inline] pub fn drain(&self, _vm: u64) -> (Vec<(JsVal, Data)>, bool) { (Vec::new(), false) }
        #[inline] pub fn reap(&self, _keep_vm: Option<u64>) {}
        #[inline] pub fn watch(
            self: &Rc<Self>, _ctx: &mut HostCtx<'_>, _vm: u64, _script_signal: &JsFn,
            _waker: Option<rune::Waker>, _workspace_root: &str, _raw_path: &str,
        ) -> JsResult<Val> {
            Err(JsError::runtime("Workspace.WatchPath is not available on wasm32"))
        }
    }
}
#[cfg(target_arch = "wasm32")]
pub use web::Watchers;

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    MAX_DRAIN_PER_POLL, WatchEffect, WatchEvent, WatchPhase, Watchers, confine_parent,
    confine_path, normalize_lexical, relative_slash, step, validate_raw_path,
};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::borrow::Cow;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::path::{Component, Path, PathBuf};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    #[cfg(target_os = "linux")]
    use std::sync::{OnceLock, atomic::AtomicUsize};

    use rune_psychoscript::bridge::{HostCtx, Val};
    use rune_psychoscript::{Data, JsError, JsFn, JsResult, JsVal};

    use crate::js::{call_fn_val, method};

    /// Bounded queued path notifications per plugin half.
    const MAX_PENDING: usize = 512;

    /// Maximum watcher events delivered per poll so bursts do not stall a 120 Hz frame.
    pub const MAX_DRAIN_PER_POLL: usize = 64;

    /// Heavy directories skipped when recursively watching a parent directory.
    const IGNORED_DIRS: &[&str] = &[".git", "node_modules", "target", ".hg", ".svn"];

    /// Explicit lifecycle phase of a plugin filesystem watch.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WatchPhase {
        Watching,
        Closed,
    }

    /// Inputs driving [`step`].
    #[derive(Debug)]
    pub enum WatchEvent {
        FsChanged(String),
        CloseRequested,
    }

    /// Effects emitted by [`step`].
    #[derive(Debug, PartialEq, Eq)]
    pub enum WatchEffect {
        EmitChanged(String),
        StopWatcher,
    }

    /// Pure transition function for a filesystem watch handle.
    pub fn step(phase: &mut WatchPhase, event: WatchEvent) -> Option<WatchEffect> {
        match (*phase, event) {
            (WatchPhase::Watching, WatchEvent::FsChanged(rel)) => Some(WatchEffect::EmitChanged(rel)),
            (WatchPhase::Watching, WatchEvent::CloseRequested) => {
                *phase = WatchPhase::Closed;
                Some(WatchEffect::StopWatcher)
            }
            (WatchPhase::Closed, _) => None,
        }
    }

    /// Rejects UNC/device prefixes, `file:` URIs, control characters, trailing separators on write,
    /// and (on Windows) drive-relative/root-relative paths, NTFS ADS (`:`), and reserved device names
    /// BEFORE any OS syscall.
    pub fn validate_raw_path(raw: &str, for_write: bool) -> Result<(), String> {
        if raw.chars().any(|c| c == '\0' || c.is_control()) {
            return Err("path contains control characters".into());
        }
        if raw.trim_start().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
            return Err("file: URIs are not permitted".into());
        }
        let norm = if !raw.contains('\\') {
            Cow::Borrowed(raw)
        } else {
            Cow::Owned(raw.replace('\\', "/"))
        };
        let norm: &str = norm.as_ref();
        if norm.starts_with("//") || norm.starts_with("/??/") {
            return Err("UNC and device paths are not permitted".into());
        }
        if for_write && (norm.ends_with('/') || norm.is_empty() || norm == ".") {
            return Err("write target must be a file path".into());
        }
        #[cfg(windows)]
        {
            let bytes = norm.as_bytes();
            // Reject Windows drive-relative (`C:foo`) paths.
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes.get(2) != Some(&b'/') {
                return Err("drive-relative paths are not permitted".into());
            }
            // Reject root-relative paths like `\Windows` or `/Windows` without a drive prefix.
            if norm.starts_with('/') {
                return Err("root-relative paths are not permitted".into());
            }
            let body = if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
                &norm[3..]
            } else {
                norm
            };
            for seg in body.split('/') {
                if seg.is_empty() {
                    continue;
                }
                if seg.contains(':') {
                    return Err("alternate data streams and colon characters are not permitted".into());
                }
                if for_write && (seg.ends_with(' ') || seg.ends_with('.')) && seg != "." && seg != ".." {
                    return Err("trailing spaces or dots are not permitted on Windows".into());
                }
                if is_windows_reserved_name(seg) {
                    return Err(format!("reserved device name {seg:?} is not permitted"));
                }
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    fn is_windows_reserved_name(seg: &str) -> bool {
        let stem = seg.split('.').next().unwrap_or(seg).trim_end_matches(' ');
        matches!(
            stem.to_ascii_uppercase().as_str(),
            "CON" | "PRN" | "AUX" | "NUL"
                | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
                | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
        )
    }

    fn strip_verbatim(path: &Path) -> Cow<'_, Path> {
        #[cfg(windows)]
        match path.to_string_lossy() {
            Cow::Borrowed(s) => return Cow::Borrowed(Path::new(s.strip_prefix(r"\\?\").unwrap_or(s))),
            Cow::Owned(s) => if let Some(rest) = s.strip_prefix(r"\\?\") { return Cow::Owned(PathBuf::from(rest)); },
        }
        Cow::Borrowed(path)
    }

    #[cfg(windows)]
    fn os_str_eq_ci(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
        match (a.to_str(), b.to_str()) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
        }
    }

    fn path_starts_with_ci(path: &Path, root: &Path) -> bool {
        #[cfg(windows)]
        {
            let mut pc = path.components();
            for rc in root.components() {
                let Some(p) = pc.next() else { return false };
                if !os_str_eq_ci(p.as_os_str(), rc.as_os_str()) {
                    return false;
                }
            }
            true
        }
        #[cfg(not(windows))]
        {
            path.starts_with(root)
        }
    }

    fn path_eq_ci(a: &Path, b: &Path) -> bool {
        #[cfg(windows)]
        {
            os_str_eq_ci(a.as_os_str(), b.as_os_str())
        }
        #[cfg(not(windows))]
        {
            a == b
        }
    }

    /// Confines `raw` to `root` by canonicalizing ONLY the parent directory and joining the raw
    /// leaf name without following a leaf symlink. Used by `DeleteFileAsync` and `RenameFileAsync`
    /// so symlinks inside the workspace are unlinked or renamed directly rather than destroying or
    /// overwriting their target. Always refuses the workspace root itself.
    pub fn confine_parent(root: &str, raw: &str, for_write: bool) -> Result<(PathBuf, PathBuf), String> {
        if root.trim().is_empty() {
            return Err("no active workspace directory".into());
        }
        let trimmed = raw.trim().trim_end_matches(['/', '\\']);
        if trimmed.is_empty() || trimmed == "." {
            return Err("path must not be the workspace root".into());
        }
        validate_raw_path(trimmed, for_write)?;
        let canon_root = std::fs::canonicalize(root).map_err(|e| format!("workspace root unavailable: {e}"))?;
        let lex_root = normalize_lexical(&strip_verbatim(&canon_root))?;
        let input = Path::new(trimmed);
        let norm = if input.is_absolute() {
            normalize_lexical(input)?
        } else {
            normalize_lexical(&lex_root.join(input))?
        };
        if !path_starts_with_ci(&norm, &lex_root) || norm == lex_root {
            return Err("path escapes or targets the active workspace root".into());
        }
        let count = lex_root.components().count();
        let rel: PathBuf = norm.components().skip(count).collect();
        let leaf = rel.file_name().ok_or_else(|| "invalid file path".to_owned())?;
        let rel_parent = rel.parent().unwrap_or_else(|| Path::new(""));
        let parent_candidate = canon_root.join(rel_parent);
        let canon_parent =
            std::fs::canonicalize(&parent_candidate).map_err(|e| format!("parent directory unavailable: {e}"))?;
        if !canon_parent.starts_with(&canon_root) {
            return Err("parent directory escapes the active workspace".into());
        }
        let final_path = canon_parent.join(leaf);
        if final_path == canon_root {
            return Err("path must not be the workspace root".into());
        }
        Ok((canon_root, final_path))
    }

    /// Resolves `raw` inside `root` strictly, performing lexical confinement BEFORE any OS syscall
    /// on `raw` (preventing Windows SMB/UNC NTLM leaks and escape probing), then verifying physical
    /// containment via `canonicalize` and rejecting symlinks or dangling symlinks that escape.
    pub fn confine_path(root: &str, raw: &str, for_write: bool) -> Result<(PathBuf, PathBuf), String> {
        if root.trim().is_empty() {
            return Err("no active workspace directory".into());
        }
        let trimmed = raw.trim();
        if !trimmed.is_empty() || for_write {
            validate_raw_path(trimmed, for_write)?;
        }
        let canon_root = std::fs::canonicalize(root).map_err(|e| format!("workspace root unavailable: {e}"))?;
        if trimmed.is_empty() || trimmed == "." {
            if for_write {
                return Err("write target must be a file path".into());
            }
            return Ok((canon_root.clone(), canon_root));
        }
        let lex_root = normalize_lexical(&strip_verbatim(&canon_root))?;
        let input = Path::new(trimmed);
        let candidate = if input.is_absolute() {
            let norm_abs = normalize_lexical(input)?;
            if !path_starts_with_ci(&norm_abs, &lex_root) {
                return Err("path escapes the active workspace".into());
            }
            let count = lex_root.components().count();
            let rel: PathBuf = norm_abs.components().skip(count).collect();
            canon_root.join(rel)
        } else {
            let norm_rel = normalize_lexical(&lex_root.join(input))?;
            if !path_starts_with_ci(&norm_rel, &lex_root) {
                return Err("path escapes the active workspace".into());
            }
            let count = lex_root.components().count();
            let rel: PathBuf = norm_rel.components().skip(count).collect();
            canon_root.join(rel)
        };

        // Now safe to hit disk: candidate is guaranteed lexically inside canon_root.
        if let Ok(canon_target) = std::fs::canonicalize(&candidate) {
            if !canon_target.starts_with(&canon_root) {
                return Err("path escapes the active workspace".into());
            }
            return Ok((canon_root, canon_target));
        }
        // Walk up to the deepest existing entry (stopping at dangling symlinks via `symlink_metadata`)
        // so neither not-yet-created paths nor dangling symlinks can escape.
        let mut existing = candidate.as_path();
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        while std::fs::symlink_metadata(existing).is_err() {
            let Some(name) = existing.file_name() else {
                return Err("path escapes the active workspace".into());
            };
            tail.push(name.to_os_string());
            let Some(parent) = existing.parent() else {
                return Err("path escapes the active workspace".into());
            };
            existing = parent;
        }
        let canon_anc = std::fs::canonicalize(existing).map_err(|e| format!("cannot resolve path ancestor: {e}"))?;
        if !canon_anc.starts_with(&canon_root) {
            return Err("path escapes the active workspace".into());
        }
        let mut confined = canon_anc;
        for part in tail.into_iter().rev() {
            confined.push(part);
        }
        if !confined.starts_with(&canon_root) {
            return Err("path escapes the active workspace".into());
        }
        Ok((canon_root, confined))
    }

    /// Converts a canonical path inside `canon_root` to a workspace-relative `/`-separated string.
    pub fn relative_slash(canon_root: &Path, path: &Path) -> Option<String> {
        let rel = path.strip_prefix(canon_root).ok()?;
        let mut out = String::with_capacity(rel.as_os_str().len());
        for comp in rel.components() {
            if let Component::Normal(s) = comp {
                if !out.is_empty() {
                    out.push('/');
                }
                out.push_str(&s.to_string_lossy());
            }
        }
        Some(out)
    }

    pub fn normalize_lexical(path: &Path) -> Result<PathBuf, String> {
        let mut out = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::Prefix(p) => out.push(p.as_os_str()),
                Component::RootDir => out.push(comp.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !out.pop() {
                        return Err("path escapes the active workspace".into());
                    }
                }
                Component::Normal(part) => out.push(part),
            }
        }
        Ok(out)
    }

    #[derive(Default)]
    struct WatchInbox {
        queue: VecDeque<(u64, Arc<str>)>,
        set: HashSet<(u64, Arc<str>)>,
    }

    impl WatchInbox {
        fn push_dedup(&mut self, id: u64, rel: String) -> bool {
            let rel: Arc<str> = Arc::from(rel);
            if self.queue.len() >= MAX_PENDING {
                if self.set.contains(&(id, rel)) {
                    return false;
                }
                // Emit a single root/rescan marker ("") instead of silently dropping events.
                let marker: Arc<str> = Arc::from("");
                if self.set.insert((id, Arc::clone(&marker))) {
                    self.queue.push_back((id, marker));
                    return true;
                }
                return false;
            }
            if !self.set.insert((id, Arc::clone(&rel))) {
                return false;
            }
            self.queue.push_back((id, rel));
            true
        }
    }

    struct WatchEntry {
        vm: u64,
        phase: Arc<Mutex<WatchPhase>>,
        changed: JsVal,
        watcher: Arc<Mutex<Option<InstalledWatcher>>>,
    }

    impl WatchEntry {
        fn close(&self) {
            let effect = self.phase.lock().ok().and_then(|mut p| step(&mut p, WatchEvent::CloseRequested));
            if effect == Some(WatchEffect::StopWatcher) {
                let stopped = self.watcher.lock().ok().and_then(|mut w| w.take());
                drop(stopped);
            }
        }
    }

    /// All active `Workspace:WatchPath` handles owned by one plugin half.
    #[derive(Default)]
    pub struct Watchers {
        entries: RefCell<HashMap<u64, WatchEntry>>,
        inbox: Arc<Mutex<WatchInbox>>,
        has_pending: Arc<AtomicBool>,
    }

    impl Drop for Watchers {
        fn drop(&mut self) {
            self.reap(None);
        }
    }

    impl Watchers {
        /// Whether any filesystem change event is queued for draining (lock-free fast path).
        pub fn has_pending(&self) -> bool {
            self.has_pending.load(Ordering::Acquire)
        }

        /// Whether this half has any active file watchers.
        pub fn is_busy(&self) -> bool {
            !self.entries.borrow().is_empty()
        }

        /// Drains up to [`MAX_DRAIN_PER_POLL`] queued path change notifications for `vm`, returning
        /// `(deliveries, has_more)`.
        pub fn drain(&self, vm: u64) -> (Vec<(JsVal, Data)>, bool) {
            if !self.has_pending.load(Ordering::Acquire) {
                return (Vec::new(), false);
            }
            let mut popped = Vec::new();
            let has_more = {
                let Ok(mut q) = self.inbox.lock() else {
                    return (Vec::new(), false);
                };
                if q.queue.is_empty() {
                    self.has_pending.store(false, Ordering::Release);
                    return (Vec::new(), false);
                }
                let entries = self.entries.borrow();
                let mut remaining_for_vm = false;
                for _ in 0..q.queue.len() {
                    let Some((id, rel)) = q.queue.pop_front() else { break };
                    let Some(entry) = entries.get(&id) else {
                        q.set.remove(&(id, rel));
                        continue;
                    };
                    if entry.vm != vm {
                        q.queue.push_back((id, rel));
                    } else if popped.len() < MAX_DRAIN_PER_POLL {
                        q.set.remove(&(id, Arc::clone(&rel)));
                        popped.push((id, rel));
                    } else {
                        remaining_for_vm = true;
                        q.queue.push_back((id, rel));
                    }
                }
                self.has_pending.store(!q.queue.is_empty(), Ordering::Release);
                remaining_for_vm
            };
            let entries = self.entries.borrow();
            let mut out = Vec::with_capacity(popped.len());
            for (id, rel) in popped {
                let Some(entry) = entries.get(&id).filter(|e| e.vm == vm) else { continue };
                if entry.phase.lock().is_ok_and(|p| *p == WatchPhase::Watching) {
                    out.push((entry.changed.clone(), Data::List(vec![Data::String(String::from(&*rel))])));
                }
            }
            (out, has_more)
        }

        /// Closes and drops every watcher whose VM is not `keep_vm` and purges their queued events.
        pub fn reap(&self, keep_vm: Option<u64>) {
            let mut removed = Vec::new();
            self.entries.borrow_mut().retain(|&id, entry| {
                let keep = Some(entry.vm) == keep_vm;
                if !keep {
                    entry.close();
                    removed.push(id);
                }
                keep
            });
            if !removed.is_empty() && let Ok(mut q) = self.inbox.lock() {
                for _ in 0..q.queue.len() {
                    let Some((id, rel)) = q.queue.pop_front() else { break };
                    if removed.contains(&id) {
                        q.set.remove(&(id, rel));
                    } else {
                        q.queue.push_back((id, rel));
                    }
                }
                self.has_pending.store(!q.queue.is_empty(), Ordering::Release);
            }
        }

        /// Opens a confined watcher on `raw_path` inside `workspace_root` and returns a JS `WatchHandle`.
        pub fn watch(
            self: &Rc<Self>,
            ctx: &mut HostCtx<'_>,
            vm: u64,
            script_signal: &JsFn,
            waker: Option<rune::Waker>,
            workspace_root: &str,
            raw_path: &str,
        ) -> JsResult<Val> {
            let (canon_root, target) = confine_path(workspace_root, raw_path, false)
                .map_err(|e| JsError::runtime(format!("Workspace.WatchPath: {e}")))?;
            let is_dir = target.is_dir();
            let (watch_dir, target_file) = if is_dir {
                (target.clone(), None)
            } else {
                let parent = target
                    .parent()
                    .filter(|p| p.starts_with(&canon_root))
                    .ok_or_else(|| JsError::runtime("Workspace.WatchPath: parent escapes workspace"))?
                    .to_path_buf();
                (parent, Some(target))
            };
            // Skip heavy ignored dirs unless the caller explicitly targeted inside one (e.g. `.git/HEAD`).
            let skip_ignored = is_dir && !has_ignored_component(&canon_root, &watch_dir);

            let id = NEXT_WATCH.fetch_add(1, Ordering::Relaxed);
            let phase = Arc::new(Mutex::new(WatchPhase::Watching));
            let watcher_slot: Arc<Mutex<Option<InstalledWatcher>>> = Arc::new(Mutex::new(None));
            let sig_fn = script_signal.val(ctx);
            let changed_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
            let changed = JsVal::pin(ctx, changed_val)
                .ok_or_else(|| JsError::runtime("Workspace.WatchPath: failed to pin Changed signal"))?;

            let h = ctx.new_object(2);
            let k_changed = ctx.key("Changed");
            ctx.obj_set(h, k_changed, changed_val);
            let owner = Rc::downgrade(self);
            method(ctx, h, "Close", move |_, _| {
                if let Some(w) = owner.upgrade()
                    && let Some(entry) = w.entries.borrow_mut().remove(&id)
                {
                    entry.close();
                }
                Ok(Val::UNDEFINED)
            });

            self.entries.borrow_mut().insert(
                id,
                WatchEntry {
                    vm,
                    phase: phase.clone(),
                    changed,
                    watcher: watcher_slot.clone(),
                },
            );

            // Set up the OS watcher off the UI thread so recursive directory watches never stall frames.
            let inbox = self.inbox.clone();
            let has_pending = self.has_pending.clone();
            crate::tasks::run(move || {
                install_watcher(id, canon_root, watch_dir, is_dir, skip_ignored, target_file, phase, watcher_slot, inbox, has_pending, waker);
            });
            Ok(h)
        }
    }

    static NEXT_WATCH: AtomicU64 = AtomicU64::new(1);

    /// Half of `fs.inotify.max_user_watches`, clamped to a safe range shared by every watch root.
    #[cfg(target_os = "linux")]
    fn linux_inotify_budget() -> usize {
        static BUDGET: OnceLock<usize> = OnceLock::new();
        *BUDGET.get_or_init(|| {
            let raw = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches").ok();
            let limit = raw.and_then(|s| s.trim().parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(8192);
            (limit / 2).clamp(512, 8192)
        })
    }
    #[cfg(target_os = "linux")]
    static LINUX_WATCH_SLOTS: AtomicUsize = AtomicUsize::new(0);
    #[cfg(target_os = "linux")]
    fn try_reserve_linux_slot(budget: usize) -> bool {
        let mut current = LINUX_WATCH_SLOTS.load(Ordering::Acquire);
        while current < budget {
            let next = current + 1;
            match LINUX_WATCH_SLOTS.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
        false
    }
    #[cfg(target_os = "linux")]
    fn release_linux_slots(count: usize) {
        if count > 0 { LINUX_WATCH_SLOTS.fetch_sub(count, Ordering::AcqRel); }
    }
    /// RAII inotify reservation: dropping the watcher frees its slots for other roots.
    #[cfg(target_os = "linux")]
    #[derive(Default)]
    struct LinuxSlots {
        count: usize,
    }
    #[cfg(target_os = "linux")]
    impl LinuxSlots {
        fn mark_watched(&mut self) { self.count += 1; }
    }
    #[cfg(target_os = "linux")]
    impl Drop for LinuxSlots {
        fn drop(&mut self) { release_linux_slots(self.count); }
    }
    /// A live watcher plus the inotify slots it holds; both die together when it is replaced.
    struct InstalledWatcher {
        _watcher: notify::RecommendedWatcher,
        #[cfg(target_os = "linux")]
        _slots: LinuxSlots,
    }

    /// True when `path` is under `root` with an ignored segment; false on `..` so callers canonicalize.
    fn has_ignored_component(root: &Path, path: &Path) -> bool {
        path.strip_prefix(root).ok().is_some_and(|rel| {
            rel.components().try_fold(false, |ignored, c| match c {
                Component::ParentDir => None,
                Component::Normal(s) if s.to_str().is_some_and(|n| IGNORED_DIRS.contains(&n)) => Some(true),
                _ => Some(ignored),
            }).unwrap_or(false)
        })
    }

    /// Resolves an OS event path inside `canon_root`, falling back to canonicalizing its parent
    /// when the leaf was deleted or renamed away.
    fn resolve_event_path(canon_root: &Path, raw: &Path) -> Option<PathBuf> {
        if let Ok(canon) = std::fs::canonicalize(raw) {
            return canon.starts_with(canon_root).then_some(canon);
        }
        let name = raw.file_name()?;
        let parent = raw.parent()?;
        let canon_parent = std::fs::canonicalize(parent).ok()?;
        if !canon_parent.starts_with(canon_root) {
            return None;
        }
        Some(canon_parent.join(name))
    }

    #[allow(clippy::too_many_arguments)]
    fn install_watcher(
        id: u64,
        canon_root: PathBuf,
        watch_dir: PathBuf,
        is_dir: bool,
        skip_ignored: bool,
        target_file: Option<PathBuf>,
        phase: Arc<Mutex<WatchPhase>>,
        watcher_slot: Arc<Mutex<Option<InstalledWatcher>>>,
        inbox: Arc<Mutex<WatchInbox>>,
        has_pending: Arc<AtomicBool>,
        waker: Option<rune::Waker>,
    ) {
        if phase.lock().is_ok_and(|p| *p == WatchPhase::Closed) {
            return;
        }
        #[cfg(target_os = "linux")]
        let mut slots = LinuxSlots::default();
        let phase_cb = phase.clone();
        let lex_root_cb = strip_verbatim(&canon_root).into_owned();
        let root_cb = canon_root;
        let Ok(mut rec) = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            if matches!(ev.kind, notify::EventKind::Access(_)) || ev.paths.is_empty() {
                return;
            }
            let mut accepted = Vec::new();
            for p in ev.paths {
                if skip_ignored && has_ignored_component(&lex_root_cb, &strip_verbatim(&p)) { continue; }
                let Some(resolved) = resolve_event_path(&root_cb, &p) else { continue };
                if skip_ignored && has_ignored_component(&root_cb, &resolved) {
                    continue;
                }
                if let Some(ref only_file) = target_file
                    && !path_eq_ci(&resolved, only_file)
                {
                    continue;
                }
                if let Some(rel) = relative_slash(&root_cb, &resolved) { accepted.push(rel); }
            }
            if accepted.is_empty() { return; }
            {
                let Ok(mut ph) = phase_cb.lock() else { return };
                accepted.retain_mut(|rel| match step(&mut ph, WatchEvent::FsChanged(std::mem::take(rel))) {
                    Some(WatchEffect::EmitChanged(out)) => { *rel = out; true }
                    Some(WatchEffect::StopWatcher) | None => false,
                });
            }
            if accepted.is_empty() { return; }
            let mut pushed = false;
            if let Ok(mut q) = inbox.lock() {
                for rel in accepted { pushed |= q.push_dedup(id, rel); }
                if pushed { has_pending.store(true, Ordering::Release); }
            }
            if pushed && let Some(w) = &waker {
                w();
            }
        }) else {
            return;
        };
        use notify::Watcher as _;
        if !is_dir {
            #[cfg(target_os = "linux")]
            {
                use std::io::Write as _;
                let budget = linux_inotify_budget();
                if !try_reserve_linux_slot(budget) {
                    writeln!(std::io::stderr(), "WatchPath: inotify budget {budget} exhausted at {}", watch_dir.display()).ok();
                    return;
                }
                if let Err(err) = rec.watch(&watch_dir, notify::RecursiveMode::NonRecursive) {
                    release_linux_slots(1);
                    writeln!(std::io::stderr(), "WatchPath: cannot watch {}: {err}", watch_dir.display()).ok();
                    return;
                }
                slots.mark_watched();
            }
            #[cfg(not(target_os = "linux"))]
            if rec.watch(&watch_dir, notify::RecursiveMode::NonRecursive).is_err() {
                return;
            }
        } else {
            #[cfg(target_os = "linux")]
            {
                use std::io::Write as _;
                // Walk non-ignored dirs so inotify does not burn handles on `.git`/`node_modules`.
                const MAX_LINUX_DIRS: usize = 4096;
                let budget = linux_inotify_budget();
                let mut stack = vec![watch_dir];
                let mut count = 0usize;
                let mut reported_error = false;
                while let Some(dir) = stack.pop() {
                    if phase.lock().is_ok_and(|p| *p == WatchPhase::Closed) {
                        break;
                    }
                    if count >= MAX_LINUX_DIRS {
                        writeln!(std::io::stderr(), "WatchPath: inotify dir cap {MAX_LINUX_DIRS} at {}", dir.display()).ok();
                        break;
                    }
                    if !try_reserve_linux_slot(budget) {
                        writeln!(std::io::stderr(), "WatchPath: inotify budget {budget} exhausted at {}", dir.display()).ok();
                        break;
                    }
                    match rec.watch(&dir, notify::RecursiveMode::NonRecursive) {
                        Ok(()) => {
                            slots.mark_watched();
                            count += 1;
                        }
                        Err(err) => {
                            release_linux_slots(1);
                            let limit = matches!(&err.kind, notify::ErrorKind::MaxFilesWatch)
                                || matches!(&err.kind, notify::ErrorKind::Io(io) if io.raw_os_error() == Some(28));
                            if limit {
                                writeln!(std::io::stderr(), "WatchPath: inotify watch limit reached at {}", dir.display()).ok();
                                break;
                            }
                            if !reported_error {
                                writeln!(std::io::stderr(), "WatchPath: cannot watch {}: {err}", dir.display()).ok();
                                reported_error = true;
                            }
                        }
                    }
                    let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                    for entry in entries.flatten() {
                        let Ok(ft) = entry.file_type() else { continue };
                        if !ft.is_dir() || ft.is_symlink() {
                            continue;
                        }
                        if skip_ignored && entry.file_name().to_str().is_some_and(|n| IGNORED_DIRS.contains(&n)) {
                            continue;
                        }
                        stack.push(entry.path());
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            if rec.watch(&watch_dir, notify::RecursiveMode::Recursive).is_err() {
                return;
            }
        }
        // Re-check Close() race before installing the watcher.
        let still_open = phase.lock().is_ok_and(|p| *p == WatchPhase::Watching);
        if still_open {
            #[cfg(target_os = "linux")]
            let installed = InstalledWatcher { _watcher: rec, _slots: slots };
            #[cfg(not(target_os = "linux"))]
            let installed = InstalledWatcher { _watcher: rec };
            let prev = watcher_slot.lock().ok().and_then(|mut slot| slot.replace(installed));
            drop(prev);
        }
    }
}
