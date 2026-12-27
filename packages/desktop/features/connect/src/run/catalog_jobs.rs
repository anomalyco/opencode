//! Narrow Frame-0 catalog/picker job requests and replies, plus post-sign-in catalog refresh
//! helpers.
//!
//! [`CatalogRequest`] and [`CatalogReply`] hold only the two eager catalog variants
//! (`SyncCatalogs` and `PickerRead`) so split WebAssembly builds keep the eager `main` job
//! dispatcher free of full [`ConnectRequest`]/[`ConnectReply`] sign-in/account match arms and
//! async state machines.

use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::machine::Attempt;
use serde_json::Value;

use super::{ConnectJob, ConnectReply, ConnectRequest};
use crate::ConnectHost;
use crate::catalog::{self, CatalogRead, SyncAfter};
use crate::dialog::{CONSOLE, Event, ModelChoice, Snapshot};
use crate::machine::Event as Answer;
use crate::picker_reads::{self, PickerList, PickerRead, PickerReadReply};

/// How long the Console's workspace providers may take to show after a sign-in.
pub(super) const CONSOLE_SETTLE_TRIES: u32 = 20;

/// Providers whose first catalog model + recommended variant are auto-selected right after sign-in.
const SIGN_IN_DEFAULT_PROVIDERS: &[(&str, &str)] = &[("google-ai-plan", "high")];

/// Narrow off-thread server request for Frame-0 catalog sync and picker reads.
#[derive(Clone, Debug)]
pub enum CatalogRequest {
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
}

impl CatalogRequest {
    /// Extracts a Frame-0 catalog/picker request from `request`, returning `Err(request)` for
    /// dialog sign-in and account-mutation requests handled by the lazy `connect` chunk.
    pub fn from_connect(request: ConnectRequest) -> Result<Self, ConnectRequest> {
        match request {
            ConnectRequest::SyncCatalogs { dir, after } => Ok(Self::SyncCatalogs { dir, after }),
            ConnectRequest::PickerRead { generation, list, dir, read } => {
                Ok(Self::PickerRead { generation, list, dir, read })
            }
            other => Err(other),
        }
    }
}

/// Narrow UI-thread reply for a [`CatalogRequest`].
// `CatalogsSynced` keeps `CatalogRead` inline, matching `ConnectReply::CatalogsSynced`.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum CatalogReply {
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
}

impl CatalogReply {
    /// Widens this catalog reply into a full [`ConnectReply`] for dialog-continuation dispatch.
    pub fn into_connect(self) -> ConnectReply {
        match self {
            Self::CatalogsSynced { dir, read, after } => {
                ConnectReply::CatalogsSynced { dir, read, after }
            }
            Self::PickerRead { generation, list, dir, read, value, client_error } => {
                ConnectReply::PickerRead { generation, list, dir, read, value, client_error }
            }
        }
    }
}

pub(super) fn dialog_matches(host: &dyn ConnectHost, reply_server: &ServerKey) -> bool {
    host.connect().dialog().is_some_and(|o| host.same_peer_key(&o.server, reply_server))
}

/// Executes a Frame-0 catalog or picker read request without referencing dialog sign-in code.
pub async fn execute_catalog_request(srv: &Server, request: CatalogRequest) -> CatalogReply {
    match request {
        CatalogRequest::SyncCatalogs { dir, after } => {
            let read = catalog::fetch_read(srv, dir.as_deref()).await;
            CatalogReply::CatalogsSynced { dir, read, after }
        }
        CatalogRequest::PickerRead { generation, list, dir, read } => {
            let PickerReadReply { generation, list, dir, read, value, client_error } =
                picker_reads::execute(srv, generation, list, dir, read).await;
            CatalogReply::PickerRead { generation, list, dir, read, value, client_error }
        }
    }
}

/// Applies a Frame-0 catalog or picker reply without referencing dialog transition code.
/// Returns `Some(reply)` when `apply_reply_on` is needed for an active dialog continuation.
pub fn apply_catalog_reply_on(
    host: &mut dyn ConnectHost,
    reply_server: &ServerKey,
    reply: CatalogReply,
    tx: &mut Tx,
) -> Option<CatalogReply> {
    match reply {
        CatalogReply::PickerRead { generation, list, dir, read, value, client_error } => {
            picker_reads::apply(
                host,
                PickerReadReply { generation, list, dir, read, value, client_error },
                tx,
            );
            None
        }
        CatalogReply::CatalogsSynced { dir, read, after }
            if matches!(after, SyncAfter::None) || !dialog_matches(host, reply_server) =>
        {
            let _applied = catalog::apply_read(host, reply_server, dir.as_deref(), read, tx);
            None
        }
        other => Some(other),
    }
}

pub(super) fn settle_account(
    host: &mut dyn ConnectHost,
    server: &ServerKey,
    dir: Option<String>,
    session: u32,
    attempt: u32,
) {
    let after = if session == 0 || !dialog_matches(host, server) {
        SyncAfter::None
    } else {
        SyncAfter::AccountSettled { session, attempt }
    };
    catalog::sync_catalogs_with_on(host, server, dir, after);
}

/// Reads the catalogs after a sign-in. The Console's credential can land after its grant, so its
/// refresh (`tries`) reads again until the credential shows or the tries run out.
pub(super) fn refresh_connection(
    host: &mut dyn ConnectHost,
    server: &ServerKey,
    dir: Option<String>,
    provider: String,
    session: u32,
    attempt: u32,
    tries: Option<u32>,
) {
    catalog::sync_catalogs_with_on(
        host,
        server,
        dir.clone(),
        SyncAfter::RefreshConnection { dir, provider, session, attempt, tries },
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_refresh_connection(
    host: &mut dyn ConnectHost,
    server: &ServerKey,
    dir: Option<String>,
    provider: String,
    session: u32,
    attempt: u32,
    tries: Option<u32>,
    ok: bool,
    tx: &mut Tx,
) {
    if provider == CONSOLE && !ok {
        let error = opencode_i18n::t!("provider.connect.console.refreshFailed").into();
        crate::connect_event(
            host,
            Event::Result { session, provider, event: Answer::RefreshFailed { attempt, error }, catalog: None },
            tx,
        );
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
    crate::connect_event(
        host,
        Event::Result { session, provider, event: Answer::RefreshSucceeded { attempt }, catalog: Some(catalog) },
        tx,
    );
}

fn sign_in_model(host: &dyn ConnectHost, provider: &str) -> Option<ModelChoice> {
    let &(_, preset_variant) = SIGN_IN_DEFAULT_PROVIDERS.iter().find(|&&(p, _)| p == provider)?;
    let model = crate::steps::connection_groups(host, provider)
        .into_iter()
        .flat_map(|(_, models)| models)
        .find(|m| m.provider() == provider)?;
    let variant = model.variants.iter().any(|v| v == preset_variant).then(|| preset_variant.to_owned());
    Some(ModelChoice { key: model.key.into_string(), variant })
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
