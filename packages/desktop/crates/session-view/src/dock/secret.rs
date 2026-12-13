//! `request_secret` for subagents (historical `packages/app/src/session/requests/session-secret-dock.tsx`)
//! and the shared masked input used by inline timeline cards. Both use the standard form reply machine.

use std::collections::HashMap;

use opencode_kit::model::Pending;
use rune::{El, Key, SecretInput, TextStyle, Tx, col, icon, row, secret_input, text};
use rune_theme_opencode::icons as ic;

use super::{DockHost, Variant, button, face_transition, morph};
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
    drafts: HashMap<String, Draft>,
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

/// The background subagent `env-secret` form waiting on the open session, if any.
pub fn asking<S: DockHost>(s: &S) -> Option<PendingSecretForm> {
    let active = s.active_session_id()?;
    let is_child = s.dock_parent(active).is_some();
    s.dock_pending(active).into_iter().find_map(|p| match p {
        Pending::Form { id, session, secret: Some(m), .. }
            if session != active && (!is_child || super::permission::under(s, &session, active)) =>
        {
            Some(PendingSecretForm {
                form_id: id,
                name: m.name,
                reason: m.reason,
                destination: m.destination,
            })
        }
        _ => None,
    })
}

pub fn id<S: DockHost>(s: &S) -> Option<String> {
    asking(s).map(|f| f.form_id)
}

pub fn focus_on_morph<S: DockHost>(s: &mut S, tx: &mut Tx) {
    let Some(req) = asking(s) else { return };
    s.dock_mut().secret.draft_mut(&req.form_id).edit.set_focused(true);
    tx.focus_when_shown(format!("secret-dock-input-{}", req.form_id), tx.focus_visible());
}

fn dismiss_dock<S: DockHost>(s: &mut S, form_id: &str, tx: &mut Tx) {
    if !s.dock_busy(form_id) {
        s.dock_dismiss_form(form_id);
        morph(s, tx);
    }
}

fn dock_draft_mut<'a, S: DockHost>(s: &'a mut S, id: &str) -> Option<&'a mut Draft> {
    Some(s.dock_mut().secret.draft_mut(id))
}

pub(crate) fn secret_reason_text(p: &Pal, key: &str, reason: &str, is_error: bool) -> El {
    let t = text(reason.to_owned()).key(key).font(REASON).color(if is_error { p.danger } else { p.muted }).truncate().shrink().min_w(0.0).help(reason.to_owned());
    if is_error { t.role("alert") } else { t }
}

pub(crate) fn secret_header_row(p: &Pal, prefix: &'static str, name: &str, subtitle: Option<El>, destination: Option<El>) -> El {
    let title = row()
        .key(format!("{prefix}-title"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .center_y()
        .gap(6.0)
        .child(icon(&ic::LOCK, 14.0).color(p.icon_muted))
        .child(text(name.to_owned()).key(format!("{prefix}-name")).font(NAME).color(p.text).truncate().shrink().min_w(0.0).help(name.to_owned()))
        .children(subtitle);
    row().key(format!("{prefix}-header")).w_full().h(20.0).center_y().gap(8.0).child(title).children(destination)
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
}

fn submit_secret<S: 'static>(
    s: &mut S,
    id: &str,
    is_busy: fn(&S, &str) -> bool,
    mut_draft: for<'d> fn(&'d mut S, &str) -> Option<&'d mut Draft>,
    on_save: fn(&mut S, &str),
    tx: &mut Tx,
) {
    if is_busy(s, id) {
        return;
    }
    let Some(d) = mut_draft(s, id) else { return };
    tx.instant();
    if d.edit.is_empty() {
        d.error = Some(opencode_i18n::t!("ui.secret.emptyError"));
        d.edit.set_focused(true);
        return;
    }
    d.edit.set_revealed(false);
    on_save(s, id);
}

pub(crate) fn render_secret_form_parts<S: 'static>(p: &Pal, spec: SecretFormSpec<'_, S>) -> (El, El) {
    let (prefix, req) = (spec.prefix, spec.req);
    let (mut_draft, is_busy, on_dismiss, on_save) = (spec.mut_draft, spec.is_busy, spec.on_dismiss, spec.on_save);
    let destination = text(opencode_i18n::t!("ui.secret.destination", destination = &req.destination))
        .key(format!("{prefix}-destination"))
        .font(DESTINATION)
        .color(p.muted)
        .truncate()
        .shrink()
        .min_w(0.0)
        .help(req.destination.clone());
    let subtitle = spec.subtitle.map(|(txt, is_err)| secret_reason_text(p, &format!("{prefix}-reason"), txt, is_err));
    let header = secret_header_row(p, prefix, &req.name, subtitle, Some(destination));

    let empty_edit = SecretInput::empty();
    let edit = spec.draft.map_or(&empty_edit, |d| &d.edit);
    let revealed = edit.is_revealed();
    let has_err = spec.draft.is_some_and(|d| d.error.is_some());

    let (fid_edit, fid_chg, fid_key, req_sub) = (req.form_id.clone(), req.form_id.clone(), req.form_id.clone(), req.form_id.clone());
    let input = secret_input(edit, INPUT)
        .key(format!("{prefix}-input-{}", req.form_id))
        .color(p.text)
        .spellcheck(false)
        .placeholder(opencode_i18n::t!("ui.secret.placeholder"), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_secret_edit_opt(move |s: &mut S| mut_draft(s, &fid_edit).map(|d| &mut d.edit));
    let input_el = rune_kit::headless::TextField::wrap(input)
        .single_line()
        .secure(true)
        .label(req.name.clone())
        .disabled(spec.busy)
        .invalid(has_err)
        .on_change(move |s: &mut S, _tx: &mut Tx| {
            if let Some(d) = mut_draft(s, &fid_chg) {
                d.error = None;
            }
        })
        .on_key(move |s: &mut S, ev, tx| {
            let esc = ev.key == Key::Escape;
            if esc {
                on_dismiss(s, &fid_key, tx);
            }
            esc
        })
        .on_submit(move |s: &mut S, tx: &mut Tx| submit_secret(s, &req_sub, is_busy, mut_draft, on_save, tx))
        .build();

    let fid_eye = req.form_id.clone();
    let eye_label = if revealed { opencode_i18n::t!("ui.secret.hideValue") } else { opencode_i18n::t!("ui.secret.showValue") };
    let eye = row()
        .key(format!("{prefix}-eye"))
        .role("button")
        .label(eye_label.to_owned())
        .disabled(spec.busy)
        .size(22.0, 22.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if let Some(d) = mut_draft(s, &fid_eye) {
                d.edit.toggle_visibility();
            }
        })
        .child(icon(if revealed { &ic::OUTLINE_EYE_SLASH } else { &ic::OUTLINE_EYE }, 14.0).color(p.icon_muted));

    let ring = if has_err { p.danger } else if edit.is_focused() { p.q.border_strong } else { p.border };
    let input_box = row()
        .key(format!("{prefix}-input-box"))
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
        .child(eye);

    let mut dismiss_btn = button(p, &format!("{prefix}-dismiss"), opencode_i18n::t!("ui.secret.dismiss"), Variant::Ghost, None, !spec.busy);
    if !spec.busy {
        let fid_dis = req.form_id.clone();
        dismiss_btn = dismiss_btn.on_press(move |s: &mut S, tx: &mut Tx| on_dismiss(s, &fid_dis, tx));
    }
    let save_live = !spec.busy && !edit.is_empty();
    let mut save_btn = button(p, &format!("{prefix}-save"), opencode_i18n::t!("ui.secret.save"), Variant::Submit, None, save_live);
    if save_live {
        let req_save = req.form_id.clone();
        save_btn = save_btn.on_press(move |s: &mut S, tx: &mut Tx| submit_secret(s, &req_save, is_busy, mut_draft, on_save, tx));
    }
    let action_row = row().key(spec.row_key).w_full().center_y().gap(6.0).child(input_box).child(dismiss_btn).child(save_btn);
    (header, if spec.fixed_row_h { action_row.h(30.0) } else { action_row })
}

/// The subagent secret dock's face in the composer slot (`SessionSecretDock`).
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let req = asking(s)?;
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
            on_save: S::dock_submit_form,
        },
    );
    let mut body = col().key("secret-dock-body").w_full().px(14.0).py(12.0).gap(8.0).child(header).child(input_row);
    if let Some(msg) = draft.and_then(|d| d.error) {
        body = body.child(text(msg.to_owned()).key("secret-dock-error").role("alert").font(ERROR).color(p.danger).wrap());
    }
    Some(vec![
        col()
            .key(format!("secret-dock-{}", req.form_id))
            .role("region")
            .label(req.name.clone())
            .w_full()
            .radius(crate::composer::RADIUS)
            .fill(crate::composer::composer_fill(p))
            .box_shadow(Pal::ring_out(p.bg_base))
            .elevate(p.raised)
            .transition(face_transition(s.knobs()))
            .child(body),
    ])
}
