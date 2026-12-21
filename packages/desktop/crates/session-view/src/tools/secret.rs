//! Inline timeline card for the `request_secret` tool (`packages/session-ui/src/tools/secret.tsx`,
//! `secret.css`, `opencode#68325`).
//!
//! Renders an interactive 78 pt masked input card while a matching `env-secret` form is pending in
//! the active session, and a settled / waiting / declined status card otherwise. Cancelled secret
//! tool errors render the declined card rather than a generic tool error box.

use opencode_kit::model::{EnvSecretScope, ToolPayload, ToolStatus};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, TextStyle, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use crate::TimelineHost;
use crate::dock::secret::{
    PendingSecretForm, SecretFormSpec, SecretLabels, render_secret_form_parts, scope_pill_box,
    secret_header_row, secret_reason_text,
};
use crate::palette::Pal;

const CARD_W: f32 = 480.0;
const CARD_H: f32 = 78.0;
const STATUS: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const MASK: TextStyle = TextStyle::new(11.0, 440.0).mono().lh(16.0).tracking(1.5);

/// Whether a failed `request_secret` call was cancelled by the user rather than an unexpected error
/// (`isCancelledSecretError`, `secret.tsx:27-32`).
pub fn is_cancelled_secret_error(metadata: &Value, error: Option<&str>) -> bool {
    metadata.get("cancelled").and_then(Value::as_bool) == Some(true)
        || error.is_some_and(|e| e.contains("was cancelled before a value was provided"))
}

struct SecretInfo {
    name: String,
    reason: Option<String>,
    scope: Option<EnvSecretScope>,
    already_set: bool,
}

fn str_field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn parse_info(input: &Value, metadata: &Value) -> SecretInfo {
    let name = str_field(metadata, "name").or_else(|| str_field(input, "name")).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("SECRET").to_owned();
    let reason = str_field(input, "reason").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let scope = str_field(metadata, "scope").or_else(|| str_field(input, "scope")).and_then(EnvSecretScope::parse);
    let already_set = str_field(metadata, "status") == Some("already_set");
    SecretInfo { name, reason, scope, already_set }
}

fn scope_label(scope: EnvSecretScope) -> &'static str {
    match scope {
        EnvSecretScope::Global => opencode_i18n::t!("ui.secret.scope.global"),
        EnvSecretScope::Project => opencode_i18n::t!("ui.secret.scope.project"),
    }
}

fn dismiss_inline<S: TimelineHost>(s: &mut S, form_id: &str, tx: &mut Tx) {
    if !s.secret_draft(form_id).is_some_and(|d| d.busy) {
        s.secret_dismiss(form_id, tx);
    }
}

fn secret_card_frame(p: &Pal, call_id: &str, header: El, bottom: El) -> El {
    with_prefixed_key("secret-card-", call_id, |k| col().key(k))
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
        .child(bottom)
}

/// Renders the `request_secret` tool row (`SecretRequestTool`).
#[inline]
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn view<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
    crate::dock::secret::split_bridge::tool_view(s, p, session, id, status, payload)
}

/// Renders the `request_secret` tool row (`SecretRequestTool`).
#[inline]
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub fn view<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
    view_impl(s, p, session, id, status, payload)
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(crate) fn view_impl<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
    let (input, metadata) = (payload.input(), payload.metadata());
    let err = payload.summary().error().filter(|_| *status == ToolStatus::Error);
    if *status == ToolStatus::Error && !is_cancelled_secret_error(&metadata, err) {
        let call = crate::tools::Call::from_payload(id, "request_secret", status, payload);
        return with_prefixed_key("secret-err-", id, |k| col().key(k)).w_full().child(crate::tools::error::card(s, p, session, &call));
    }
    let info = parse_info(&input, &metadata);
    if !matches!(status, ToolStatus::Completed | ToolStatus::Error)
        && let Some(req) = s.secret_form_pending(id, &info.name)
    {
        return pending_card(s, p, id, &req, info.reason.as_deref());
    }
    settled_card(p, id, status, &info)
}

fn pending_card<S: TimelineHost>(s: &S, p: &Pal, call_id: &str, req: &PendingSecretForm, fallback_reason: Option<&str>) -> El {
    let draft = s.secret_draft(&req.form_id);
    let scope = draft.map_or(req.default_scope, |d| d.scope);
    let error = draft.and_then(|d| d.error.as_deref());
    let subtitle = error.or(req.reason.as_deref()).or(fallback_reason).map(|txt| (txt, error.is_some()));
    let (header, action_row) = render_secret_form_parts::<S>(
        p,
        SecretFormSpec {
            prefix: "secret",
            row_key: "secret-row",
            fixed_row_h: true,
            req,
            draft,
            busy: draft.is_some_and(|d| d.busy),
            subtitle,
            labels: SecretLabels {
                scope: scope_label(scope),
                scope_tip: None,
                placeholder: opencode_i18n::t!("ui.secret.placeholder"),
                show: opencode_i18n::t!("ui.secret.showValue"),
                hide: opencode_i18n::t!("ui.secret.hideValue"),
                dismiss: opencode_i18n::t!("ui.secret.dismiss"),
                save: opencode_i18n::t!("ui.secret.save"),
                empty_err: opencode_i18n::t!("ui.secret.emptyError"),
            },
            is_busy: |_, _| false,
            mut_draft: S::secret_draft_mut,
            on_dismiss: dismiss_inline::<S>,
            on_save: S::secret_save,
            guard: None,
        },
    );
    secret_card_frame(p, call_id, header, action_row)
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
    let scope_pill = info.scope.map(|sc| scope_pill_box(p, "secret-scope", scope_label(sc)));
    let subtitle = info.reason.as_deref().map(|r| secret_reason_text(p, "secret-reason", r, false));
    let header = secret_header_row(p, "secret", &info.name, subtitle, scope_pill);
    let inner = row()
        .key("secret-settled-status")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .center_y()
        .gap(6.0)
        .child(icon(if declined { &ic::CLOSE } else { &ic::CHECK }, 14.0).color(p.icon_muted))
        .child(text(status_text).font(STATUS).color(p.muted).truncate());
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
        .child(inner)
        .children((!declined && !waiting).then(|| text("••••••••").key("secret-mask").font(MASK).color(p.faint)));
    secret_card_frame(p, call_id, header, status_row)
}
