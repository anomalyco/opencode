//! Non-generic dock queue-sync, lookup, morph, and question-navigation helpers compiled once
//! inside `session-view` behind [`DockOps`].

use std::ops::ControlFlow;
use std::rc::Rc;

use opencode_kit::model::Pending;
use rune::{KeyEvent, TextEdit, Tx};
use rune_knobs::Knobs;

use super::permission::{self, QueueState};
use super::question::{self, Enter, Event, Form, InputModality, NextStep};
use super::{BoundRequest, Dock, DockHost, DockKind, DockPendingStamp, knobs};
use crate::TimelineHost;
use crate::composer::ComposerHost;

/// Dyn-compatible host boundary for non-generic dock helpers in this module and its siblings.
///
/// Read-only methods inspect `DockHost::dock` and `ComposerHost::composer_edit` without calling
/// `dock_mut` or `composer_edit_mut` so tracked-state slots stay clean until a mutation happens.
pub(super) trait DockOps: 'static {
    fn dock(&self) -> &Dock;
    fn dock_mut(&mut self) -> &mut Dock;
    fn visit_dock_pending(&self, id: &str, f: &mut dyn FnMut(&Pending) -> ControlFlow<()>);
    fn dock_pending_stamp(&self, id: &str) -> DockPendingStamp;
    fn dock_parent(&self, id: &str) -> Option<String>;
    fn dock_session_label(&self, id: &str) -> Option<String>;
    fn dock_auto_accept(&self, session: &str) -> bool;
    fn dock_permission_failed(&self, id: &str) -> bool;
    fn dock_reply_permission(&mut self, id: &str, decision: &str);
    fn dock_submit_form(&mut self, id: &str);
    fn dock_dismiss_form(&mut self, id: &str);
    fn dock_waiting(&self, id: &str) -> bool;
    fn dock_busy(&self, id: &str) -> bool;
    fn dock_refocus(&self) -> bool;
    fn dock_shortcut(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
    fn dock_server(&self) -> Option<&str>;
    fn composer_edit(&self) -> &TextEdit;
    fn composer_edit_mut(&mut self) -> &mut TextEdit;
    fn knobs(&self) -> &Knobs;
    fn open_external(&mut self, url: &str, tx: &mut Tx);
    fn clock(&self) -> f64;
    fn reduced_motion(&self) -> bool;
    fn active_session_id(&self) -> Option<&str>;
    fn set_question_modality(&mut self, f: &Form, m: InputModality);
}

const _: Option<&dyn DockOps> = None;

impl<S: DockHost> DockOps for S {
    fn dock(&self) -> &Dock {
        <S as DockHost>::dock(self)
    }
    fn dock_mut(&mut self) -> &mut Dock {
        <S as DockHost>::dock_mut(self)
    }
    fn visit_dock_pending(&self, id: &str, f: &mut dyn FnMut(&Pending) -> ControlFlow<()>) {
        <S as DockHost>::visit_dock_pending(self, id, f);
    }
    fn dock_pending_stamp(&self, id: &str) -> DockPendingStamp {
        <S as DockHost>::dock_pending_stamp(self, id)
    }
    fn dock_parent(&self, id: &str) -> Option<String> {
        <S as DockHost>::dock_parent(self, id)
    }
    fn dock_session_label(&self, id: &str) -> Option<String> {
        <S as DockHost>::dock_session_label(self, id)
    }
    fn dock_auto_accept(&self, session: &str) -> bool { <S as DockHost>::dock_auto_accept(self, session) }
    fn dock_permission_failed(&self, id: &str) -> bool { <S as DockHost>::dock_permission_failed(self, id) }
    fn dock_reply_permission(&mut self, id: &str, decision: &str) {
        <S as DockHost>::dock_reply_permission(self, id, decision);
    }
    fn dock_submit_form(&mut self, id: &str) {
        <S as DockHost>::dock_submit_form(self, id);
    }
    fn dock_dismiss_form(&mut self, id: &str) {
        <S as DockHost>::dock_dismiss_form(self, id);
    }
    fn dock_waiting(&self, id: &str) -> bool {
        <S as DockHost>::dock_waiting(self, id)
    }
    fn dock_busy(&self, id: &str) -> bool {
        <S as DockHost>::dock_busy(self, id)
    }
    fn dock_refocus(&self) -> bool {
        <S as DockHost>::dock_refocus(self)
    }
    fn dock_shortcut(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        <S as DockHost>::dock_shortcut(self, ev, tx)
    }
    fn dock_server(&self) -> Option<&str> {
        <S as DockHost>::dock_server(self)
    }
    fn composer_edit(&self) -> &TextEdit {
        <S as ComposerHost>::composer_edit(self)
    }
    fn composer_edit_mut(&mut self) -> &mut TextEdit {
        <S as ComposerHost>::composer_edit_mut(self)
    }
    fn knobs(&self) -> &Knobs {
        <S as TimelineHost>::knobs(self)
    }
    fn open_external(&mut self, url: &str, tx: &mut Tx) { <S as TimelineHost>::open_external(self, url, tx); }
    fn clock(&self) -> f64 {
        <S as TimelineHost>::clock(self)
    }
    fn reduced_motion(&self) -> bool {
        <S as TimelineHost>::reduced_motion(self)
    }
    fn active_session_id(&self) -> Option<&str> {
        <S as TimelineHost>::active_session_id(self)
    }
    fn set_question_modality(&mut self, f: &Form, m: InputModality) {
        question::set_modality_host(self, f, m);
    }
}

#[inline(never)]
pub(super) fn bound_capture(s: &dyn DockOps, id: &str, session: &str) -> Rc<BoundRequest> {
    Rc::new(BoundRequest {
        server: s.dock_server().map(str::to_owned),
        active_session: s.active_session_id().map(str::to_owned),
        id: id.to_owned(),
        session: session.to_owned(),
    })
}

#[inline(never)]
pub(super) fn bound_matches_context(bound: &BoundRequest, s: &dyn DockOps) -> bool {
    s.dock_server() == bound.server.as_deref()
        && s.active_session_id()
            .is_some_and(|a| Some(a) == bound.active_session.as_deref())
}

#[inline(never)]
pub(super) fn bare(s: &dyn DockOps) -> bool {
    question::has_asking_ops(s) || perm_has_asked(s)
}

#[inline(never)]
pub(super) fn shown(s: &dyn DockOps) -> Option<String> {
    question::id_ops(s).or_else(|| perm_id(s))
}

#[inline(never)]
pub(super) fn morph(s: &mut dyn DockOps, tx: &mut Tx) {
    // Requests arrive in a poll: selecting a curve alone leaves that commit unprompted.
    // Deliberately morph questions too; session-composer-region.tsx snaps that face only.
    tx.animated();
    tx.motion_curve(knobs::morph(s.knobs()));
    tx.follow_edge();
    if shown(s).is_none() {
        s.dock().clear_rendered();
        if s.dock_refocus() && focus_left_in_dock(tx) {
            s.composer_edit_mut().focused = true;
        }
    } else {
        // The dock replaces the composer (`session-composer-region.tsx` unmounts the composer while
        // `blocked()`), so the hidden editor must not retain focus and intercept Escape/Stop.
        let from_composer = s.composer_edit().focused;
        if from_composer {
            s.composer_edit_mut().focused = false;
        }
        if from_composer
            || question::focus_in_dock(question::effective_focus(tx))
            || tx.focus_within("composer")
        {
            focus_active_dock(s, false, tx);
        }
    }
}

/// The composer takes the keyboard back only from the closing dock (or from nowhere). A request
/// resolved elsewhere (another client, a stopped turn) must not pull typing out of a terminal or
/// any other field the user moved to while it waited.
fn focus_left_in_dock(tx: &Tx) -> bool {
    let focused = question::effective_focus(tx);
    question::focus_in_dock(focused)
        || focused.is_some_and(|k| k.starts_with("perm"))
        || tx.focus_within("composer")
}

fn perm_sync_next(s: &dyn DockOps) -> Option<QueueState> {
    let Some(session) = s.active_session_id() else {
        if matches!(s.dock().permission, QueueState::Empty) {
            return None;
        }
        permission::clear_settled(s.dock());
        return Some(QueueState::Empty);
    };
    let stamp = match s.dock_pending_stamp(session) {
        DockPendingStamp::Empty => {
            permission::clear_settled(s.dock());
            if matches!(s.dock().permission, QueueState::Empty) {
                return None;
            }
            return Some(QueueState::Empty);
        }
        DockPendingStamp::Uncached => None,
        DockPendingStamp::NonEmpty(v) => Some(v),
    };
    let mut auto_accept = None;
    if let Some(stamp) = stamp {
        let aa = s.dock_auto_accept(session);
        if permission::is_settled(s.dock(), session, stamp, aa) {
            return None;
        }
        auto_accept = Some(aa);
    }
    let pinned = perm_pinned_request_id(s, session);
    let mut child = None;
    let mut matched_pinned = false;
    let mut first: Option<String> = None;
    s.visit_dock_pending(session, &mut |p| {
        if !matches!(p, Pending::Permission { id: req_id, session: req_session, required, .. } if *required || !s.dock_auto_accept(req_session) || s.dock_permission_failed(req_id))
            || !perm_in_scope(s, &mut child, p.session(), session)
        {
            return ControlFlow::Continue(());
        }
        if pinned == Some(p.id()) {
            matched_pinned = true;
            return ControlFlow::Break(());
        }
        if first.is_none() {
            first = Some(p.id().to_owned());
        }
        ControlFlow::Continue(())
    });
    if matched_pinned {
        if let Some(stamp) = stamp {
            let aa = auto_accept.unwrap_or_else(|| s.dock_auto_accept(session));
            permission::record_settled(s.dock(), session, stamp, aa, pinned);
        }
        return None;
    }
    let next = match first {
        Some(request_id) => QueueState::Showing {
            session: session.to_owned(),
            request_id,
            details: permission::Details::Summary,
        },
        None => {
            if matches!(s.dock().permission, QueueState::Empty) {
                if let Some(stamp) = stamp {
                    let aa = auto_accept.unwrap_or_else(|| s.dock_auto_accept(session));
                    permission::record_settled(s.dock(), session, stamp, aa, None);
                }
                return None;
            }
            QueueState::Empty
        }
    };
    if let Some(stamp) = stamp {
        let aa = auto_accept.unwrap_or_else(|| s.dock_auto_accept(session));
        let next_pinned = match &next {
            QueueState::Empty => None,
            QueueState::Showing { request_id, .. } => Some(request_id.as_str()),
        };
        permission::record_settled(s.dock(), session, stamp, aa, next_pinned);
    }
    Some(next)
}

#[inline(never)]
pub(super) fn perm_sync(s: &mut dyn DockOps) -> bool {
    let Some(next) = perm_sync_next(s) else {
        return false;
    };
    s.dock_mut().permission = next;
    true
}

fn perm_pinned_request_id<'a>(s: &'a dyn DockOps, id: &str) -> Option<&'a str> {
    match &s.dock().permission {
        QueueState::Showing {
            session,
            request_id,
            ..
        } if session == id => Some(request_id.as_str()),
        _ => None,
    }
}

fn perm_in_scope(s: &dyn DockOps, child: &mut Option<bool>, session: &str, active: &str) -> bool {
    !*child.get_or_insert_with(|| s.dock_parent(active).is_some()) || perm_under(s, session, active)
}

#[inline(never)]
fn perm_scan_active(s: &dyn DockOps, id: &str) -> Option<(usize, usize)> {
    let mut child = None;
    let mut pinned_slot: Option<Option<&str>> = None;
    let mut total = 0usize;
    let mut seen = 0usize;
    let mut first = None;
    let mut pinned = None;
    let mut blocked = false;
    s.visit_dock_pending(id, &mut |p| {
        let idx = seen;
        seen += 1;
        match p {
            // Match `question::asking` so a waiting question hides permissions in one scan.
            Pending::Form { session, fields, .. } if !fields.is_empty() && perm_in_scope(s, &mut child, session, id) => {
                blocked = true;
                return ControlFlow::Break(());
            }
            // `model.ts:154-156` (`opencode#67687`): requests with `metadata.required === true` bypass auto-accept.
            Pending::Permission {
                id: req_id,
                session,
                required,
                ..
            } if (*required || !s.dock_auto_accept(session) || s.dock_permission_failed(req_id))
                && perm_in_scope(s, &mut child, session, id) =>
            {
                total += 1;
                let want = *pinned_slot.get_or_insert_with(|| perm_pinned_request_id(s, id));
                if first.is_none() {
                    first = Some(idx);
                }
                if pinned.is_none() && want == Some(req_id.as_str()) {
                    pinned = Some(idx);
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    });
    if blocked {
        None
    } else {
        pinned.or(first).map(|idx| (idx, total))
    }
}

fn perm_with_active(s: &dyn DockOps, f: &mut dyn FnMut(&Pending, usize)) {
    let Some(id) = s.active_session_id() else {
        return;
    };
    let Some((target, total)) = perm_scan_active(s, id) else {
        return;
    };
    let mut seen = 0usize;
    let mut called = false;
    s.visit_dock_pending(id, &mut |p| {
        if seen == target {
            if !called {
                called = true;
                f(p, total);
            }
            return ControlFlow::Break(());
        }
        seen += 1;
        ControlFlow::Continue(())
    });
}

#[inline(never)]
pub(super) fn perm_active(s: &dyn DockOps) -> Option<(Pending, usize)> {
    let mut out = None;
    perm_with_active(s, &mut |p, total| out = Some((p.clone(), total)));
    out
}

#[inline(never)]
pub(super) fn perm_asked(s: &dyn DockOps) -> Option<Pending> {
    perm_active(s).map(|(p, _)| p)
}

#[inline(never)]
fn perm_id(s: &dyn DockOps) -> Option<String> {
    let mut out = None;
    perm_with_active(s, &mut |p, _| out = Some(p.id().to_owned()));
    out
}

#[inline(never)]
fn perm_has_asked(s: &dyn DockOps) -> bool {
    s.active_session_id()
        .and_then(|id| perm_scan_active(s, id))
        .is_some()
}

#[inline(never)]
pub(super) fn perm_matches_bound(s: &dyn DockOps, bound: &BoundRequest) -> bool {
    if !bound_matches_context(bound, s) {
        return false;
    }
    let mut matched = false;
    perm_with_active(s, &mut |p, _| {
        matched = p.id() == bound.id && p.session() == bound.session;
    });
    matched
}

#[inline(never)]
pub(super) fn perm_matches_session_bound(s: &dyn DockOps, bound: &BoundRequest) -> bool {
    if !bound_matches_context(bound, s) { return false; }
    let mut matched = false;
    s.visit_dock_pending(&bound.session, &mut |p| {
        matched = matches!(p, Pending::Permission { .. }) && p.id() == bound.id && p.session() == bound.session;
        if matched { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    });
    matched
}

#[inline(never)]
pub(super) fn perm_rendered_id(s: &dyn DockOps) -> Option<String> {
    let bound = s.dock().rendered_for(DockKind::Permission)?;
    perm_matches_bound(s, &bound).then(|| bound.id.clone())
}

#[inline(never)]
pub(super) fn perm_origin(s: &dyn DockOps, request_session: &str) -> Option<String> {
    let active = s.active_session_id()?;
    if request_session.is_empty() || request_session == active {
        return None;
    }
    Some(
        s.dock_session_label(request_session)
            .filter(|label| !label.trim().is_empty())
            .unwrap_or_else(|| opencode_i18n::t!("rune.session.chip.subagent").to_owned()),
    )
}

/// Whether `session` is `top` or a subagent somewhere under it.
#[inline(never)]
pub(super) fn perm_under(s: &dyn DockOps, session: &str, top: &str) -> bool {
    if session == top {
        return true;
    }
    let mut at = s.dock_parent(session);
    for _ in 0..31 {
        match at {
            Some(x) if x == top => return true,
            Some(x) => at = s.dock_parent(&x),
            None => return false,
        }
    }
    false
}

#[inline(never)]
pub(super) fn perm_decide(s: &mut dyn DockOps, id: &str, decision: &str, tx: &mut Tx) {
    s.dock_reply_permission(id, decision);
    perm_sync(s);
    morph(s, tx);
}

#[inline(never)]
pub(super) fn question_activate_kept_draft(s: &mut dyn DockOps, f: &Form, tab: usize) {
    let (k, has_text, multi) = (
        f.key(tab),
        question::has_typed_text_dock(s.dock(), f, tab, true),
        f.multi(tab),
    );
    let d = question::ensure_dock_mut(s.dock_mut(), f);
    question::step(&mut d.state, Event::ActiveOption(None));
    if has_text {
        question::mark_custom_active(d, &k, multi);
    }
}

/// Focuses `q-input` without activating custom until typed (`session-question-dock-classic.tsx:730-735`).
#[inline(never)]
pub(super) fn question_enter_field(s: &mut dyn DockOps, f: &Form, tab: usize) {
    s.composer_edit_mut().focused = false;
    s.dock_mut().typed_mut(&f.id, &f.fields[tab].key).focused = true;
}

#[inline(never)]
pub(super) fn question_step_back_or_advance(
    s: &mut dyn DockOps,
    bound: &Rc<BoundRequest>,
    f: &Form,
    tab: usize,
    ev: &KeyEvent,
    on_advance: fn(&mut dyn DockOps, &Rc<BoundRequest>, &Form, usize, &mut Tx),
    tx: &mut Tx,
) -> bool {
    if question::back(ev, tx) {
        s.dock().note_interacted(&f.id);
        question::step(
            &mut question::ensure_dock_mut(s.dock_mut(), f).state,
            Event::Modality(InputModality::Keyboard),
        );
        question_cancel_confirm(s, tx);
        if tab > 0 {
            question_jump(s, f, tab - 1, tx);
        }
        return true;
    }
    if question::advance(ev) {
        if s.dock().allow_submit_key(&f.id, s.clock()) {
            question::step(
                &mut question::ensure_dock_mut(s.dock_mut(), f).state,
                Event::Modality(InputModality::Keyboard),
            );
            on_advance(s, bound, f, tab, tx);
        }
        return true;
    }
    false
}

#[inline(never)]
pub(super) fn question_begin_submit_key(s: &mut dyn DockOps, f: &Form, tx: &Tx) -> bool {
    if s.dock().allow_submit_key(&f.id, s.clock()) && !tx.key_repeat() {
        question::step(
            &mut question::ensure_dock_mut(s.dock_mut(), f).state,
            Event::Modality(InputModality::Keyboard),
        );
        true
    } else {
        false
    }
}

#[inline(never)]
pub(super) fn question_handle_typed_enter(
    s: &mut dyn DockOps,
    f: &Form,
    tab: usize,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    match question::enter(ev) {
        Some(Enter::Submit) => {
            if question_begin_submit_key(s, f, tx) {
                question_next(s, f, tx);
            }
            true
        }
        Some(Enter::Select) if !ev.mods.shift => {
            question::insert_typed_newline_in(s.dock_mut(), f, tab);
            true
        }
        _ => false,
    }
}

#[inline(never)]
pub(super) fn question_type_text(s: &mut dyn DockOps, text: &str) {
    let Some(f) = question::asking_ops(s) else {
        return;
    };
    let (tab, _) = question::place_dock(s.dock(), &f);
    question_start_typing(s, &f, tab);
    let t = s.dock_mut().typed_mut(&f.id, &f.fields[tab].key);
    *t = TextEdit::new(text);
    t.focused = true;
}

#[inline(never)]
pub(super) fn question_go_last(s: &mut dyn DockOps) {
    let Some(f) = question::asking_ops(s) else {
        return;
    };
    let last = f.fields.len() - 1;
    let focus = question::pick_focus_dock(s.dock(), &f, last);
    let d = question::ensure_dock_mut(s.dock_mut(), &f);
    (d.tab, d.focus) = (last, focus);
}

#[inline(never)]
pub(super) fn focus(s: &mut dyn DockOps, tx: &mut Tx) {
    focus_active_dock(s, true, tx);
}

#[inline(never)]
fn focus_active_dock(s: &mut dyn DockOps, blur_when_busy: bool, tx: &mut Tx) {
    if s.composer_edit().focused {
        s.composer_edit_mut().focused = false;
    }
    if let Some(f) = question::asking_ops(s) {
        if !s.dock_busy(&f.id) {
            let target = question::initial_focus_ops(s);
            let (tab, _) = question::place_dock(s.dock(), &f);
            let (n, minimized) = (
                question::row_count(&f.fields[tab]),
                question::ensure_dock_mut(s.dock_mut(), &f).is_minimized(&f.id),
            );
            if target == "q-input" {
                question::step(
                    &mut question::ensure_dock_mut(s.dock_mut(), &f).state,
                    Event::ActiveOption(None),
                );
                question_enter_field(s, &f, tab);
            } else {
                if question::editing_key_dock(s.dock(), &f.id, &f.fields[tab].key) {
                    question::blur_typing_in(s.dock_mut(), &f, tab);
                }
                if n > 0 && !minimized {
                    question_land_composer_resting(s, &f, tab, n);
                }
            }
            tx.focus_when_shown(target, tx.focus_visible());
        } else if blur_when_busy && tx.focused().is_some() {
            tx.blur();
        }
    } else if perm_has_asked(s) {
        tx.focus_when_shown(permission::PERMISSION_FOCUS, tx.focus_visible());
    }
}

#[inline(never)]
pub(super) fn question_land_composer_resting(
    s: &mut dyn DockOps,
    f: &Form,
    tab: usize,
    n: usize,
) -> usize {
    let rest = question::resting_option_dock(s.dock(), f, tab).min(n - 1);
    let d = question::ensure_dock_mut(s.dock_mut(), f);
    d.focus = rest;
    question::step(&mut d.state, Event::ActiveOption(Some(rest)));
    rest
}

#[inline(never)]
pub(super) fn question_leave_field(s: &mut dyn DockOps) {
    let Some(f) = question::asking_ops(s) else {
        return;
    };
    let (tab, _) = question::place_dock(s.dock(), &f);
    question::blur_typing_in(s.dock_mut(), &f, tab);
    let n = question::row_count(&f.fields[tab]);
    if n > 0 {
        question_land_composer_resting(s, &f, tab, n);
    } else {
        question::ensure_dock_mut(s.dock_mut(), &f).focus = n;
    }
}

#[inline(never)]
pub(super) fn question_select(s: &mut dyn DockOps, f: &Form, tab: usize, i: usize) {
    if s.dock_busy(&f.id) {
        return;
    }
    let Some(value) = question::option_value_dock(f, tab, i) else {
        return;
    };
    question::select_in(s.dock_mut(), f, tab, value, !f.multi(tab));
}

#[inline(never)]
fn question_start_typing(s: &mut dyn DockOps, f: &Form, tab: usize) {
    if !s.dock_busy(&f.id) {
        let k = f.key(tab);
        let d = question::ensure_dock_mut(s.dock_mut(), f);
        d.focus = question::row_count(&f.fields[tab]);
        question::mark_custom_active(d, &k, f.multi(tab));
        question_enter_field(s, f, tab);
    }
}

#[inline(never)]
pub(super) fn question_cancel_confirm(s: &mut dyn DockOps, tx: &mut Tx) {
    if !s.dock().confirm.is_armed() {
        return;
    }
    let effect = question::confirm::step(
        &mut s.dock_mut().confirm,
        question::confirm::ConfirmEvent::Cancel,
    );
    question::confirm::apply_effect(effect, tx);
}

#[inline(never)]
pub(super) fn question_confirm_single(
    s: &mut dyn DockOps,
    f: &Form,
    bound: Rc<BoundRequest>,
    tab: usize,
    value: String,
    tx: &mut Tx,
) {
    if question::open_external_field(s, f, tab, tx) { return; }
    if s.reduced_motion() {
        question_next(s, f, tx);
        return;
    }
    let due = s.clock().max(tx.clock()) + question::CONFIRM_BEAT_SECS;
    let effect = question::confirm::step(
        &mut s.dock_mut().confirm,
        question::confirm::ConfirmEvent::Arm { bound, tab, value, due },
    );
    question::confirm::apply_effect(effect, tx);
}

#[inline(never)]
fn confirm_still_valid(s: &dyn DockOps, bound: &BoundRequest, tab: usize, value: &str, tx: &Tx) -> bool {
    if !bound_matches_context(bound, s) || s.dock_busy(&bound.id) {
        return false;
    }
    let mut valid = false;
    question::with_asking_ops(s, &mut |id, session, fields| {
        let d = s.dock();
        valid = id == bound.id
            && session == bound.session
            && !d.is_minimized(&bound.id)
            && tab < fields.len()
            && question::place_for_dock(d, id, fields).0 == tab
            && fields[tab].kind != opencode_kit::model::FieldKind::Multi
            && !question::editing_key_dock(d, id, &fields[tab].key)
            && tx.focused() != Some("q-input")
            && !d.custom_on_field(id, &fields[tab].key)
            && d.picks.iter().any(|(k, picks)| {
                k.strip_prefix(id).and_then(|rest| rest.strip_prefix('/')) == Some(fields[tab].key.as_str())
                    && picks.len() == 1
                    && picks[0].as_str() == value
            });
    });
    valid
}

#[inline(never)]
pub(super) fn question_poll_confirm(s: &mut dyn DockOps, now: f64, tx: &mut Tx) -> bool {
    let valid = {
        let question::confirm::ConfirmState::Pending { bound, tab, value, .. } = &s.dock().confirm else {
            return false;
        };
        confirm_still_valid(s, bound, *tab, value, tx)
    };
    if !s.dock().confirm.needs_tick(now, valid) {
        return false;
    }
    let effect = question::confirm::step(
        &mut s.dock_mut().confirm,
        question::confirm::ConfirmEvent::Tick { now, valid },
    );
    let cancelling = matches!(effect, Some(question::confirm::ConfirmEffect::CancelWake));
    let Some(bound) = question::confirm::apply_effect(effect, tx) else {
        return cancelling;
    };
    let Some(f) = question::asking_for_ops(s, &bound) else {
        return cancelling;
    };
    if s.dock_busy(&f.id) {
        return cancelling;
    }
    question_next(s, &f, tx);
    true
}

#[inline(never)]
pub(super) fn question_jump(s: &mut dyn DockOps, f: &Form, tab: usize, tx: &mut Tx) {
    question_cancel_confirm(s, tx);
    let (from, _) = question::place_dock(s.dock(), f);
    if tab == from || tab >= f.fields.len() || s.dock_busy(&f.id) {
        return;
    }
    question::stop_typing_in(s.dock_mut(), f, from);
    let (focus, minimized) = (
        question::pick_focus_dock(s.dock(), f, tab),
        s.dock().is_minimized(&f.id),
    );
    let d = question::ensure_dock_mut(s.dock_mut(), f);
    (d.tab, d.focus) = (tab, focus);
    question::step(&mut d.state, Event::ActiveOption(Some(focus)));
    tx.animated();
    tx.motion_curve(knobs::morph(s.knobs()));
    tx.follow_edge();
    if !minimized {
        question::land_dock(s, f, tab, tx);
    }
}

#[inline(never)]
pub(super) fn question_next(s: &mut dyn DockOps, f: &Form, tx: &mut Tx) {
    question_cancel_confirm(s, tx);
    match question::decide_next_in(s.dock_mut(), f) {
        NextStep::Done { instant } => {
            if instant {
                tx.instant();
            }
        }
        NextStep::Jump { target, instant } => {
            question_jump(s, f, target, tx);
            if instant {
                tx.instant();
            }
        }
        NextStep::Submit => {
            s.dock_submit_form(&f.id);
            if !s.dock_waiting(&f.id) {
                morph(s, tx);
            }
        }
    }
}

#[inline(never)]
pub(super) fn question_dismiss(s: &mut dyn DockOps, f: &Form, tx: &mut Tx) {
    question_cancel_confirm(s, tx);
    s.dock_dismiss_form(&f.id);
    if !s.dock_waiting(&f.id) {
        morph(s, tx);
    }
}
