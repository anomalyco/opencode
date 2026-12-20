//! Inline timeline card for the `request_secret` tool (`packages/session-ui/src/tools/secret.tsx`,
//! `secret.css`).
//!
//! Renders an interactive 78 pt masked input card while a matching `env-secret` form is pending in
//! the active session, and a settled / waiting / declined status card otherwise. Cancelled secret
//! tool errors render the declined card rather than a generic tool error box.

use opencode_kit::model::{ToolPayload, ToolStatus};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, TextStyle, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use crate::TimelineHost;
use crate::dock::secret::{
    PendingSecretForm, SecretFormSpec, render_secret_form_parts,
    secret_header_row, secret_reason_text,
};
use crate::palette::Pal;

const CARD_W: f32 = 480.0;
const CARD_H: f32 = 78.0;
const STATUS: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

/// Whether a failed `request_secret` call was cancelled by the user rather than an unexpected error
/// (`isCancelledSecretError`, `secret.tsx:27-32`).
pub fn is_cancelled_secret_error(metadata: &Value, error: Option<&str>) -> bool {
    metadata.get("cancelled").and_then(Value::as_bool) == Some(true)
        || error.is_some_and(|e| e.contains("nothing was saved"))
}

struct SecretInfo {
    name: String,
    reason: Option<String>,
    destination: Option<String>,
}

fn str_field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn parse_info(input: &Value, metadata: &Value) -> SecretInfo {
    let name = str_field(metadata, "name").or_else(|| str_field(input, "name")).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("SECRET").to_owned();
    let reason = str_field(input, "reason").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let destination = str_field(metadata, "destination")
        .or_else(|| str_field(&input["destination"], "file"))
        .or_else(|| str_field(&input["destination"], "command"))
        .map(str::to_owned);
    SecretInfo { name, reason, destination }
}

fn dismiss_inline<S: TimelineHost>(s: &mut S, form_id: &str, tx: &mut Tx) {
    if !s.secret_busy(form_id) {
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
pub fn view<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
    let (input, metadata) = (payload.input(), payload.metadata());
    let err = payload.summary().error().filter(|_| *status == ToolStatus::Error);
    if *status == ToolStatus::Error && !is_cancelled_secret_error(&metadata, err) {
        let call = crate::tools::Call::from_payload(id, "request_secret", status, payload);
        return with_prefixed_key("secret-err-", id, |k| col().key(k)).w_full().child(crate::tools::error::card(s, p, session, &call));
    }
    let info = parse_info(&input, &metadata);
    if !matches!(status, ToolStatus::Completed | ToolStatus::Error)
        && s.active_session_id() == Some(session)
        && let Some(req) = s.secret_form_pending(id, &info.name)
    {
        return pending_card(s, p, id, &req, info.reason.as_deref());
    }
    settled_card(p, id, status, &info)
}

fn pending_card<S: TimelineHost>(s: &S, p: &Pal, call_id: &str, req: &PendingSecretForm, fallback_reason: Option<&str>) -> El {
    let draft = s.secret_draft(&req.form_id);
    let error = draft.and_then(|d| d.error);
    let subtitle = error.or(req.reason.as_deref()).or(fallback_reason).map(|txt| (txt, error.is_some()));
    let (header, action_row) = render_secret_form_parts::<S>(
        p,
        SecretFormSpec {
            prefix: "secret",
            row_key: "secret-row",
            fixed_row_h: true,
            req,
            draft,
            busy: s.secret_busy(&req.form_id),
            subtitle,
            is_busy: S::secret_busy,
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
        opencode_i18n::t!("ui.secret.status.declined").to_owned()
    } else if waiting {
        opencode_i18n::t!("ui.secret.status.waiting").to_owned()
    } else if let Some(destination) = &info.destination {
        opencode_i18n::t!("ui.secret.status.savedTo", destination = destination)
    } else {
        opencode_i18n::t!("ui.secret.status.saved").to_owned()
    };
    let subtitle = info.reason.as_deref().map(|r| secret_reason_text(p, "secret-reason", r, false));
    let header = secret_header_row(p, "secret", &info.name, subtitle, None);
    let inner = row()
        .key("secret-settled-status")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .center_y()
        .gap(6.0)
        .child(icon(if declined { &ic::CLOSE } else { &ic::CHECK }, 14.0).color(p.icon_muted))
        .child(text(status_text.clone()).font(STATUS).color(p.muted).truncate().shrink().min_w(0.0).help(status_text));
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
        .child(inner);
    secret_card_frame(p, call_id, header, status_row)
}
