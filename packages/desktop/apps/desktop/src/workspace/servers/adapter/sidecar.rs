//! Native sidecar probe discovery, reconnect fallback, and [`SidecarHost`] adapter for [`App`].

#![forbid(unsafe_code)]

use std::cell::RefCell;

use opencode_kit::client::Server as ClientServer;
use opencode_kit::servers::ServerKey;
use opencode_servers::ServerConn;
use opencode_servers::health::ProbeResult;
use rune::{LiveRegion, Tx};

use super::super::host::NativeProbeOutcome;
use super::super::sidecar::host::{
    NoticeToast, NoticeToastKind, SidecarEnv, SidecarHost, WindowNotice, configure,
};
use super::super::sidecar::{self, VERSION_NOTICE};
use super::super::{has_local_server_slot, health, local_server_disabled};
use crate::App;
use crate::status_toast::{self, DesktopToastAction, Entry, ToastButton, ToastHost};

fn server_from_local(svc: opencode_kit::local_service::LocalService) -> ClientServer {
    let srv = ClientServer::anonymous(&svc.base);
    match svc.password.as_deref() {
        Some(pw) => srv.with_password(pw),
        None => srv,
    }
}

/// Resolves the managed local sidecar target without adopting an outdated daemon or dead `:4096`.
fn managed_sidecar_candidate(sidecar_gen: u64, skip_unreachable: bool) -> Option<ClientServer> {
    if sidecar_gen > 0
        && let Some(published) = sidecar::current()
    {
        return (!skip_unreachable || published.reachable()).then_some(published);
    }
    let file = sidecar::registration_file_cached()?;
    opencode_kit::local_service::read_local_service_from(&[file])
        .map(server_from_local)
        .filter(|c| !skip_unreachable || c.reachable())
        .filter(sidecar::head_start_matches)
}

/// Resolves and probes the native `"sidecar"` slot on a worker thread, including managed
/// candidate resolution, unversioned-idle local fallback discovery, and reconnect-on-failure.
pub(super) fn probe_native(
    server: ClientServer,
    conn: &ServerConn,
    discover_sidecar: bool,
) -> NativeProbeOutcome {
    let (mut sidecar_gen, mut notice_gen) = sidecar::probe_tokens();
    let managed = discover_sidecar && sidecar::managed();
    let unversioned_idle =
        managed && sidecar::bundled_probe_version().is_none() && !sidecar::is_starting();
    let (mut server, mut accepted) = if managed {
        managed_sidecar_candidate(sidecar_gen, unversioned_idle)
            .map_or_else(|| (server, false), |c| (c, true))
    } else if discover_sidecar {
        (
            opencode_kit::local_service::discover_local_server(&server),
            true,
        )
    } else {
        (server, true)
    };
    let (mut result, mut pid) = if accepted {
        health::probe_http(&server, conn)
    } else {
        (ProbeResult::Unreachable, None)
    };
    let mut from_fallback = false;
    if unversioned_idle
        && (!accepted || matches!(result, ProbeResult::Unreachable | ProbeResult::Unauthorized))
        && !sidecar::is_starting()
    {
        let (fallback, up) = opencode_kit::local_service::discover_local_reach(&server, None);
        if up != Some(false)
            && (!accepted
                || fallback.base != server.base
                || fallback.auth_header() != server.auth_header())
            && sidecar::published_version() == sidecar_gen
            && !sidecar::is_starting()
        {
            let (fb_res, fb_pid) = health::probe_http(&fallback, conn);
            if sidecar::published_version() == sidecar_gen && !sidecar::is_starting() {
                (result, pid, server, accepted, from_fallback) =
                    (fb_res, fb_pid, fallback, true, true);
            }
        }
    }
    let (server, result, pid, accepted) =
        if matches!(result, ProbeResult::Unreachable | ProbeResult::Unauthorized)
            && managed
            && sidecar::published_version() == sidecar_gen
            && !sidecar::is_starting()
        {
            match sidecar::reconnect_with_tokens() {
                Ok((restarted, tokens)) => {
                    (sidecar_gen, notice_gen, from_fallback) = (tokens.0, tokens.1, false);
                    let (res, pid) = health::probe_http(&restarted, conn);
                    (restarted, res, pid, true)
                }
                Err(_) => (server, result, pid, accepted),
            }
        } else {
            (server, result, pid, accepted)
        };
    let healthy = matches!(result, ProbeResult::Healthy { .. });
    let discovered = (discover_sidecar && (!managed || (accepted && healthy)))
        .then(|| (server.clone(), from_fallback));
    NativeProbeOutcome {
        server,
        result,
        pid,
        sidecar_gen,
        notice_gen,
        discovered,
    }
}

/// Wires desktop's process-wide directory and local-server policy resolvers into [`sidecar`].
pub(crate) fn init_sidecar() {
    configure(SidecarEnv {
        data_dir: crate::dirs::data,
        official_dirs: crate::dirs::official,
        #[cfg(unix)]
        rooted: crate::dirs::rooted,
        managed_allowed: || !crate::headless() && has_local_server_slot(),
        local_server_disabled,
    });
}

fn toast_entry(toast: NoticeToast) -> Entry {
    let restart_button = || {
        ToastButton::primary(
            opencode_i18n::t!("rune.sidecar.versionMismatch.restart"),
            DesktopToastAction::RestartLocalServer,
        )
        .with_key("toast-restart-local-server")
    };
    match toast.kind {
        NoticeToastKind::Mismatch | NoticeToastKind::Failed => Entry {
            icon: Some(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION),
            buttons: vec![restart_button()],
            ..Entry::new(toast.title, Some(toast.description), true)
        },
        NoticeToastKind::Restarting => Entry {
            loading: true,
            ..Entry::new(toast.title, Some(toast.description), true)
        },
        NoticeToastKind::Restarted => Entry {
            icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
            ..Entry::new(toast.title, Some(toast.description), false)
        },
    }
}

impl SidecarHost for App {
    fn version_notice_slot(&self) -> Option<&RefCell<WindowNotice>> {
        self.kernel.slots.try_untracked(&VERSION_NOTICE)
    }

    fn show_retry_toast(&mut self, title: &str, description: String) {
        status_toast::say(self, title, description);
    }

    fn show_notice_toast(&mut self, replace_id: Option<u64>, toast: NoticeToast) -> Option<u64> {
        let urgent = toast.kind == NoticeToastKind::Failed;
        let secs = (toast.kind == NoticeToastKind::Restarted).then_some(status_toast::DURATION);
        let entry = toast_entry(toast);
        if let Some(id) = replace_id
            && status_toast::update_id(self, id, entry.clone(), secs)
        {
            let Entry {
                title, description, ..
            } = entry;
            let words = match description.as_deref() {
                Some(d) if !d.is_empty() => format!("{title}. {d}"),
                _ => title,
            };
            ToastHost::announce(self, words, LiveRegion::Polite);
            if urgent {
                ToastHost::announce_urgent(self);
            }
            return None;
        }
        *self.diag.status = match entry.description.as_deref() {
            Some(d) if !d.is_empty() => format!("{}: {d}", entry.title),
            _ => entry.title.clone(),
        };
        let id = status_toast::show(self, entry, secs);
        if urgent {
            ToastHost::announce_urgent(self);
        }
        Some(id)
    }

    fn dismiss_toast(&mut self, id: u64) {
        status_toast::dismiss_id(self, id);
    }

    fn nudge_sidecar_health(&self, tx: &mut Tx) {
        health::nudge_host(self, &ServerKey::sidecar(), tx);
    }
}
