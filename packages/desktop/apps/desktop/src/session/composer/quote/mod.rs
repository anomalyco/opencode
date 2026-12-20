//! Desktop host adapter for `opencode-feature-annotations::quote` (`features/annotations`).
//!
//! `QUOTE`, `QUOTE_MORE`, and lightweight types/predicates stay in `main.wasm`; `dyn QuoteHost`
//! coercion, toolbar/editor views, and quote cards sit behind `#[rune::split("annotations")]`
//! via [`split`] and `crate::line_comments::split`.

#![deny(unsafe_code)]

pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod card_stories;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories;

pub use opencode_feature_annotations::quote::{
    FollowUp, MAX_LEN, OUTLINE_QUOTE, Origin, Pending, QuoteHost, Quotes, SelectionUpdate,
    SendResult, comment, file_source, machine, place, quote_text,
};

pub mod cards {
    pub use opencode_feature_annotations::quote::cards::{card, chip_key};

    use rune::El;
    use session_view::palette::Pal;

    use crate::App;

    pub fn chips(s: &App, p: &Pal) -> Vec<El> { super::split::chips(s, p) }
}

pub mod editor {
    pub use opencode_feature_annotations::quote::editor::{FollowUp, PathSearch, SendResult};

    use rune::{Cx, El, Mods, Tx};
    use session_view::palette::Pal;

    use crate::App;

    pub fn modifiers(s: &mut App, mods: Mods, tx: &mut Tx) -> bool { super::split::editor_modifiers(s, mods, tx) }
    pub fn view(s: &App, p: &Pal, cx: &mut Cx<App>) -> Option<El> { super::split::editor_view(s, p, cx) }
}

use opencode_kit::client::Server;
use rune::{Cx, El, SelectionChange, TextMark, Tx};
use rune_knobs::Knobs;
use serde_json::Value;
use session_view::palette::Pal;

use crate::{App, Route, Source};

pub fn add(s: &mut App, comment: bool, tx: &mut Tx) { split::add(s, comment, tx); }
pub fn can_quote(s: &App, selected: &str) -> bool { split::can_quote(s, selected) }
pub fn can_quote_active_markdown(s: &App) -> bool { split::can_quote_active_markdown(s) }
pub fn dismiss(s: &mut App, tx: &mut Tx) -> bool { split::dismiss(s, tx) }
pub fn markdown_selection_changed(s: &mut App, sid: &str, path: &str, scroll_key: &str, up: SelectionUpdate<'_>, tx: &mut Tx) {
    split::markdown_selection_changed(s, sid, path, scroll_key, up, tx);
}
pub fn marks(s: &App) -> Vec<TextMark> { split::marks(s) }
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool { split::poll(s, now, tx) }
pub fn quote_active_markdown(s: &mut App, tx: &mut Tx) -> bool { split::quote_active_markdown(s, tx) }
pub fn quote_selected(s: &mut App, selected: &str, tx: &mut Tx) { split::quote_selected(s, selected, tx); }
pub fn quote_selected_from(s: &mut App, selected: &str, src: Value, comment: bool, anchor: Option<comment::Anchor>, tx: &mut Tx) {
    split::quote_selected_from(s, selected, src, comment, anchor, tx);
}
pub fn selected_in(s: &App, message: &str) -> Option<String> { split::selected_in(s, message) }
pub fn selection_changed(s: &mut App, change: &SelectionChange, tx: &mut Tx) { split::selection_changed(s, change, tx); }
pub fn send_result(s: &mut App, id: &str, result: SendResult) { split::send_result(s, id, result); }
pub fn toolbar(s: &App, p: &Pal, cx: &mut Cx<App>) -> Option<El> { split::toolbar(s, p, cx) }
pub fn typed(s: &mut App, tx: &mut Tx) { split::typed(s, tx); }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn quote_session_untracked(s: &App) -> Option<&str> {
    let Route::Session { id, .. } = rune::Tracked::untracked(&s.route) else { return None };
    let child = s.session_untracked(id).is_some_and(|i| i.parent.is_some());
    let shell = s.kernel.slots.try_untracked(&crate::add_menu::ADD_MENU).is_some_and(|m| m.shell());
    let settings = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
    (!child && !shell && !settings).then_some(id.as_str())
}

pub(crate) static QUOTE: opencode_kernel::Slot<Quotes> = opencode_kernel::Slot::new();

/// Per-session expanded quote-card sets (`"Show more"` on sent prompts), isolated from global
/// [`QUOTE`] composer edits so expanding quotes in Session B produces zero stamp changes in
/// Session A and composer quote drafts never invalidate timeline regions.
#[derive(Default)]
pub(crate) struct QuoteMore {
    open: std::collections::HashSet<String>,
    session_vers: std::collections::HashMap<String, u64>,
    fallback: u64,
}

#[cfg(feature = "perf-monitor")]
impl QuoteMore {
    pub(crate) fn estimated_bytes(&self) -> usize {
        let open_b = self
            .open
            .capacity()
            .saturating_mul(std::mem::size_of::<String>() + 1)
            .saturating_add(self.open.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())));
        let vers_b = self
            .session_vers
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, u64)>() + 1)
            .saturating_add(
                self.session_vers
                    .keys()
                    .fold(0usize, |a, s| a.saturating_add(s.capacity())),
            );
        open_b.saturating_add(vers_b)
    }
}

pub(crate) static QUOTE_MORE: opencode_kernel::Slot<QuoteMore> = opencode_kernel::Slot::new();

pub(crate) fn open_more(app: &mut App, session: Option<&str>, id: String) {
    if app.kernel.slots.try_untracked(&QUOTE_MORE).is_some_and(|m| m.open.contains(&id)) {
        return;
    }
    let m = app.kernel.slots.get_or_default(&QUOTE_MORE);
    if m.open.insert(id) {
        match session.filter(|s| !s.is_empty()) {
            Some(sid) => {
                if let Some(v) = m.session_vers.get_mut(sid) {
                    *v = v.wrapping_add(1);
                } else {
                    m.session_vers.insert(sid.to_owned(), 1);
                }
            }
            None => m.fallback = m.fallback.wrapping_add(1),
        }
    }
}

#[inline]
pub(crate) fn is_more_open(app: &App, id: &str) -> bool {
    app.kernel.slots.try_untracked(&QUOTE_MORE).is_some_and(|m| m.open.contains(id))
}

#[inline]
pub(crate) fn more_session_stamp(app: &App, session: &str) -> u64 {
    let Some(m) = app.kernel.slots.try_untracked(&QUOTE_MORE) else {
        return 0;
    };
    let sv = m.session_vers.get(session).copied().unwrap_or(0);
    if m.fallback == 0 {
        sv
    } else {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (sv, m.fallback).hash(&mut h);
        h.finish()
    }
}

impl QuoteHost for App {
    fn quotes(&self) -> &Quotes {
        self.kernel.slots.get(&QUOTE)
    }

    fn quotes_mut(&mut self) -> &mut Quotes {
        self.kernel.slots.get_mut(&QUOTE)
    }

    fn quote_session(&self) -> Option<&str> {
        let Route::Session { id, .. } = &*self.route else { return None };
        let child = self.session_untracked(id).is_some_and(|i| i.parent.is_some());
        (!child && !self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() && !self.settings_open()).then_some(id.as_str())
    }

    fn markdown_quote_visible(&self, session: &str, path: &str) -> bool {
        self.active_session_id() == Some(session)
            && crate::files::split::ready_module(self).is_some_and(|m| (m.markdown_quote_visible)(self, session, path))
    }

    fn quote_session_busy(&self) -> bool {
        matches!(&*self.route, Route::Session { id, .. } if self.busy(id))
    }

    fn quote_follow_up(&self) -> FollowUp {
        match self.settings.follow_up {
            crate::settings::FollowUp::Queue => FollowUp::Queue,
            crate::settings::FollowUp::Steer => FollowUp::Steer,
        }
    }

    fn can_send_quote(&self) -> bool {
        let Route::Session { id, .. } = &*self.route else { return false };
        let active_server = crate::servers::runtime::active(self);
        !self.composer_ext.attach.has_pending_uploads_for(active_server, Some(id.as_str()))
            && !self.composer_ext.attach.has_pending_reads_for(active_server, Some(id.as_str()))
            && self.opening.is_none()
    }

    fn send_quote(&mut self, key: u64, from: Option<&str>, tx: &mut Tx) -> Option<Option<String>> {
        App::send_quote(self, key, from, tx)
    }

    fn send_comment(&mut self, key: u64, from: Option<&str>, tx: &mut Tx) -> Option<Option<String>> {
        App::send_comment(self, key, false, from, tx)
    }

    fn quote_send_result(&self, id: &str) -> Option<SendResult> {
        self.send_result(id)
    }

    fn delete_failed_quote_prompt(&mut self, id: &str) {
        self.outbox_action(id, "outbox-delete");
    }

    fn narrow(&self) -> bool {
        App::narrow(self)
    }

    fn knobs(&self) -> &Knobs {
        &self.diag.knobs
    }

    fn auto_focus_composer(&self, tx: &Tx) -> bool {
        crate::auto_focus_composer(tx)
    }

    fn set_composer_focused(&mut self, focused: bool) {
        self.composer.focused = focused;
    }

    fn live_server(&self) -> Option<Server> {
        match &*self.source {
            Source::Live { server, .. } => Some(server.clone()),
            Source::Fixture => None,
        }
    }

    fn active_directory(&self) -> String {
        self.composer_directory()
    }

    fn search_local_paths(&self, query: &str, limit: usize) -> Vec<String> {
        self.kernel.slots.get(&crate::mentions::MENTIONS).local_paths(query, limit)
    }

    fn active_line_comment_card(&self) -> Option<u64> {
        self.active_line_comment_card_key()
    }

    fn open_line_comment_card(&mut self, key: u64, tx: &mut Tx) {
        App::open_line_comment_card(self, key, tx);
    }

    fn remove_line_comment_card(&mut self, key: u64) {
        App::remove_line_comment_card(self, key);
    }

    fn open_note_card(&mut self, origin: &str, href: &str, tx: &mut Tx) {
        #[cfg(not(target_arch = "wasm32"))]
        if origin == "browser" {
            self.reveal_browser_note_href(href, tx);
        }
        let _ = (origin, href, tx);
    }
}

pub(crate) fn markdown_quote_visible_impl(s: &App, session: &str, path: &str) -> bool {
    if !crate::files::markdown::is_markdown(path) { return false; }
    let Some(ws) = s.kernel.slots.get(&crate::files::FILES).sessions.get(session) else { return false };
    if !crate::files::markdown::shows_rendered(ws, path) { return false; }
    let matches = |key: &str| key.strip_prefix("file://") == Some(path)
        || key.strip_prefix("file:").and_then(crate::files::data::file_tab_path).as_deref() == Some(path);
    let Some(st) = s.kernel.slots.get(&crate::panels::SIDE).sessions.get(s.panel_root(session)) else { return false };
    let tabs = &st.tab_state.tabs;
    if s.narrow() {
        if !s.narrow_view().starts_with("file") || ws.narrow == crate::files::narrow::NarrowFiles::Browse { return false; }
        let is_file = |k: &str| k.starts_with("file:") && k != crate::files::data::OPEN_TAB_KEY;
        return tabs.active.as_deref().filter(|k| is_file(k) && tabs.all.iter().any(|t| t == k))
            .or_else(|| tabs.all.iter().map(String::as_str).find(|k| is_file(k)))
            .is_some_and(matches);
    }
    let pane_matches = |pane: crate::panels::SessionPane| {
        crate::panels::tabs::session_pane_tab(tabs, pane)
            .filter(|k| tabs.all.iter().any(|t| t == k))
            .or_else(|| (pane != crate::panels::SessionPane::Side).then(|| tabs.all.iter().map(String::as_str).find(|k| crate::panels::tabs::session_tab_pane(tabs, k) == pane))?)
            .is_some_and(matches)
    };
    let in_side = (s.side_open() || s.fixture_run.stage.is_some())
        && (pane_matches(crate::panels::SessionPane::Side) || pane_matches(crate::panels::SessionPane::Split)
            || s.active_file_tab().is_some_and(|(sid, p)| sid == session && p.as_deref() == Some(path)));
    in_side || (s.bottom_open() && pane_matches(crate::panels::SessionPane::Bottom))
}