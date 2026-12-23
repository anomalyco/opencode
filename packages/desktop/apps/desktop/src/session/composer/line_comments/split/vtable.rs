//! Plain-function-pointer vtable and `#[rune::split("annotations")]` boundary payload for
//! `opencode-feature-annotations::line_comments`, plus the split-`wasm32` shadowing `Notes`
//! wrapper that keeps `impl LineNotes<App>` for upstream `host::Notes` out of `workspace_code`
//! and `main.wasm`. Text-selection quote adapters live in `#[rune::split("composer_quote")]`.

#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::hash::{DefaultHasher, Hash, Hasher};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::rc::Rc;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_code_view::notes::{Handoff, LineNotes};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_annotations::line_comments::{HostCast, LineCommentsHost, Surface};
use opencode_feature_annotations::line_comments::{self, Discarded, Range, Spot, machine, selection};
use opencode_feature_annotations::quote::comment::{Config, FieldEvent};
use opencode_kit::model::CommentOrigin;
use opencode_kit::servers::ServerKey;
use rune::{Cx, El, Mods, Tx, Waker};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune_kit::diff::Side;
use session_view::palette::Pal;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::{ANNOTATIONS_SPLIT, lazy, pending, ready_module, ui_split};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::super::LINE_COMMENTS;
use crate::App;

/// Packed input for `add_comment_with_id` so internal helpers stay within the 7-parameter cap.
pub(crate) struct AddCommentArgs {
    pub(crate) server: ServerKey,
    pub(crate) sid: String,
    pub(crate) id: String,
    pub(crate) file: String,
    pub(crate) selection: Range,
    pub(crate) comment: String,
    pub(crate) origin: Option<CommentOrigin>,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
type NotesTextSelectionFn = fn(&Notes, &mut App, &str, bool, Option<(&str, Range, bool)>, &mut Tx);

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[derive(Clone, Copy)]
pub(super) struct NotesVtable {
    pub(super) text_selection: NotesTextSelectionFn,
    pub(super) version: fn(&Notes, &App, &str) -> u64,
    pub(super) commented: fn(&Notes, &App, &str, Side, u32) -> bool,
    pub(super) commented_lines: fn(&Notes, &App, &str) -> Vec<(Side, u32)>,
    pub(super) saved_version: fn(&Notes, &App, &str) -> u64,
    pub(super) annotations: fn(&Notes, &App, &Pal, &str, Side, u32) -> Vec<El>,
    pub(super) has_annotations: fn(&Notes, &App, &Pal, &str, Side, u32) -> bool,
    pub(super) handoff: fn(&Notes, &mut App, &str, Handoff, &mut Tx),
    pub(super) plus: fn(&Notes, &mut App, &str, Option<Side>, u32, &mut Tx),
    pub(super) plus_quiet: fn(&Notes, &App) -> bool,
    pub(super) plus_quiet_on: fn(&Notes, &App, &str) -> bool,
    pub(super) pointer_moved: fn(&Notes, &mut App, &mut Tx),
    pub(super) pose_quiet: fn(&Notes, &App, &str) -> bool,
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("annotations")]`.
#[derive(Clone, Copy)]
pub(crate) struct AnnotationsModule {
    pub(super) init_state: fn(&mut App, Option<Waker>),
    pub(super) lc_add_with_id: fn(&mut App, AddCommentArgs, &mut Tx),
    pub(super) lc_update_by_id: fn(&mut App, &ServerKey, &str, &str, String) -> bool,
    pub(super) lc_set_focused: fn(&mut App, &ServerKey, &str, Option<&str>, &mut Tx),
    pub(super) lc_remove: fn(&mut App, &ServerKey, &str, &str),
    pub(super) lc_clear: fn(&mut App, &ServerKey, &str),
    pub(super) lc_open_card: fn(&mut App, u64, &mut Tx),
    pub(super) lc_remove_card: fn(&mut App, u64),
    pub(super) lc_restore_discarded: fn(&mut App, Discarded, &mut Tx),
    pub(super) lc_event: fn(&mut App, &Spot, machine::Event, &mut Tx),
    pub(super) lc_field: fn(&mut App, &Spot, FieldEvent, &mut Tx) -> bool,
    pub(super) lc_config: fn(&App, &Spot) -> Config,
    pub(super) lc_modifiers: fn(&mut App, Mods, &mut Tx) -> bool,
    pub(super) lc_poll: fn(&mut App, &mut Tx) -> bool,
    pub(super) lc_poll_saved: fn(&mut App) -> bool,
    pub(super) lc_selection_dispatch: fn(&mut App, selection::Event, &mut Tx) -> bool,
    pub(super) lc_selection_toolbar: fn(&App, &Pal, &mut Cx<App>) -> Option<El>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) notes: NotesVtable,
}

fn init_state_impl(s: &mut App, waker: Option<Waker>) {
    #[cfg(target_arch = "wasm32")]
    {
        line_comments::install_default_cards_hooks();
        if !line_comments::saved_bridge::has_core_ops() {
            line_comments::saved_bridge::install_core_for::<App>();
        }
    }
    if let Some(w) = waker {
        line_comments::setup(s, w);
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn add_comment_impl(s: &mut App, a: AddCommentArgs, tx: &mut Tx) {
    line_comments::add_comment_with_id(s, &a.server, &a.sid, a.id, a.file, a.selection, a.comment, a.origin, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn add_comment_split_impl(s: &mut App, a: AddCommentArgs, tx: &mut Tx) {
    let visible = ui_split::ready_module(s).is_none()
        && <App as LineCommentsHost>::showing_surface(s, &a.server, &a.sid, &a.file).is_some();
    line_comments::add_comment_with_id(s, &a.server, &a.sid, a.id, a.file, a.selection, a.comment, a.origin, tx);
    if visible {
        ui_split::request_load(s, false, false, Some(tx));
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn set_focused_split_impl(s: &mut App, srv: &ServerKey, sid: &str, id: Option<&str>, tx: &mut Tx) {
    line_comments::set_focused_comment(s, srv, sid, id, tx);
    if id.is_some() && ui_split::ready_module(s).is_none() {
        let has_pending = s.kernel.slots.try_untracked(&LINE_COMMENTS).is_some_and(|lc| {
            lc.session_matching(srv, sid, crate::servers::runtime::same_peer_key)
                .is_some_and(|c| c.focus.target().is_some())
        });
        if has_pending {
            ui_split::request_load(s, false, false, Some(tx));
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn notes_text_selection_impl(n: &Notes, s: &mut App, v: &str, drag: bool, sel: Option<(&str, Range, bool)>, tx: &mut Tx) {
    match ui_split::ready_module(s) {
        Some(um) => (um.text_selection)(n.inner.as_ref(), s, v, drag, sel, tx),
        None => n.text_selection_unloaded(s, v, drag, sel, tx),
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn build_notes_vtable() -> NotesVtable {
    NotesVtable {
        text_selection: notes_text_selection_impl,
        version: |n, s, path| LineNotes::version(n.inner.as_ref(), s, path),
        commented: |n, s, path, side, line| LineNotes::commented(n.inner.as_ref(), s, path, side, line),
        commented_lines: |n, s, path| LineNotes::commented_lines(n.inner.as_ref(), s, path),
        saved_version: |n, s, path| LineNotes::saved_comments_version(n.inner.as_ref(), s, path),
        annotations: |n, s, p, path, side, line| match ui_split::ready_module(s) {
            Some(um) => (um.annotations)(s, p, &n.inner.as_ref().spot_for(s, path), side, line, HostCast::<App>::of()),
            None => {
                if LineNotes::has_annotations(n.inner.as_ref(), s, p, path, side, line) {
                    let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
                    ui_split::maybe_schedule_background_load(s);
                }
                Vec::new()
            }
        },
        has_annotations: |n, s, p, path, side, line| {
            if !LineNotes::has_annotations(n.inner.as_ref(), s, p, path, side, line) {
                return false;
            }
            if ui_split::ready_module(s).is_some() {
                return true;
            }
            let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
            ui_split::maybe_schedule_background_load(s);
            false
        },
        handoff: |n, s, path, h, tx| match ui_split::ready_module(s) {
            Some(um) => (um.handoff)(n.inner.as_ref(), s, path, h, tx),
            None => n.handoff_unloaded(s, path, h, tx),
        },
        plus: |n, s, path, side, line, tx| match ui_split::ready_module(s) {
            Some(um) => (um.plus)(n.inner.as_ref(), s, path, side, line, tx),
            None => n.plus_unloaded(s, path, side, line, tx),
        },
        plus_quiet: |n, s| LineNotes::plus_quiet(n.inner.as_ref(), s),
        plus_quiet_on: |n, s, path| LineNotes::plus_quiet_on(n.inner.as_ref(), s, path),
        pointer_moved: |n, s, tx| LineNotes::pointer_moved(n.inner.as_ref(), s, tx),
        pose_quiet: |n, s, path| LineNotes::pose_quiet(n.inner.as_ref(), s, path),
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn build_module() -> AnnotationsModule {
    AnnotationsModule {
        init_state: init_state_impl,
        lc_add_with_id: add_comment_impl,
        lc_update_by_id: |s, srv, sid, id, c| line_comments::update_comment_by_id(s, srv, sid, id, c),
        lc_set_focused: |s, srv, sid, id, tx| line_comments::set_focused_comment(s, srv, sid, id, tx),
        lc_remove: |s, srv, sid, id| line_comments::remove_line_comment(s, srv, sid, id),
        lc_clear: |s, srv, sid| line_comments::clear_line_comments(s, srv, sid),
        lc_open_card: |s, key, tx| line_comments::open_line_comment_card(s, key, tx),
        lc_remove_card: |s, key| line_comments::remove_line_comment_card(s, key),
        lc_restore_discarded: |s, d, tx| line_comments::restore_discarded_comment(s, d, tx),
        lc_event: |s, spot, ev, tx| line_comments::line_comment(s, spot, ev, tx),
        lc_field: |s, spot, ev, tx| line_comments::line_comment_field(s, spot, ev, tx),
        lc_config: |s, spot| line_comments::line_comment_config(s, spot),
        lc_modifiers: |s, mods, tx| line_comments::modifiers(s, mods, tx),
        lc_poll: |s, tx| line_comments::poll(s, tx),
        lc_poll_saved: |s| line_comments::poll_saved(s),
        lc_selection_dispatch: |s, ev, tx| selection::dispatch(s, ev, tx),
        lc_selection_toolbar: selection::toolbar::<App>,
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn build_module() -> AnnotationsModule {
    AnnotationsModule {
        init_state: init_state_impl,
        lc_add_with_id: add_comment_split_impl,
        lc_update_by_id: |s, srv, sid, id, c| line_comments::update_comment_by_id(s, srv, sid, id, c),
        lc_set_focused: set_focused_split_impl,
        lc_remove: |s, srv, sid, id| line_comments::remove_line_comment(s, srv, sid, id),
        lc_clear: |s, srv, sid| line_comments::clear_line_comments(s, srv, sid),
        lc_open_card: |s, key, tx| {
            if ui_split::ready_module(s).is_some() {
                line_comments::open_line_comment_card(s, key, tx);
            } else {
                tx.instant();
                lazy::request_open(s, lazy::OpenKind::LineCommentCard { key }, Some(tx));
            }
        },
        lc_remove_card: |s, key| {
            line_comments::remove_line_comment_card(s, key);
            lazy::cancel_card_if(s, key);
        },
        lc_restore_discarded: |s, d, tx| match ui_split::ready_module(s) {
            Some(um) => (um.restore_discarded)(s, d, tx),
            None if s.is_active_comment_server(d.server()) => {
                lazy::request_open(s, lazy::OpenKind::RestoreDiscarded { discarded: Box::new(d) }, Some(tx));
            }
            None => {}
        },
        lc_event: |s, spot, ev, tx| match ui_split::ready_module(s) {
            Some(um) => (um.line_comment)(s, spot, ev, tx),
            None => {
                if let machine::Event::CommentDeleted { id } = ev {
                    if s.is_active_comment_server(&spot.server) {
                        tx.instant();
                        line_comments::remove_line_comment(s, &spot.server, &spot.session, &id);
                    }
                } else {
                    pending::line_comment_unloaded(s, spot, ev, tx);
                }
            }
        },
        lc_field: |s, spot, ev, tx| ui_split::ready_module(s).is_some_and(|um| (um.line_comment_field)(s, spot, ev, tx)),
        lc_config: |s, spot| match ui_split::ready_module(s) {
            Some(um) => (um.line_comment_config)(s, spot),
            None => Config {
                alternate: Some(!opencode_feature_annotations::quote::QuoteHost::can_send_comment(s)),
                submitting: false,
                allow_empty: false,
                blank: true,
            },
        },
        lc_modifiers: |s, mods, tx| ui_split::ready_module(s).is_some_and(|um| (um.modifiers)(s, mods, tx)),
        lc_poll: |s, tx| match ui_split::ready_module(s) {
            Some(um) => (um.poll)(s, tx),
            None => line_comments::expire_pending_focus(s, tx),
        },
        lc_poll_saved: |s| line_comments::poll_saved(s),
        lc_selection_dispatch: |s, ev, tx| match ui_split::ready_module(s) {
            Some(um) => (um.selection_dispatch)(s, ev, tx),
            None => pending::selection_dispatch_unloaded(s, ev, tx),
        },
        lc_selection_toolbar: |s, p, cx| match ui_split::ready_module(s) {
            Some(um) => (um.selection_toolbar)(s, p, cx, HostCast::<App>::of()),
            None => { let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT); None }
        },
        notes: build_notes_vtable(),
    }
}

/// Shadowing `LineNotes<App>` adapter on split `wasm32` so `workspace_code` callers never coerce
/// the upstream `host::Notes` or pull `dyn LineCommentsHost` into the shared main module.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub struct Notes {
    inner: Rc<line_comments::host::Notes>,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl Notes {
    pub fn new(server: ServerKey, session: &str, surface: Surface) -> Rc<Self> {
        Rc::new(Self { inner: line_comments::host::Notes::new(server, session, surface) })
    }

    pub fn mapped(server: ServerKey, session: &str, surface: Surface, key: Rc<dyn Fn(&str) -> String>) -> Rc<Self> {
        Rc::new(Self { inner: line_comments::host::Notes::mapped(server, session, surface, key) })
    }

    pub(super) fn from_spot(spot: &Spot) -> Self {
        Self {
            inner: line_comments::host::Notes::new(spot.server.clone(), &spot.session, spot.surface),
        }
    }

    fn spot(&self, path: &str) -> Spot {
        Spot {
            server: self.inner.server.clone(),
            session: self.inner.session.clone(),
            surface: self.inner.surface,
            path: path.to_owned(),
        }
    }

    fn text_selection_unloaded(&self, s: &mut App, viewer: &str, dragging: bool, selected: Option<(&str, Range, bool)>, tx: &mut Tx) {
        if !s.is_active_comment_server(&self.inner.server) { return; }
        let Some((path, range, backward)) = (!dragging).then_some(selected).flatten() else {
            pending::clear_pending_lc_selection(s); tx.live_only(); return;
        };
        pending::record_lc_selection(s, selection::Offer { viewer: viewer.to_owned(), spot: self.spot(path), range, backward }, tx);
    }

    fn handoff_unloaded(&self, s: &mut App, path: &str, h: Handoff, tx: &mut Tx) {
        if !s.is_active_comment_server(&self.inner.server) { return; }
        match h {
            Handoff::Selected(None) | Handoff::Ended(None) => pending::clear_pending_lc_handoff(s),
            Handoff::Selected(Some(_)) | Handoff::Ended(Some(_)) | Handoff::Unselected(_) => {
                pending::record_lc_handoff(s, self.spot(path), h, tx);
            }
        }
    }

    fn plus_unloaded(&self, s: &mut App, path: &str, side: Option<Side>, line: u32, tx: &mut Tx) {
        if !s.is_active_comment_server(&self.inner.server) { return; }
        tx.instant();
        lazy::request_open(s, lazy::OpenKind::LineCommentPlus { spot: Box::new(self.spot(path)), side, line }, Some(tx));
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl LineNotes<App> for Notes {
    fn text_selection(&self, s: &mut App, viewer: &str, dragging: bool, selected: Option<(&str, Range, bool)>, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.notes.text_selection)(self, s, viewer, dragging, selected, tx); }
        else { self.text_selection_unloaded(s, viewer, dragging, selected, tx); }
    }

    fn version(&self, s: &App, path: &str) -> u64 {
        if let Some(m) = ready_module(s) { return (m.notes.version)(self, s, path); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let lc = s.kernel.slots.get(&LINE_COMMENTS);
        let fver = if lc.by_server.is_empty() { 0 } else {
            lc.file_version_matching(&self.inner.server, &self.inner.session, self.inner.surface, path, crate::servers::runtime::same_peer_key)
        };
        let mut h = DefaultHasher::new();
        (s.kernel.slots.version(&ANNOTATIONS_SPLIT), fver, opencode_kernel::AppEnv::spellcheck(s)).hash(&mut h);
        h.finish()
    }

    fn commented(&self, s: &App, path: &str, side: Side, line: u32) -> bool {
        if let Some(m) = ready_module(s) { return (m.notes.commented)(self, s, path, side, line); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let lc = s.kernel.slots.get(&LINE_COMMENTS);
        !lc.by_server.is_empty()
            && lc.session_matching(&self.inner.server, &self.inner.session, crate::servers::runtime::same_peer_key)
                .is_some_and(|c| c.on_file(path).any(|it| it.selection.contains(line, Some(side))))
    }

    fn commented_lines(&self, s: &App, path: &str) -> Vec<(Side, u32)> {
        if let Some(m) = ready_module(s) { return (m.notes.commented_lines)(self, s, path); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        Vec::new()
    }

    fn saved_comments_version(&self, s: &App, path: &str) -> u64 {
        if let Some(m) = ready_module(s) { return (m.notes.saved_version)(self, s, path); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let _lc = s.kernel.slots.get(&LINE_COMMENTS);
        s.kernel.slots.version(&ANNOTATIONS_SPLIT)
    }

    fn annotations(&self, s: &App, p: &Pal, path: &str, side: Side, line: u32) -> Vec<El> {
        if let Some(m) = ready_module(s) { return (m.notes.annotations)(self, s, p, path, side, line); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        Vec::new()
    }

    fn has_annotations(&self, s: &App, p: &Pal, path: &str, side: Side, line: u32) -> bool {
        if let Some(m) = ready_module(s) { return (m.notes.has_annotations)(self, s, p, path, side, line); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        false
    }

    fn handoff(&self, s: &mut App, path: &str, h: Handoff, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.notes.handoff)(self, s, path, h, tx); }
        else { self.handoff_unloaded(s, path, h, tx); }
    }

    fn plus(&self, s: &mut App, path: &str, side: Option<Side>, line: u32, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.notes.plus)(self, s, path, side, line, tx); }
        else { self.plus_unloaded(s, path, side, line, tx); }
    }

    fn plus_quiet(&self, s: &App) -> bool { ready_module(s).is_some_and(|m| (m.notes.plus_quiet)(self, s)) }
    fn plus_quiet_on(&self, s: &App, path: &str) -> bool { ready_module(s).is_some_and(|m| (m.notes.plus_quiet_on)(self, s, path)) }

    fn pointer_moved(&self, s: &mut App, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.notes.pointer_moved)(self, s, tx); } else { tx.live_only(); }
    }

    fn pose_quiet(&self, s: &App, path: &str) -> bool {
        if let Some(m) = ready_module(s) { return (m.notes.pose_quiet)(self, s, path); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let lc = s.kernel.slots.get(&LINE_COMMENTS);
        lc.by_server.is_empty() && matches!(lc.selection, selection::State::Idle) && !lazy::has_pending_lc_selection(s)
    }
}
