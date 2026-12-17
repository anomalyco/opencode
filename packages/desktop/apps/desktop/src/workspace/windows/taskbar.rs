//! What a window's taskbar button says about the sessions in its tabs (`rune::Taskbar`): one
//! machine per window, stepped by each poll from the marks its tabs already show
//! (`session_status`), so it costs nothing while nothing changes and a window that never runs
//! anything never touches the taskbar. Each window speaks for its own tabs: with several
//! windows, the button that lights is the one with the session that needs you.
//!
//! The rules:
//! - **Bar:** amber while a session waits on you (a permission or a question); else red while a
//!   run failed and you haven't looked at it; else Windows' moving bar while a session works;
//!   else none.
//! - **Badge:** how many tabs need you: a permission or a question, or a run that ended since
//!   you last looked at it. Looking at the session, answering it here, in another window or
//!   from its toast, takes it off at once.
//! - **Flash:** only for a new permission or question while the app isn't in front and no
//!   toast announced it (Settings turned that kind's notifications off, or the system has
//!   none): twice, then the button stays lit until the window comes forward. Never for a run
//!   that ends, never during Focus Assist (Rune), and it stops when the request is answered
//!   anywhere.

/// `poll`: steps the window's taskbar machine and shows what it says (no-op on `wasm32`, which
/// has no OS taskbar button or badge).
#[cfg(target_arch = "wasm32")]
impl crate::App {
    #[inline]
    pub(crate) fn poll_taskbar(&mut self) {}
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::Cell;

    use opencode_kit::model::{Pending, SessionInfo};
    use opencode_kit::servers::ServerKey;
    use rune::{TaskbarProgress, Tracked, WindowHandle};
    use rustc_hash::FxHashSet;

    use crate::{App, TabStatus};

    /// What the window's tabs need.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Summary {
        /// Tabs whose session waits on a permission or a question.
        pub waiting: u32,
        /// Tabs whose run ended since they were last looked at.
        pub unread: u32,
        /// One of those ended failed.
        pub failed: bool,
        /// A tab's session works.
        pub busy: bool,
        /// Additional badge count set by plugins (`App:SetBadge`), added onto host waiting/unread.
        pub plugin_badge: u32,
    }

    impl Summary {
        fn progress(self) -> TaskbarProgress {
            if self.waiting > 0 {
                return TaskbarProgress::Paused;
            }
            if self.failed {
                return TaskbarProgress::Error;
            }
            if self.busy {
                return TaskbarProgress::Busy;
            }
            TaskbarProgress::None
        }

        fn count(self) -> u32 {
            self.waiting.saturating_add(self.unread).saturating_add(self.plugin_badge)
        }

        fn shown(self) -> rune::Taskbar {
            let n = self.count();
            // Official's `notification.taskbar.badge` (`desktop-app.tsx:301`), in the app's language.
            let description = opencode_i18n::plural!("notification.taskbar.badge", n);
            rune::Taskbar::new().progress(self.progress()).badge(n, description)
        }
    }

    /// A window's taskbar button.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum Taskbar {
        /// Shows nothing, and never showed anything: the taskbar's COM object isn't made.
        #[default]
        Blank,
        /// Shows `summary`; `lit` while a flash for one of its requests stays on the button.
        Showing { summary: Summary, lit: bool },
    }

    #[derive(Clone, Copy, Debug)]
    enum Event {
        /// A poll read the tabs. `focused`: one of the app's windows is in front. `announced`: a toast tells of a
        /// new permission or question (Settings has both on and the system shows notifications).
        Polled { summary: Summary, focused: bool, announced: bool },
        /// The window came to the front: Windows put out the button's light itself.
        Focused,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Effect {
        Show(rune::Taskbar),
        Flash(bool),
    }

    impl Taskbar {
        fn step(self, event: Event) -> (Taskbar, Vec<Effect>) {
            match (self, event) {
                (Taskbar::Blank, Event::Polled { summary, .. }) if summary == Summary::default() => (Taskbar::Blank, Vec::new()),
                (Taskbar::Blank, Event::Focused) => (Taskbar::Blank, Vec::new()),
                (Taskbar::Showing { summary, .. }, Event::Focused) => (Taskbar::Showing { summary, lit: false }, Vec::new()),
                (state, Event::Polled { summary, focused, announced }) => {
                    let (before, lit) = match state {
                        Taskbar::Blank => (Summary::default(), false),
                        Taskbar::Showing { summary, lit } => (summary, lit),
                    };
                    let mut effects = Vec::new();
                    if (before.progress(), before.count()) != (summary.progress(), summary.count()) {
                        effects.push(Effect::Show(summary.shown()));
                    }
                    let asked = summary.waiting > before.waiting && !focused && !announced;
                    let lit = match (lit, asked, summary.waiting) {
                        (_, true, _) => {
                            effects.push(Effect::Flash(true));
                            true
                        }
                        (true, false, 0) => {
                            effects.push(Effect::Flash(false));
                            false
                        }
                        (lit, false, _) => lit,
                    };
                    (Taskbar::Showing { summary, lit }, effects)
                }
            }
        }
    }

    /// Monotonic input stamp covering every value read by `App::taskbar_summary`.
    /// When identical to the last polled stamp, `summary` is unchanged so `Taskbar::step` is a no-op
    /// (`focused`/`announced` only matter when `summary.waiting` increases; focus clearing is handled
    /// by `App::taskbar_focused`).
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct TaskbarStamp {
        tabs: u64,
        checkout: u64,
        sessions: (u64, u64),
        requests: u64,
        pending: u64,
        running: u64,
        working_jobs: u64,
        starts: u64,
        stops: u64,
        inboxes: u64,
        inbox_state: (u64, u64),
        permission_sent: u64,
        settings: u64,
        projects: u64,
        menus: u64,
        unread_gen: u64,
        prefs_gen: u64,
        plugin_badge: u32,
    }

    static TASKBAR_STAMP: opencode_kernel::Slot<Cell<Option<TaskbarStamp>>> = opencode_kernel::Slot::new();

    impl App {
        /// Every session tab in the window, on any server, as their avatars mark them: Desktop's
        /// `useWindowTabActivity` (opencode#65317) reads each tab on its own server. A tab on a server
        /// the window isn't checked out on counts as its mark was when the window last read it there.
        fn taskbar_summary(&self) -> Summary {
            let server = crate::servers::runtime::active(self);
            let tabs = Tracked::untracked(&self.tabs);
            let has_active_tabs = tabs.iter().any(|t| !t.is_draft() && t.server == *server);
            let mut attention_roots: FxHashSet<&str> = FxHashSet::default();
            let mut busy_roots: FxHashSet<&str> = FxHashSet::default();
            if has_active_tabs {
                let requests = Tracked::untracked(&self.requests);
                let pending = Tracked::untracked(&self.pending);
                if !requests.is_empty() {
                    let permission_sent = self
                        .kernel
                        .slots
                        .untracked(&crate::permission::PERMISSION_SENT)
                        .for_server(server);
                    for (session, id) in requests {
                        let (form, required) = match pending.iter().find(|p| p.id() == id) {
                            Some(Pending::Form { .. }) => (true, false),
                            Some(Pending::Permission { required, .. }) => (false, *required),
                            None => (!id.starts_with("per"), false),
                        };
                        if !form && (permission_sent.busy(id) || (self.auto_accepts(session) && !required)) {
                            continue;
                        }
                        attention_roots.insert(self.root_of(session));
                    }
                }
                for id in Tracked::untracked(&self.running) {
                    busy_roots.insert(self.root_of(id));
                }
                for job in self.working_jobs_on(server) {
                    busy_roots.insert(self.root_of(&job.session_id));
                }
                for id in Tracked::untracked(&self.inboxes).keys() {
                    if crate::session::meta::status::inbox_active_for_untracked(self, id) {
                        busy_roots.insert(self.root_of(id));
                    }
                }
                for p in pending {
                    if matches!(p, Pending::Permission { .. }) {
                        busy_roots.insert(self.root_of(p.session()));
                    }
                }
            }
            let archives = &self.sidebar_inbox.state_untracked().archives;
            let archived_in_cache = |srv: &ServerKey, id: &str| {
                archives.get(srv).is_some_and(|a| a.list.iter().any(|s| s.id.as_str() == id))
            };
            let is_archived = |srv: &ServerKey, id: &str, info: Option<&SessionInfo>| {
                info.map_or_else(|| archived_in_cache(srv, id), SessionInfo::is_archived)
            };
            let mut counted_active_roots: FxHashSet<&str> = FxHashSet::default();
            let mut sum = tabs.iter().filter(|t| !t.is_draft()).fold(Summary::default(), |mut sum, t| {
                let (active_root, mut attention, mut unread, busy, failed) = if t.server == *server {
                    let info = self.session_untracked(&t.id);
                    let root = self.root_of(&t.id);
                    let root_info = if root == t.id.as_str() { info } else { self.session_untracked(root) };
                    // Archived sessions (including subagent tabs under an archived root) never
                    // contribute to waiting, unread, failed, or busy taskbar state.
                    if is_archived(server, &t.id, info)
                        || (root != t.id.as_str() && is_archived(server, root, root_info))
                    {
                        return sum;
                    }
                    let attention = attention_roots.contains(root);
                    let busy = !attention && busy_roots.contains(root);
                    // Reuse `App::session_unread` on the root session (covering `session_viewed::cleared`
                    // under New navigation) while still requiring loaded `root_info` (matching
                    // `status_from_marks`) so unloaded, offline-deleted, or archived-before-restart
                    // sessions without a tab dot never keep a stale manual-unread badge count.
                    let (unread, failed) = if attention || busy {
                        (attention, false)
                    } else {
                        root_info.map_or((false, false), |r| {
                            (self.session_unread(server, root), r.outcome_str() == Some("failed"))
                        })
                    };
                    (Some(root), attention, unread, busy, failed)
                } else {
                    let archived = self.checkout.snap_archived(&t.server, &t.id).unwrap_or_else(|| {
                        archived_in_cache(&t.server, &t.id)
                            || self
                                .checkout
                                .snap_missing_root(&t.server, &t.id)
                                .is_some_and(|root| archived_in_cache(&t.server, root))
                    });
                    if archived {
                        return sum;
                    }
                    let (attention, unread, busy, failed) = match self.checkout.snap(&t.server, &t.id) {
                        Some(TabStatus::Busy) => (false, false, true, false),
                        Some(TabStatus::Attention) => (true, true, false, false),
                        Some(TabStatus::Unread) => (false, true, false, false),
                        Some(TabStatus::Failed) => (false, true, false, true),
                        None => (false, false, false, false),
                    };
                    (None, attention, unread, busy, failed)
                };
                // A muted session (itself or via its root) never waits or ends unread, and one
                // still working hasn't ended.
                let muted = crate::session_menu::preferences::muted(&t.server, &t.id)
                    || active_root.is_some_and(|root| {
                        root != t.id.as_str() && crate::session_menu::preferences::muted(&t.server, root)
                    });
                if muted {
                    (attention, unread) = (false, false);
                }
                let ended = unread && !attention && !busy;
                let duplicate = (attention || ended)
                    && active_root.is_some_and(|root| !counted_active_roots.insert(root));
                if !duplicate {
                    sum.waiting += u32::from(attention);
                    sum.unread += u32::from(ended);
                    sum.failed |= ended && failed;
                }
                sum.busy |= busy;
                sum
            });
            sum.plugin_badge = crate::plugin_host::services::app_meta::plugin_badge_count();
            sum
        }

        fn taskbar_stamp(&self) -> TaskbarStamp {
            TaskbarStamp {
                tabs: Tracked::version(&self.tabs),
                checkout: self.checkout.version(),
                // `taskbar_summary` never reads `SessionInfo.cost`, so pure cost ticks keep the stamp warm.
                sessions: crate::session_cost::sessions_structural_version(self),
                requests: Tracked::version(&self.requests),
                pending: Tracked::version(&self.pending),
                running: Tracked::version(&self.running),
                working_jobs: self.kernel.slots.version(&crate::subagents::WORKING_JOBS),
                starts: Tracked::version(&self.queue.starts),
                stops: Tracked::version(&self.stops),
                inboxes: Tracked::version(&self.inboxes),
                inbox_state: (
                    Tracked::id(self.sidebar_inbox.state_tracked()),
                    Tracked::version(self.sidebar_inbox.state_tracked()),
                ),
                permission_sent: self.kernel.slots.version(&crate::permission::PERMISSION_SENT),
                settings: Tracked::version(&self.settings),
                projects: Tracked::version(&self.projects),
                menus: self.kernel.slots.version(&crate::session_menu::MENUS),
                unread_gen: crate::session_menu::unread::current_generation(),
                prefs_gen: crate::session_menu::preferences::current_generation(),
                plugin_badge: crate::plugin_host::services::app_meta::plugin_badge_count(),
            }
        }

        /// `poll`: steps the window's taskbar machine and shows what it says.
        pub(crate) fn poll_taskbar(&mut self) {
            // Nothing before the first frame: a launch costs the taskbar nothing.
            if !matches!(self.checkout.boot, crate::servers::runtime::Boot::Ready) {
                return;
            }
            let stamp = self.taskbar_stamp();
            if self.kernel.slots.try_untracked(&TASKBAR_STAMP).and_then(Cell::get) == Some(stamp) {
                return;
            }
            let Some(handle) = super::super::handle(&self.window.id) else { return };
            let summary = self.taskbar_summary();
            let before_waiting = match self.window.taskbar {
                Taskbar::Blank => 0,
                Taskbar::Showing { summary, .. } => summary.waiting,
            };
            let (focused, announced) = if summary.waiting > before_waiting {
                let k = self.settings.notify;
                (super::super::app_focused(self), k.permissions && k.questions && crate::notifications::shows(self))
            } else {
                (false, false)
            };
            let event = Event::Polled { summary, focused, announced };
            self.step_taskbar(&handle, event);
            if let Some(cell) = self.kernel.slots.try_untracked(&TASKBAR_STAMP) {
                cell.set(Some(stamp));
            } else {
                self.kernel.slots.get_or_default(&TASKBAR_STAMP).set(Some(stamp));
            }
        }

        /// The window came to the front.
        pub(crate) fn taskbar_focused(&mut self) {
            if let Some(handle) = super::super::handle(&self.window.id) {
                self.step_taskbar(&handle, Event::Focused);
            }
        }

        fn step_taskbar(&mut self, handle: &WindowHandle, event: Event) {
            let (next, effects) = self.window.taskbar.step(event);
            if self.window.taskbar != next {
                self.window.taskbar = next;
            }
            for effect in effects {
                match effect {
                    Effect::Show(state) => handle.set_taskbar(state),
                    Effect::Flash(on) => handle.flash(on),
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::Taskbar;
