//! `SettingsServerUnavailable` (`settings/servers/unavailable.tsx`): a per-server page while its
//! server can't be reached keeps its header and the switcher, and shows instead of its body
//! "Can't reach <server>", Retry and Edit server.

use opencode_i18n::t;
use opencode_servers::settings::{self, Availability, Reason, RetryEffect, RetryEvent};
use opencode_ui::popup::PopupHost;
use opencode_ui::widgets;
use rune::machine::Attempt;
use rune::{El, Tx, WakeKey, col, icon, row, text};
use rune_kit::{Button, ButtonVariant};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::{Pal, kit};

use super::inventory::{self, Kind};
use crate::host::SettingsHost;

/// The Retry's probe and its timeout (`retry.run`'s effects), on the app's clock.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Wait {
    #[default]
    Off,
    Armed { attempt: Attempt, waiter: u64, due: f64 },
}

const TITLE: rune::TextStyle = rune::TextStyle::new(13.0, 530.0).lh(16.0);
const DESCRIPTION: rune::TextStyle = rune::TextStyle::new(13.0, 440.0).lh(20.0);
/// Keyed wake for unavailable-server retry timeouts (`0x0700_0B00_...`, even, disjoint).
const RETRY_WAKE_KEY: WakeKey = WakeKey::new(0x0700_0B00_0000_0000);

fn edit_unavailable_server(s: &mut dyn SettingsHost, http: Option<&str>, tx: &mut Tx) {
    match http {
        Some(url) => s.open_server_dialog(Some(url), tx),
        None => crate::pages::open_page(s, crate::pages::Page::Link, tx),
    }
}

fn recover_unavailable_server(
    s: &mut dyn SettingsHost,
    key: &opencode_kit::servers::ServerKey,
    http: Option<&str>,
    tx: &mut Tx,
) {
    if !s.recover_signed_out_server(key, tx) {
        edit_unavailable_server(s, http, tx);
    }
}

enum UnavailableAction {
    AddRemote,
    EnableLocal,
    Retry,
    Edit(Option<String>),
    Recover(opencode_kit::servers::ServerKey, Option<String>),
}

fn run_unavailable_action(s: &mut dyn SettingsHost, action: &UnavailableAction, tx: &mut Tx) {
    match action {
        UnavailableAction::AddRemote => s.open_server_dialog(None, tx),
        UnavailableAction::EnableLocal => s.set_disable_local_server(false, tx),
        UnavailableAction::Retry => step(s, RetryEvent::Clicked, tx),
        UnavailableAction::Edit(http) => edit_unavailable_server(s, http.as_deref(), tx),
        UnavailableAction::Recover(key, http) => recover_unavailable_server(s, key, http.as_deref(), tx),
    }
}

/// The page `title` of a server that can't be reached (or is disabled), with its `description`.
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, key: &str, title: &str, description: &str) -> El {
    let header = crate::pages::header_with(p, title, description, super::switcher(s, p));
    crate::pages::page(p, key, header, card(s, p))
}

fn card<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    crate::list(p, "settings-server-unavailable-list", vec![block(s, p)])
}

/// Link shows the recovery action next to the affected server, independent of the switcher.
pub(crate) fn inline<H: SettingsHost + 'static>(s: &H, p: &Pal, server: &inventory::Server) -> Option<El> {
    let name = server.name.as_str();
    let (message, action) = match &server.availability {
        Availability::Ready { .. } => return None,
        Availability::Unauthorized { .. } => {
            // HTTP rows already have Authenticate.
            if matches!(server.kind, Kind::Http(_)) {
                return None;
            }
            let key = server.key.clone();
            let sign_in = widgets::button(t!("session.error.signedOut.signIn"), ButtonVariant::Neutral)
                .on_press(move |s: &mut H, tx: &mut Tx| recover_unavailable_server(s, &key, None, tx))
                .build(&kit(p));
            (t!("session.error.signedOut").to_owned(), Some(sign_in))
        }
        Availability::Starting => (t!("rune.settings.server.starting.title", server = name), None),
        Availability::Unreachable { reason, .. } => {
            let message = match reason {
                Reason::Incompatible => t!("session.error.incompatible").to_owned(),
                Reason::Stopped => t!("rune.settings.server.stopped.title", server = name),
                Reason::Offline => t!("settings.server.unreachable.title", server = name),
            };
            // The existing health retry probes the whole inventory.
            let retry = widgets::button(t!("settings.server.unreachable.retry"), ButtonVariant::Neutral)
                .disabled(s.settings_pages().server.retry.retrying())
                .on_press(|s: &mut H, tx: &mut Tx| step(s, RetryEvent::Clicked, tx))
                .build(&kit(p));
            (message, Some(retry))
        }
    };
    Some(row().role("status").w_full().px(16.0).py(12.0).gap(12.0).center_y()
        .child(text(message).font(DESCRIPTION).color(p.muted).grow(1.0).shrink().min_w(0.0).wrap())
        .children(action))
}
fn block<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let wire = |btn: Button, action: UnavailableAction| {
        btn.on_press(move |s: &mut H, tx: &mut Tx| run_unavailable_action(s, &action, tx))
    };
    card_inner(s, p, &wire)
}

#[inline(never)]
fn card_inner(
    s: &dyn SettingsHost,
    p: &Pal,
    wire_button: &dyn Fn(Button, UnavailableAction) -> Button,
) -> El {
    let server = inventory::selected(s);
    let local_disabled = server.key.is_sidecar() && s.local_server_disabled();
    let k = kit(p);
    let (glyph, heading, body, actions) = if local_disabled {
        let forced = s.local_server_forced_disabled();
        let add = wire_button(
            widgets::button(t!("dialog.server.add.button"), ButtonVariant::Contrast).icon(&ic::PLUS),
            UnavailableAction::AddRemote,
        )
        .build(&k)
        .key("settings-server-add-remote");
        let mut enable = wire_button(
            widgets::button(t!("rune.server.menu.enableLocal"), ButtonVariant::Neutral).disabled(forced),
            UnavailableAction::EnableLocal,
        )
        .build(&k)
        .key("settings-server-enable-local");
        if forced {
            enable = enable.help(t!("rune.settings.servers.localForcedDisabled"));
        }
        (
            &ic::OUTLINE_HEXAGONAL_WARNING,
            t!("rune.settings.server.disabled.title").to_owned(),
            t!("rune.settings.server.disabled.description").to_owned(),
            Some(row().key("settings-server-unavailable-actions").mt(12.0).gap(8.0).justify_center().child(add).child(enable)),
        )
    } else {
        let retrying = s.settings_pages().server.retry.retrying();
        let http = match &server.kind {
            Kind::Http(h) => Some(h.url.clone()),
            _ => None,
        };
        let make_retry = |variant: ButtonVariant| {
            wire_button(
                widgets::button(t!("settings.server.unreachable.retry"), variant).icon(&ic::REFRESH).disabled(retrying),
                UnavailableAction::Retry,
            )
            .build(&k)
            .key("settings-server-retry")
        };
        let make_secondary = |http_url: Option<String>| -> Option<El> {
            let label = if http_url.is_some() {
                t!("settings.server.unreachable.edit")
            } else {
                t!("settings.server.switcher.manage")
            };
            Some(
                wire_button(widgets::button(label, ButtonVariant::GhostMuted), UnavailableAction::Edit(http_url))
                    .build(&k)
                    .key("settings-server-edit"),
            )
        };
        let default_actions = |http_url: Option<String>| Some(
            row()
                .key("settings-server-unavailable-actions")
                .mt(12.0)
                .gap(8.0)
                .justify_center()
                .child(make_retry(ButtonVariant::Neutral))
                .children(make_secondary(http_url)),
        );
        match &server.availability {
            Availability::Unauthorized { .. } => {
                let server_key = server.key.clone();
                let http_sign_in = http.clone();
                let sign_in = wire_button(
                    widgets::button(t!("session.error.signedOut.signIn"), ButtonVariant::Neutral),
                    UnavailableAction::Recover(server_key, http_sign_in),
                )
                .build(&k)
                .key("settings-server-sign-in");
                let secondary = if http.is_some() {
                    Some(make_retry(ButtonVariant::GhostMuted))
                } else {
                    make_secondary(None)
                };
                (
                    &ic::LOCK,
                    t!("session.error.signedOut").to_owned(),
                    t!("session.error.signedOut.description", server = server.name.as_str()),
                    Some(
                        row()
                            .key("settings-server-unavailable-actions")
                            .mt(12.0)
                            .gap(8.0)
                            .justify_center()
                            .child(sign_in)
                            .children(secondary),
                    ),
                )
            }
            Availability::Unreachable { reason: Reason::Incompatible, .. } => {
                let version = opencode_servers::health::version(server.health.as_ref()).unwrap_or("1");
                (
                    &ic::OUTLINE_HEXAGONAL_WARNING,
                    t!("session.error.incompatible").to_owned(),
                    t!("session.error.incompatible.description", server = server.name.as_str(), version = version),
                    default_actions(http),
                )
            }
            Availability::Unreachable { reason: Reason::Stopped, .. } => (
                &ic::OUTLINE_HEXAGONAL_WARNING,
                t!("rune.settings.server.stopped.title", server = server.name.as_str()),
                t!("rune.settings.server.stopped.description", server = server.name.as_str()),
                default_actions(http),
            ),
            Availability::Starting => (
                &ic::OUTLINE_HEXAGONAL_WARNING,
                t!("rune.settings.server.starting.title", server = server.name.as_str()),
                t!("rune.settings.server.starting.description", server = server.name.as_str()),
                default_actions(http),
            ),
            Availability::Unreachable { reason: Reason::Offline, .. } | Availability::Ready { .. } => (
                &ic::OUTLINE_HEXAGONAL_WARNING,
                t!("settings.server.unreachable.title", server = server.name.as_str()),
                t!("settings.server.unreachable.description", server = server.name.as_str()),
                default_actions(http),
            ),
        }
    };
    col()
        .key("settings-server-unavailable")
        .role("status")
        .w_full()
        .px(16.0)
        .py(40.0)
        .gap(8.0)
        .items_center()
        .child(icon(glyph, 16.0).color(p.icon_muted).mb(4.0))
        .child(text(heading).font(TITLE).color(p.text).align(rune::Align::Center))
        .child(text(body).font(DESCRIPTION).color(p.muted).align(rune::Align::Center).wrap().max_w(360.0))
        .children(actions)
}

/// Steps the Retry (`transitionServerRetry`) and runs its effects.
pub fn step(s: &mut dyn SettingsHost, event: RetryEvent, tx: &mut Tx) {
    let before = s.settings_pages().server.retry.retrying();
    let effects = settings::step(&mut s.settings_pages_mut().server.retry, event);
    for effect in effects {
        match effect {
            RetryEffect::Run { attempt, timeout_ms } => {
                let due = s.clock() + timeout_ms as f64 / 1000.0;
                let waiter = s.retry_server_health(tx).unwrap_or(0);
                s.settings_pages_mut().server.wait = Wait::Armed { attempt, waiter, due };
                if due.is_finite() {
                    tx.wake_at_key(RETRY_WAKE_KEY, due);
                } else {
                    tx.cancel_wake(RETRY_WAKE_KEY);
                }
            }
            RetryEffect::TimeoutCancel => {
                if matches!(s.settings_pages().server.wait, Wait::Armed { .. }) {
                    s.settings_pages_mut().server.wait = Wait::Off;
                    tx.cancel_wake(RETRY_WAKE_KEY);
                }
            }
        }
    }
    if before != s.settings_pages().server.retry.retrying() {
        tx.instant();
    }
}

/// `poll`: the Retry's probes answered (`retry.settled`) or its time ran out (`retry.timed-out`);
/// the page follows the server it shows (`server.synced`).
pub fn poll(s: &mut dyn SettingsHost, tx: &mut Tx) {
    if *s.settings_pages().server.retry.server() != s.settings_pages().server.key {
        let key = s.settings_pages().server.key.clone();
        step(s, RetryEvent::ServerSynced(key), tx);
    }
    let Wait::Armed { attempt, waiter, due } = s.settings_pages().server.wait else { return };
    if s.server_health_retry_resolved(waiter) {
        return step(s, RetryEvent::Settled { attempt }, tx);
    }
    if s.clock() >= due || !due.is_finite() {
        s.settings_pages_mut().server.wait = Wait::Off;
        tx.cancel_wake(RETRY_WAKE_KEY);
        step(s, RetryEvent::TimedOut { attempt }, tx);
    }
}
