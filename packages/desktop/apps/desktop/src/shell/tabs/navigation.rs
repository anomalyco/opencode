//! Session navigation resolves every repeat, but opens only its final target per input batch.

use opencode_kernel::{Feature, KernelBuilder, Slot};
use rune::{KeyEvent, Tracked, Tx};
use rustc_hash::FxHashSet;

use super::actions::NavSurface;
use crate::tabs::{self, Tab};
use crate::{App, Route, TabStatus, shortcuts};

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

impl App {
    fn navigation_current(&self) -> Option<String> {
        if let Navigation::Queued { target, context } = self.kernel.slots.untracked(&NAVIGATION)
            && *context == Context::of(self)
        {
            return Some(target.id.clone());
        }
        self.nav_current()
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
        if target.reveal {
            // Numbered picks reveal; stepping does not (official tab-strip.tsx
            // createSessionRowNavigation / inbox.tsx navigate(key, reveal)).
            if self.nav_surface() == NavSurface::Sessions {
                crate::shell::navigation::list::reveal(self, &target.id, tx);
            }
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
        if let Some(r) = crate::tabs::pins::visible_refs(self).into_iter().find(|r| r.uid() == uid)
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
        if let Some(id) = self.nav_order().get(n).cloned() {
            self.request_navigation(id, true, tx);
        }
    }

    /// ⌃Tab, ⌥↑ and ⌥↓: the next tab or inbox row that way, wrapping (`adjacentTabKey`).
    pub(crate) fn select_adjacent(&mut self, offset: i32, tx: &mut Tx) {
        let order = self.nav_order();
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        let current = self.navigation_current();
        if let Some(id) = shortcuts::adjacent(&order, current.as_deref(), offset, |_| true) {
            self.request_navigation(id, false, tx);
        }
    }

    /// ⌥J, Next needs you: the next row in displayed order that waits on an approval or
    /// question, wrapping; skips unread, failed and working rows. Rows inside collapsed
    /// sections keep their displayed position without expanding any section. With no current
    /// row (Home), starts at the top.
    pub(crate) fn select_next_attention(&mut self, tx: &mut Tx) {
        if !self.settings.new_navigation.enabled {
            return;
        }
        let (order, attention) = if self.nav_surface() == NavSurface::Sessions {
            // Project with sections expanded locally so rows hidden inside collapsed sections keep
            // their displayed position without changing the window's collapsed state.
            let input = crate::shell::navigation::cached_or_collect_input(self);
            let mut expanded = (*input).clone();
            expanded.collapsed = Default::default();
            let view = crate::shell::navigation::view_model::project(&expanded, &self.settings.new_navigation);
            let order = crate::tabs::strip_motion::without_closing(self, view.order.to_vec());
            (order, attention_uids_in(&view))
        } else {
            let (_, view) = crate::shell::navigation::cached_view(self);
            (self.nav_order(), attention_uids_in(&view))
        };
        if order.is_empty() {
            return;
        }
        let needs_you = |uid: &str| {
            attention.contains(uid)
                || self.tab_by_uid(uid).is_some_and(|t| {
                    !t.is_draft() && matches!(self.tab_status_of(t), Some(TabStatus::Attention))
                })
        };
        let current = self.navigation_current().filter(|c| order.contains(c));
        let order_refs: Vec<&str> = order.iter().map(String::as_str).collect();
        let next = match current.as_deref() {
            Some(current) => shortcuts::adjacent(&order_refs, Some(current), 1, needs_you),
            None => order.iter().find(|uid| needs_you(uid.as_str())).cloned(),
        };
        if let Some(id) = next {
            self.request_navigation(id, true, tx);
        }
    }

    /// ⌥⇧↑ and ⌥⇧↓, Previous and Next unread session: the nearest tab or list row that way
    /// whose dot shows, a question or permission waiting on you or something new, wrapping; none
    /// without an open tab (`session.previous.unseen`, tab-strip.tsx:578-591, `adjacentTabKey`).
    pub(crate) fn select_unread(&mut self, offset: i32, tx: &mut Tx) {
        let order = self.nav_order();
        let Some(current) = self.navigation_current().filter(|c| order.contains(c)) else { return };
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        let nav_unread: Option<FxHashSet<String>> = (self.nav_surface() == NavSurface::Sessions).then(|| {
            use crate::shell::navigation::view_model::Status;
            crate::shell::navigation::cached_or_collect_input(self)
                .sessions
                .iter()
                .filter(|s| matches!(s.status, Status::Approval | Status::Question | Status::Unread | Status::Failed))
                .map(|s| s.uid.to_string())
                .collect()
        });
        let dot = |k: &str| {
            if let Some(unread) = &nav_unread {
                return unread.contains(k);
            }
            let status = match self.tab_by_uid(k) {
                Some(t) if !t.is_draft() => self.tab_status_of(t),
                Some(_) => None,
                None => self.resolve_session_uid(k).and_then(|(server, sid)| {
                    if server == *crate::servers::runtime::active(self) {
                        self.status_here(&sid)
                    } else {
                        self.checkout.snap(&server, &sid)
                    }
                }),
            };
            matches!(status, Some(TabStatus::Attention | TabStatus::Unread | TabStatus::Failed))
        };
        if let Some(id) = shortcuts::adjacent(&order, Some(&current), offset, dot) {
            self.request_navigation(id, false, tx);
        }
    }
}

/// UIDs of session rows waiting on an approval or a question, across eligible servers.
fn attention_uids_in(view: &crate::shell::navigation::view_model::ListView) -> FxHashSet<String> {
    use crate::shell::navigation::view_model::{Row, Status};
    let mut out = FxHashSet::default();
    for sec in &view.sections {
        for row in &sec.rows {
            if let Row::Session(sr) = row
                && matches!(sr.status, Status::Approval | Status::Question)
            {
                out.insert(sr.uid().to_owned());
            }
        }
    }
    out
}

pub(crate) fn flush(s: &mut App, tx: &mut Tx) -> bool {
    if matches!(s.kernel.slots.untracked(&NAVIGATION), Navigation::Idle) { return false; }
    let context = Context::of(s);
    let Some(target) = s.kernel.slots.get_mut(&NAVIGATION).step(Event::Flush(context)) else { return false };
    if !s.nav_order().contains(&target.id) { return false; }
    s.commit_navigation(target, true, tx);
    true
}

/// Finish navigation before the next unrelated key (typing must reach the chosen session).
pub(crate) fn before_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !tx.key_repeat() || !shortcuts::is_navigation(s, ev, tx) { return flush(s, tx); }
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
        builder.schedule(crate::tick::stage::INGEST_HYDRATE, "tabs.navigation", |s, now, tx| {
            flush(s, tx) | crate::session::meta::open::poll_pending_side_effects(s, now, tx)
        });
    }
}
