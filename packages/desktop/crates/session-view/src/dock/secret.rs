//! Subagent environment secret request dock (`packages/app/src/session/requests/session-secret-dock.tsx`,
//! `opencode#68325`) and shared per-form draft state + masked form builder for both the dock
//! fallback and inline timeline `request_secret` cards (`crate::tools::secret`, `form.session != active_session`).

use std::collections::HashMap;
use std::ops::ControlFlow;

use opencode_kit::model::{EnvSecretScope, Pending, SecretRequestMeta};
use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};
use rune::{El, Key, TextEdit, TextStyle, Tx, col, icon, row, spacer, text};
use rune_kit::TextInput;
use rune_theme_opencode::icons as ic;

use super::{DockHost, Variant, button, face_transition, ops};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal, kit};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod split_bridge;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::{
    SecretFormsLoadState, has_deferred, has_request, install_split_hooks, register_host,
    set_load_state, take_deferred, take_requests,
};

const NAME: TextStyle = TextStyle::new(12.0, 560.0).mono().lh(16.0);
const REASON: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const SCOPE: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0);
const INPUT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0);
const ERROR: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

/// A pending `env-secret` form request (`SecretRequestPending`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSecretForm {
    pub form_id: String,
    pub session_id: String,
    pub directory: Option<String>,
    pub name: String,
    pub reason: Option<String>,
    pub default_scope: EnvSecretScope,
    pub project_id: Option<String>,
    pub call_id: Option<String>,
}

/// Payload handed to the host when the user saves a secret from a timeline card or dock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRequest {
    pub form_id: String,
    pub session_id: String,
    pub directory: Option<String>,
    pub name: String,
    pub value: String,
    pub scope: EnvSecretScope,
    pub project_id: Option<String>,
}

impl SaveRequest {
    pub(crate) fn from_pending(req: &PendingSecretForm, value: String, scope: EnvSecretScope) -> Self {
        let project_id = (scope == EnvSecretScope::Project).then(|| req.project_id.clone()).flatten();
        Self {
            form_id: req.form_id.clone(),
            session_id: req.session_id.clone(),
            directory: req.directory.clone(),
            name: req.name.clone(),
            value,
            scope,
            project_id,
        }
    }
}

/// Ephemeral UI state for one pending `env-secret` form (never persisted).
pub struct Draft {
    pub edit: TextEdit,
    pub revealed: bool,
    pub scope: EnvSecretScope,
    pub busy: bool,
    pub error: Option<String>,
}

impl Draft {
    pub fn new(default_scope: EnvSecretScope) -> Self {
        Self { edit: TextEdit::new(""), revealed: false, scope: default_scope, busy: false, error: None }
    }

    pub fn clear_secret(&mut self) {
        self.edit.text.clear();
        self.edit = TextEdit::new("");
        self.revealed = false;
    }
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

    pub fn get_mut(&mut self, form_id: &str) -> Option<&mut Draft> {
        self.drafts.get_mut(form_id)
    }

    pub fn draft_mut(&mut self, form_id: &str, default_scope: EnvSecretScope) -> &mut Draft {
        self.drafts.entry(form_id.to_owned()).or_insert_with(|| Draft::new(default_scope))
    }

    pub fn forget(&mut self, form_id: &str) {
        if let Some(mut d) = self.drafts.remove(form_id) {
            d.clear_secret();
        }
    }
}

fn with_asking_ops(
    s: &dyn ops::DockOps,
    f: &mut dyn FnMut(&str, &str, Option<&str>, &SecretRequestMeta),
) {
    let Some(active) = s.active_session_id() else {
        return;
    };
    let mut is_child = None;
    let mut called = false;
    s.visit_dock_pending(active, &mut |p| {
        if let Pending::Form { id, session, directory, secret: Some(m), .. } = p
            && session.as_str() != active
            && (!*is_child.get_or_insert_with(|| s.dock_parent(active).is_some())
                || ops::perm_under(s, session, active))
        {
            if !called {
                called = true;
                f(id, session, directory.as_deref(), m);
            }
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
}

#[inline(never)]
fn asking_ops(s: &dyn ops::DockOps) -> Option<PendingSecretForm> {
    let mut out = None;
    with_asking_ops(s, &mut |id, session, directory, m| {
        out = Some(PendingSecretForm {
            form_id: id.to_owned(),
            session_id: session.to_owned(),
            directory: directory.map(str::to_owned),
            name: m.name.clone(),
            reason: m.reason.clone(),
            default_scope: m.default_scope,
            project_id: m.project_id.clone(),
            call_id: m.call_id.clone(),
        });
    });
    out
}

/// The background subagent `env-secret` form waiting on the open session, if any.
#[inline]
pub fn asking<S: DockHost>(s: &S) -> Option<PendingSecretForm> { asking_ops(s) }

#[inline(never)]
pub(super) fn id_ops(s: &dyn ops::DockOps) -> Option<String> {
    let mut out = None;
    with_asking_ops(s, &mut |id, _, _, _| out = Some(id.to_owned()));
    out
}

#[inline]
pub fn id<S: DockHost>(s: &S) -> Option<String> { id_ops(s) }

#[inline(never)]
pub(super) fn has_asking_ops(s: &dyn ops::DockOps) -> bool {
    let mut found = false;
    with_asking_ops(s, &mut |_, _, _, _| found = true);
    found
}

#[inline(never)]
pub(super) fn focus_on_morph_ops(s: &mut dyn ops::DockOps, tx: &mut Tx) {
    let mut found = None;
    with_asking_ops(s, &mut |id, _, _, m| found = Some((id.to_owned(), m.default_scope)));
    let Some((form_id, default_scope)) = found else {
        return;
    };
    s.dock_mut().secret.draft_mut(&form_id, default_scope).edit.focused = true;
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
    with_asking_ops(s, &mut |id, session, _, _| matched = id == bound.id && session == bound.session);
    matched
}

fn is_rendered_dock_ops(s: &dyn ops::DockOps, form_id: &str) -> bool {
    s.dock()
        .rendered_for(super::DockKind::Secret)
        .is_some_and(|b| b.id == form_id && is_active_dock_ops(s, &b))
}

#[inline(never)]
fn dismiss_dock_ops(s: &mut dyn ops::DockOps, form_id: &str, tx: &mut Tx) {
    if is_rendered_dock_ops(s, form_id)
        && !s.dock().secret.get(form_id).is_some_and(|d| d.busy)
        && !s.dock_busy(form_id)
    {
        s.dock_mut().secret.forget(form_id);
        s.dock_dismiss_form(form_id);
        ops::morph(s, tx);
    }
}

#[inline]
fn dismiss_dock<S: DockHost>(s: &mut S, form_id: &str, tx: &mut Tx) { dismiss_dock_ops(s, form_id, tx); }

#[inline(never)]
fn dock_draft_mut_ops<'a>(s: &'a mut dyn ops::DockOps, id: &str, scope: EnvSecretScope) -> Option<&'a mut Draft> {
    is_rendered_dock_ops(s, id).then(|| s.dock_mut().secret.draft_mut(id, scope))
}

#[inline]
fn dock_draft_mut<'a, S: DockHost>(s: &'a mut S, id: &str, scope: EnvSecretScope) -> Option<&'a mut Draft> {
    dock_draft_mut_ops(s, id, scope)
}

#[inline(never)]
fn save_dock_ops(s: &mut dyn ops::DockOps, req: SaveRequest, tx: &mut Tx) {
    if is_rendered_dock_ops(s, &req.form_id) {
        s.dock_save_secret(req, tx);
    }
}

#[inline]
fn save_dock<S: DockHost>(s: &mut S, req: SaveRequest, tx: &mut Tx) { save_dock_ops(s, req, tx); }

pub(crate) fn scope_pill_box(p: &Pal, key: &str, label: &'static str) -> El {
    row().key(key).h(20.0).px(7.0).center_y().radius(5.0).fill(p.bg_base).box_shadow(Pal::ring_in(p.border)).child(text(label).font(SCOPE).color(p.muted))
}

pub(crate) fn secret_reason_text(p: &Pal, key: &str, reason: &str, is_error: bool) -> El {
    let t = text(reason.to_owned()).key(key).font(REASON).color(if is_error { p.danger } else { p.muted }).truncate().shrink().min_w(0.0).help(reason.to_owned());
    if is_error { t.role("alert") } else { t }
}

pub(crate) fn secret_header_row(p: &Pal, prefix: &'static str, name: &str, subtitle: Option<El>, scope: Option<El>) -> El {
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
                .color(p.text),
        )
        .children(subtitle);
    with_prefixed_key(prefix, "-header", |k| row().key(k))
        .w_full()
        .h(20.0)
        .center_y()
        .gap(8.0)
        .child(title)
        .child(spacer().min_w(0.0))
        .children(scope)
}

pub(crate) struct SecretLabels {
    pub scope: &'static str,
    pub scope_tip: Option<&'static str>,
    pub placeholder: &'static str,
    pub show: &'static str,
    pub hide: &'static str,
    pub dismiss: &'static str,
    pub save: &'static str,
    pub empty_err: &'static str,
}

pub(crate) struct SecretFormSpec<'a, S: 'static> {
    pub prefix: &'static str,
    pub row_key: &'static str,
    pub fixed_row_h: bool,
    pub req: &'a PendingSecretForm,
    pub draft: Option<&'a Draft>,
    pub busy: bool,
    pub subtitle: Option<(&'a str, bool)>,
    pub labels: SecretLabels,
    pub is_busy: fn(&S, &str) -> bool,
    pub mut_draft: for<'d> fn(&'d mut S, &str, EnvSecretScope) -> Option<&'d mut Draft>,
    pub on_dismiss: fn(&mut S, &str, &mut Tx),
    pub on_save: fn(&mut S, SaveRequest, &mut Tx),
    pub guard: Option<std::rc::Rc<dyn Fn(&S) -> bool>>,
}

#[inline(never)]
fn prepare_save_secret(d: &mut Draft, req: &PendingSecretForm, empty_err: &'static str, tx: &mut Tx) -> Option<SaveRequest> {
    if d.busy { return None; }
    if d.edit.text.is_empty() {
        d.error = Some(empty_err.to_owned());
        d.edit.focused = true;
        tx.instant();
        return None;
    }
    (d.busy, d.error) = (true, None);
    let scope = if req.project_id.is_some() { d.scope } else { EnvSecretScope::Global };
    Some(SaveRequest::from_pending(req, d.edit.text.clone(), scope))
}

#[inline]
fn submit_secret<S: 'static>(
    s: &mut S,
    req: &PendingSecretForm,
    empty_err: &'static str,
    is_busy: fn(&S, &str) -> bool,
    mut_draft: for<'d> fn(&'d mut S, &str, EnvSecretScope) -> Option<&'d mut Draft>,
    on_save: fn(&mut S, SaveRequest, &mut Tx),
    tx: &mut Tx,
) {
    if is_busy(s, &req.form_id) { return; }
    let Some(save_req) = mut_draft(s, &req.form_id, req.default_scope)
        .and_then(|d| prepare_save_secret(d, req, empty_err, tx))
    else { return };
    tx.instant();
    on_save(s, save_req, tx);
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
    labels: &'a SecretLabels,
}

struct SecretWire<'a> {
    scope: &'a dyn Fn(El) -> El,
    input: &'a dyn Fn(TextInput) -> TextInput,
    eye: &'a dyn Fn(El) -> El,
    dismiss: &'a dyn Fn(El) -> El,
    save: &'a dyn Fn(El) -> El,
}

#[inline(never)]
fn render_secret_form_parts_inner(p: &Pal, d: SecretFormData<'_>, wire: &SecretWire<'_>) -> (El, El) {
    let (prefix, req, lbl) = (d.prefix, d.req, d.labels);
    let scope_btn = req.project_id.is_some().then(|| {
        let mut b = with_prefixed_key(prefix, "-scope", |k| scope_pill_box(p, k, lbl.scope))
            .role("button")
            .label(lbl.scope.to_owned());
        if let Some(tip) = lbl.scope_tip {
            b = b.help(tip.to_owned());
        }
        if d.busy {
            b.disabled(true).opacity(0.5)
        } else {
            (wire.scope)(b.focus_default(p).hover(p.hover).press(p.pressed))
        }
    });
    let subtitle = d.subtitle.map(|(txt, is_err)| {
        with_prefixed_key(prefix, "-reason", |k| secret_reason_text(p, k, txt, is_err))
    });
    let header = secret_header_row(p, prefix, &req.name, subtitle, scope_btn);

    let empty_edit = TextEdit::new("");
    let edit = d.draft.map_or(&empty_edit, |dr| &dr.edit);
    let revealed = d.draft.is_some_and(|dr| dr.revealed);
    let err_msg = d.draft.and_then(|dr| dr.error.as_deref());
    let has_err = err_msg.is_some();

    let mut input = (wire.input)(
        TextInput::new(edit)
            .placeholder(lbl.placeholder)
            .label(req.name.clone())
            .spellcheck(false)
            .width(None)
            .height(30.0)
            .plain()
            .text_style(INPUT)
            .selection_style(p.field_selection)
            .disabled(d.busy)
            .invalid(has_err),
    );
    if !revealed {
        input = input.secure();
    }
    if let Some(msg) = err_msg {
        input = input.description(msg);
    }
    let mut input_el = with_stack_key_parts(&[prefix, "-input-", req.form_id.as_str()], |k| {
        input.build(&kit(p)).key(k)
    })
    .grow(1.0)
    .shrink()
    .min_w(0.0);
    if has_err {
        let err_key = if d.subtitle.is_some_and(|(_, is_err)| is_err) {
            format!("{prefix}-reason")
        } else {
            format!("{prefix}-error")
        };
        input_el = input_el.described_by(err_key);
    }

    let eye_label = if revealed { lbl.hide } else { lbl.show };
    let eye = (wire.eye)(
        with_prefixed_key(prefix, "-eye", |k| row().key(k))
            .role("button")
            .label(eye_label.to_owned())
            .size(22.0, 22.0)
            .center()
            .radius(4.0)
            .focus_default(p)
            .hover(p.hover)
            .press(p.pressed),
    )
    .child(icon(if revealed { &ic::OUTLINE_EYE_SLASH } else { &ic::OUTLINE_EYE }, 14.0).color(p.icon_muted));

    let input_box = secret_input_box(p, prefix, has_err, edit.focused, input_el, eye);
    let mut dismiss_btn = with_prefixed_key(prefix, "-dismiss", |k| {
        button(p, k, lbl.dismiss, Variant::Ghost, None, !d.busy)
    });
    if !d.busy {
        dismiss_btn = (wire.dismiss)(dismiss_btn);
    }
    let save_live = !d.busy && !edit.text.is_empty();
    let mut save_btn = with_prefixed_key(prefix, "-save", |k| {
        button(p, k, lbl.save, Variant::Submit, None, save_live)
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
    let (mut_draft, is_busy, on_dismiss, on_save, empty_err, def_scope) =
        (spec.mut_draft, spec.is_busy, spec.on_dismiss, spec.on_save, spec.labels.empty_err, req.default_scope);
    let data = SecretFormData {
        prefix: spec.prefix, row_key: spec.row_key, fixed_row_h: spec.fixed_row_h, req,
        draft: spec.draft, busy: spec.busy, subtitle: spec.subtitle, labels: &spec.labels,
    };
    render_secret_form_parts_inner(p, data, &SecretWire {
        scope: &|b| {
            let (fid, g) = (req.form_id.clone(), guard.clone());
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                if !guard_ok(&g, s) { return; }
                tx.instant();
                if let Some(d) = mut_draft(s, &fid, def_scope) {
                    d.scope = if d.scope == EnvSecretScope::Project { EnvSecretScope::Global } else { EnvSecretScope::Project };
                }
            })
        },
        input: &|input| {
            let (fid_e, fid_c, fid_k, req_s) = (req.form_id.clone(), req.form_id.clone(), req.form_id.clone(), req.clone());
            let (ge, gc, gk, gs) = (guard.clone(), guard.clone(), guard.clone(), guard.clone());
            input
                .on_edit_opt(move |s: &mut S| guard_ok(&ge, s).then(|| mut_draft(s, &fid_e, def_scope).map(|d| &mut d.edit)).flatten())
                .on_change(move |s: &mut S, _tx: &mut Tx| { if guard_ok(&gc, s) && let Some(d) = mut_draft(s, &fid_c, def_scope) { d.error = None; } })
                .on_key(move |s: &mut S, ev, tx| if ev.key == Key::Escape && guard_ok(&gk, s) { on_dismiss(s, &fid_k, tx); true } else { false })
                .on_submit(move |s: &mut S, tx: &mut Tx| if guard_ok(&gs, s) { submit_secret(s, &req_s, empty_err, is_busy, mut_draft, on_save, tx); })
        },
        eye: &|b| {
            let (fid, g) = (req.form_id.clone(), guard.clone());
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                if !guard_ok(&g, s) { return; }
                tx.instant();
                if let Some(d) = mut_draft(s, &fid, def_scope) { d.revealed = !d.revealed; }
            })
        },
        dismiss: &|b| {
            let (fid, g) = (req.form_id.clone(), guard.clone());
            b.on_press(move |s: &mut S, tx: &mut Tx| if guard_ok(&g, s) { on_dismiss(s, &fid, tx); })
        },
        save: &|b| {
            let (req_s, g) = (req.clone(), guard.clone());
            b.on_press(move |s: &mut S, tx: &mut Tx| if guard_ok(&g, s) { submit_secret(s, &req_s, empty_err, is_busy, mut_draft, on_save, tx); })
        },
    })
}

/// The subagent secret dock's face in the composer slot (`SessionSecretDock`).
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> { split_bridge::face(s, p) }

/// The subagent secret dock's face in the composer slot (`SessionSecretDock`).
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> { face_impl(s, p) }

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn face_impl<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let req = asking(s)?;
    let bound = super::BoundRequest::capture(s, &req.form_id, &req.session_id);
    s.dock().set_rendered(Some(super::RenderedDock { kind: super::DockKind::Secret, bound: std::rc::Rc::clone(&bound) }));
    let draft = s.dock().secret.get(&req.form_id);
    let scope = draft.map_or(req.default_scope, |d| d.scope);
    let busy = draft.is_some_and(|d| d.busy) || s.dock_busy(&req.form_id);
    let (scope_lbl, scope_tip) = if scope == EnvSecretScope::Project {
        (opencode_i18n::t!("settings.secrets.scope.project"), opencode_i18n::t!("settings.secrets.scope.projectDescription"))
    } else {
        (opencode_i18n::t!("settings.secrets.scope.global"), opencode_i18n::t!("settings.secrets.scope.globalDescription"))
    };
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
            labels: SecretLabels {
                scope: scope_lbl,
                scope_tip: Some(scope_tip),
                placeholder: opencode_i18n::t!("settings.secrets.field.value.placeholder"),
                show: opencode_i18n::t!("settings.secrets.action.showValue"),
                hide: opencode_i18n::t!("settings.secrets.action.hideValue"),
                dismiss: opencode_i18n::t!("ui.common.dismiss"),
                save: opencode_i18n::t!("common.save"),
                empty_err: opencode_i18n::t!("settings.secrets.error.emptyValue"),
            },
            is_busy: S::dock_busy,
            mut_draft: dock_draft_mut::<S>,
            on_dismiss: dismiss_dock::<S>,
            on_save: save_dock::<S>,
            guard: Some(std::rc::Rc::new(move |s: &S| is_active_dock_ops(s, &bound))),
        },
    );
    let error = draft.and_then(|d| d.error.as_deref());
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
