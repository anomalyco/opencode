//! `request_secret` for subagents (historical `packages/app/src/session/requests/session-secret-dock.tsx`)
//! and the shared masked input used by inline timeline cards. Both use the standard form reply machine.

use std::collections::HashMap;
use std::ops::ControlFlow;

use opencode_kit::model::{Pending, SecretRequestMeta};
use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};
use rune::{El, Key, SecretInput, TextStyle, Tx, col, icon, row, secret_input, text};
use rune_kit::headless::TextField;
use rune_theme_opencode::icons as ic;

use super::{DockHost, Variant, button, face_transition, ops};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};

const NAME: TextStyle = TextStyle::new(12.0, 560.0).mono().lh(16.0);
const REASON: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const DESTINATION: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0);
const INPUT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0);
const ERROR: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

/// A pending `env-secret` form request (`SecretRequestPending`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSecretForm {
    pub form_id: String,
    pub name: String,
    pub reason: Option<String>,
    pub destination: String,
}

/// Rune keeps the editor secure even while its characters are revealed.
pub struct Draft {
    pub edit: SecretInput,
    pub error: Option<&'static str>,
}

/// Shared draft map stored on [`super::Dock`] so both inline cards and the fallback dock
/// reuse one state per form id without adding fields to `App`.
#[derive(Default)]
pub struct State {
    pub(super) drafts: HashMap<String, Draft>,
}

impl State {
    pub fn get(&self, form_id: &str) -> Option<&Draft> {
        self.drafts.get(form_id)
    }

    pub fn draft_mut(&mut self, form_id: &str) -> &mut Draft {
        self.drafts.entry(form_id.to_owned()).or_insert_with(|| Draft {
            edit: SecretInput::empty(),
            error: None,
        })
    }

    pub fn focused(&self) -> bool {
        self.drafts.values().any(|d| d.edit.is_focused())
    }

    pub fn blur(&mut self) {
        for d in self.drafts.values_mut() {
            d.edit.set_focused(false);
            d.edit.set_revealed(false);
        }
    }

    pub fn forget(&mut self, form_id: &str) {
        self.drafts.remove(form_id);
    }
}

fn with_asking_ops(
    s: &dyn ops::DockOps,
    f: &mut dyn FnMut(&str, &str, &SecretRequestMeta),
) {
    let Some(active) = s.active_session_id() else {
        return;
    };
    let mut is_child = None;
    let mut called = false;
    s.visit_dock_pending(active, &mut |p| {
        if let Pending::Form { id, session, secret: Some(m), .. } = p
            && session.as_str() != active
            && (!*is_child.get_or_insert_with(|| s.dock_parent(active).is_some())
                || ops::perm_under(s, session, active))
        {
            if !called {
                called = true;
                f(id, session, m);
            }
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
}

/// The waiting form and the session that raised it.
#[inline(never)]
fn asking_ops(s: &dyn ops::DockOps) -> Option<(PendingSecretForm, String)> {
    let mut out = None;
    with_asking_ops(s, &mut |id, session, m| {
        out = Some((
            PendingSecretForm {
                form_id: id.to_owned(),
                name: m.name.clone(),
                reason: m.reason.clone(),
                destination: m.destination.clone(),
            },
            session.to_owned(),
        ));
    });
    out
}

/// The background subagent `env-secret` form waiting on the open session, if any.
#[inline]
pub fn asking<S: DockHost>(s: &S) -> Option<PendingSecretForm> { asking_ops(s).map(|(req, _)| req) }

#[inline(never)]
pub(super) fn id_ops(s: &dyn ops::DockOps) -> Option<String> {
    let mut out = None;
    with_asking_ops(s, &mut |id, _, _| out = Some(id.to_owned()));
    out
}

#[inline]
pub fn id<S: DockHost>(s: &S) -> Option<String> { id_ops(s) }

#[inline(never)]
pub(super) fn has_asking_ops(s: &dyn ops::DockOps) -> bool {
    let mut found = false;
    with_asking_ops(s, &mut |_, _, _| found = true);
    found
}

#[inline(never)]
pub(super) fn focus_on_morph_ops(s: &mut dyn ops::DockOps, tx: &mut Tx) {
    let Some(form_id) = id_ops(s) else {
        return;
    };
    s.dock_mut().secret.draft_mut(&form_id).edit.set_focused(true);
    tx.focus_when_shown(format!("secret-dock-input-{form_id}"), tx.focus_visible());
}

#[inline]
pub fn focus_on_morph<S: DockHost>(s: &mut S, tx: &mut Tx) { focus_on_morph_ops(s, tx); }

#[inline(never)]
fn is_active_dock_ops(s: &dyn ops::DockOps, bound: &super::BoundRequest) -> bool {
    if !ops::bound_matches_context(bound, s) || super::question::has_asking_ops(s) {
        return false;
    }
    let mut matched = false;
    with_asking_ops(s, &mut |id, session, _| matched = id == bound.id && session == bound.session);
    matched
}

fn is_rendered_dock_ops(s: &dyn ops::DockOps, form_id: &str) -> bool {
    s.dock()
        .rendered_for(super::DockKind::Secret)
        .is_some_and(|b| b.id == form_id && is_active_dock_ops(s, &b))
}

#[inline(never)]
fn dismiss_dock_ops(s: &mut dyn ops::DockOps, form_id: &str, tx: &mut Tx) {
    if is_rendered_dock_ops(s, form_id) && !s.dock_busy(form_id) {
        s.dock_dismiss_form(form_id);
        ops::morph(s, tx);
    }
}

#[inline]
fn dismiss_dock<S: DockHost>(s: &mut S, form_id: &str, tx: &mut Tx) { dismiss_dock_ops(s, form_id, tx); }

#[inline(never)]
fn dock_draft_mut_ops<'a>(s: &'a mut dyn ops::DockOps, id: &str) -> Option<&'a mut Draft> {
    is_rendered_dock_ops(s, id).then(|| s.dock_mut().secret.draft_mut(id))
}

#[inline]
fn dock_draft_mut<'a, S: DockHost>(s: &'a mut S, id: &str) -> Option<&'a mut Draft> {
    dock_draft_mut_ops(s, id)
}

#[inline(never)]
fn save_dock_ops(s: &mut dyn ops::DockOps, form_id: &str) {
    if is_rendered_dock_ops(s, form_id) {
        s.dock_submit_form(form_id);
    }
}

#[inline]
fn save_dock<S: DockHost>(s: &mut S, form_id: &str) { save_dock_ops(s, form_id); }

pub(crate) fn secret_reason_text(p: &Pal, key: &str, reason: &str, is_error: bool) -> El {
    let t = text(reason.to_owned()).key(key).font(REASON).color(if is_error { p.danger } else { p.muted }).truncate().shrink().min_w(0.0).help(reason.to_owned());
    if is_error { t.role("alert") } else { t }
}

pub(crate) fn secret_header_row(p: &Pal, prefix: &'static str, name: &str, subtitle: Option<El>, destination: Option<El>) -> El {
    let title = with_prefixed_key(prefix, "-title", |k| row().key(k))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .center_y()
        .gap(6.0)
        .child(icon(&ic::LOCK, 14.0).color(p.icon_muted))
        .child(
            with_prefixed_key(prefix, "-name", |k| text(name.to_owned()).key(k))
                .font(NAME)
                .color(p.text)
                .truncate()
                .shrink()
                .min_w(0.0)
                .help(name.to_owned()),
        )
        .children(subtitle);
    with_prefixed_key(prefix, "-header", |k| row().key(k))
        .w_full()
        .h(20.0)
        .center_y()
        .gap(8.0)
        .child(title)
        .children(destination)
}

pub(crate) struct SecretFormSpec<'a, S: 'static> {
    pub prefix: &'static str,
    pub row_key: &'static str,
    pub fixed_row_h: bool,
    pub req: &'a PendingSecretForm,
    pub draft: Option<&'a Draft>,
    pub busy: bool,
    pub subtitle: Option<(&'a str, bool)>,
    pub is_busy: fn(&S, &str) -> bool,
    pub mut_draft: for<'d> fn(&'d mut S, &str) -> Option<&'d mut Draft>,
    pub on_dismiss: fn(&mut S, &str, &mut Tx),
    pub on_save: fn(&mut S, &str),
    pub guard: Option<std::rc::Rc<dyn Fn(&S) -> bool>>,
}

/// Whether the draft holds a value to send; an empty one shows the error instead.
#[inline(never)]
fn prepare_save_secret(d: &mut Draft) -> bool {
    if d.edit.is_empty() {
        d.error = Some(opencode_i18n::t!("ui.secret.emptyError"));
        d.edit.set_focused(true);
        return false;
    }
    d.edit.set_revealed(false);
    true
}

#[inline]
fn submit_secret<S: 'static>(
    s: &mut S,
    id: &str,
    is_busy: fn(&S, &str) -> bool,
    mut_draft: for<'d> fn(&'d mut S, &str) -> Option<&'d mut Draft>,
    on_save: fn(&mut S, &str),
    tx: &mut Tx,
) {
    if is_busy(s, id) { return; }
    let Some(d) = mut_draft(s, id) else { return };
    tx.instant();
    if prepare_save_secret(d) {
        on_save(s, id);
    }
}

fn guard_ok<S>(g: &Option<std::rc::Rc<dyn Fn(&S) -> bool>>, s: &S) -> bool {
    g.as_ref().is_none_or(|f| f(s))
}

struct SecretFormData<'a> {
    prefix: &'static str,
    row_key: &'static str,
    fixed_row_h: bool,
    req: &'a PendingSecretForm,
    draft: Option<&'a Draft>,
    busy: bool,
    subtitle: Option<(&'a str, bool)>,
}

struct SecretWire<'a> {
    edit: &'a dyn Fn(El) -> El,
    input: &'a dyn Fn(TextField) -> TextField,
    eye: &'a dyn Fn(El) -> El,
    dismiss: &'a dyn Fn(El) -> El,
    save: &'a dyn Fn(El) -> El,
}

#[inline(never)]
fn render_secret_form_parts_inner(p: &Pal, d: SecretFormData<'_>, wire: &SecretWire<'_>) -> (El, El) {
    let (prefix, req) = (d.prefix, d.req);
    let destination = with_prefixed_key(prefix, "-destination", |k| {
        text(opencode_i18n::t!("ui.secret.destination", destination = &req.destination)).key(k)
    })
    .font(DESTINATION)
    .color(p.muted)
    .truncate()
    .shrink()
    .min_w(0.0)
    .help(req.destination.clone());
    let subtitle = d.subtitle.map(|(txt, is_err)| {
        with_prefixed_key(prefix, "-reason", |k| secret_reason_text(p, k, txt, is_err))
    });
    let header = secret_header_row(p, prefix, &req.name, subtitle, Some(destination));

    let empty_edit = SecretInput::empty();
    let edit = d.draft.map_or(&empty_edit, |dr| &dr.edit);
    let revealed = edit.is_revealed();
    let err_msg = d.draft.and_then(|dr| dr.error);
    let has_err = err_msg.is_some();

    let input = (wire.edit)(
        with_stack_key_parts(&[prefix, "-input-", req.form_id.as_str()], |k| secret_input(edit, INPUT).key(k))
            .color(p.text)
            .spellcheck(false)
            .placeholder(opencode_i18n::t!("ui.secret.placeholder"), p.faint)
            .caret(p.text, p.selection)
            .selection_style(p.field_selection)
            .grow(1.0)
            .shrink()
            .min_w(0.0),
    );
    let mut field = (wire.input)(
        TextField::wrap(input)
            .single_line()
            .secure(true)
            .label(req.name.clone())
            .disabled(d.busy)
            .invalid(has_err),
    );
    if let Some(msg) = err_msg {
        field = field.description(msg);
    }
    let mut input_el = field.build();
    if has_err {
        let err_key = if d.subtitle.is_some_and(|(_, is_err)| is_err) {
            format!("{prefix}-reason")
        } else {
            format!("{prefix}-error")
        };
        input_el = input_el.described_by(err_key);
    }

    let eye_label = if revealed { opencode_i18n::t!("ui.secret.hideValue") } else { opencode_i18n::t!("ui.secret.showValue") };
    let eye = (wire.eye)(
        with_prefixed_key(prefix, "-eye", |k| row().key(k))
            .role("button")
            .label(eye_label.to_owned())
            .disabled(d.busy)
            .size(22.0, 22.0)
            .center()
            .radius(4.0)
            .focus_default(p)
            .hover(p.hover)
            .press(p.pressed),
    )
    .child(icon(if revealed { &ic::OUTLINE_EYE_SLASH } else { &ic::OUTLINE_EYE }, 14.0).color(p.icon_muted));

    let input_box = secret_input_box(p, prefix, has_err, edit.is_focused(), input_el, eye);
    let mut dismiss_btn = with_prefixed_key(prefix, "-dismiss", |k| {
        button(p, k, opencode_i18n::t!("ui.secret.dismiss"), Variant::Ghost, None, !d.busy)
    });
    if !d.busy {
        dismiss_btn = (wire.dismiss)(dismiss_btn);
    }
    let save_live = !d.busy && !edit.is_empty();
    let mut save_btn = with_prefixed_key(prefix, "-save", |k| {
        button(p, k, opencode_i18n::t!("ui.secret.save"), Variant::Submit, None, save_live)
    });
    if save_live {
        save_btn = (wire.save)(save_btn);
    }
    let action_row = row().key(d.row_key).w_full().center_y().gap(6.0).child(input_box).child(dismiss_btn).child(save_btn);
    (header, if d.fixed_row_h { action_row.h(30.0) } else { action_row })
}

#[inline]
pub(crate) fn render_secret_form_parts<S: 'static>(p: &Pal, spec: SecretFormSpec<'_, S>) -> (El, El) {
    let (req, guard) = (spec.req, spec.guard);
    let (mut_draft, is_busy, on_dismiss, on_save) = (spec.mut_draft, spec.is_busy, spec.on_dismiss, spec.on_save);
    let data = SecretFormData {
        prefix: spec.prefix, row_key: spec.row_key, fixed_row_h: spec.fixed_row_h, req,
        draft: spec.draft, busy: spec.busy, subtitle: spec.subtitle,
    };
    render_secret_form_parts_inner(p, data, &SecretWire {
        edit: &|input| {
            let (fid, g) = (req.form_id.clone(), guard.clone());
            input.on_secret_edit_opt(move |s: &mut S| guard_ok(&g, s).then(|| mut_draft(s, &fid).map(|d| &mut d.edit)).flatten())
        },
        input: &|field| {
            let (fid_c, fid_k, fid_s) = (req.form_id.clone(), req.form_id.clone(), req.form_id.clone());
            let (gc, gk, gs) = (guard.clone(), guard.clone(), guard.clone());
            field
                .on_change(move |s: &mut S, _tx: &mut Tx| { if guard_ok(&gc, s) && let Some(d) = mut_draft(s, &fid_c) { d.error = None; } })
                .on_key(move |s: &mut S, ev, tx| if ev.key == Key::Escape && guard_ok(&gk, s) { on_dismiss(s, &fid_k, tx); true } else { false })
                .on_submit(move |s: &mut S, tx: &mut Tx| if guard_ok(&gs, s) { submit_secret(s, &fid_s, is_busy, mut_draft, on_save, tx); })
        },
        eye: &|b| {
            let (fid, g) = (req.form_id.clone(), guard.clone());
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                if !guard_ok(&g, s) { return; }
                tx.instant();
                if let Some(d) = mut_draft(s, &fid) { d.edit.toggle_visibility(); }
            })
        },
        dismiss: &|b| {
            let (fid, g) = (req.form_id.clone(), guard.clone());
            b.on_press(move |s: &mut S, tx: &mut Tx| if guard_ok(&g, s) { on_dismiss(s, &fid, tx); })
        },
        save: &|b| {
            let (fid, g) = (req.form_id.clone(), guard.clone());
            b.on_press(move |s: &mut S, tx: &mut Tx| if guard_ok(&g, s) { submit_secret(s, &fid, is_busy, mut_draft, on_save, tx); })
        },
    })
}

/// The subagent secret dock's face in the composer slot (`SessionSecretDock`).
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let (req, session) = asking_ops(s)?;
    let bound = super::BoundRequest::capture(s, &req.form_id, &session);
    s.dock().set_rendered(Some(super::RenderedDock { kind: super::DockKind::Secret, bound: std::rc::Rc::clone(&bound) }));
    let draft = s.dock().secret.get(&req.form_id);
    let busy = s.dock_busy(&req.form_id);
    let (header, input_row) = render_secret_form_parts::<S>(
        p,
        SecretFormSpec {
            prefix: "secret-dock",
            row_key: "secret-dock-input-row",
            fixed_row_h: false,
            req: &req,
            draft,
            busy,
            subtitle: req.reason.as_deref().map(|r| (r, false)),
            is_busy: S::dock_busy,
            mut_draft: dock_draft_mut::<S>,
            on_dismiss: dismiss_dock::<S>,
            on_save: save_dock::<S>,
            guard: Some(std::rc::Rc::new(move |s: &S| is_active_dock_ops(s, &bound))),
        },
    );
    let error = draft.and_then(|d| d.error);
    Some(vec![secret_dock_frame(p, &req.form_id, req.name, header, input_row, error, face_transition(s.knobs()))])
}

#[inline(never)]
fn secret_input_box(p: &Pal, prefix: &'static str, has_err: bool, focused: bool, input_el: El, eye: El) -> El {
    let ring = if has_err { p.danger } else if focused { p.q.border_strong } else { p.border };
    with_prefixed_key(prefix, "-input-box", |k| row().key(k))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(30.0)
        .pl(8.0)
        .pr(4.0)
        .center_y()
        .gap(4.0)
        .radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(ring))
        .child(input_el)
        .child(eye)
}

#[inline(never)]
fn secret_dock_frame(
    p: &Pal,
    form_id: &str,
    name: String,
    header: El,
    input_row: El,
    error: Option<&str>,
    fade: rune::Transition,
) -> El {
    let mut body = col().key("secret-dock-body").w_full().px(14.0).py(12.0).gap(8.0).child(header).child(input_row);
    if let Some(msg) = error {
        body = body.child(text(msg.to_owned()).key("secret-dock-error").role("alert").font(ERROR).color(p.danger).wrap());
    }
    with_prefixed_key("secret-dock-", form_id, |k| col().key(k))
        .role("region")
        .label(name)
        .w_full()
        .radius(crate::composer::RADIUS)
        .fill(crate::composer::composer_fill(p))
        .box_shadow(Pal::ring_out(p.bg_base))
        .elevate(p.raised)
        .transition(fade)
        .child(body)
}