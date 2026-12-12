//! Off-thread server requests and replies for the OpenCode Go onboarding dialog
//! (`GET /api/experimental/usage/limits` and headless OpenCode Console device sign-in).

use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::integration::{AttemptStatus, Authorization, MethodKind, location_query};
use serde_json::Value;

use crate::dialog::CONSOLE;
use crate::run::append_console_desktop_params;
use crate::ConnectReply;

use super::arm::{GoArm, has_arm_field};
use super::machine::{GoUsageInfo, GoWorkspace};

const USAGE_TIMEOUT: Duration = Duration::from_secs(15);

/// Outcome of `GET /api/experimental/usage/limits`.
#[derive(Clone, Debug, PartialEq)]
pub enum GoUsageOutcome {
    SignedOut,
    Loaded(GoUsageInfo),
    Error,
}

/// Result of polling Console OAuth status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsolePollStatus {
    Pending,
    Complete,
    Expired,
    Failed,
}

/// Off-thread server requests owned by Go onboarding (boxed inside [`crate::ConnectRequest::GoOnboarding`]).
#[derive(Clone, Debug)]
pub enum GoRequest {
    ReadUsage {
        session: u64,
        dir: Option<String>,
        silent_intro: bool,
    },
    ReadUsageLate {
        generation: u64,
        dir: Option<String>,
        scope: Option<String>,
    },
    LoadConsole {
        session: u64,
        sign_in_id: u64,
        dir: Option<String>,
    },
    StartConsoleOauth {
        session: u64,
        sign_in_id: u64,
        dir: Option<String>,
        method_id: String,
        window_id: String,
        desktop_return: bool,
        arm: Option<GoArm>,
    },
    PollConsoleOauth {
        session: u64,
        sign_in_id: u64,
        dir: Option<String>,
        attempt_id: String,
    },
    CancelConsoleOauth {
        dir: Option<String>,
        attempt_id: String,
    },
}

/// Async replies and timer ticks owned by Go onboarding (boxed inside [`crate::ConnectReply::GoOnboarding`]).
#[derive(Clone, Debug)]
pub enum GoReply {
    UsageRead {
        session: u64,
        silent_intro: bool,
        outcome: GoUsageOutcome,
    },
    UsageReadLate {
        generation: u64,
        dir: Option<String>,
        scope: Option<String>,
        outcome: GoUsageOutcome,
    },
    PollUsageTimer {
        session: u64,
        poll_gen: u64,
    },
    DeadlineTimer {
        session: u64,
        deadline_gen: u64,
    },
    SignInPollTimer {
        session: u64,
        sign_in_id: u64,
    },
    ConsoleLoaded {
        session: u64,
        sign_in_id: u64,
        method_id: Option<String>,
        has_arm_field: bool,
    },
    ConsoleOauthStarted {
        session: u64,
        sign_in_id: u64,
        result: Result<Authorization, String>,
    },
    ConsoleOauthPolled {
        session: u64,
        sign_in_id: u64,
        attempt_id: String,
        status: ConsolePollStatus,
    },
    BrowserOpened {
        session: u64,
        sign_in_id: u64,
        attempt_id: String,
        opened: bool,
    },
}

/// Executes a [`GoRequest`] off the UI thread against `srv`.
pub(crate) fn execute_request(srv: &Server, request: GoRequest) -> ConnectReply {
    let reply = match request {
        GoRequest::ReadUsage { session, dir, silent_intro } => {
            let outcome = fetch_usage_limits(srv, dir.as_deref());
            GoReply::UsageRead { session, silent_intro, outcome }
        }
        GoRequest::ReadUsageLate { generation, dir, scope } => {
            let outcome = fetch_usage_limits(srv, dir.as_deref());
            GoReply::UsageReadLate { generation, dir, scope, outcome }
        }
        GoRequest::LoadConsole { session, sign_in_id, dir } => {
            let (method_id, has_arm_field) = srv
                .integration(CONSOLE, dir.as_deref())
                .ok()
                .and_then(|i| i.connect_methods().into_iter().find(|m| m.kind == MethodKind::Oauth))
                .map(|m| (m.id, has_arm_field(&m.form)))
                .unwrap_or((None, false));
            GoReply::ConsoleLoaded { session, sign_in_id, method_id, has_arm_field }
        }
        GoRequest::StartConsoleOauth { session, sign_in_id, dir, method_id, window_id, desktop_return, arm } => {
            let answer = arm.map(|a| serde_json::json!({ "arm": a.as_str() }));
            let result = srv
                .oauth_connect(CONSOLE, dir.as_deref(), &method_id, answer.as_ref())
                .map(|mut auth| {
                    if desktop_return && !cfg!(target_arch = "wasm32") {
                        append_console_desktop_params(&mut auth.url, &window_id);
                    }
                    auth
                });
            GoReply::ConsoleOauthStarted { session, sign_in_id, result }
        }
        GoRequest::PollConsoleOauth { session, sign_in_id, dir, attempt_id } => {
            let status = match srv.oauth_status(CONSOLE, &attempt_id, dir.as_deref()) {
                Ok(AttemptStatus::Pending(_)) => ConsolePollStatus::Pending,
                Ok(AttemptStatus::Complete) => ConsolePollStatus::Complete,
                Ok(AttemptStatus::Expired) => ConsolePollStatus::Expired,
                Ok(AttemptStatus::Failed(m)) if m.contains("expired_token") => ConsolePollStatus::Expired,
                Ok(AttemptStatus::Failed(_)) | Err(_) => ConsolePollStatus::Failed,
            };
            GoReply::ConsoleOauthPolled { session, sign_in_id, attempt_id, status }
        }
        GoRequest::CancelConsoleOauth { dir, attempt_id } => {
            drop(srv.oauth_cancel(CONSOLE, &attempt_id, dir.as_deref()));
            return ConnectReply::None;
        }
    };
    ConnectReply::GoOnboarding(Box::new(reply))
}

fn fetch_usage_limits(srv: &Server, dir: Option<&str>) -> GoUsageOutcome {
    let path = format!("/api/experimental/usage/limits{}", location_query(dir));
    match srv.get_within(&path, USAGE_TIMEOUT) {
        Ok(val) => parse_usage_limits(val),
        Err(_) => GoUsageOutcome::Error,
    }
}

fn parse_usage_limits(val: Value) -> GoUsageOutcome {
    if val.is_null() {
        return GoUsageOutcome::SignedOut;
    }
    let Some(obj) = val.as_object() else {
        return GoUsageOutcome::Error;
    };
    if !obj.contains_key("workspace") && obj.get("data").is_some_and(Value::is_null) {
        return GoUsageOutcome::SignedOut;
    }
    let body = if obj.contains_key("workspace") {
        &val
    } else {
        obj.get("data").unwrap_or(&val)
    };
    let Some(ws) = body.get("workspace").and_then(Value::as_object) else {
        return GoUsageOutcome::Error;
    };
    let Some(id) = ws.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return GoUsageOutcome::Error;
    };
    let name = ws
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let go = opencode_ui::go_meter::parse_go_usage(body);
    GoUsageOutcome::Loaded(GoUsageInfo {
        workspace: GoWorkspace { id: id.to_owned(), name },
        go,
    })
}