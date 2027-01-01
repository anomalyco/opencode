//! Session navigation resolves every repeat, but opens only its final target per input batch.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use rune::{KeyEvent, Tracked, Tx};

use super::actions::NavSurface;
use crate::tabs::{self, Tab};
use crate::{App, Route, TabStatus, shortcuts};

/// Minimum slice length before indexing open tabs or visible pins with SipHash during unread nav.
const INDEX_THRESHOLD: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Context {
    route: u64,
    settings: u64,
    surface: NavSurface,
}

impl Context {
    fn of(s: &App) -> Self {
        Self {
            route: Tracked::version(&s.route),
            settings: s.kernel.slots.version(&crate::settings::SETTINGS_SCREEN),
            surface: s.nav_surface(),
        }
    }
}

struct Target { id: String, reveal: bool }

#[derive(Default)]
enum Navigation {
    #[default]
    Idle,
    Queued { target: Target, context: Context },
}

enum Event {
    Select { target: Target, context: Context, repeat: bool },
    Flush(Context),
    Cancel,
}

impl Navigation {
    fn step(&mut self, event: Event) -> Option<Target> {
        match event {
            Event::Select { target, context, repeat: true } => {
                *self = Self::Queued { target, context };
                None
            }
            Event::Select { target, repeat: false, .. } => {
                *self = Self::Idle;
                Some(target)
            }
            Event::Flush(now) => match std::mem::take(self) {
                Self::Queued { target, context } if context == now => Some(target),
                _ => None,
            },
            Event::Cancel => { *self = Self::Idle; None }
        }
    }
}

static NAVIGATION: Slot<Navigation> = Slot::new();

/// Matches `tabs::session_uid`'s non-sidecar `"{id}~{:08x}"` suffix.
fn has_uid_server_hash(id: &str) -> bool {
    id.rsplit_once('~').is_some_and(|(prefix, hex)| {
        !prefix.is_empty()
            && hex.len() == 8
            && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

fn adjacent_from<'a>(
    iter: impl Iterator<Item = &'a str>,
    current: Option<&str>,
    offset: i32,
    include: impl Fn(&str) -> bool,
) -> Option<String> {
    const INLINE_CAP: usize = 32;
    let mut stack: [&'a str; INLINE_CAP] = [""; INLINE_CAP];
    let mut len = 0usize;
    let mut spill: Vec<&'a str> = Vec::new();
    for uid in iter {
        if spill.is_empty() && len < INLINE_CAP {
            stack[len] = uid;
            len += 1;
        } else {
            if spill.is_empty() {
                spill.reserve(INLINE_CAP + 1);
                spill.extend_from_slice(&stack);
            }
            spill.push(uid);
        }
    }
    let order: &[&str] = if spill.is_empty() { &stack[..len] } else { &spill };
    shortcuts::adjacent(order, current, offset, include)
}

impl App {
    fn navigation_current(&self) -> Option<Cow<'_, str>> {
        if let Navigation::Queued { target, context } = self.kernel.slots.untracked(&NAVIGATION)
            && *context == Context::of(self)
        {
            return Some(Cow::Borrowed(target.id.as_str()));
        }
        self.nav_current().map(Cow::Owned)
    }

    fn visit_nav_uids<R>(&self, mut visit: impl FnMut(&str) -> ControlFlow<R>) -> Option<R> {
        let res = match self.nav_surface() {
            NavSurface::Sessions => {
                let (_, list) = crate::shell::navigation::cached_view(self);
                list.order
                    .iter()
                    .map(String::as_str)
                    .filter(|u| !tabs::strip_motion::closing_uid(self, u))
                    .try_for_each(&mut visit)
            }
            NavSurface::Tabs if tabs::pins::state(self).doc.items.is_empty() => {
                let tabs_slice = &*self.tabs;
                if tabs::sections::on(self) {
                    let laid = tabs::sections::laid(self);
                    laid.visible()
                        .filter_map(|i| tabs_slice.get(i))
                        .filter(|t| !tabs::strip_motion::closing(self, t))
                        .map(Tab::uid_str)
                        .try_for_each(&mut visit)
                } else {
                    tabs_slice
                        .iter()
                        .filter(|t| self.tab_in_strip(t) && !tabs::strip_motion::closing(self, t))
                        .map(Tab::uid_str)
                        .try_for_each(&mut visit)
                }
            }
            NavSurface::Tabs => {
                self.nav_order().iter().map(String::as_str).try_for_each(&mut visit)
            }
            NavSurface::Narrow => {
                let tabs_slice = &*self.tabs;
                let open = crate::shell::narrow::ordered_open_tabs(self);
                open.iter()
                    .filter_map(|&(i, _)| tabs_slice.get(i))
                    .filter(|t| !tabs::strip_motion::closing(self, t))
                    .map(Tab::uid_str)
                    .try_for_each(&mut visit)
            }
        };
        match res {
            ControlFlow::Break(found) => Some(found),
            ControlFlow::Continue(()) => None,
        }
    }

    fn adjacent_nav_uid(
        &self,
        current: Option<&str>,
        offset: i32,
        include: impl Fn(&str) -> bool,
    ) -> Option<String> {
        match self.nav_surface() {
            NavSurface::Sessions => {
                let (_, list) = crate::shell::navigation::cached_view(self);
                let iter = list
                    .order
                    .iter()
                    .map(String::as_str)
                    .filter(|u| !tabs::strip_motion::closing_uid(self, u));
                adjacent_from(iter, current, offset, include)
            }
            NavSurface::Tabs if tabs::pins::state(self).doc.items.is_empty() => {
                let tabs_slice = &*self.tabs;
                if tabs::sections::on(self) {
                    let laid = tabs::sections::laid(self);
                    let iter = laid
                        .visible()
                        .filter_map(|i| tabs_slice.get(i))
                        .filter(|t| !tabs::strip_motion::closing(self, t))
                        .map(Tab::uid_str);
                    adjacent_from(iter, current, offset, include)
                } else {
                    let iter = tabs_slice
                        .iter()
                        .filter(|t| self.tab_in_strip(t) && !tabs::strip_motion::closing(self, t))
                        .map(Tab::uid_str);
                    adjacent_from(iter, current, offset, include)
                }
            }
            NavSurface::Tabs => {
                let order = self.nav_order();
                adjacent_from(order.iter().map(String::as_str), current, offset, include)
            }
            NavSurface::Narrow => {
                let tabs_slice = &*self.tabs;
                let open = crate::shell::narrow::ordered_open_tabs(self);
                let iter = open
                    .iter()
                    .filter_map(|&(i, _)| tabs_slice.get(i))
                    .filter(|t| !tabs::strip_motion::closing(self, t))
                    .map(Tab::uid_str);
                adjacent_from(iter, current, offset, include)
            }
        }
    }

    fn request_navigation(&mut self, id: String, reveal: bool, tx: &mut Tx) {
        let event = Event::Select { target: Target { id, reveal }, context: Context::of(self), repeat: tx.key_repeat() };
        if let Some(target) = self.kernel.slots.get_mut(&NAVIGATION).step(event) {
            self.commit_navigation(target, false, tx);
        } else {
            // Rune drains queued keys, then runs this poll before presenting the same frame.
            // No debounce timer: a fresh press still opens synchronously in its handler.
            tx.request_poll();
        }
    }

    fn commit_navigation(&mut self, target: Target, repeat: bool, tx: &mut Tx) {
        self.nav_select_now(&target.id, repeat, tx);
        match self.nav_surface() {
            NavSurface::Sessions if target.reveal => {
                // Numbered picks reveal; stepping does not (official tab-strip.tsx
                // createSessionRowNavigation / inbox.tsx navigate(key, reveal)).
                crate::shell::navigation::list::reveal(self, &target.id, tx);
            }
            NavSurface::Tabs if self.tab_layout() == crate::layout_state::TabLayout::Horizontal => {
                // Keep the active top tab visible when stepping or jumping past an overflow edge
                // (unlike the historical web strip, which left it scrolled offscreen).
                tx.scroll_into_view_in("tab-strip-scroll", format!("t-{}", target.id));
            }
            _ => {}
        }
    }

    /// Selects a navigation UID immediately without repeat queuing.
    pub(crate) fn nav_select_uid(&mut self, id: &str, tx: &mut Tx) {
        self.nav_select_now(id, false, tx);
    }

    /// Returns the open tab whose `Tab::uid` matches `uid` exactly, without bare-ID fallback.
    fn tab_by_uid(&self, uid: &str) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.uid_eq(uid))
    }

    /// Resolves a navigation UID (`Tab::uid` / `session_uid`) back to its `(server, session_id)`
    /// across open tabs, visible pins, New navigation's collected sessions, active-server sessions,
    /// and parked-server sessions/archives (including non-sidecar `~hash` UIDs).
    fn resolve_session_uid(&self, uid: &str) -> Option<(opencode_kit::servers::ServerKey, String)> {
        if let Some(t) = self.tab_by_uid(uid)
            && !t.is_draft()
        {
            return Some((t.server.clone(), t.id.clone()));
        }
        if let Some(r) = crate::tabs::pins::visible_refs(self).into_iter().find(|r| tabs::pins::uid_eq(r, uid))
        {
            return Some((r.server, r.session_id));
        }
        if let Some(found) = crate::shell::navigation::cached_or_collect_input(self)
                .sessions
                .iter()
                .find(|n| &*n.uid == uid)
                .map(|n| (n.server.clone(), n.id.to_string()))
        {
            return Some(found);
        }
        let here = crate::servers::runtime::active(self);
        if let Some(found) = self
            .sessions
            .iter()
            .chain(self.inbox_archived())
            .find(|s| tabs::session_uid_eq(here, &s.id, uid))
            .map(|s| (here.clone(), s.id.to_string()))
        {
            return Some(found);
        }
        let archives = &self.sidebar_inbox.state_untracked().archives;
        for key in self.checkout.keys_untracked_ref() {
            if key == here {
                continue;
            }
            if let Some(sid) = self
                .checkout
                .with_parked_nav(key, |link, _, _, _, _| {
                    link.with_home_data(|_, sessions, _, _, _| {
                        sessions
                            .iter()
                            .find(|s| tabs::session_uid_eq(key, &s.id, uid))
                            .map(|s| s.id.to_string())
                    })
                    .flatten()
                })
                .flatten()
            {
                return Some((key.clone(), sid));
            }
            if let Some(archive) = archives.get(key)
                && let Some(s) = archive.list.iter().find(|s| tabs::session_uid_eq(key, &s.id, uid))
            {
                return Some((key.clone(), s.id.to_string()));
            }
        }
        None
    }

    /// Shows `id` from the tab keys: its tab, pinned session, Recent/Customize row, or inbox row.
    fn nav_select_now(&mut self, id: &str, repeat: bool, tx: &mut Tx) {
        // Only a held-key repeat may skip an already server-synced destination. A restored
        // route or disk preview is not loaded. Fresh selections still run open's focus,
        // notifications::seen and jump::settle (official session/composer/focus.tsx).
        if repeat && !self.settings_open() && self.opening.is_none()
            && let Route::Session { server, id: active } = &*self.route
            && server == crate::servers::runtime::active(self)
            && tabs::session_uid_eq(server, active, id)
            && self.transcripts.contains_key(active)
            && self.pages.sync.live(active)
            && !self.launch.cold_transcripts.contains_key(active)
        {
            return;
        }
        let mode = if repeat {
            crate::session::meta::open::OpenMode::RapidRepeat
        } else {
            crate::session::meta::open::OpenMode::Immediate
        };
        if self.tab_by_uid(id).is_some() {
            self.select_tab_mode(id, mode, tx);
            return;
        }
        if let Some((server, sid)) = self.resolve_session_uid(id) {
            crate::servers::runtime::switch(self, &server);
            self.open_mode(&sid, mode, tx);
            return;
        }
        if has_uid_server_hash(id) || self.tabs.iter().any(|t| !t.is_draft() && t.id == id) {
            return;
        }
        self.select_tab_mode(id, mode, tx);
    }

    /// ⌘1–⌘9: the `n`th tab, or inbox row, from the top.
    pub(crate) fn select_nth(&mut self, n: usize, tx: &mut Tx) {
        let mut idx = 0usize;
        let next = self.visit_nav_uids(|uid| {
            if idx == n {
                return ControlFlow::Break(uid.to_owned());
            }
            idx += 1;
            ControlFlow::Continue(())
        });
        if let Some(id) = next {
            self.request_navigation(id, true, tx);
        }
    }

    /// ⌃Tab, ⌥↑ and ⌥↓: the next tab or inbox row that way, wrapping (`adjacentTabKey`).
    pub(crate) fn select_adjacent(&mut self, offset: i32, tx: &mut Tx) {
        let next = {
            let current = self.navigation_current();
            self.adjacent_nav_uid(current.as_deref(), offset, |_| true)
        };
        if let Some(id) = next {
            self.request_navigation(id, false, tx);
        }
    }

    /// ⌥⇧↑ and ⌥⇧↓, Previous and Next unread session: the nearest tab or list row that way
    /// with a question, permission or unread result, wrapping at the ends. From Home or a
    /// hidden tab, start at the first or last visible match.
    /// (`session.previous.unseen`, tab-strip.tsx:578-591, `adjacentTabKey`).
    pub(crate) fn select_unread(&mut self, offset: i32, tx: &mut Tx) {
        if self.window.is_settings() || crate::servers::connect_screen::should_show(self) {
            return;
        }
        let next = if self.nav_surface() == NavSurface::Sessions {
            use crate::shell::navigation::view_model::Status;
            let (_, list) = crate::shell::navigation::cached_view(self);
            let current = self.navigation_current();
            let input = crate::shell::navigation::cached_or_collect_input(self);
            let unread: HashSet<&str> = input
                .sessions
                .iter()
                .filter(|s| matches!(s.status, Status::Approval | Status::Question | Status::Unread | Status::Failed))
                .map(|s| &*s.uid)
                .collect();
            let iter = list
                .order
                .iter()
                .map(String::as_str)
                .filter(|u| !tabs::strip_motion::closing_uid(self, u));
            adjacent_from(iter, current.as_deref(), offset, |k| unread.contains(k))
        } else {
            let current = self.navigation_current();
            self.adjacent_unread_tab(current.as_deref(), offset)
        };
        if let Some(id) = next {
            self.request_navigation(id, false, tx);
        }
    }

    /// Evaluates unread status for `NavSurface::Tabs` and `NavSurface::Narrow` against lazily
    /// shared `MarksSnapshot`, open-tab UID index, and visible-pin UID index so stepping across
    /// many tabs or closed pins avoids repeating linear scans per candidate.
    fn adjacent_unread_tab(&self, current: Option<&str>, offset: i32) -> Option<String> {
        let tabs_slice = &*self.tabs;
        let active = crate::servers::runtime::active(self);
        let tab_probes = Cell::new(0usize);
        let tab_index: OnceCell<HashMap<&str, &Tab>> = OnceCell::new();
        let marks: OnceCell<crate::session::meta::status::MarksSnapshot<'_>> = OnceCell::new();
        let pins = OnceCell::new();
        let status_of = |server: &opencode_kit::servers::ServerKey, sid: &str| {
            if server == active {
                let snap = marks.get_or_init(|| self.marks_snapshot());
                self.status_from_marks(sid, snap.marks_for_root(sid))
            } else {
                self.checkout.snap(server, sid)
            }
        };
        self.adjacent_nav_uid(current, offset, |k| {
            let tab = if let Some(map) = tab_index.get() {
                map.get(k).copied()
            } else if tabs_slice.len() > INDEX_THRESHOLD && tab_probes.get() >= 1 {
                tab_index
                    .get_or_init(|| {
                        let mut map = HashMap::with_capacity(tabs_slice.len());
                        for t in tabs_slice {
                            map.entry(t.uid_str()).or_insert(t);
                        }
                        map
                    })
                    .get(k)
                    .copied()
            } else {
                tab_probes.set(tab_probes.get().saturating_add(1));
                tabs_slice.iter().find(|t| t.uid_eq(k))
            };
            let status = match tab {
                Some(t) if !t.is_draft() => status_of(&t.server, &t.id),
                Some(_) => None,
                None => {
                    let (refs, pin_map) = pins.get_or_init(|| {
                        let refs = tabs::pins::visible_refs(self);
                        let map = (refs.len() > INDEX_THRESHOLD).then(|| {
                            let mut map = HashMap::with_capacity(refs.len());
                            for (i, r) in refs.iter().enumerate() {
                                map.entry(r.uid()).or_insert(i);
                            }
                            map
                        });
                        (refs, map)
                    });
                    let pinned = match pin_map {
                        Some(map) => map.get(k).map(|&i| &refs[i]),
                        None => refs.iter().find(|r| tabs::pins::uid_eq(r, k)),
                    };
                    match pinned {
                        Some(r) => status_of(&r.server, &r.session_id),
                        None => self
                            .resolve_session_uid(k)
                            .and_then(|(server, sid)| status_of(&server, &sid)),
                    }
                }
            };
            matches!(status, Some(TabStatus::Attention | TabStatus::Unread | TabStatus::Failed))
        })
    }
}

pub(crate) fn flush(s: &mut App, tx: &mut Tx) -> bool {
    if matches!(s.kernel.slots.untracked(&NAVIGATION), Navigation::Idle) { return false; }
    let context = Context::of(s);
    let Some(target) = s.kernel.slots.get_mut(&NAVIGATION).step(Event::Flush(context)) else { return false };
    let present = s
        .visit_nav_uids(|uid| {
            if uid == target.id.as_str() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some();
    if !present { return false; }
    s.commit_navigation(target, true, tx);
    true
}

/// Finish navigation before the next unrelated key (typing must reach the chosen session).
pub(crate) fn before_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !tx.key_repeat() || !shortcuts::is_navigation(ev, tx) { return flush(s, tx); }
    false
}

/// O(1) idle predicate for `tabs.navigation` (`SKIP_NAV_IDLE`): true when neither a held-key
/// navigation repeat nor deferred route side effects are armed.
pub(crate) fn is_idle(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&NAVIGATION)
        .is_none_or(|n| matches!(n, Navigation::Idle))
        && s.kernel
            .slots
            .try_untracked(&crate::session::meta::open::PENDING_SIDE_EFFECTS)
            .is_none_or(|p| {
                matches!(p, crate::session::meta::open::PendingRouteSideEffects::Idle)
            })
}

/// A pointer or window-focus change takes over from a queued repeat.
pub(crate) fn cancel(s: &mut App) {
    if !matches!(s.kernel.slots.untracked(&NAVIGATION), Navigation::Idle) {
        s.kernel.slots.get_mut(&NAVIGATION).step(Event::Cancel);
    }
}

pub(crate) struct NavigationFeature;
impl Feature<App> for NavigationFeature {
    fn id(&self) -> &'static str { "feature.tab-navigation" }
    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&NAVIGATION);
        builder.register_slot(&crate::session::meta::open::PENDING_SIDE_EFFECTS);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("genui.waker", crate::genui::split::setup_waker);
            builder.add_close("genui.close", crate::genui::split::on_close);
            builder.add_setup(
                "theme_icons.waker",
                crate::plugin_host::runtime::engine::theme_icons::setup_waker,
            );
            builder.add_setup(
                "pinned_tabs.waker",
                crate::shell::view::sidebar::pinned_area::setup_waker,
            );
            builder.add_close(
                "pinned_tabs.close",
                crate::shell::view::sidebar::pinned_area::on_close,
            );
        }
        builder.schedule(crate::tick::stage::INGEST_HYDRATE, "tabs.navigation", |s, now, tx| {
            flush(s, tx) | crate::session::meta::open::poll_pending_side_effects(s, now, tx)
        });
    }
}
