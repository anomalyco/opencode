//! Desktop side of Settings › Orchestrator (`pages::orchestrator`): the composer's agent list
//! says whether the active server has Orchestrator, and the toasts that introduce it.

use std::sync::atomic::{AtomicBool, Ordering};

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::pages::Page;
use super::pages::orchestrator::{self, Worker};
use super::{SettingsHost as _, change_settings};
use crate::App;
use crate::pickers::PickerHost as _;
use crate::route::Route;
use crate::status_toast::{DesktopToastAction, Entry, ToastButton, show};

/// Set once a window of this process shows "Orchestrator is ready", so windows that start
/// together don't each show it before the setting reaches them.
static READY_SHOWN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Button {
    /// Selects Orchestrator in the composer, while the server is still the active one.
    Switch(ServerKey),
    /// Opens Settings › Orchestrator for the server.
    Settings(ServerKey),
    /// Opens Settings › Orchestrator for the server with the worker menu open.
    ChooseWorker(ServerKey),
}

fn is_go(reference: &str) -> bool {
    reference.split_once('/').is_some_and(|(p, _)| p == orchestrator::GO)
}

/// Whether this window may still introduce Orchestrator.
fn may_introduce(s: &App) -> bool {
    !s.settings().orchestrator_notice_shown && !READY_SHOWN.load(Ordering::Acquire) && s.can_write() && !s.window.is_settings()
}

/// The composer installed the active server's `/api/agent` (fetched or cached).
pub(crate) fn agents_changed(s: &mut App) {
    let cat = s.composer_ext.pickers.catalog_untracked();
    let listed = cat.agents.iter().any(|a| a == orchestrator::AGENT);
    let model = cat.agent_models.get(orchestrator::AGENT).map(|m| [m.provider.as_str(), "/", m.id.as_str()].concat());
    let go = model.as_deref().is_some_and(is_go);
    orchestrator::on_agents_changed(s, listed, model);
    // Only a Go user's server adds it by itself; reading its worker and config once tells.
    let key = s.active_server_key();
    if listed && go && may_introduce(s) && !s.settings_pages().orchestrator.notice_read.contains(&key) {
        s.settings_pages_mut().orchestrator.notice_read.insert(key.clone());
        let dir = crate::connect::ConnectHost::agent_directory(s);
        read_for_notice(s, key, dir);
    }
}

/// Reads the server's Orchestrator where the composer's agent list came from. It runs here, not
/// through Settings' jobs, which wait for the Settings chunk.
fn read_for_notice(s: &mut App, key: ServerKey, dir: Option<String>) {
    let request = orchestrator::Request::Load { key: key.clone(), agent: true, dir };
    crate::servers::runtime::with_server(s, &key, |s| {
        s.job_async(move |srv| async move {
            let reply = orchestrator::execute(&srv, request).await;
            Box::new(move |s: &mut App, tx: &mut Tx| orchestrator::apply(s, reply, tx)) as crate::jobs::Apply
        });
    });
}

/// Once, when the active server added Orchestrator by itself (nothing set, OpenCode Go's
/// models for both): "Orchestrator is ready". `server`'s config and agent were just read.
pub(crate) fn loaded(s: &mut App, server: &ServerKey) {
    if !may_introduce(s) || *server != s.active_server_key() {
        return;
    }
    let Some(snap) = s.settings_pages().orchestrator.by_server.get(server) else { return };

    let (Some(agent), true) = (&snap.agent, snap.read) else { return };
    if snap.explicit.is_some() || snap.configured || snap.worker != Worker::Automatic {
        // Set up by hand: there's nothing to introduce.
        change_settings(s, |x| x.orchestrator_notice_shown = true);
        return;
    }
    let (Some(main), Some(worker)) = (agent.model.clone(), agent.worker.clone()) else { return };
    if !is_go(&main) || !is_go(&worker) || READY_SHOWN.swap(true, Ordering::AcqRel) {
        return;
    }
    change_settings(s, |x| x.orchestrator_notice_shown = true);
    ready_toast(s, server, &main, &worker);
}

/// A Switch button, where picking an agent is something this window shows.
fn switch_button(s: &App, server: &ServerKey, primary: bool) -> Option<ToastButton<DesktopToastAction>> {
    if s.window.is_settings() || !s.picker_agent_enabled() {
        return None;
    }
    let label = t!("rune.toast.orchestrator.switch");
    let action = DesktopToastAction::Orchestrator(Button::Switch(server.clone()));
    let button = if primary { ToastButton::primary(label, action) } else { ToastButton::secondary(label, action) };
    Some(button.with_key("toast-orchestrator-switch"))
}

/// "Orchestrator is ready", naming the main model and the worker.
pub(crate) fn ready_toast(s: &mut App, server: &ServerKey, main: &str, worker: &str) {
    let description = t!(
        "rune.toast.orchestrator.ready.description",
        main = orchestrator::model_name(s, main),
        worker = orchestrator::model_name(s, worker),
    );
    let settings = ToastButton::secondary(t!("rune.toast.orchestrator.settings"), DesktopToastAction::Orchestrator(Button::Settings(server.clone())));
    let buttons = switch_button(s, server, true).into_iter().chain([settings.with_key("toast-orchestrator-settings")]).collect();
    show(s, Entry { buttons, ..Entry::new(t!("rune.toast.orchestrator.ready.title"), Some(description), true) }, None);
}

/// "Orchestrator is on", after turning it on without OpenCode Go: there's no worker to suggest.
pub(crate) fn on_toast(s: &mut App, server: &ServerKey) {
    let choose = ToastButton::primary(t!("rune.toast.orchestrator.chooseWorker"), DesktopToastAction::Orchestrator(Button::ChooseWorker(server.clone())));
    let buttons = [choose.with_key("toast-orchestrator-worker")].into_iter().chain(switch_button(s, server, false)).collect();
    show(s, Entry { buttons, ..Entry::new(t!("rune.toast.orchestrator.on.title"), None, true) }, None);
}

/// After the Experimental switch saved (`enabled`), or failed (`None`): the flag and, for the
/// active server, the composer's agents follow.
pub(crate) fn changed(s: &mut App, server: &ServerKey, enabled: Option<bool>, tx: &mut Tx) {
    if let Some(on) = enabled {
        crate::session::meta::flags::set_cached_server_flag(s, server, orchestrator::AGENT, on);
    }
    crate::session::meta::flags::connection_replaced(s, server);
    tx.instant();
    if *server != s.active_server_key() {
        return;
    }
    s.sync_catalogs(None);
    if enabled == Some(true) && !orchestrator::has_go(s) {
        on_toast(s, server);
    }
}

pub fn pressed(s: &mut App, id: u64, button: Button, tx: &mut Tx) {
    crate::status_toast::dismiss_id(s, id);
    match button {
        Button::Switch(server) => switch(s, &server, tx),
        Button::Settings(server) => super::split::open_settings_on_server(s, server, Page::Orchestrator, tx),
        Button::ChooseWorker(server) => {
            s.settings_pages_mut().orchestrator.menu_requested = true;
            super::split::open_settings_on_server(s, server, Page::Orchestrator, tx);
        }
    }
}

/// Selects Orchestrator in a top-level session or a draft: from Settings, Home or a subagent's
/// session it starts a new session for it rather than change what isn't shown.
fn switch(s: &mut App, server: &ServerKey, tx: &mut Tx) {
    let listed = s.composer_ext.pickers.catalog_untracked().agents.iter().any(|a| a == orchestrator::AGENT);
    if s.window.is_settings() || *server != s.active_server_key() || !listed {
        return;
    }
    if s.settings_open() {
        super::split::back_to_app_app(s, tx);
    }
    let top_level = |s: &App| match &*s.route {
        Route::Draft(_) => true,
        Route::Session { id, .. } => s.session(id).is_some_and(|info| info.parent.is_none()),
        Route::Home | Route::Automations => false,
    };
    if !top_level(s) {
        s.new_session(tx);
    }
    if !top_level(s) || !s.picker_agent_enabled() {
        return;
    }
    s.apply_selection_for(crate::pickers::Kind::Agent, orchestrator::AGENT);
    tx.instant();
}
