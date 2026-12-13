//! Only describe what the failed request proved. A failed response can follow a successful admission.

use opencode_kit::wire_error::{WireError, WireKind};

/// What an error says when it proves nothing about the prompt (a read that didn't parse, say).
pub const NO_RECEIPT: &str = "no delivery receipt";

pub fn words(error: &WireError) -> &'static str {
    // Something between the app and OpenCode answered (`opencode_kit::wire_error`): a captive
    // portal or a proxy. It isn't a refusal by OpenCode, so it never reads as one.
    match &error.kind {
        WireKind::Redirected { .. } => return "the network sent it to a sign-in page",
        WireKind::NotOpenCode { what, .. } if what.contains("text/html") => return "the network answered with a web page, not OpenCode",
        WireKind::NotOpenCode { .. } => return "the answer didn't come from OpenCode",
        _ => {}
    }
    if error.is_skill_load_error() {
        return "couldn't load a skill";
    }
    match error.status() {
        Some(401) => "sign in to OpenCode",
        Some(403) => "permission denied",
        Some(404) => "session not found",
        Some(408 | 504) => "server timed out",
        Some(409) => "the session rejected this message",
        Some(413) => "message is too large",
        Some(425 | 429 | 503) => "server is busy",
        Some(500..=599) => "server error",
        Some(400..=499) => "OpenCode rejected this message",
        _ => match &error.kind {
            WireKind::TimedOut => "server didn't answer in time",
            WireKind::Unreachable(_) => "can't reach OpenCode",
            WireKind::Dropped(_) => "connection interrupted",
            _ => NO_RECEIPT,
        },
    }
}

/// Display-time translation for canonical outbox failure/wait reasons stored in SQLite.
/// Unknown reasons (such as server-provided skill load messages) pass through unchanged.
pub fn localize(why: &str) -> &str {
    match why {
        "the network sent it to a sign-in page" => opencode_i18n::t!("rune.sendFailed.reason.signInPage"),
        "the network answered with a web page, not OpenCode" => opencode_i18n::t!("rune.sendFailed.reason.webPage"),
        "the answer didn't come from OpenCode" => opencode_i18n::t!("rune.sendFailed.reason.notOpenCode"),
        "couldn't load a skill" => opencode_i18n::t!("rune.sendFailed.reason.skillLoad"),
        "sign in to OpenCode" => opencode_i18n::t!("rune.sendFailed.reason.signIn"),
        "permission denied" => opencode_i18n::t!("rune.sendFailed.reason.permissionDenied"),
        "session not found" => opencode_i18n::t!("rune.sendFailed.reason.sessionNotFound"),
        "server timed out" => opencode_i18n::t!("rune.sendFailed.reason.serverTimedOut"),
        "the session rejected this message" => opencode_i18n::t!("rune.sendFailed.reason.sessionRejected"),
        "message is too large" => opencode_i18n::t!("rune.sendFailed.reason.tooLarge"),
        "server is busy" => opencode_i18n::t!("rune.sendFailed.reason.serverBusy"),
        "server error" => opencode_i18n::t!("rune.sendFailed.reason.serverError"),
        "OpenCode rejected this message" => opencode_i18n::t!("rune.sendFailed.reason.rejected"),
        "server didn't answer in time" => opencode_i18n::t!("rune.sendFailed.reason.noAnswerInTime"),
        "can't reach OpenCode" => opencode_i18n::t!("rune.sendFailed.reason.unreachable"),
        "connection interrupted" => opencode_i18n::t!("rune.sendFailed.reason.connectionInterrupted"),
        NO_RECEIPT => opencode_i18n::t!("rune.sendFailed.reason.noReceipt"),
        "waiting for connection" => opencode_i18n::t!("rune.sendFailed.reason.waitingConnection"),
        "Couldn't read its attachment" => opencode_i18n::t!("rune.sendFailed.reason.attachmentUnreadable"),
        "Ready to edit" => opencode_i18n::t!("rune.sendFailed.reason.readyToEdit"),
        _ => why,
    }
}
