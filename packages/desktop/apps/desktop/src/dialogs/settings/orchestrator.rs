//! Desktop side of Settings › Orchestrator (`pages::orchestrator`): the server's Orchestrator is
//! read again when the composer's agent list gains or loses it, and the toasts that introduce it.

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::pages::orchestrator::{self, Worker};
use super::pages::{self, Page};
use super::{SettingsHost as _, change_settings};
use crate::App;
use crate::status_toast::{DesktopToastAction, Entry, ToastButton, show};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// Selects Orchestrator in the composer.
    Switch,
    /// Opens Settings › Orchestrator.
    Settings,
    /// Opens Settings › Orchestrator with the worker menu open.
    ChooseWorker,
}

/// The composer installed the active server's `/api/agent`.
pub(crate) fn agents_changed(s: &mut App) {
    let present = s.composer_ext.pickers.catalog_untracked().agents.iter().any(|a| a == orchestrator::AGENT);
    orchestrator::on_agents_changed(s, present);
}

/// Once, when the active server added Orchestrator by itself (nothing set, OpenCode Go's
/// models): "Orchestrator is ready".
pub(crate) fn loaded(s: &mut App, server: &ServerKey) {
    if s.settings().orchestrator_notice_shown || *server != s.active_server_key() {
        return;
    }
    let Some(snap) = s.settings_pages().orchestrator.by_server.get(server) else { return };
    let Some(agent) = &snap.agent else { return };
    if snap.explicit.is_some() || snap.configured || snap.worker != Worker::Automatic {
        return;
    }
    let (Some(main), Some(worker)) = (agent.model.clone(), agent.worker.clone()) else { return };
    let go = |r: &str| r.split_once('/').is_some_and(|(p, _)| p == "opencode-go");
    if !go(&main) || !go(&worker) {
        return;
    }
    change_settings(s, |x| x.orchestrator_notice_shown = true);
    ready_toast(s, &main, &worker);
}

/// "Orchestrator is ready", naming the main model and the worker.
pub(crate) fn ready_toast(s: &mut App, main: &str, worker: &str) {
    let description = t!(
        "rune.toast.orchestrator.ready.description",
        main = orchestrator::model_name(s, main),
        worker = orchestrator::model_name(s, worker),
    );
    let buttons = vec![
        ToastButton::primary(t!("rune.toast.orchestrator.switch"), DesktopToastAction::Orchestrator(Button::Switch)).with_key("toast-orchestrator-switch"),
        ToastButton::secondary(t!("rune.toast.orchestrator.settings"), DesktopToastAction::Orchestrator(Button::Settings)).with_key("toast-orchestrator-settings"),
    ];
    show(s, Entry { buttons, ..Entry::new(t!("rune.toast.orchestrator.ready.title"), Some(description), true) }, None);
}

/// "Orchestrator is on", after turning it on without OpenCode Go: there's no worker to suggest.
pub(crate) fn on_toast(s: &mut App) {
    let buttons = vec![
        ToastButton::primary(t!("rune.toast.orchestrator.chooseWorker"), DesktopToastAction::Orchestrator(Button::ChooseWorker)).with_key("toast-orchestrator-worker"),
        ToastButton::secondary(t!("rune.toast.orchestrator.switch"), DesktopToastAction::Orchestrator(Button::Switch)).with_key("toast-orchestrator-switch"),
    ];
    show(s, Entry { buttons, ..Entry::new(t!("rune.toast.orchestrator.on.title"), None, true) }, None);
}

/// After the Experimental switch saved: the composer's agents and the flag follow.
pub(crate) fn changed(s: &mut App, server: &ServerKey, enabled: Option<bool>, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(on) = enabled {
        crate::session::meta::flags::set_cached_server_flag(s, server, orchestrator::AGENT, on);
    }
    crate::session::meta::flags::connection_replaced(s, server);
    s.sync_catalogs(None);
    if enabled == Some(true) && !orchestrator::has_go(s) {
        on_toast(s);
    }
    tx.instant();
}

pub fn pressed(s: &mut App, id: u64, button: Button, tx: &mut Tx) {
    crate::status_toast::dismiss_id(s, id);
    match button {
        Button::Switch => {
            use crate::pickers::PickerHost as _;
            if s.settings_open() {
                s.close_settings();
            }
            s.apply_selection_for(crate::pickers::Kind::Agent, orchestrator::AGENT);
            tx.instant();
        }
        Button::Settings => s.open_settings_at(Page::Orchestrator),
        Button::ChooseWorker => {
            s.open_settings_at(Page::Orchestrator);
            pages::orchestrator::open_menu(s, tx);
        }
    }
}
