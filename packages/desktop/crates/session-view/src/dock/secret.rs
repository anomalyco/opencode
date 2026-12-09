//! Subagent environment secret request dock (`packages/app/src/session/requests/session-secret-dock.tsx`,
//! `opencode#68325`) and shared per-form draft state for both the dock fallback and inline timeline
//! `request_secret` cards.
//!
//! Primary-session `request_secret` calls render inline inside the transcript (`crate::tools::secret`);
//! this dock handles background subagent secret requests (`form.session != active_session`) so they
//! never go unseen while never masking questions.

use std::collections::HashMap;

use opencode_kit::model::{EnvSecretScope, Pending};
use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, icon, row, spacer, text};
use rune_kit::TextInput;
use rune_theme_opencode::icons as ic;

use super::{DockHost, Variant, button, face_transition, morph};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal, kit};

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
        Self {
            edit: TextEdit::new(""),
            revealed: false,
            scope: default_scope,
            busy: false,
            error: None,
        }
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
    drafts: HashMap<String, Draft>,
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

/// The background subagent `env-secret` form waiting on the open session, if any.
/// Primary-session secret requests render inline inside the timeline (`crate::tools::secret`).
pub fn asking<S: DockHost>(s: &S) -> Option<PendingSecretForm> {
    let active = s.active_session_id()?;
    if s.dock_parent(active).is_some() {
        return None;
    }
    s.dock_pending(active).into_iter().find_map(|p| match p {
        Pending::Form { id, session, directory, secret: Some(meta), .. } if session != active => {
            Some(PendingSecretForm {
                form_id: id,
                session_id: session,
                directory,
                name: meta.name,
                reason: meta.reason,
                default_scope: meta.default_scope,
                project_id: meta.project_id,
                call_id: meta.call_id,
            })
        }
        _ => None,
    })
}

/// The form id the secret dock currently shows.
pub fn id<S: DockHost>(s: &S) -> Option<String> {
    asking(s).map(|f| f.form_id)
}

/// Focuses the dock's masked secret field when the subagent secret dock opens.
pub fn focus_on_morph<S: DockHost>(s: &mut S, tx: &mut Tx) {
    let Some(req) = asking(s) else { return };
    let draft = s.dock_mut().secret.draft_mut(&req.form_id, req.default_scope);
    draft.edit.focused = true;
    tx.focus_when_shown(format!("secret-dock-input-{}", req.form_id), tx.focus_visible());
}

fn submit_dock<S: DockHost>(s: &mut S, req: &PendingSecretForm, tx: &mut Tx) {
    let (busy, value, chosen_scope) = {
        let d = s.dock_mut().secret.draft_mut(&req.form_id, req.default_scope);
        let scope = if req.project_id.is_some() { d.scope } else { EnvSecretScope::Global };
        (d.busy, d.edit.text.clone(), scope)
    };
    if busy || s.dock_busy(&req.form_id) {
        return;
    }
    if value.is_empty() {
        let d = s.dock_mut().secret.draft_mut(&req.form_id, req.default_scope);
        d.error = Some(opencode_i18n::t!("settings.secrets.error.emptyValue").to_owned());
        d.edit.focused = true;
        tx.instant();
        return;
    }
    let d = s.dock_mut().secret.draft_mut(&req.form_id, req.default_scope);
    d.busy = true;
    d.error = None;
    tx.instant();
    s.dock_save_secret(
        SaveRequest {
            form_id: req.form_id.clone(),
            session_id: req.session_id.clone(),
            directory: req.directory.clone(),
            name: req.name.clone(),
            value,
            scope: chosen_scope,
            project_id: (chosen_scope == EnvSecretScope::Project).then(|| req.project_id.clone()).flatten(),
        },
        tx,
    );
}

fn dismiss_dock<S: DockHost>(s: &mut S, form_id: &str, tx: &mut Tx) {
    if s.dock().secret.get(form_id).is_some_and(|d| d.busy) || s.dock_busy(form_id) {
        return;
    }
    s.dock_mut().secret.forget(form_id);
    s.dock_dismiss_form(form_id);
    morph(s, tx);
}

fn dock_key<S: DockHost>(s: &mut S, form_id: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        dismiss_dock(s, form_id, tx);
        return true;
    }
    false
}

/// The subagent secret dock's face in the composer slot (`SessionSecretDock`).
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let req = asking(s)?;
    let empty_edit = TextEdit::new("");
    let draft = s.dock().secret.get(&req.form_id);
    let edit = draft.map_or(&empty_edit, |d| &d.edit);
    let revealed = draft.is_some_and(|d| d.revealed);
    let scope = draft.map_or(req.default_scope, |d| d.scope);
    let busy = draft.is_some_and(|d| d.busy) || s.dock_busy(&req.form_id);
    let error = draft.and_then(|d| d.error.as_deref());
    let has_value = !edit.text.is_empty();

    let scope_btn = req.project_id.is_some().then(|| {
        let label = if scope == EnvSecretScope::Project {
            opencode_i18n::t!("settings.secrets.scope.project")
        } else {
            opencode_i18n::t!("settings.secrets.scope.global")
        };
        let tip = if scope == EnvSecretScope::Project {
            opencode_i18n::t!("settings.secrets.scope.projectDescription")
        } else {
            opencode_i18n::t!("settings.secrets.scope.globalDescription")
        };
        let form_id = req.form_id.clone();
        let default_scope = req.default_scope;
        let mut b = row()
            .key("secret-dock-scope")
            .role("button")
            .label(label.to_owned())
            .help(tip.to_owned())
            .h(20.0)
            .px(7.0)
            .center_y()
            .radius(5.0)
            .fill(p.bg_base)
            .box_shadow(Pal::ring_in(p.border))
            .child(text(label).font(SCOPE).color(p.muted));
        if busy {
            b = b.disabled(true).opacity(0.5);
        } else {
            b = b
                .focus_default(p)
                .hover(p.hover)
                .press(p.pressed)
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    let d = s.dock_mut().secret.draft_mut(&form_id, default_scope);
                    d.scope = if d.scope == EnvSecretScope::Project {
                        EnvSecretScope::Global
                    } else {
                        EnvSecretScope::Project
                    };
                });
        }
        b
    });

    let header = row()
        .key("secret-dock-header")
        .w_full()
        .h(20.0)
        .center_y()
        .gap(8.0)
        .child(
            row()
                .key("secret-dock-title")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .center_y()
                .gap(6.0)
                .child(icon(&ic::LOCK, 14.0).color(p.icon_muted))
                .child(text(req.name.clone()).key("secret-dock-name").font(NAME).color(p.text))
                .children(req.reason.as_ref().map(|r| {
                    text(r.clone())
                        .key("secret-dock-reason")
                        .font(REASON)
                        .color(p.muted)
                        .truncate()
                        .shrink()
                        .min_w(0.0)
                        .help(r.clone())
                })),
        )
        .child(spacer().min_w(0.0))
        .children(scope_btn);

    let form_edit = req.form_id.clone();
    let default_edit = req.default_scope;
    let form_change = req.form_id.clone();
    let default_change = req.default_scope;
    let form_key = req.form_id.clone();
    let req_submit = req.clone();
    let mut input = TextInput::new(edit)
        .placeholder(opencode_i18n::t!("settings.secrets.field.value.placeholder"))
        .label(req.name.clone())
        .spellcheck(false)
        .width(None)
        .height(30.0)
        .plain()
        .text_style(INPUT)
        .disabled(busy)
        .invalid(error.is_some())
        .on_edit_opt(move |s: &mut S| Some(&mut s.dock_mut().secret.draft_mut(&form_edit, default_edit).edit))
        .on_change(move |s: &mut S, _tx: &mut Tx| {
            let d = s.dock_mut().secret.draft_mut(&form_change, default_change);
            d.error = None;
        })
        .on_key(move |s: &mut S, ev, tx| dock_key(s, &form_key, ev, tx))
        .on_submit(move |s: &mut S, tx: &mut Tx| submit_dock(s, &req_submit, tx));
    if !revealed {
        input = input.secure();
    }
    let input_el = input
        .build(&kit(p))
        .key(format!("secret-dock-input-{}", req.form_id))
        .grow(1.0)
        .shrink()
        .min_w(0.0);

    let form_eye = req.form_id.clone();
    let default_eye = req.default_scope;
    let eye_label = if revealed {
        opencode_i18n::t!("settings.secrets.action.hideValue")
    } else {
        opencode_i18n::t!("settings.secrets.action.showValue")
    };
    let eye = row()
        .key("secret-dock-eye")
        .role("button")
        .label(eye_label.to_owned())
        .size(22.0, 22.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            let d = s.dock_mut().secret.draft_mut(&form_eye, default_eye);
            d.revealed = !d.revealed;
        })
        .child(icon(if revealed { &ic::OUTLINE_EYE_SLASH } else { &ic::OUTLINE_EYE }, 14.0).color(p.icon_muted));

    let ring_color = if error.is_some() {
        p.danger
    } else if edit.focused {
        p.q.border_strong
    } else {
        p.border
    };
    let input_box = row()
        .key("secret-dock-input-box")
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
        .box_shadow(Pal::ring_in(ring_color))
        .child(input_el)
        .child(eye);

    let form_dismiss = req.form_id.clone();
    let mut dismiss_btn = button(p, "secret-dock-dismiss", opencode_i18n::t!("ui.common.dismiss"), Variant::Ghost, None, !busy);
    if !busy {
        dismiss_btn = dismiss_btn.on_press(move |s: &mut S, tx: &mut Tx| dismiss_dock(s, &form_dismiss, tx));
    }

    let req_save = req.clone();
    let save_live = !busy && has_value;
    let mut save_btn = button(p, "secret-dock-save", opencode_i18n::t!("common.save"), Variant::Submit, None, save_live);
    if save_live {
        save_btn = save_btn.on_press(move |s: &mut S, tx: &mut Tx| submit_dock(s, &req_save, tx));
    }

    let input_row = row()
        .key("secret-dock-input-row")
        .w_full()
        .center_y()
        .gap(6.0)
        .child(input_box)
        .child(dismiss_btn)
        .child(save_btn);

    let mut body = col()
        .key("secret-dock-body")
        .w_full()
        .px(14.0)
        .py(12.0)
        .gap(8.0)
        .child(header)
        .child(input_row);
    if let Some(msg) = error {
        body = body.child(
            text(msg.to_owned())
                .key("secret-dock-error")
                .role("alert")
                .font(ERROR)
                .color(p.danger)
                .wrap(),
        );
    }

    let fade = face_transition(s.knobs());
    let card = col()
        .key(format!("secret-dock-{}", req.form_id))
        .role("region")
        .label(req.name.clone())
        .w_full()
        .radius(crate::composer::RADIUS)
        .fill(crate::composer::composer_fill(p))
        .box_shadow(Pal::ring_out(p.bg_base))
        .elevate(p.raised)
        .transition(fade)
        .child(body);
    Some(vec![card])
}
