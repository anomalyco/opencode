//! The taskbar's jump list (`rune::set_jump_list`): New session and New window, then the recent
//! projects and sessions on the app's own server, each a link on the app's scheme
//! (`deep_links`) that reaches the running app through `single_instance`, or starts it.
//!
//! It costs nothing at launch: the first list goes out from a poll after the window's first
//! frame (and at least two seconds into the run), and later ones only when what they'd show changed, at most every
//! two seconds, on polls the app runs anyway (no timer of its own). Rune commits it on a thread
//! of its own; an unchanged list does nothing there either.

#[cfg(not(target_arch = "wasm32"))]
use rune::{JumpItem, JumpList};

use crate::App;

/// `poll`, in a live window: sends the list when it changed (no-op on `wasm32`, which has no
/// OS taskbar jump list).
#[cfg(target_arch = "wasm32")]
pub fn poll(_: &mut App) {}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;

    /// How many of each the list shows: Windows shows ten recent entries by default, all categories
    /// together.
    const RECENT: usize = 5;
    /// Seconds between two looks at what the list would show.
    const EVERY: f64 = 2.0;

    type JumpStamp = (bool, (u64, u64), u64, u64, u64, u64);

    /// When the jump list was last looked at and the input versions last checked (stored per
    /// window in `App::kernel.slots`).
    #[derive(Default)]
    struct JumpListClock {
        last: std::cell::Cell<f64>,
        stamp: std::cell::Cell<Option<JumpStamp>>,
    }

    static JUMP_LIST_CLOCK: opencode_kernel::Slot<JumpListClock> = opencode_kernel::Slot::new();

    thread_local! {
        /// Process-wide last [`JumpList`] committed to the OS (the macOS Dock menu / Windows jump
        /// list is shared across all windows, so per-window caching would falsely suppress Window A
        /// after Window B replaced the OS menu).
        static LAST_JUMP_LIST: std::cell::RefCell<Option<JumpList>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn poll(s: &mut App) {
        let now = *s.clock;
        let last = s.kernel.slots.try_untracked(&JUMP_LIST_CLOCK).map_or(0.0, |c| c.last.get());
        if !s.live() || !s.persists() || !matches!(s.checkout.boot, crate::servers::runtime::Boot::Ready) || now - last < EVERY {
            return;
        }
        let is_sidecar = crate::servers::runtime::is_local_sidecar(crate::servers::runtime::active(s));
        let stamp: JumpStamp = (
            is_sidecar,
            crate::session_cost::sessions_structural_version(s),
            rune::Tracked::version(&s.projects),
            rune::Tracked::version(&s.project_state.used),
            rune::Tracked::version(&s.recent_page),
            rune::Tracked::version(&s.appearance_state.language),
        );
        if let Some(cell) = s.kernel.slots.try_untracked(&JUMP_LIST_CLOCK) {
            cell.last.set(now);
            if cell.stamp.get() == Some(stamp) {
                return;
            }
            cell.stamp.set(Some(stamp));
        } else {
            let cell = s.kernel.slots.get_or_default(&JUMP_LIST_CLOCK);
            cell.last.set(now);
            cell.stamp.set(Some(stamp));
        }
        // A run under a scratch root (`RUNE_DIRS_ROOT`) shares the installed app's identity unless it
        // took its own (`--app-id`), and leaves that list alone. Under its own, a pick carries the
        // root back (`--dirs-root`, which only debug builds read) so it reaches this run, not the
        // usual profile; a release build's scratch run has no list.
        let next = if !crate::dirs::rooted() {
            list(s)
        } else if let Some(lead) = scratch_lead() {
            list(s).lead(lead)
        } else {
            return;
        };
        // Skip OS menu/jump-list commits when the rendered top-5 list matches the process-wide
        // list already installed on the OS (prevents 2 s AppKit `NSMenu` rebuilds on macOS while
        // streaming without suppressing cross-window updates).
        let changed = LAST_JUMP_LIST.with(|cell| {
            let mut last_list = cell.borrow_mut();
            if last_list.as_ref() == Some(&next) {
                false
            } else {
                *last_list = Some(next.clone());
                true
            }
        });
        if changed {
            rune::set_jump_list(next);
        }
    }

    /// What brings a scratch run's picks back to it, when they can come back: it has an identity of
    /// its own and is a debug build.
    fn scratch_lead() -> Option<String> {
        let own_identity = rune::extra_args().iter().any(|a| a.starts_with("--app-id="));
        // Debug-only harness jump-list helper reads RUNE_DIRS_ROOT (set at startup via --dirs-root) to forward it to jump-list tasks.
        #[allow(clippy::disallowed_methods)]
        let root = std::env::var("RUNE_DIRS_ROOT").ok()?;
        (own_identity && cfg!(debug_assertions)).then(|| format!("--dirs-root={root}"))
    }

    fn list(s: &App) -> JumpList {
        let scheme = crate::launch::product().scheme().to_owned();
        // `{scheme}://{path}{arg}` at its exact size: one allocation per link, no `format!` within it.
        let link = |path: &str, arg: &str| [scheme.as_str(), "://", path, arg].concat();
        let list = JumpList::new()
            .task(JumpItem::new(opencode_i18n::t!("desktop.menu.newSession"), link("new-session", "")))
            .task(JumpItem::new(opencode_i18n::t!("desktop.menu.newWindow"), link("new-window", "")));
        // Only the app's own server's: a link opens there.
        if !crate::servers::runtime::is_local_sidecar(crate::servers::runtime::active(s)) {
            return list;
        }
        let projects = s
            .used_projects()
            .into_iter()
            .take(RECENT)
            .map(|p| JumpItem::new(if p.name.is_empty() { crate::projects::folder_name(&p.directory) } else { p.name.clone() }, link("open?project=", &percent(&p.directory))).description(p.directory.clone()))
            .collect();
        let mut top: Vec<(&opencode_kit::model::SessionInfo, i64)> = Vec::with_capacity(RECENT);
        for info in s.sessions.iter().filter(|i| i.parent.is_none() && !i.is_archived() && !i.title.is_empty()) {
            let ms = s.recent_page.active_ms(info);
            if top.len() == RECENT && ms <= top[RECENT - 1].1 {
                continue;
            }
            let at = top.partition_point(|&(_, existing)| existing >= ms);
            if top.len() == RECENT {
                top.pop();
            }
            top.insert(at, (info, ms));
        }
        let sessions = top.into_iter().map(|(i, _)| JumpItem::new(i.title.clone(), link("session?id=", &percent(&i.id))).description(i.directory.clone())).collect();
        list.category(opencode_i18n::t!("home.projects"), projects).category(opencode_i18n::t!("sidebar.project.recentSessions"), sessions)
    }

    fn percent(s: &str) -> String {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
                out.push(b as char);
            } else {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
        out
    }
}

/// `poll`, in a live window: sends the list when it changed.
#[cfg(not(target_arch = "wasm32"))]
pub fn poll(s: &mut App) {
    native::poll(s);
}
