//! Inline timeline card for the `request_secret` tool (`packages/session-ui/src/tools/secret.tsx`,
//! `secret.css`, `opencode#68325`).
//!
//! Renders an interactive 78 pt masked input card while a matching `env-secret` form is pending in
//! the active session, and a settled / waiting / declined status card otherwise. Cancelled secret
//! tool errors render the declined card rather than a generic tool error box.

use opencode_kit::model::{EnvSecretScope, ToolPayload, ToolStatus};
use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, icon, row, spacer, text};
use rune_kit::TextInput;
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use crate::TimelineHost;
use crate::dock::secret::{PendingSecretForm, SaveRequest};
use crate::dock::{Variant, button};
use crate::focus::FocusExt;
use crate::palette::{Pal, kit};

const CARD_W: f32 = 480.0;
const CARD_H: f32 = 78.0;
const NAME: TextStyle = TextStyle::new(12.0, 560.0).mono().lh(16.0);
const REASON: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const SCOPE: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0);
const INPUT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0);
const STATUS: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const MASK: TextStyle = TextStyle::new(11.0, 440.0).mono().lh(16.0).tracking(1.5);

/// Whether a failed `request_secret` call was cancelled by the user rather than an unexpected error
/// (`isCancelledSecretError`, `secret.tsx:27-32`).
pub fn is_cancelled_secret_error(metadata: &Value, error: Option<&str>) -> bool {
    if metadata.get("cancelled").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    error.is_some_and(|e| e.contains("was cancelled before a value was provided"))
}

struct SecretInfo {
    name: String,
    reason: Option<String>,
    scope: Option<EnvSecretScope>,
    already_set: bool,
}

fn parse_info(input: &Value, metadata: &Value) -> SecretInfo {
    let name = metadata
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| input.get("name").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("SECRET")
        .to_owned();
    let reason = input
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let scope = metadata
        .get("scope")
        .and_then(Value::as_str)
        .or_else(|| input.get("scope").and_then(Value::as_str))
        .and_then(EnvSecretScope::parse);
    let already_set = metadata.get("status").and_then(Value::as_str) == Some("already_set");
    SecretInfo { name, reason, scope, already_set }
}

fn scope_label(scope: EnvSecretScope) -> &'static str {
    match scope {
        EnvSecretScope::Global => opencode_i18n::t!("ui.secret.scope.global"),
        EnvSecretScope::Project => opencode_i18n::t!("ui.secret.scope.project"),
    }
}

fn submit_inline<S: TimelineHost>(s: &mut S, req: &PendingSecretForm, tx: &mut Tx) {
    let Some((busy, value, chosen_scope)) = s.secret_draft_mut(&req.form_id, req.default_scope).map(|d| {
        let scope = if req.project_id.is_some() { d.scope } else { EnvSecretScope::Global };
        (d.busy, d.edit.text.clone(), scope)
    }) else {
        return;
    };
    if busy {
        return;
    }
    if value.is_empty() {
        if let Some(d) = s.secret_draft_mut(&req.form_id, req.default_scope) {
            d.error = Some(opencode_i18n::t!("ui.secret.emptyError").to_owned());
            d.edit.focused = true;
        }
        tx.instant();
        return;
    }
    if let Some(d) = s.secret_draft_mut(&req.form_id, req.default_scope) {
        d.busy = true;
        d.error = None;
    }
    tx.instant();
    s.secret_save(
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

fn dismiss_inline<S: TimelineHost>(s: &mut S, form_id: &str, tx: &mut Tx) {
    if s.secret_draft(form_id).is_some_and(|d| d.busy) {
        return;
    }
    s.secret_dismiss(form_id, tx);
}

fn inline_key<S: TimelineHost>(s: &mut S, form_id: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        dismiss_inline(s, form_id, tx);
        return true;
    }
    false
}

/// Renders the `request_secret` tool row (`SecretRequestTool`).
pub fn view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    status: &ToolStatus,
    payload: &ToolPayload,
) -> El {
    let input = payload.input();
    let metadata = payload.metadata();
    let err = payload.summary().error().filter(|_| *status == ToolStatus::Error);
    if *status == ToolStatus::Error && !is_cancelled_secret_error(&metadata, err) {
        let call = crate::tools::Call::from_payload(id, "request_secret", status, payload);
        return col()
            .key(format!("secret-err-{id}"))
            .w_full()
            .child(crate::tools::error::card(s, p, session, &call));
    }

    let info = parse_info(&input, &metadata);
    let pending = (!matches!(status, ToolStatus::Completed | ToolStatus::Error))
        .then(|| s.secret_form_pending(id, &info.name))
        .flatten();
    if let Some(req) = pending {
        return pending_card(s, p, id, &req, info.reason.as_deref());
    }
    settled_card(p, id, status, &info)
}

fn pending_card<S: TimelineHost>(
    s: &S,
    p: &Pal,
    call_id: &str,
    req: &PendingSecretForm,
    fallback_reason: Option<&str>,
) -> El {
    let empty_edit = TextEdit::new("");
    let draft = s.secret_draft(&req.form_id);
    let edit = draft.map_or(&empty_edit, |d| &d.edit);
    let revealed = draft.is_some_and(|d| d.revealed);
    let scope = draft.map_or(req.default_scope, |d| d.scope);
    let busy = draft.is_some_and(|d| d.busy);
    let error = draft.and_then(|d| d.error.as_deref());
    let has_value = !edit.text.is_empty();
    let subtitle = error.or(req.reason.as_deref()).or(fallback_reason);

    let scope_btn = req.project_id.is_some().then(|| {
        let label = scope_label(scope);
        let form_id = req.form_id.clone();
        let default_scope = req.default_scope;
        let mut b = row()
            .key("secret-scope")
            .role("button")
            .label(label.to_owned())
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
                    if let Some(d) = s.secret_draft_mut(&form_id, default_scope) {
                        d.scope = if d.scope == EnvSecretScope::Project {
                            EnvSecretScope::Global
                        } else {
                            EnvSecretScope::Project
                        };
                    }
                });
        }
        b
    });

    let subtitle_el = subtitle.map(|text_str| {
        let mut t = text(text_str.to_owned())
            .key("secret-reason")
            .font(REASON)
            .color(if error.is_some() { p.danger } else { p.muted })
            .truncate()
            .shrink()
            .min_w(0.0)
            .help(text_str.to_owned());
        if error.is_some() {
            t = t.role("alert");
        }
        t
    });

    let header = row()
        .key("secret-header")
        .w_full()
        .h(20.0)
        .center_y()
        .gap(8.0)
        .child(
            row()
                .key("secret-title")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .center_y()
                .gap(6.0)
                .child(icon(&ic::LOCK, 14.0).color(p.icon_muted))
                .child(text(req.name.clone()).key("secret-name").font(NAME).color(p.text))
                .children(subtitle_el),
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
        .placeholder(opencode_i18n::t!("ui.secret.placeholder"))
        .label(req.name.clone())
        .spellcheck(false)
        .width(None)
        .height(30.0)
        .plain()
        .text_style(INPUT)
        .disabled(busy)
        .invalid(error.is_some())
        .on_edit_opt(move |s: &mut S| s.secret_draft_mut(&form_edit, default_edit).map(|d| &mut d.edit))
        .on_change(move |s: &mut S, _tx: &mut Tx| {
            if let Some(d) = s.secret_draft_mut(&form_change, default_change) {
                d.error = None;
            }
        })
        .on_key(move |s: &mut S, ev, tx| inline_key(s, &form_key, ev, tx))
        .on_submit(move |s: &mut S, tx: &mut Tx| submit_inline(s, &req_submit, tx));
    if !revealed {
        input = input.secure();
    }
    let input_el = input
        .build(&kit(p))
        .key(format!("secret-input-{}", req.form_id))
        .grow(1.0)
        .shrink()
        .min_w(0.0);

    let form_eye = req.form_id.clone();
    let default_eye = req.default_scope;
    let eye_label = if revealed {
        opencode_i18n::t!("ui.secret.hideValue")
    } else {
        opencode_i18n::t!("ui.secret.showValue")
    };
    let eye = row()
        .key("secret-eye")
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
            if let Some(d) = s.secret_draft_mut(&form_eye, default_eye) {
                d.revealed = !d.revealed;
            }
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
        .key("secret-input-box")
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
    let mut dismiss_btn = button(p, "secret-dismiss", opencode_i18n::t!("ui.secret.dismiss"), Variant::Ghost, None, !busy);
    if !busy {
        dismiss_btn = dismiss_btn.on_press(move |s: &mut S, tx: &mut Tx| dismiss_inline(s, &form_dismiss, tx));
    }

    let req_save = req.clone();
    let save_live = !busy && has_value;
    let mut save_btn = button(p, "secret-save", opencode_i18n::t!("ui.secret.save"), Variant::Submit, None, save_live);
    if save_live {
        save_btn = save_btn.on_press(move |s: &mut S, tx: &mut Tx| submit_inline(s, &req_save, tx));
    }

    let action_row = row()
        .key("secret-row")
        .w_full()
        .h(30.0)
        .center_y()
        .gap(6.0)
        .child(input_box)
        .child(dismiss_btn)
        .child(save_btn);

    col()
        .key(format!("secret-card-{call_id}"))
        .w_full()
        .max_w(CARD_W)
        .h(CARD_H)
        .px(12.0)
        .py(10.0)
        .justify_between()
        .gap(8.0)
        .radius(8.0)
        .fill(p.hover)
        .box_shadow(Pal::ring_in(p.border))
        .child(header)
        .child(action_row)
}

fn settled_card(p: &Pal, call_id: &str, status: &ToolStatus, info: &SecretInfo) -> El {
    let declined = *status == ToolStatus::Error;
    let waiting = matches!(status, ToolStatus::Pending | ToolStatus::Running);
    let status_text = if declined {
        opencode_i18n::t!("ui.secret.status.declined")
    } else if waiting {
        opencode_i18n::t!("ui.secret.status.waiting")
    } else if info.already_set {
        opencode_i18n::t!("ui.secret.status.alreadySet")
    } else {
        opencode_i18n::t!("ui.secret.status.saved")
    };

    let scope_pill = info.scope.map(|sc| {
        row()
            .key("secret-scope")
            .h(20.0)
            .px(7.0)
            .center_y()
            .radius(5.0)
            .fill(p.bg_base)
            .box_shadow(Pal::ring_in(p.border))
            .child(text(scope_label(sc)).font(SCOPE).color(p.muted))
    });

    let header = row()
        .key("secret-header")
        .w_full()
        .h(20.0)
        .center_y()
        .gap(8.0)
        .child(
            row()
                .key("secret-title")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .center_y()
                .gap(6.0)
                .child(icon(&ic::LOCK, 14.0).color(p.icon_muted))
                .child(text(info.name.clone()).key("secret-name").font(NAME).color(p.text))
                .children(info.reason.as_ref().map(|r| {
                    text(r.clone())
                        .key("secret-reason")
                        .font(REASON)
                        .color(p.muted)
                        .truncate()
                        .shrink()
                        .min_w(0.0)
                        .help(r.clone())
                })),
        )
        .child(spacer().min_w(0.0))
        .children(scope_pill);

    let status_row = row()
        .key("secret-settled")
        .w_full()
        .h(30.0)
        .px(9.0)
        .center_y()
        .gap(8.0)
        .radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(p.border))
        .child(
            row()
                .key("secret-settled-status")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .center_y()
                .gap(6.0)
                .child(icon(if declined { &ic::CLOSE } else { &ic::CHECK }, 14.0).color(p.icon_muted))
                .child(text(status_text).font(STATUS).color(p.muted).truncate()),
        )
        .children((!declined && !waiting).then(|| text("••••••••").key("secret-mask").font(MASK).color(p.faint)));

    col()
        .key(format!("secret-card-{call_id}"))
        .w_full()
        .max_w(CARD_W)
        .h(CARD_H)
        .px(12.0)
        .py(10.0)
        .justify_between()
        .gap(8.0)
        .radius(8.0)
        .fill(p.hover)
        .box_shadow(Pal::ring_in(p.border))
        .child(header)
        .child(status_row)
}

