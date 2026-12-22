//! Borrowed-lookup keys and dep-hashing helpers for `panels::answer` and `panels::listed` caches.

use std::borrow::Borrow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_spec::PanelTab;
use rune_psychoscript::Data;

use super::surfaces::hash_dep_scoped;
use crate::App;
use crate::plugin_host::cx;

/// Owned composite key for `panels::answer` (`(plugin_id, key)`), enabling zero-alloc borrowed
/// lookup via `&(plugin, key)`.
#[derive(PartialEq, Eq)]
pub(crate) struct AnswerKey {
    pub(super) plugin: Rc<str>,
    pub(super) key: String,
}

impl AnswerKey {
    pub(crate) fn plugin(&self) -> &str {
        &self.plugin
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }
}

pub(super) trait AnswerKeyRef {
    fn parts(&self) -> (&str, &str);
}

impl AnswerKeyRef for AnswerKey {
    fn parts(&self) -> (&str, &str) {
        (&self.plugin, &self.key)
    }
}

impl AnswerKeyRef for (&str, &str) {
    fn parts(&self) -> (&str, &str) {
        (self.0, self.1)
    }
}

impl<'a> Borrow<dyn AnswerKeyRef + 'a> for AnswerKey {
    fn borrow(&self) -> &(dyn AnswerKeyRef + 'a) {
        self
    }
}

impl PartialEq for dyn AnswerKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn AnswerKeyRef + '_ {}

impl Hash for dyn AnswerKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl Hash for AnswerKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

/// Owned composite key for `panels::listed` (`(plugin, panel, session)`), enabling zero-alloc
/// borrowed lookup via `&(plugin, panel, session)`.
#[derive(PartialEq, Eq)]
pub(crate) struct ListedKey {
    pub(super) plugin: String,
    pub(super) panel: String,
    pub(super) session: String,
}

impl ListedKey {
    pub(crate) fn plugin(&self) -> &str {
        &self.plugin
    }

    pub(crate) fn session(&self) -> &str {
        &self.session
    }
}

pub(crate) trait ListedKeyRef {
    fn parts(&self) -> (&str, &str, &str);
}

impl ListedKeyRef for ListedKey {
    fn parts(&self) -> (&str, &str, &str) {
        (&self.plugin, &self.panel, &self.session)
    }
}

impl ListedKeyRef for (&str, &str, &str) {
    fn parts(&self) -> (&str, &str, &str) {
        (self.0, self.1, self.2)
    }
}

impl<'a> Borrow<dyn ListedKeyRef + 'a> for ListedKey {
    fn borrow(&self) -> &(dyn ListedKeyRef + 'a) {
        self
    }
}

impl PartialEq for dyn ListedKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn ListedKeyRef + '_ {}

impl Hash for dyn ListedKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl Hash for ListedKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

pub(crate) type AnswerEntry = (u64, Option<Data>, Vec<cx::Dep>);

/// An instance panel's `list` answer and what it was asked on: the script's version, the open
/// tabs, and what the call read (`cx::Dep`) as it read it.
pub(crate) struct Listed {
    pub(crate) asked: u64,
    pub(crate) reads: Vec<cx::Dep>,
    pub(crate) read: u64,
    pub(crate) tabs: Rc<[PanelTab]>,
}

/// Whether stamping `deps` can re-enter `app.side_width` -> `panels::wide` -> `panels::answer`.
pub(crate) fn deps_may_reenter(deps: &[cx::Dep]) -> bool {
    deps.iter().any(|d| matches!(d, cx::Dep::SideWidth | cx::Dep::Sidebar))
}

/// Extracts the session ID suffix from a session-scoped `panels::answer` key
/// (`when|opened|detail|enabled|title:<...>:<sid>`), returning `None` for global/non-session keys
/// (such as `wide:<id>`) or empty session IDs.
pub(crate) fn answer_key_session(key: &str) -> Option<&str> {
    let (kind, tail) = key.split_once(':')?;
    if matches!(kind, "when" | "opened" | "detail" | "enabled" | "title")
        && let Some((_, sid)) = tail.rsplit_once(':')
        && !sid.is_empty()
    {
        return Some(sid);
    }
    None
}

/// Zero-allocation exact dep deduplicator for a single `surfaces_version_for` pass.
///
/// Tracks unit `cx::Dep` variants in a `u64` bitmask and single-session-keyed variants for
/// `sessions[0..4]` (plus `""` at slot 4) in `[u16; 5]`, with zero hash-collision false skips.
/// Defers `Dep::SideWidth` and `Dep::Sidebar` so callers flush them only after every `RefCell`
/// borrow guard (`contribs`, `reads`, `panel_answers`, `panel_listed`, `titlebar_answers`) drops.
pub(crate) struct DepDeduper<'a> {
    sessions: [Option<&'a str>; 4],
    units: u64,
    session_deps: [u16; 5],
    defer_side_width: bool,
    defer_sidebar: bool,
}

impl<'a> DepDeduper<'a> {
    pub(crate) fn new(sessions: [Option<&'a str>; 4]) -> Self {
        Self { sessions, units: 0, session_deps: [0; 5], defer_side_width: false, defer_sidebar: false }
    }

    #[inline]
    fn unit_bit(dep: &cx::Dep) -> Option<u8> {
        Some(match dep {
            cx::Dep::Routed => 0,
            cx::Dep::Sessions => 1,
            cx::Dep::Models => 2,
            cx::Dep::AnyDialog => 3,
            cx::Dep::Narrow => 4,
            cx::Dep::Locale => 5,
            cx::Dep::ReducedMotion => 6,
            cx::Dep::HostWindowCount => 7,
            cx::Dep::Server => 8,
            cx::Dep::Servers => 9,
            cx::Dep::Console => 10,
            cx::Dep::Perf => 11,
            cx::Dep::DiffMode => 12,
            cx::Dep::Updater => 13,
            cx::Dep::Browser => 14,
            cx::Dep::EmbedEngine => 15,
            cx::Dep::Composer => 16,
            cx::Dep::ComposerText => 17,
            cx::Dep::Tabs => 18,
            cx::Dep::AllSessions => 19,
            cx::Dep::TimelineActive => 20,
            cx::Dep::ComposerFocus => 21,
            _ => return None,
        })
    }

    #[inline]
    fn session_dep(dep: &cx::Dep) -> Option<(u8, &str)> {
        Some(match dep {
            cx::Dep::Session(s) => (0, s),
            cx::Dep::StoredPanels(s) => (1, s),
            cx::Dep::Diff(s) => (2, s),
            cx::Dep::DiffTotals(s) => (3, s),
            cx::Dep::DiffTree(s) => (4, s),
            cx::Dep::DiffMeta(s) => (5, s),
            cx::Dep::NarrowReview(s) => (6, s),
            cx::Dep::Files(s) => (7, s),
            cx::Dep::FilesTree(s) => (8, s),
            cx::Dep::Terminals(s) => (9, s),
            cx::Dep::TerminalScreen(s) => (10, s),
            cx::Dep::TimelineTurns(s) => (11, s),
            cx::Dep::Comments(s) => (12, s),
            cx::Dep::DiffView(s) => (13, s),
            cx::Dep::FilesTreeView(s) => (14, s),
            _ => return None,
        })
    }

    /// `#[track_caller]` so opt-in [`super::dep_stamps`] attributes each dep to this call's caller.
    #[track_caller]
    #[inline]
    pub(crate) fn hash_dep(
        &mut self,
        app: &App,
        plugins: &crate::plugin_host::PluginHost,
        dep: &cx::Dep,
        h: &mut impl Hasher,
    ) {
        match dep {
            cx::Dep::SideWidth => self.defer_side_width = true,
            cx::Dep::Sidebar => self.defer_sidebar = true,
            _ => {
                if let Some(idx) = Self::unit_bit(dep) {
                    let bit = 1u64 << idx;
                    if self.units & bit != 0 {
                        return;
                    }
                    self.units |= bit;
                    (0u8, idx).hash(h);
                } else if let Some((idx, sid)) = Self::session_dep(dep) {
                    let slot = if sid.is_empty() {
                        Some(4)
                    } else {
                        self.sessions.iter().position(|s| *s == Some(sid))
                    };
                    if let Some(slot) = slot {
                        let bit = 1u16 << idx;
                        if self.session_deps[slot] & bit != 0 {
                            return;
                        }
                        self.session_deps[slot] |= bit;
                        (1u8, idx, slot as u8).hash(h);
                    } else {
                        2u8.hash(h);
                    }
                } else {
                    2u8.hash(h);
                }
                hash_dep_scoped(app, plugins, dep, h);
            }
        }
    }

    /// Flushes deferred `Dep::SideWidth` and `Dep::Sidebar` reads after all `RefCell` borrows drop.
    #[track_caller]
    pub(crate) fn flush_deferred(
        &self,
        app: &App,
        plugins: &crate::plugin_host::PluginHost,
        h: &mut impl Hasher,
    ) {
        if self.defer_side_width {
            (0u8, 22u8).hash(h);
            hash_dep_scoped(app, plugins, &cx::Dep::SideWidth, h);
        }
        if self.defer_sidebar {
            (0u8, 23u8).hash(h);
            hash_dep_scoped(app, plugins, &cx::Dep::Sidebar, h);
        }
    }
}

/// Hashes cached `panel_answers` and `panel_listed` deps into `h`, scoping both session-keyed
/// caches to `dedup.sessions` (`[active_sid, shown_sid, panel_sid, shown_panel_sid]`; global keys
/// like `wide:{id}`, empty session IDs, and all entries when `sessions[0]` is `None` are always
/// hashed). Defers `Dep::SideWidth` and `Dep::Sidebar` inside `dedup` until all `RefCell` guards drop.
pub(crate) fn hash_cached_deps(
    app: &App,
    plugins: &crate::plugin_host::PluginHost,
    dedup: &mut DepDeduper<'_>,
    h: &mut impl Hasher,
) {
    let scoped = dedup.sessions[0].is_some();
    for (key, (_, _, deps)) in plugins.panel_answers.borrow().iter() {
        if scoped
            && let Some(sid) = answer_key_session(key.key())
            && !dedup.sessions.contains(&Some(sid))
        {
            continue;
        }
        for dep in deps {
            dedup.hash_dep(app, plugins, dep, h);
        }
    }
    for (key, entry) in plugins.panel_listed.borrow().iter() {
        let sid = key.session();
        if scoped && !sid.is_empty() && !dedup.sessions.contains(&Some(sid)) {
            continue;
        }
        for dep in &entry.reads {
            dedup.hash_dep(app, plugins, dep, h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn panel_surface_is_active(
    app: &App,
    plugins: &crate::plugin_host::PluginHost,
    plugin_id: &str,
    contribs: &crate::plugin_host::plugin::Contribs,
    rest: &str,
    active_sid: Option<&str>,
    shown_sid: Option<&str>,
    panel_sid: Option<&str>,
) -> bool {
    use crate::panels::{SIDE, SessionPane, SessionTabs, peek_resolved_side_region};
    let narrow = rune::Tracked::untracked(&app.layout).narrow.is_narrow()
        && rune::Tracked::untracked(&app.fixture_run.stage).is_none();
    if narrow || active_sid != shown_sid {
        return true;
    }
    let (Some(view_sid), Some(root_sid)) = (active_sid, panel_sid) else {
        return false;
    };
    let Some(side) = app.kernel.slots.try_untracked(&SIDE) else {
        return false;
    };
    if side.closing.session().is_some_and(|s| s == root_sid) {
        return true;
    }
    let st = side.sessions.get(root_sid);
    let side_is_open = if rune::Tracked::untracked(&app.settings).shared_side_panel {
        side.shared_open.unwrap_or(false)
    } else {
        st.is_some_and(|s| s.visibility.open())
    };
    let bottom_is_open = st.is_some_and(|s| s.bottom_open);
    if !side_is_open && !bottom_is_open {
        return false;
    }
    let Some(reg) = peek_resolved_side_region(side)
        .filter(|r| r.session_id == root_sid && r.view_session == view_sid)
    else {
        return true;
    };
    let mut best: Option<(_, &str)> = None;
    for panel in &contribs.panels {
        if let Some(after) = rest.strip_prefix(panel.spec.id.as_str()).and_then(|r| r.strip_prefix(':'))
            && best.is_none_or(|(_, prev)| after.len() < prev.len())
        {
            best = Some((panel, after));
        }
    }
    let Some((panel, after_spec)) = best else {
        return true;
    };
    let Some(tail) = after_spec.strip_prefix(view_sid).and_then(|r| r.strip_prefix(':')) else {
        return false;
    };
    if tail.ends_with(":mobile") {
        return false;
    }
    let is_instance = panel.f("list").is_some();
    let shared_file = is_instance && plugin_id == "file" && plugins.is_builtin_plugin("file");
    let tabs = if let Some(st) = st { &st.tab_state.tabs } else { SessionTabs::empty() };
    [(side_is_open, SessionPane::Side), (side_is_open, SessionPane::Split), (bottom_is_open, SessionPane::Bottom)]
        .into_iter()
        .any(|(open, pane)| {
            open && reg.pane_active(pane, tabs).as_deref().and_then(|k| reg.entry(k)).is_some_and(|e| {
                if e.plugin != plugin_id {
                    false
                } else if shared_file {
                    tail == pane.name()
                } else if is_instance {
                    tail == e.tab.id.as_str()
                } else {
                    tail.is_empty() && e.tab.id == panel.spec.id
                }
            })
        })
}

/// Whether any currently active/visible plugin surface or relevant cached panel/titlebar/pill query
/// reads `Dep::SideWidth`, ignoring stale entries on background sessions or inactive panel tabs.
pub(crate) fn has_side_width_dep(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if plugins.titlebar_answers.borrow().iter().any(|(_, e)| e.deps.contains(&cx::Dep::SideWidth)) {
        return true;
    }
    let active_sid = match rune::Tracked::untracked(&app.route) {
        crate::Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    };
    let (shown_sid, panel_sid, shown_panel_sid) = {
        let _paused = rune::tracked::Paused::new();
        let shown = active_sid.and_then(|id| app.displayed_session(id));
        let panel = active_sid.map(|id| app.panel_root(id));
        let shown_panel = shown.filter(|&id| Some(id) != active_sid).map(|id| app.panel_root(id));
        (shown, panel, shown_panel)
    };
    let sessions = [active_sid, shown_sid, panel_sid, shown_panel_sid];
    let matches_session = |sid: &str| !sid.is_empty() && sessions.contains(&Some(sid));
    if plugins.pill_answers.borrow().iter().any(|((_, sid), e)| {
        e.deps.contains(&cx::Dep::SideWidth)
            && (super::slots::pills::composer_scope_matches(app, sid) || shown_sid == Some(sid.as_str()))
    }) {
        return true;
    }
    if plugins.panel_answers.borrow().iter().any(|(key, (_, _, d))| {
        d.contains(&cx::Dep::SideWidth) && answer_key_session(key.key()).is_none_or(matches_session)
    }) {
        return true;
    }
    if plugins.panel_listed.borrow().iter().any(|(key, l)| {
        l.reads.contains(&cx::Dep::SideWidth) && (key.session().is_empty() || matches_session(key.session()))
    }) {
        return true;
    }
    plugins.running().any(|(_, p)| {
        let reads = p.half.reads.borrow();
        if !reads.values().any(|d| d.contains(&cx::Dep::SideWidth)) {
            return false;
        }
        let contribs = p.half.contribs.borrow();
        reads.iter().any(|(key, d)| {
            if !d.contains(&cx::Dep::SideWidth) {
                return false;
            }
            if let Some(sid) = crate::plugin_host::feature::surface_key_session(key, &contribs)
                && !matches_session(sid)
            {
                return false;
            }
            match key.strip_prefix("panel:") {
                Some(rest) => panel_surface_is_active(
                    app, plugins, p.half.id.as_ref(), &contribs, rest, active_sid, shown_sid, panel_sid,
                ),
                None => true,
            }
        })
    })
}
