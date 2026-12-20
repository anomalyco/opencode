//! Lazy Wasm split adapters for `opencode-feature-annotations::quote`, sharing the single
//! `#[rune::split("annotations")]` chunk managed by `crate::line_comments::split`.
//!
//! While unloaded on split `wasm32`, active timeline/Markdown selections are buffered in
//! `ANNOTATIONS_SPLIT` so right-click Copy/Quote and `context.addSelection` stay synchronous,
//! empty composer quote docks return `Vec::new()` in O(1) without loading the chunk, and any
//! restored or freshly attached quote cards render immediately via `session_view` while the chunk
//! warms on demand.

#![deny(unsafe_code)]

use opencode_feature_annotations::quote::comment::Anchor;
use opencode_feature_annotations::quote::{SelectionUpdate, SendResult};
use rune::{Cx, El, Mods, SelectionChange, TextMark, Tx};
use serde_json::Value;
use session_view::palette::Pal;

use crate::App;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use crate::line_comments::split::eager_module;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::line_comments::split::{self, ready_module};

pub(super) fn chips(s: &App, p: &Pal) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_chips)(s, p) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_chips)(s, p) } else { lazy::chips_unloaded(s, p) }
}
pub(super) fn editor_modifiers(s: &mut App, mods: Mods, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_editor_modifiers)(s, mods, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).is_some_and(|m| (m.quote_editor_modifiers)(s, mods, tx))
}
pub(super) fn editor_view(s: &App, p: &Pal, cx: &mut Cx<App>) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_editor_view)(s, p, cx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_editor_view)(s, p, cx) } else { None }
}
pub(super) fn add(s: &mut App, comment: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().quote_add)(s, comment, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_add)(s, comment, tx); } else { lazy::add_unloaded(s, comment, tx); }
}
pub(super) fn can_quote(s: &App, selected: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_can_quote)(s, selected) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_can_quote)(s, selected) } else { lazy::can_quote_unloaded(s, selected) }
}
pub(super) fn can_quote_active_markdown(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_can_quote_active_markdown)(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_can_quote_active_markdown)(s) } else { lazy::can_quote_active_markdown_unloaded(s) }
}
pub(super) fn dismiss(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_dismiss)(s, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_dismiss)(s, tx) } else { split::lazy::cancel_pending(s, true, Some(tx)) }
}
pub(super) fn markdown_selection_changed(s: &mut App, sid: &str, path: &str, scroll_key: &str, up: SelectionUpdate<'_>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().quote_markdown_selection_changed)(s, sid, path, scroll_key, up, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_markdown_selection_changed)(s, sid, path, scroll_key, up, tx); }
    else { lazy::markdown_selection_changed_unloaded(s, sid, path, scroll_key, up, tx); }
}
pub(super) fn marks(s: &App) -> Vec<TextMark> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_marks)(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_marks)(s) } else { let _quotes = s.kernel.slots.get(&super::QUOTE); Vec::new() }
}

/// Polls the shared `annotations` loader slot on split `wasm32` before driving `quote::poll`.
///
/// Reuses the existing `"quote.poll"` schedule entry (`SKIP_QUIET`) alongside the `jobs.poll`
/// deliverer wake in `line_comments::split`, preserving fast-exit certification with zero new
/// scheduled system IDs.
pub(super) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_poll)(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let split_changed = split::lazy::poll(s, tx);
        let quote_changed = ready_module(s).is_some_and(|m| (m.quote_poll)(s, now, tx));
        split_changed || quote_changed
    }
}
pub(super) fn quote_active_markdown(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_active_markdown)(s, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_active_markdown)(s, tx) } else { lazy::quote_active_markdown_unloaded(s, tx) }
}
pub(super) fn quote_selected(s: &mut App, selected: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().quote_selected)(s, selected, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_selected)(s, selected, tx); } else { lazy::quote_selected_unloaded(s, selected, tx); }
}
pub(super) fn quote_selected_from(s: &mut App, selected: &str, src: Value, comment: bool, anchor: Option<Anchor>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().quote_selected_from)(s, selected, src, comment, anchor, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_selected_from)(s, selected, src, comment, anchor, tx); }
    else { lazy::quote_selected_from_unloaded(s, selected, src, comment, anchor, tx); }
}
pub(super) fn selected_in(s: &App, message: &str) -> Option<String> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_selected_in)(s, message) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_selected_in)(s, message) } else { lazy::selected_in_unloaded(s, message) }
}
pub(super) fn selection_changed(s: &mut App, change: &SelectionChange, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().quote_selection_changed)(s, change, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_selection_changed)(s, change, tx); } else { lazy::selection_changed_unloaded(s, change, tx); }
}
pub(super) fn send_result(s: &mut App, id: &str, result: SendResult) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().quote_send_result)(s, id, result);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_send_result)(s, id, result); } else { }
}
pub(super) fn toolbar(s: &App, p: &Pal, cx: &mut Cx<App>) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().quote_toolbar)(s, p, cx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_toolbar)(s, p, cx) } else { None }
}
pub(super) fn typed(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().quote_typed)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.quote_typed)(s, tx); } else { lazy::typed_unloaded(s, tx); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy {
    use std::borrow::Cow;

    use opencode_feature_annotations::quote::cards::chip_key;
    use opencode_feature_annotations::quote::comment::Anchor;
    use opencode_feature_annotations::quote::machine::Ident;
    use opencode_feature_annotations::quote::{MAX_LEN, QuoteHost, SelectionUpdate, file_source, quote_text};
    use opencode_kit::model::Quote;
    use opencode_kit::servers::ServerKey;
    use rune::{El, SelectionChange, TextMark, Tx, el};
    use serde_json::Value;
    use session_view::composer::attachments::remove_button;
    use session_view::palette::Pal;
    use session_view::user_parts::comment_card;

    use super::super::{QUOTE, quote_session_untracked};
    use crate::App;
    use crate::line_comments::split::lazy::{
        OpenKind, cancel_card_if, cancel_pending, maybe_schedule_background_load, pending_card_key,
        request_load, request_open,
    };
    use crate::line_comments::split::vtable::AnnotationsModule;
    use crate::line_comments::split::{ANNOTATIONS_SPLIT, ready_module};
    use crate::surfaces::split::{ActionOrigin, LoadPhase};

    #[derive(Default)]
    pub(crate) struct QuoteLazy { pub(crate) selection: Option<PendingSelection> }

    impl QuoteLazy {
        pub(crate) fn forget_server(&mut self, key: &ServerKey) -> bool {
            let drop_it = self.selection.as_ref().is_some_and(|sel| sel.origin().belongs_to_server(key));
            if drop_it { self.selection = None; }
            drop_it
        }
    }

    pub(crate) enum PendingSelection {
        Timeline { origin: ActionOrigin, session: String, change: SelectionChange },
        Markdown {
            origin: ActionOrigin, session: String, path: String, scroll_key: String,
            text: String, truncated: bool, backward: bool, ident: Ident, marks: Vec<TextMark>,
        },
    }

    impl PendingSelection {
        fn origin(&self) -> &ActionOrigin {
            match self { Self::Timeline { origin, .. } | Self::Markdown { origin, .. } => origin }
        }
        pub(crate) fn is_valid(&self, s: &App) -> bool {
            match self {
                Self::Timeline { origin, session, .. } => {
                    origin.matches_foreground(s) && quote_session_untracked(s) == Some(session.as_str())
                }
                Self::Markdown { origin, session, path, .. } => {
                    if !origin.matches_foreground(s) || quote_session_untracked(s) != Some(session.as_str()) { return false; }
                    let _paused = rune::tracked::Paused::new();
                    QuoteHost::markdown_quote_visible(s, session, path)
                }
            }
        }
    }

    struct AttachQuote { text: String, source: Option<Value>, marks: Vec<TextMark>, comment: bool, anchor: Option<Anchor> }

    fn exceeds_max_len(selected: &str) -> bool {
        selected.len() > MAX_LEN && selected.char_indices().nth(MAX_LEN).is_some()
    }
    fn clear_timeline(s: &mut App) {
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT)
            && matches!(st.lazy.quote.selection, Some(PendingSelection::Timeline { .. }))
        {
            st.lazy.quote.selection = None;
        }
    }
    fn clear_markdown(s: &mut App, path: &str, scroll_key: &str) -> bool {
        let hit = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT) else { return false };
            let matches_md = matches!(
                &st.lazy.quote.selection,
                Some(PendingSelection::Markdown { path: p, scroll_key: sk, .. }) if p == path && sk == scroll_key
            );
            if matches_md { st.lazy.quote.selection = None; }
            matches_md
        };
        if hit { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
        hit
    }
    fn take_selection(s: &mut App) -> Option<PendingSelection> {
        let prev = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT)?.lazy.quote.selection.take();
        if prev.is_some() { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
        prev
    }
    fn attach_quote(s: &mut App, req: AttachQuote, tx: &mut Tx) {
        tx.clear_text_selection(); tx.instant(); tx.follow_edge();
        let quote = Quote { text: req.text, comment: None, source: req.source };
        let key = s.kernel.slots.get_mut(&QUOTE).push_from(quote.into(), req.marks);
        if req.comment {
            request_open(s, OpenKind::QuoteEditor { key, anchor: req.anchor }, Some(tx));
        } else {
            if crate::auto_focus_composer(tx) { s.composer.focused = true; }
            request_load(s, false, false, Some(tx));
        }
    }
    fn toggle_quote_card(s: &mut App, key: u64, tx: &mut Tx) {
        tx.instant();
        if let Some(m) = ready_module(s) {
            if s.kernel.slots.get(&QUOTE).comment.key() == Some(key) {
                s.kernel.slots.get_mut(&QUOTE).keep_typed(); (m.quote_editor_close)(s, false);
            } else { (m.quote_editor_open)(s, key, None); }
            return;
        }
        if pending_card_key(s, true) == Some(key) { let _cancelled = cancel_pending(s, true, Some(tx)); }
        else { request_open(s, OpenKind::QuoteEditor { key, anchor: None }, Some(tx)); }
    }

    pub(super) fn chips_unloaded(s: &App, p: &Pal) -> Vec<El> {
        let q = s.kernel.slots.get(&QUOTE);
        if q.items.is_empty() { return Vec::new(); }
        maybe_schedule_background_load(s);
        let (active_quote, active_lc) = (pending_card_key(s, true), pending_card_key(s, false));
        q.items.iter().map(|item| {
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
                .label_static(opencode_i18n::t!("session.quote.add"))
                .on_press(move |s: &mut App, tx: &mut Tx| toggle_quote_card(s, key, tx));
            let remove = remove_button(p, "", 160.0, move |s: &mut App| {
                s.kernel.slots.get_mut(&QUOTE).remove(key); cancel_card_if(s, key, true);
            });
            el().key(chip_key(key)).hover_group().child(body).child(remove)
        }).collect()
    }

    pub(super) fn selection_changed_unloaded(s: &mut App, change: &SelectionChange, tx: &mut Tx) {
        if change.dragging() { clear_timeline(s); tx.live_only(); return; }
        let Some(sel) = change.selection() else { clear_timeline(s); tx.live_only(); return; };
        let Some(session) = QuoteHost::quote_session(s).map(str::to_owned) else { clear_timeline(s); tx.live_only(); return; };
        if !sel.truncated() && sel.text().trim().is_empty() { clear_timeline(s); tx.live_only(); return; }
        let unchanged = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(|st| matches!(
            &st.lazy.quote.selection,
            Some(PendingSelection::Timeline { session: prev_s, change: prev_c, .. })
                if *prev_s == session && prev_c.selection().is_some_and(|ps| ps.truncated() == sel.truncated() && ps.backward() == sel.backward() && ps.text() == sel.text())
        ));
        if unchanged {
            if let Some(st) = s.kernel.slots.try_get_mut_untracked(&ANNOTATIONS_SPLIT)
                && let Some(PendingSelection::Timeline { change: prev_c, .. }) = &mut st.lazy.quote.selection
            { *prev_c = change.clone(); }
            tx.live_only(); return;
        }
        s.sync_history();
        let origin = ActionOrigin::capture(s);
        let idle = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
            st.lazy.quote.selection = Some(PendingSelection::Timeline { origin, session, change: change.clone() });
            st.phase == LoadPhase::Idle && st.slot.is_idle()
        };
        if idle { request_load(s, false, false, Some(tx)); }
    }

    pub(super) fn markdown_selection_changed_unloaded(s: &mut App, sid: &str, path: &str, scroll_key: &str, up: SelectionUpdate<'_>, tx: &mut Tx) {
        if matches!(up, SelectionUpdate::Cleared) || QuoteHost::quote_session(s) != Some(sid) || !QuoteHost::markdown_quote_visible(s, sid, path) {
            if !clear_markdown(s, path, scroll_key) { tx.live_only(); }
            return;
        }
        match up {
            SelectionUpdate::Dragging => { let _cleared = clear_markdown(s, path, scroll_key); tx.live_only(); }
            SelectionUpdate::Selected { text, truncated, backward, ident, marks } => {
                if !truncated && text.trim().is_empty() { let _cleared = clear_markdown(s, path, scroll_key); tx.live_only(); return; }
                s.sync_history();
                let origin = ActionOrigin::capture(s);
                let idle = {
                    let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
                    st.lazy.quote.selection = Some(PendingSelection::Markdown {
                        origin, session: sid.to_owned(), path: path.to_owned(), scroll_key: scroll_key.to_owned(),
                        text: text.into_owned(), truncated, backward, ident, marks,
                    });
                    st.phase == LoadPhase::Idle && st.slot.is_idle()
                };
                s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
                if idle { request_load(s, false, false, Some(tx)); }
            }
            SelectionUpdate::Cleared => {}
        }
    }

    pub(super) fn can_quote_unloaded(s: &App, selected: &str) -> bool {
        QuoteHost::quote_session(s).is_some() && !exceeds_max_len(selected) && !selected.trim().is_empty()
    }
    pub(super) fn selected_in_unloaded(s: &App, message: &str) -> Option<String> {
        let st = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT)?;
        let Some(PendingSelection::Timeline { origin, session, change }) = &st.lazy.quote.selection else { return None };
        if !origin.matches_foreground(s) || quote_session_untracked(s) != Some(session.as_str()) { return None; }
        let sel = change.selection()?;
        sel.texts().iter().any(|t| t.is_selected() && t.path().contains(message)).then(|| sel.text().to_owned()).filter(|t| !t.trim().is_empty())
    }
    pub(super) fn can_quote_active_markdown_unloaded(s: &App) -> bool {
        let st = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let Some(PendingSelection::Markdown { session, path, text, truncated, .. }) = &st.lazy.quote.selection else { return false };
        QuoteHost::quote_session(s) == Some(session.as_str()) && QuoteHost::markdown_quote_visible(s, session, path)
            && !*truncated && !exceeds_max_len(text) && !text.trim().is_empty()
    }
    pub(super) fn quote_active_markdown_unloaded(s: &mut App, tx: &mut Tx) -> bool {
        if !can_quote_active_markdown_unloaded(s) { return false; }
        let Some(PendingSelection::Markdown { path, text, marks, .. }) = take_selection(s) else { return false };
        let (clean, truncated) = quote_text(&text);
        if truncated || clean.is_empty() { return false; }
        attach_quote(s, AttachQuote { text: clean, source: Some(file_source(&path)), marks, comment: false, anchor: None }, tx);
        true
    }
    pub(super) fn quote_selected_unloaded(s: &mut App, selected: &str, tx: &mut Tx) {
        let (clean, truncated) = quote_text(selected);
        if QuoteHost::quote_session(s).is_none() || truncated || clean.is_empty() { return; }
        let marks = match take_selection(s) {
            Some(PendingSelection::Timeline { change, .. }) => change.selection()
                .map(|sel| sel.texts().iter().filter(|t| t.is_selected()).map(|t| t.mark()).collect()).unwrap_or_default(),
            _ => Vec::new(),
        };
        attach_quote(s, AttachQuote { text: clean, source: None, marks, comment: false, anchor: None }, tx);
    }
    pub(super) fn quote_selected_from_unloaded(s: &mut App, selected: &str, src: Value, comment: bool, anchor: Option<Anchor>, tx: &mut Tx) {
        let (clean, truncated) = quote_text(selected);
        if QuoteHost::quote_session(s).is_none() || truncated || clean.is_empty() { return; }
        drop(take_selection(s));
        attach_quote(s, AttachQuote { text: clean, source: Some(src), marks: Vec::new(), comment, anchor: anchor.filter(|_| comment) }, tx);
    }
    pub(super) fn add_unloaded(s: &mut App, comment: bool, tx: &mut Tx) {
        let Some(sel) = take_selection(s) else { return };
        if !sel.is_valid(s) { return; }
        let (raw, raw_trunc, source, marks) = match sel {
            PendingSelection::Timeline { change, .. } => {
                let Some(ts) = change.selection() else { return };
                let marks = ts.texts().iter().filter(|t| t.is_selected()).map(|t| t.mark()).collect();
                (ts.text().to_owned(), ts.truncated(), None, marks)
            }
            PendingSelection::Markdown { path, text, truncated, marks, .. } => (text, truncated, Some(file_source(&path)), marks),
        };
        if raw_trunc { return; }
        let (clean, trunc) = quote_text(&raw);
        if trunc || clean.is_empty() { return; }
        attach_quote(s, AttachQuote { text: clean, source, marks, comment, anchor: None }, tx);
    }
    pub(super) fn typed_unloaded(s: &mut App, tx: &mut Tx) {
        if take_selection(s).is_some() { tx.clear_text_selection(); }
    }
    pub(crate) fn replay_selection(s: &mut App, m: AnnotationsModule, sel: PendingSelection, tx: &mut Tx) -> bool {
        match sel {
            PendingSelection::Timeline { origin, session, change } => {
                if !origin.matches_foreground(s) || QuoteHost::quote_session(s) != Some(session.as_str()) { return false; }
                (m.quote_selection_changed)(s, &change, tx); true
            }
            PendingSelection::Markdown { origin, session, path, scroll_key, text, truncated, backward, ident, marks } => {
                if !origin.matches_foreground(s) || QuoteHost::quote_session(s) != Some(session.as_str())
                    || !QuoteHost::markdown_quote_visible(s, &session, &path) { return false; }
                let up = SelectionUpdate::Selected { text: Cow::Owned(text), truncated, backward, ident, marks };
                (m.quote_markdown_selection_changed)(s, &session, &path, &scroll_key, up, tx); true
            }
        }
    }
}
