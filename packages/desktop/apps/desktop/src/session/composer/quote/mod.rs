//! Desktop host adapter for `opencode-feature-annotations::quote` (`features/annotations`).
//!
//! `QUOTE` and lightweight types/predicates stay eagerly registered in `main.wasm` (`QUOTE_MORE`
//! initializes on demand via `get_or_default`); `dyn QuoteHost` coercion, toolbar/editor views,
//! and quote cards sit behind `#[rune::split("composer_quote")]` via [`split`].

#![deny(unsafe_code)]

pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod card_stories;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories;

pub use opencode_feature_annotations::quote::{
    OUTLINE_QUOTE, QuoteHost, SelectionUpdate, comment, file_source, machine, quote_text,
};

pub mod cards {
    pub use opencode_feature_annotations::quote::cards::chip_key;

    use rune::El;
    use session_view::palette::Pal;

    use crate::App;

    pub fn chips(s: &App, p: &Pal) -> Vec<El> { super::split::chips(s, p, None) }

    /// The cards waiting in side thread `thread`'s composer.
    pub fn thread_chips(s: &App, p: &Pal, thread: &str) -> Vec<El> { super::split::chips(s, p, Some(thread)) }
}

pub mod editor {
    use rune::{Mods, Tx};

    use crate::App;

    pub fn modifiers(s: &mut App, mods: Mods, tx: &mut Tx) -> bool { super::split::editor_modifiers(s, mods, tx) }
}

use opencode_feature_annotations::quote::{FollowUp, Quotes, SendResult};
use opencode_kit::client::Server;
use rune::{SelectionChange, TextMark, Tx};
use rune_knobs::Knobs;
use serde_json::Value;

use crate::{App, Route, Source};

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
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
pub fn selection_changed(s: &mut App, session: &str, change: &SelectionChange, tx: &mut Tx) { split::selection_changed(s, session, change, tx); }
pub fn send_result(s: &mut App, id: &str, result: SendResult) { split::send_result(s, id, result); }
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

    fn thread_takes_quotes(&self, session: &str) -> bool {
        !self.settings_open() && crate::plugin_host::native::thread::takes_quotes(self, session)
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

#[cfg(target_arch = "wasm32")]
mod vtable {
    use opencode_feature_annotations::quote::comment::Anchor;
    use opencode_feature_annotations::quote::{self, SelectionUpdate, SendResult};
    use rune::{Cx, El, Mods, SelectionChange, TextMark, Tx, Waker};
    use serde_json::Value;
    use session_view::palette::Pal;

    use crate::App;

    type MarkdownSelectionFn = for<'a> fn(&mut App, &str, &str, &str, SelectionUpdate<'a>, &mut Tx);

    /// `Copy` vtable of plain function pointers returned across `#[rune::split("composer_quote")]`.
    #[derive(Clone, Copy)]
    pub(super) struct QuoteModule {
        pub(super) init_state: fn(&mut App, Option<Waker>),
        pub(super) chips: fn(&App, &Pal, Option<&str>) -> Vec<El>,
        pub(super) editor_modifiers: fn(&mut App, Mods, &mut Tx) -> bool,
        pub(super) editor_view: fn(&App, &Pal, &mut Cx<App>) -> Option<El>,
        #[cfg(rune_wasm_split)]
        pub(super) editor_open: fn(&mut App, u64, Option<Anchor>),
        #[cfg(rune_wasm_split)]
        pub(super) editor_close: fn(&mut App, bool),
        pub(super) can_quote: fn(&App, &str) -> bool,
        pub(super) can_quote_active_markdown: fn(&App) -> bool,
        pub(super) dismiss: fn(&mut App, &mut Tx) -> bool,
        pub(super) markdown_selection_changed: MarkdownSelectionFn,
        pub(super) marks: fn(&App) -> Vec<TextMark>,
        pub(super) poll: fn(&mut App, f64, &mut Tx) -> bool,
        pub(super) active_markdown: fn(&mut App, &mut Tx) -> bool,
        pub(super) selected: fn(&mut App, &str, &mut Tx),
        pub(super) selected_from: fn(&mut App, &str, Value, bool, Option<Anchor>, &mut Tx),
        pub(super) selected_in: fn(&App, &str) -> Option<String>,
        pub(super) selection_changed: fn(&mut App, &str, &SelectionChange, &mut Tx),
        pub(super) send_result: fn(&mut App, &str, SendResult),
        pub(super) toolbar: fn(&App, &Pal, &mut Cx<App>) -> Option<El>,
        pub(super) typed: fn(&mut App, &mut Tx),
    }

    fn init_state_impl(s: &mut App, waker: Option<Waker>) {
        if let Some(w) = waker { quote::setup(s, w); }
    }

    fn markdown_selection_impl(s: &mut App, sid: &str, path: &str, scroll_key: &str, up: SelectionUpdate<'_>, tx: &mut Tx) {
        quote::markdown_selection_changed(s, sid, path, scroll_key, up, tx);
    }

    pub(super) fn build_module() -> QuoteModule {
        QuoteModule {
            init_state: init_state_impl,
            chips: quote::cards::chips::<App>,
            editor_modifiers: |s, mods, tx| quote::editor::modifiers(s, mods, tx),
            editor_view: quote::editor::view::<App>,
            #[cfg(rune_wasm_split)]
            editor_open: |s, key, anchor| quote::editor::open(s, key, anchor),
            #[cfg(rune_wasm_split)]
            editor_close: |s, focus| quote::editor::close(s, focus),
            can_quote: |s, selected| quote::can_quote(s, selected),
            can_quote_active_markdown: |s| quote::can_quote_active_markdown(s),
            dismiss: |s, tx| quote::dismiss(s, tx),
            markdown_selection_changed: markdown_selection_impl,
            marks: |s| quote::marks(s),
            poll: |s, now, tx| quote::poll(s, now, tx),
            active_markdown: |s, tx| quote::quote_active_markdown(s, tx),
            selected: |s, selected, tx| quote::quote_selected(s, selected, tx),
            selected_from: |s, selected, src, c, a, tx| quote::quote_selected_from(s, selected, src, c, a, tx),
            selected_in: |s, msg| quote::selected_in(s, msg),
            selection_changed: |s, session, change, tx| quote::selection_changed(s, session, change, tx),
            send_result: |s, id, res| quote::send_result(s, id, res),
            toolbar: quote::toolbar::<App>,
            typed: |s, tx| quote::typed(s, tx),
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_pending {
    use std::borrow::Cow;

    use opencode_feature_annotations::quote::cards::chip_key;
    use opencode_feature_annotations::quote::comment::Anchor;
    use opencode_feature_annotations::quote::machine::Ident;
    use opencode_feature_annotations::quote::{MAX_LEN, Pending, QuoteHost, Quotes, SelectionUpdate};
    use opencode_kit::model::Quote;
    use serde_json::Value;
    use opencode_i18n::t;
    use opencode_kernel::AppEnv;
    use opencode_ui::popover::{self, MENU};
    use rune::lazy::LazyError;
    use rune::split::SplitError;
    use rune::{Align, Cx, El, Key, KeyEvent, SelectionChange, TextMark, Transition, Tx, col, el, row, text};
    use rune_kit::ButtonVariant;
    use session_view::composer::attachments::remove_button;
    use session_view::dialog::DialogSize;
    use session_view::palette::Pal;
    use session_view::user_parts::comment_card;

    use super::vtable::QuoteModule;
    use super::{QUOTE, quote_session_untracked};
    use crate::line_comments::split::lazy::composer_dock_visible;
    use crate::palette::kit;
    use crate::surfaces::split::{ActionOrigin, reload_browser_page, skeleton_bar, toast_load_failure};
    use crate::widgets::{self, DialogKind, Fit};
    use crate::App;

    pub(super) enum PendingSelection {
        Timeline { origin: ActionOrigin, session: String, change: SelectionChange },
        Markdown {
            origin: ActionOrigin, session: String, path: String, scroll_key: String,
            text: String, truncated: bool, backward: bool, ident: Ident, marks: Vec<TextMark>,
        },
    }

    impl PendingSelection {
        pub(super) fn origin(&self) -> &ActionOrigin {
            match self { Self::Timeline { origin, .. } | Self::Markdown { origin, .. } => origin }
        }
        pub(super) fn is_valid(&self, s: &App) -> bool {
            match self {
                Self::Timeline { origin, session, .. } => {
                    origin.matches_foreground(s) && timeline_quotable_untracked(s, session)
                }
                Self::Markdown { origin, session, path, .. } => {
                    if !origin.matches_foreground(s) || quote_session_untracked(s) != Some(session.as_str()) { return false; }
                    let _paused = rune::tracked::Paused::new();
                    QuoteHost::markdown_quote_visible(s, session, path)
                }
            }
        }
        pub(super) fn is_same_timeline(&self, session: &str, truncated: bool, backward: bool, body: &str) -> bool {
            matches!(
                self,
                Self::Timeline { session: prev_s, change: prev_c, .. }
                    if prev_s == session && prev_c.selection().is_some_and(|ps| ps.truncated() == truncated && ps.backward() == backward && ps.text() == body)
            )
        }
        pub(super) fn selected_in(&self, s: &App, message: &str) -> Option<String> {
            let Self::Timeline { origin, session, change } = self else { return None };
            if !origin.matches_foreground(s) || !timeline_quotable_untracked(s, session) { return None; }
            let sel = change.selection()?;
            sel.texts().iter().any(|t| t.is_selected() && t.path().contains(message)).then(|| sel.text().to_owned()).filter(|t| !t.trim().is_empty())
        }
        pub(super) fn can_quote_active_markdown(&self, s: &App) -> bool {
            let Self::Markdown { session, path, text: body, truncated, .. } = self else { return false };
            QuoteHost::quote_session(s) == Some(session.as_str()) && QuoteHost::markdown_quote_visible(s, session, path)
                && !*truncated && !exceeds_max_len(body) && !body.trim().is_empty()
        }
    }

    /// Whether `session`'s timeline is the routed one or a side thread's, with a composer to quote into.
    fn timeline_quotable(s: &App, session: &str) -> bool {
        QuoteHost::quote_session(s) == Some(session) || QuoteHost::thread_takes_quotes(s, session)
    }

    fn timeline_quotable_untracked(s: &App, session: &str) -> bool {
        let _paused = rune::tracked::Paused::new();
        timeline_quotable(s, session)
    }

    fn exceeds_max_len(selected: &str) -> bool {
        selected.len() > MAX_LEN && selected.char_indices().nth(MAX_LEN).is_some()
    }

    pub(super) fn can_quote(s: &App, selected: &str) -> bool {
        (QuoteHost::quote_session(s).is_some() || super::split::lazy::pending_thread(s).is_some()) && !exceeds_max_len(selected) && !selected.trim().is_empty()
    }

    pub(super) fn timeline_marks(sel: Option<PendingSelection>) -> Vec<TextMark> {
        match sel {
            Some(PendingSelection::Timeline { change, .. }) => change.selection()
                .map(|cur| cur.texts().iter().filter(|t| t.is_selected()).map(|t| t.mark()).collect()).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    pub(super) fn has_quote_card(items: &[&Pending]) -> bool {
        items.iter().any(|it| it.comment.file().is_none() && it.comment.note().is_none())
    }

    pub(super) struct AttachQuote {
        pub(super) text: String, pub(super) source: Option<Value>, pub(super) marks: Vec<TextMark>,
        pub(super) comment: bool, pub(super) anchor: Option<Anchor>,
        /// The side thread whose composer takes it, else the session's.
        pub(super) thread: Option<String>,
    }

    pub(super) fn push_quote(s: &mut App, req: AttachQuote, tx: &mut Tx) -> (u64, bool, Option<Anchor>) {
        tx.clear_text_selection(); tx.instant(); tx.follow_edge();
        let quote = Quote { text: req.text, comment: None, source: req.source };
        let focus = !req.comment && crate::auto_focus_composer(tx);
        let q = s.kernel.slots.get_mut(&QUOTE);
        let key = match req.thread {
            Some(id) => {
                if focus { tx.focus(format!("prompt-{id}"), false); }
                q.push_to_thread(id, quote.into(), req.marks)
            }
            None => {
                let key = q.push_from(quote.into(), req.marks);
                if focus { s.composer.focused = true; }
                key
            }
        };
        (key, req.comment, req.anchor)
    }

    pub(super) fn replay_selection(s: &mut App, m: QuoteModule, sel: PendingSelection, tx: &mut Tx) -> bool {
        match sel {
            PendingSelection::Timeline { origin, session, change } => {
                if !origin.matches_foreground(s) || !timeline_quotable(s, &session) { return false; }
                (m.selection_changed)(s, &session, &change, tx); true
            }
            PendingSelection::Markdown { origin, session, path, scroll_key, text, truncated, backward, ident, marks } => {
                if !origin.matches_foreground(s) || QuoteHost::quote_session(s) != Some(session.as_str())
                    || !QuoteHost::markdown_quote_visible(s, &session, &path) { return false; }
                let up = SelectionUpdate::Selected { text: Cow::Owned(text), truncated, backward, ident, marks };
                (m.markdown_selection_changed)(s, &session, &path, &scroll_key, up, tx); true
            }
        }
    }

    pub(super) fn render_chips<'a>(
        s: &App,
        p: &Pal,
        q: &Quotes,
        items: impl Iterator<Item = &'a Pending>,
        active_quote: Option<u64>,
        active_lc: Option<u64>,
        on_toggle: fn(&mut App, u64, &mut Tx),
        on_remove: fn(&mut App, u64),
    ) -> Vec<El> {
        items.map(|item| {
            let key = item.key;
            if item.comment.file().is_some() {
                let active = s.active_line_comment_card_key() == Some(key) || active_lc == Some(key);
                let body = comment_card(p, &item.comment, false, active, false).role("button")
                    .on_press(move |s: &mut App, tx: &mut Tx| s.open_line_comment_card(key, tx));
                let remove = remove_button(p, "", 160.0, move |s: &mut App| s.remove_line_comment_card(key));
                return el().key(chip_key(key)).hover_group().child(body).child(remove);
            }
            if item.comment.note().is_some() {
                let body = comment_card(p, &item.comment, false, false, false).role("button");
                let remove = remove_button(p, "", 160.0, move |s: &mut App| { s.kernel.slots.get_mut(&QUOTE).remove(key); });
                return el().key(chip_key(key)).hover_group().child(body).child(remove);
            }
            let active = q.comment.key() == Some(key) || active_quote == Some(key);
            let body = comment_card(p, &item.comment, true, active, false).role("button")
                .label_static(t!("session.quote.add"))
                .on_press(move |s: &mut App, tx: &mut Tx| on_toggle(s, key, tx));
            let remove = remove_button(p, "", 160.0, move |s: &mut App| on_remove(s, key));
            el().key(chip_key(key)).hover_group().child(body).child(remove)
        }).collect()
    }

    fn dismiss_scrim(on_bg: fn(&mut App, &mut Tx)) -> El {
        el().key("quote-split-dismiss").a11y_hidden().absolute(0.0, 0.0).w_full().h_full()
            .transition(Transition::none())
            .on_background_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); on_bg(s, tx); })
    }

    pub(super) fn skeleton(p: &Pal) -> El {
        col().key("quote-split-skeleton").w_full().padding(14.0).gap(10.0)
            .child(skeleton_bar(p, 140.0, 12.0, 0.8))
            .child(skeleton_bar(p, 210.0, 10.0, 0.5))
            .child(skeleton_bar(p, 160.0, 10.0, 0.4))
    }

    pub(super) fn failed(
        p: &Pal,
        err: &LazyError<SplitError>,
        surface: &'static str,
        on_retry: fn(&mut App, &mut Tx),
        on_close: fn(&mut App, &mut Tx),
    ) -> El {
        let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
        let title = if stale { "A new version is available" } else { "Couldn't load quotes" };
        let detail = if stale { "Reload the page to open quotes with the latest build." }
            else if matches!(err, LazyError::TimedOut) { "Loading timed out. Check your connection and try again." }
            else { "Check your connection and try again." };
        let k = &kit(p);
        let primary = if stale {
            widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { toast_load_failure(s, surface, true); } })
                .build(k).key("quote-split-reload")
        } else {
            widgets::button(t!("common.retry"), ButtonVariant::Contrast)
                .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); on_retry(s, tx); })
                .build(k).key("quote-split-retry")
        };
        let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
            .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); on_close(s, tx); })
            .build(k).key("quote-split-close");
        col().key("quote-split-failed").w_full().padding(14.0).gap(10.0)
            .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(2.0).child(primary).child(close))
    }

    pub(super) fn place(
        s: &App,
        cx: &Cx<App>,
        p: &Pal,
        preferred: &str,
        body: El,
        on_bg: fn(&mut App, &mut Tx),
        on_close: fn(&mut App, &mut Tx),
    ) -> Vec<El> {
        let title = t!("session.quote.addComment");
        let anchor = if composer_dock_visible(s, true) {
            if cx.window_layout(preferred).is_some() { Some(preferred) }
            else { cx.window_layout("composer-dock").map(|_| "composer-dock") }
        } else {
            None
        };
        if let Some(anchor) = anchor {
            let surface = popover::surface::<App>(p, MENU, "quote-split-surface", title).w(280.0).child(body);
            return vec![dismiss_scrim(on_bg), popover::place(&s.diag.knobs, surface, anchor, rune::Side::Top, Align::Start, 8.0)];
        }
        let win = widgets::dialog_window(cx, AppEnv::zoom(s));
        let card = widgets::dialog_card(p, DialogKind::Form)
            .key("quote-split-card")
            .child(body)
            .modal_tx(true, move |s: &mut App, tx: &mut Tx| { tx.instant(); on_close(s, tx); });
        widgets::sized_modal("quote-split-modal", p, DialogSize::Normal, Fit::Content, win, card)
    }

    pub(super) fn swallow_key(ev: &KeyEvent, tx: &Tx) -> bool {
        if ev.key == Key::Escape { return false; }
        let focused = tx.focused();
        if matches!(focused, Some("quote-split-retry" | "quote-split-reload" | "quote-split-close")) {
            return false;
        }
        let plain_mods = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
        let swallow_enter = ev.key == Key::Enter && !(ev.mods.alt || ev.mods.logo);
        let swallow_text = plain_mods
            && matches!(&ev.key, Key::Text(t) if !t.is_empty() && !t.chars().any(char::is_control));
        let swallow_edit = matches!(ev.key, Key::Backspace | Key::Delete) && !(ev.mods.alt || ev.mods.logo);
        (swallow_enter || swallow_text || swallow_edit)
            && focused.is_none_or(|k| matches!(k, "prompt" | "quote-split-surface" | "quote-split-card"))
    }
}
