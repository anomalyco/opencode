//! The connect dialog's effects against the server (Desktop's `providers/connect/controller.ts`):
//! each request runs as a [`ConnectJob`] and its answer comes back as a [`ConnectReply`] applied
//! via [`apply_reply`]. A window that can't write answers a write with the read-only message
//! instead.

use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::integration::{AttemptStatus, Method, MethodKind};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::machine::Attempt;
use serde_json::Value;

use crate::catalog::{self, CatalogRead, SyncAfter};
use crate::custom::CreateRequest;
use crate::dialog::{CLAUDE, CLAUDE_CHECK_TIMEOUT_S, CONSOLE, Effect, Event, Snapshot};
use crate::machine::{Catalog, Effect as SignIn, Event as Answer, Outcome, Signin};
use crate::picker_reads::{self, PickerList, PickerRead};
use crate::ConnectHost;

/// How long the Console's workspace providers may take to show after a sign-in.
const CONSOLE_SETTLE_TRIES: u32 = 20;

/// A background server request, timer, or next-poll deferred reply scheduled by the host.
#[derive(Clone, Debug)]
pub enum ConnectJob {
    /// Run `request` against the live [`Server`] after `delay` (`Duration::ZERO` for immediate),
    /// then deliver the resulting [`ConnectReply`] via [`apply_reply`].
    Server { delay: Duration, request: ConnectRequest },
    /// Wait `delay` (without hitting the server) and deliver `reply` via [`apply_reply`].
    Timer { delay: Duration, reply: ConnectReply },
    /// Deliver `reply` on the next UI poll (e.g. a read-only write refusal or browser-open ack).
    Defer { reply: ConnectReply },
}

/// Boxed payload for [`ConnectRequest::StartSignIn`].
#[derive(Clone, Debug)]
pub struct StartSignInRequest {
    pub session: u32,
    pub provider: String,
    pub dir: Option<String>,
    pub attempt: u32,
    pub method_id: String,
    pub kind: MethodKind,
    pub answer: Option<Value>,
    pub window_id: String,
    pub desktop_return: bool,
}

/// Boxed payload for [`ConnectRequest::PollSignIn`].
#[derive(Clone, Debug)]
pub struct PollSignInRequest {
    pub session: u32,
    pub provider: String,
    pub dir: Option<String>,
    pub attempt: u32,
    pub signin: Signin,
}

/// Boxed payload for [`ConnectRequest::PasteOauth`].
#[derive(Clone, Debug)]
pub struct PasteOauthRequest {
    pub session: u32,
    pub provider: String,
    pub dir: Option<String>,
    pub attempt: u32,
    pub attempt_id: String,
    pub value: String,
}

/// Boxed payload for [`ConnectRequest::SubmitEntry`].
#[derive(Clone, Debug)]
pub struct SubmitEntryRequest {
    pub session: u32,
    pub provider: String,
    pub dir: Option<String>,
    pub attempt: u32,
    pub signin: Signin,
    pub value: String,
    pub answer: Option<Value>,
}

/// Boxed payload for [`ConnectRequest::AccountActivate`] and [`ConnectRequest::AccountRemove`].
#[derive(Clone, Debug)]
pub struct AccountOpRequest {
    pub session: u32,
    pub attempt: u32,
    pub dir: Option<String>,
    pub provider_name: String,
    pub account_label: String,
    pub account: String,
    pub last: bool,
}

/// Off-thread server work executed by [`execute_request`].
#[derive(Clone, Debug)]
pub enum ConnectRequest {
    SyncCatalogs {
        dir: Option<String>,
        after: SyncAfter,
    },
    PickerRead {
        generation: Attempt,
        list: PickerList,
        dir: Option<String>,
        read: PickerRead,
    },
    LoadIntegration {
        session: u32,
        provider: String,
        dir: Option<String>,
        attempt: u32,
    },
    StartSignIn(Box<StartSignInRequest>),
    PollSignIn(Box<PollSignInRequest>),
    PasteOauth(Box<PasteOauthRequest>),
    CancelSignIn {
        provider: String,
        dir: Option<String>,
        command: bool,
        attempt_id: String,
    },
    SubmitEntry(Box<SubmitEntryRequest>),
    CreateCustomProvider(Box<CreateRequest>),
    AccountActivate(Box<AccountOpRequest>),
    AccountRemove(Box<AccountOpRequest>),
    AccountRename {
        dir: Option<String>,
        credential: String,
        label: String,
    },
    CredentialRemove {
        account: String,
    },
}

/// Boxed payload for [`ConnectReply::DialogResult`].
#[derive(Clone, Debug)]
pub struct DialogResultReply {
    pub session: u32,
    pub provider: String,
    pub event: Answer,
    pub catalog: Option<Snapshot>,
}

/// Boxed payload for [`ConnectReply::AccountActivated`] and [`ConnectReply::AccountRemoved`].
#[derive(Clone, Debug)]
pub struct AccountOpReply {
    pub session: u32,
    pub attempt: u32,
    pub dir: Option<String>,
    pub provider_name: String,
    pub account_label: String,
    pub last: bool,
    pub result: Result<(), String>,
}

/// Result of a [`ConnectRequest`] or timer, applied on the UI thread by [`apply_reply`].
// `CatalogsSynced` keeps `CatalogRead` inline because external callers construct it directly.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum ConnectReply {
    CatalogsSynced {
        dir: Option<String>,
        read: CatalogRead,
        after: SyncAfter,
    },
    PickerRead {
        generation: Attempt,
        list: PickerList,
        dir: Option<String>,
        read: PickerRead,
        value: Option<Value>,
        client_error: bool,
    },
    DialogResult(Box<DialogResultReply>),
    AccountActivated(Box<AccountOpReply>),
    AccountRemoved(Box<AccountOpReply>),
    AccountRenamed {
        dir: Option<String>,
        result: Result<(), String>,
    },
    ClaudeTimedOut { session: u32, check: u32 },
    CustomCreated { session: u32, attempt: u32, result: Result<(), Box<str>> },
    CustomTimedOut { session: u32, attempt: u32 },
    RetryConsoleRefresh {
        dir: Option<String>,
        provider: String,
        session: u32,
        attempt: u32,
        tries: u32,
    },
    None,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<ConnectRequest>() <= 104);
    assert!(std::mem::size_of::<ConnectReply>() <= 368);
};

pub(crate) fn read_only() -> String {
    opencode_i18n::t!("rune.jobs.readOnly").to_owned()
}

fn dialog_result(session: u32, provider: String, event: Answer) -> ConnectReply {
    ConnectReply::DialogResult(Box::new(DialogResultReply { session, provider, event, catalog: None }))
}

fn defer_dialog(host: &mut dyn ConnectHost, server: &ServerKey, session: u32, provider: String, event: Answer) {
    host.spawn_job_on(server, ConnectJob::Defer { reply: dialog_result(session, provider, event) });
}

fn spawn_server_on(host: &mut dyn ConnectHost, server: &ServerKey, request: ConnectRequest) {
    host.spawn_job_on(server, ConnectJob::Server { delay: Duration::ZERO, request });
}

fn dialog_matches(host: &dyn ConnectHost, reply_server: &ServerKey) -> bool {
    host.connect().dialog().is_some_and(|o| host.same_peer_key(&o.server, reply_server))
}

/// Executes Frame-0 catalog and picker read requests without referencing dialog sign-in code.
/// Returns `Err(request)` for dialog and credential requests handled by [`execute_request`].
pub async fn execute_catalog_request(srv: &Server, request: ConnectRequest) -> Result<ConnectReply, ConnectRequest> {
    match request {
        ConnectRequest::SyncCatalogs { dir, after } => {
            let read = catalog::fetch_read(srv, dir.as_deref()).await;
            Ok(ConnectReply::CatalogsSynced { dir, read, after })
        }
        ConnectRequest::PickerRead { generation, list, dir, read } => Ok(picker_reads::execute(srv, generation, list, dir, read).await),
        other => Err(other),
    }
}

/// Applies Frame-0 catalog and picker replies without referencing dialog transition code.
/// Returns `Some(reply)` when [`apply_reply_on`] is needed for an open dialog or account mutation.
pub fn apply_catalog_reply_on(host: &mut dyn ConnectHost, reply_server: &ServerKey, reply: ConnectReply, tx: &mut Tx) -> Option<ConnectReply> {
    match reply {
        ConnectReply::PickerRead { generation, list, dir, read, value, client_error } => {
            picker_reads::apply(host, picker_reads::PickerReadReply { generation, list, dir, read, value, client_error }, tx);
            None
        }
        ConnectReply::CatalogsSynced { dir, read, after } if matches!(after, SyncAfter::None) || !dialog_matches(host, reply_server) => {
            let _ = catalog::apply_read(host, reply_server, dir.as_deref(), read, tx);
            None
        }
        ConnectReply::None => None,
        other => Some(other),
    }
}

/// Executes a [`ConnectRequest`] off the UI thread against the live [`Server`].
pub async fn execute_request(srv: &Server, request: ConnectRequest) -> ConnectReply {
    match request {
        ConnectRequest::SyncCatalogs { dir, after } => {
            let read = catalog::fetch_read(srv, dir.as_deref()).await;
            ConnectReply::CatalogsSynced { dir, read, after }
        }
        ConnectRequest::PickerRead { generation, list, dir, read } => picker_reads::execute(srv, generation, list, dir, read).await,
        ConnectRequest::LoadIntegration { session, provider, dir, attempt } => {
            let catalog = match srv.integration(&provider, dir.as_deref()).await {
                Ok(i) => Catalog { methods: i.connect_methods(), integration: Some(i) },
                // One the server can't describe can still take an API key.
                Err(_) => Catalog { integration: None, methods: vec![key_method()] },
            };
            dialog_result(session, provider, Answer::Loaded { attempt, catalog, manual: false })
        }
        ConnectRequest::StartSignIn(req) => {
            let StartSignInRequest { session, provider, dir, attempt, method_id, kind, answer, window_id, desktop_return } = *req;
            let console = provider == CONSOLE;
            let result = match kind {
                MethodKind::Command => srv.command_connect(&provider, dir.as_deref(), &method_id).await.map(|id| Answer::CommandStarted { attempt, id }),
                MethodKind::External => srv.connect_external(&provider, dir.as_deref(), &method_id, answer.as_ref()).await.map(|()| Answer::ExternalSaved { attempt }),
                _ => srv.oauth_connect(&provider, dir.as_deref(), &method_id, answer.as_ref()).await.map(|mut auth| {
                    // Only ask Console to redirect back via `opencode://console/authorized` on
                    // native builds that actually register the `opencode` URL scheme (not
                    // dev/beta/local/wasm32, where `opencode://` would hijack into another app).
                    if console && desktop_return && !cfg!(target_arch = "wasm32") {
                        append_console_desktop_params(&mut auth.url, &window_id);
                    }
                    Answer::OauthStarted { attempt, auth }
                }),
            };
            dialog_result(session, provider, result.unwrap_or_else(|e| start_failed_event(attempt, console, kind, e)))
        }
        ConnectRequest::PollSignIn(req) => {
            let PollSignInRequest { session, provider, dir, attempt, signin } = *req;
            let outcome = poll(srv, &provider, dir.as_deref(), &signin, provider == CONSOLE).await;
            dialog_result(session, provider, Answer::Polled { attempt, outcome })
        }
        ConnectRequest::PasteOauth(req) => {
            let PasteOauthRequest { session, provider, dir, attempt, attempt_id, value } = *req;
            let result = srv.oauth_complete(&provider, &attempt_id, dir.as_deref(), &value).await;
            dialog_result(session, provider, Answer::PasteResult { attempt, result })
        }
        ConnectRequest::CancelSignIn { provider, dir, command, attempt_id } => {
            if command {
                drop(srv.command_cancel(&provider, &attempt_id, dir.as_deref()).await);
            } else {
                drop(srv.oauth_cancel(&provider, &attempt_id, dir.as_deref()).await);
            }
            ConnectReply::None
        }
        ConnectRequest::SubmitEntry(req) => {
            let SubmitEntryRequest { session, provider, dir, attempt, signin, value, answer } = *req;
            let code = matches!(signin, Signin::Code { .. });
            let result = match &signin {
                Signin::Code { auth, .. } => srv.oauth_complete(&provider, &auth.attempt, dir.as_deref(), &value).await,
                _ => srv.connect_key(&provider, dir.as_deref(), &value, answer.as_ref()).await,
            };
            dialog_result(session, provider, submit_result_event(attempt, code, result))
        }
        ConnectRequest::AccountActivate(req) => {
            let AccountOpRequest { session, attempt, dir, provider_name, account_label, account, .. } = *req;
            let result = srv.credential_activate(&account).await;
            ConnectReply::AccountActivated(Box::new(AccountOpReply { session, attempt, dir, provider_name, account_label, last: false, result }))
        }
        ConnectRequest::AccountRemove(req) => {
            let AccountOpRequest { session, attempt, dir, provider_name, account_label, account, last } = *req;
            let result = srv.credential_remove(&account).await;
            ConnectReply::AccountRemoved(Box::new(AccountOpReply { session, attempt, dir, provider_name, account_label, last, result }))
        }
        ConnectRequest::AccountRename { dir, credential, label } => {
            let result = srv.credential_rename(&credential, &label).await;
            ConnectReply::AccountRenamed { dir, result }
        }
        ConnectRequest::CreateCustomProvider(req) => {
            let result = srv.create_custom_provider(req.dir.as_deref(), &req.input).await.map_err(String::into_boxed_str);
            ConnectReply::CustomCreated { session: req.session, attempt: req.attempt, result }
        }
        ConnectRequest::CredentialRemove { account } => {
            drop(srv.credential_remove(&account).await);
            ConnectReply::None
        }
    }
}

/// Applies a completed [`ConnectReply`] back onto `host` on the UI thread for the active server.
pub fn apply_reply(host: &mut dyn ConnectHost, reply: ConnectReply, tx: &mut Tx) {
    let server = host.server_key();
    apply_reply_on(host, &server, reply, tx);
}

/// Applies a completed [`ConnectReply`] back onto `host` on the UI thread for `reply_server`.
pub fn apply_reply_on(host: &mut dyn ConnectHost, reply_server: &ServerKey, reply: ConnectReply, tx: &mut Tx) {
    match reply {
        ConnectReply::CatalogsSynced { dir, read, after } => {
            let ok = catalog::apply_read(host, reply_server, dir.as_deref(), read, tx);
            if !dialog_matches(host, reply_server) { return; }
            match after {
                SyncAfter::None => {}
                SyncAfter::AccountSettled { session, attempt } => {
                    if dir.is_none() && ok {
                        picker_reads::invalidate_non_default(host);
                    }
                    crate::connect_event(host, Event::AccountSettled { session, attempt }, tx);
                }
                SyncAfter::ClaudeConfirm { session, check } => {
                    let problem = crate::accounts_of(host, CLAUDE).problem;
                    if dir.is_none() && ok && !problem {
                        picker_reads::invalidate_non_default(host);
                    }
                    let has_models = crate::has_models(host, CLAUDE);
                    crate::connect_event(host, Event::ClaudeConfirmed { session, check, problem, has_models }, tx);
                }
                SyncAfter::RefreshConnection { dir, provider, session, attempt, tries } => {
                    finish_refresh_connection(host, reply_server, dir, provider, session, attempt, tries, ok, tx);
                }
            }
        }
        ConnectReply::PickerRead { generation, list, dir, read, value, client_error } => {
            picker_reads::apply(
                host,
                picker_reads::PickerReadReply { generation, list, dir, read, value, client_error },
                tx,
            );
        }
        ConnectReply::DialogResult(reply) => {
            if !dialog_matches(host, reply_server) { return; }
            let DialogResultReply { session, provider, event, catalog } = *reply;
            crate::connect_event(host, Event::Result { session, provider, event, catalog }, tx);
        }
        ConnectReply::AccountActivated(reply) => {
            let AccountOpReply { session, attempt, dir, provider_name, account_label, result, .. } = *reply;
            match result {
                Ok(()) => host.toast_succeed(
                    opencode_i18n::t!("settings.providers.account.switched.title", provider = provider_name),
                    opencode_i18n::t!("settings.providers.account.switched.description", account = account_label),
                ),
                Err(e) => host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), e),
            }
            settle_account(host, reply_server, dir, session, attempt);
        }
        ConnectReply::AccountRemoved(reply) => {
            let AccountOpReply { session, attempt, dir, provider_name, account_label, last, result } = *reply;
            match result {
                Ok(()) if last => host.toast_succeed(
                    opencode_i18n::t!("provider.disconnect.toast.disconnected.title", provider = provider_name),
                    opencode_i18n::t!("provider.disconnect.toast.disconnected.description", provider = provider_name),
                ),
                Ok(()) => host.toast_succeed(
                    opencode_i18n::t!("settings.providers.account.removed.title", account = account_label),
                    opencode_i18n::t!("settings.providers.account.removed.description", provider = provider_name),
                ),
                Err(e) => host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), e),
            }
            settle_account(host, reply_server, dir, session, attempt);
        }
        ConnectReply::AccountRenamed { dir, result } => {
            if let Err(e) = result {
                host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), e);
            }
            catalog::sync_catalogs_on(host, reply_server, dir);
        }
        ConnectReply::ClaudeTimedOut { session, check } if dialog_matches(host, reply_server) => {
            crate::connect_event(host, Event::ClaudeTimedOut { session, check }, tx);
        }
        ConnectReply::CustomCreated { session, attempt, result } if dialog_matches(host, reply_server) => {
            crate::connect_event(host, Event::CustomSaveResult { session, attempt, result: result.map_err(String::from) }, tx);
        }
        ConnectReply::CustomCreated { result: Ok(()), .. } => catalog::sync_catalogs_on(host, reply_server, None),
        ConnectReply::CustomTimedOut { session, attempt } if dialog_matches(host, reply_server) => {
            crate::connect_event(host, Event::CustomTimedOut { session, attempt }, tx);
        }
        ConnectReply::ClaudeTimedOut { .. } | ConnectReply::CustomCreated { .. } | ConnectReply::CustomTimedOut { .. } => {}
        ConnectReply::RetryConsoleRefresh { dir, provider, session, attempt, tries } => {
            if dialog_matches(host, reply_server) {
                refresh_connection(host, reply_server, dir, provider, session, attempt, Some(tries));
            }
        }
        ConnectReply::None => {}
    }
}

pub(crate) fn run_effect(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<&str>, effect: Effect, scope: Option<&str>, tx: &mut Tx) {
    match effect {
        Effect::Connect { session, provider, effect } => run_sign_in(host, server, dir, session, provider, *effect, tx),
        Effect::AccountActivate { session, attempt, provider, account } => {
            run_account_op(host, server, dir, session, attempt, &provider, account, None);
        }
        Effect::AccountRemove { session, attempt, provider, account, last } => {
            run_account_op(host, server, dir, session, attempt, &provider, account, Some(last));
        }
        Effect::ClaudeReplace(ids) => {
            if !host.can_write() { return; }
            for account in ids {
                spawn_server_on(host, server, ConnectRequest::CredentialRemove { account });
            }
        }
        Effect::ClaudeTimer { session, check } => {
            host.spawn_job_on(server, ConnectJob::Timer {
                delay: Duration::from_secs_f64(CLAUDE_CHECK_TIMEOUT_S),
                reply: ConnectReply::ClaudeTimedOut { session, check },
            });
        }
        Effect::ClaudeConfirm { session, check } => {
            catalog::sync_catalogs_with_on(host, server, dir.map(str::to_owned), SyncAfter::ClaudeConfirm { session, check });
        }
        Effect::CustomSave { session, attempt, .. } if !host.can_write() => {
            host.spawn_job_on(server, ConnectJob::Defer { reply: ConnectReply::CustomCreated { session, attempt, result: Err(read_only().into_boxed_str()) } });
        }
        Effect::CustomSave { session, attempt, input } => {
            spawn_server_on(host, server, ConnectRequest::CreateCustomProvider(Box::new(CreateRequest { session, attempt, dir: dir.map(str::to_owned), input: *input })));
        }
        Effect::CustomTimer { session, attempt } => host.spawn_job_on(server, ConnectJob::Timer { delay: Duration::from_millis(crate::custom::MODELS_TIMEOUT_MS), reply: ConnectReply::CustomTimedOut { session, attempt } }),
        Effect::Sync => {
            if dir.is_none() { picker_reads::invalidate_non_default(host); }
            catalog::sync_catalogs_on(host, server, dir.map(str::to_owned));
        }
        Effect::Reveal(provider) => {
            let keys: Vec<String> = crate::connection_models(host, &provider).into_iter().map(|m| m.key.into_string()).collect();
            host.reveal_models(&keys);
        }
        Effect::Connected(_) => {}
        Effect::Toast(provider) => {
            let name = crate::provider_name(host, &provider);
            let description = if crate::connection_models(host, &provider).is_empty() {
                String::new()
            } else {
                opencode_i18n::t!("provider.connect.toast.connected.description", provider = name)
            };
            host.toast_succeed(
                opencode_i18n::t!("provider.connect.toast.connected.title", provider = name),
                description,
            );
        }
        Effect::Apply { key, variant } => host.apply_connected_model_on(server, &key, variant.as_deref(), scope, tx),
        Effect::Close => crate::close(host, tx),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_account_op(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<&str>, session: u32, attempt: u32, provider: &str, account: String, remove: Option<bool>) {
    let provider_name = crate::provider_name(host, provider);
    let account_label = account_label(host, provider, &account);
    let (dir, last) = (dir.map(str::to_owned), remove.unwrap_or(false));
    if !host.can_write() {
        let op = Box::new(AccountOpReply { session, attempt, dir, provider_name, account_label, last, result: Err(read_only()) });
        let reply = if remove.is_some() { ConnectReply::AccountRemoved(op) } else { ConnectReply::AccountActivated(op) };
        host.spawn_job_on(server, ConnectJob::Defer { reply });
        return;
    }
    let op = Box::new(AccountOpRequest { session, attempt, dir, provider_name, account_label, account, last });
    let req = if remove.is_some() { ConnectRequest::AccountRemove(op) } else { ConnectRequest::AccountActivate(op) };
    spawn_server_on(host, server, req);
}

/// Activates a stored credential outside an open Connect dialog (`opencode#66848`).
pub(crate) fn activate_account(host: &mut dyn ConnectHost, provider_name: &str, account_id: &str, account_label: &str) {
    if !host.can_write() {
        host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), read_only());
        return;
    }
    let server = host.server_key();
    let dir = host.agent_directory().filter(|d| !d.is_empty());
    spawn_server_on(
        host,
        &server,
        ConnectRequest::AccountActivate(Box::new(AccountOpRequest {
            session: 0, attempt: 0, dir, provider_name: provider_name.to_owned(),
            account_label: account_label.to_owned(), account: account_id.to_owned(), last: false,
        })),
    );
}

fn settle_account(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<String>, session: u32, attempt: u32) {
    let after = if session == 0 || !dialog_matches(host, server) {
        SyncAfter::None
    } else {
        SyncAfter::AccountSettled { session, attempt }
    };
    catalog::sync_catalogs_with_on(host, server, dir, after);
}

fn run_sign_in(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<&str>, session: u32, provider: String, effect: SignIn, tx: &mut Tx) {
    let (dir, console) = (dir.map(str::to_owned), provider == CONSOLE);
    match effect {
        SignIn::Load { attempt } => spawn_server_on(host, server, ConnectRequest::LoadIntegration { session, provider, dir, attempt }),
        SignIn::Start { attempt, method, answer } => {
            let (answer, method_id, kind) = (answer.map(Value::Object), method.id.unwrap_or_default(), method.kind);
            if !host.can_write() {
                defer_dialog(host, server, session, provider, start_failed_event(attempt, console, kind, read_only()));
                return;
            }
            let (window_id, desktop_return) = (host.window_id().to_owned(), host.console_desktop_return());
            spawn_server_on(host, server, ConnectRequest::StartSignIn(Box::new(StartSignInRequest { session, provider, dir, attempt, method_id, kind, answer, window_id, desktop_return })));
        }
        SignIn::OpenBrowser { attempt_id, url } => {
            let opened = !host.is_headless() && host.open_external(&url, tx);
            defer_dialog(host, server, session, provider, Answer::BrowserOpened { attempt_id, opened });
        }
        SignIn::FormOpenBrowser { attempt, browser, url } => {
            let opened = !host.is_headless() && host.open_external(&url, tx);
            defer_dialog(host, server, session, provider, Answer::FormBrowserOpened { attempt, browser, opened });
        }
        SignIn::Poll { attempt, signin, delay } => {
            let every = if matches!(signin, Signin::Command { .. }) || console { 0.5 } else { 1.0 };
            host.spawn_job_on(server, ConnectJob::Server {
                delay: Duration::from_secs_f64(if delay { every } else { 0.0 }),
                request: ConnectRequest::PollSignIn(Box::new(PollSignInRequest { session, provider, dir, attempt, signin })),
            });
        }
        SignIn::PollStop | SignIn::Complete { .. } => {}
        SignIn::Paste { attempt, attempt_id, value } => {
            if !host.can_write() {
                defer_dialog(host, server, session, provider, Answer::PasteResult { attempt, result: Err(read_only()) });
                return;
            }
            spawn_server_on(host, server, ConnectRequest::PasteOauth(Box::new(PasteOauthRequest { session, provider, dir, attempt, attempt_id, value })));
        }
        SignIn::Cancel { command, attempt_id } => {
            if host.can_write() {
                spawn_server_on(host, server, ConnectRequest::CancelSignIn { provider, dir, command, attempt_id });
            }
        }
        SignIn::Submit { attempt, signin, value, answer } => {
            let (code, answer) = (matches!(signin, Signin::Code { .. }), answer.map(Value::Object));
            if !host.can_write() {
                defer_dialog(host, server, session, provider, submit_result_event(attempt, code, Err(read_only())));
                return;
            }
            spawn_server_on(host, server, ConnectRequest::SubmitEntry(Box::new(SubmitEntryRequest { session, provider, dir, attempt, signin, value, answer })));
        }
        SignIn::Refresh { attempt, method } => {
            let wait = console && method.kind != MethodKind::Key;
            refresh_connection(host, server, dir, provider, session, attempt, wait.then_some(CONSOLE_SETTLE_TRIES));
        }
        SignIn::Sync => catalog::sync_catalogs_on(host, server, dir),
    }
}

/// Reads the catalogs after a sign-in. The Console's credential can land after its grant, so its
/// refresh (`tries`) reads again until the credential shows or the tries run out.
fn refresh_connection(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<String>, provider: String, session: u32, attempt: u32, tries: Option<u32>) {
    catalog::sync_catalogs_with_on(host, server, dir.clone(), SyncAfter::RefreshConnection { dir, provider, session, attempt, tries });
}

#[allow(clippy::too_many_arguments)]
fn finish_refresh_connection(
    host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<String>, provider: String,
    session: u32, attempt: u32, tries: Option<u32>, ok: bool, tx: &mut Tx,
) {
    if provider == CONSOLE && !ok {
        let error = opencode_i18n::t!("provider.connect.console.refreshFailed").into();
        crate::connect_event(host, Event::Result { session, provider, event: Answer::RefreshFailed { attempt, error }, catalog: None }, tx);
        return;
    }
    if let Some(n) = tries.filter(|n| *n > 0) && !console_loaded(host, server, dir.as_deref()) {
        host.spawn_job_on(server, ConnectJob::Timer {
            delay: Duration::from_millis(500),
            reply: ConnectReply::RetryConsoleRefresh { dir, provider, session, attempt, tries: n - 1 },
        });
        return;
    }
    if dir.is_none() && ok {
        picker_reads::invalidate_non_default(host);
    }
    let catalog = Snapshot {
        pending: tries == Some(0) && !console_loaded(host, server, dir.as_deref()),
        has_models: crate::has_models(host, &provider),
        sign_in_model: (provider != CONSOLE).then(|| sign_in_model(host, &provider)).flatten(),
    };
    crate::connect_event(host, Event::Result { session, provider, event: Answer::RefreshSucceeded { attempt }, catalog: Some(catalog) }, tx);
}

/// Providers whose first catalog model + recommended variant are auto-selected right after sign-in.
const SIGN_IN_DEFAULT_PROVIDERS: &[(&str, &str)] = &[("google-ai-plan", "high")];

fn sign_in_model(host: &dyn ConnectHost, provider: &str) -> Option<crate::dialog::ModelChoice> {
    let &(_, preset_variant) = SIGN_IN_DEFAULT_PROVIDERS.iter().find(|&&(p, _)| p == provider)?;
    let model = crate::steps::connection_groups(host, provider)
        .into_iter()
        .flat_map(|(_, models)| models)
        .find(|m| m.provider() == provider)?;
    let variant = model.variants.iter().any(|v| v == preset_variant).then(|| preset_variant.to_owned());
    Some(crate::dialog::ModelChoice { key: model.key.into_string(), variant })
}

/// Whether the catalog sync that just landed (integrations, providers and models read together
/// after the sign-in) shows OpenCode with an active credential, as the TUI continues after its
/// one re-sync (`connected`, `packages/tui/src/component/dialog-integration.tsx`). A workspace may
/// add no providers and, unfunded, no paid models, so neither is a signal.
fn console_loaded(host: &dyn ConnectHost, server: &ServerKey, dir: Option<&str>) -> bool {
    host.catalogs()
        .integrations_matching(server, dir, |a, b| host.same_peer_key(a, b))
        .and_then(|list| list.iter().find(|i| i.id == CONSOLE))
        .and_then(|i| i.accounts().first().copied())
        .is_some_and(|c| c.status.is_none())
}

fn account_label(host: &dyn ConnectHost, provider: &str, account: &str) -> String {
    catalog::dialog_integration_of(host, provider)
        .and_then(|i| i.connections.iter().find(|c| c.id == account).map(|c| c.label.clone()))
        .unwrap_or_else(|| account.to_owned())
}

fn start_failed_event(attempt: u32, console: bool, kind: MethodKind, error: String) -> Answer {
    Answer::StartFailed {
        attempt,
        error: if console && kind == MethodKind::Oauth {
            opencode_i18n::t!("provider.connect.console.startFailed").into()
        } else {
            error
        },
    }
}

fn submit_result_event(attempt: u32, code: bool, result: Result<(), String>) -> Answer {
    match result {
        Ok(()) => Answer::SubmitSucceeded { attempt },
        Err(e) if e.is_empty() && code => Answer::SubmitFailed { attempt, error: opencode_i18n::t!("provider.connect.oauth.code.invalid").into() },
        Err(error) => Answer::SubmitFailed { attempt, error },
    }
}

fn key_method() -> Method {
    Method {
        kind: MethodKind::Key,
        id: None,
        label: Some(opencode_i18n::t!("provider.connect.method.apiKey").into()),
        form: vec![],
    }
}

/// Sets `client_id=opencode-desktop` (and `return_window` when set) on `url`, replacing any
/// existing `client_id` / `return_window` parameter (such as the sidecar's `client_id=opencode-cli`)
/// and inserting before any `#fragment`.
fn append_console_desktop_params(url: &mut String, window_id: &str) {
    let (base, frag) = match url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url.as_str(), None),
    };
    let (path, query) = match base.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (base, None),
    };
    let mut params: Vec<String> = query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = decode_query_key(pair.split_once('=').map_or(*pair, |(k, _)| k));
            key != "client_id" && key != "return_window"
        })
        .map(str::to_owned)
        .collect();
    params.push("client_id=opencode-desktop".to_owned());
    if !window_id.is_empty() {
        params.push(format!("return_window={}", encode_query(window_id)));
    }
    let joined = params.join("&");
    *url = match frag {
        Some(f) => format!("{path}?{joined}#{f}"),
        None => format!("{path}?{joined}"),
    };
}

/// Decodes an `application/x-www-form-urlencoded` query key for parameter matching.
fn decode_query_key(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) =>
            {
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-encodes a query parameter's value.
fn encode_query(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// One status read of a browser sign-in or a command, in the words the dialog shows.
async fn poll(srv: &Server, provider: &str, dir: Option<&str>, signin: &Signin, console: bool) -> Outcome {
    if let Signin::Command { attempt, .. } = signin {
        return match srv.command_status(provider, attempt, dir).await {
            Ok(AttemptStatus::Pending(output)) => Outcome::Pending(output),
            Ok(AttemptStatus::Complete) => Outcome::Complete,
            Ok(AttemptStatus::Failed(message)) => Outcome::Failed(message),
            Ok(AttemptStatus::Expired) => Outcome::Failed(opencode_i18n::t!("provider.connect.command.expired").into()),
            Err(e) => Outcome::Failed(e),
        };
    }
    let attempt = match signin {
        Signin::Browser { auth, .. } | Signin::Code { auth, .. } => auth.attempt.clone(),
        _ => return Outcome::Failed(String::new()),
    };
    let expired = if console {
        opencode_i18n::t!("provider.connect.console.expired")
    } else {
        opencode_i18n::t!("provider.connect.oauth.expired")
    };
    match srv.oauth_status(provider, &attempt, dir).await {
        Ok(AttemptStatus::Pending(_)) => Outcome::Pending(String::new()),
        Ok(AttemptStatus::Complete) => Outcome::Complete,
        Ok(AttemptStatus::Expired) => Outcome::Failed(expired.into()),
        Ok(AttemptStatus::Failed(m)) if console && m.contains("expired_token") => Outcome::Failed(expired.into()),
        Ok(AttemptStatus::Failed(m)) if console && m.contains("access_denied") => {
            Outcome::Failed(opencode_i18n::t!("provider.connect.console.denied").into())
        }
        Ok(AttemptStatus::Failed(m)) => Outcome::Failed(m),
        Err(_) if console => Outcome::Unreachable(opencode_i18n::t!("provider.connect.console.statusFailed").into()),
        Err(e) => Outcome::Unreachable(e),
    }
}
