//! OpenCode Go allowance on the connected OpenCode Go row in Settings -> Providers
//! (`packages/app/src/settings/providers/go-usage.tsx`, `opencode#68413`).

use std::collections::HashMap;

use opencode_kit::servers::ServerKey;
use opencode_ui::go_meter::{self, GoUsage};
use opencode_ui::palette::Pal;
use rune::{Align, El, EscapeBand, Key, KeyEvent, Side, Tx, el};

use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

pub const OVERLAY_ID: &str = "dialog.settings.go_usage";
const TRIGGER_KEY: &str = "settings-go-usage-trigger";

/// Per-server cached Go usage allowance and popover state for Settings -> Providers.
#[derive(Default)]
pub struct State {
    pub by_server: HashMap<ServerKey, GoUsage>,
    pub open: bool,
    pub view_all_active: bool,
}

/// Syncs `GET /api/experimental/usage/limits` for the active Settings server.
pub fn load(host: &mut dyn SettingsHost) {
    let key = host.settings_pages().server.key.clone();
    let active_dir = host.active_session_directory();
    host.spawn_job(SettingsJob::ForServer {
        server: key.clone(),
        request: SettingsRequest::LoadGoUsage { key, active_dir },
    });
}

/// Closes the Settings Go usage popover if open.
pub fn close(host: &mut dyn SettingsHost) {
    let was_open = host.settings_pages().go_usage.open;
    let st = &mut host.settings_pages_mut().go_usage;
    st.open = false;
    st.view_all_active = false;
    if was_open {
        host.on_overlay_closed(OVERLAY_ID);
    }
}

fn toggle(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    if host.settings_pages().go_usage.open {
        close(host);
    } else {
        let st = &mut host.settings_pages_mut().go_usage;
        st.open = true;
        st.view_all_active = false;
        host.on_overlay_opened(OVERLAY_ID, Some(TRIGGER_KEY.to_owned()));
    }
}

fn open_all(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    close(host);
    host.run_command("usage.view", tx);
}

/// Handles keyboard dismissal / selection while the Settings Go usage popover is open.
pub fn key(host: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.settings_open() || !host.settings_pages().go_usage.open {
        return false;
    }
    match ev.key {
        Key::Escape => {
            tx.instant();
            close(host);
            tx.focus(TRIGGER_KEY, true);
            true
        }
        Key::Down | Key::Up | Key::Home | Key::End => {
            tx.instant();
            host.settings_pages_mut().go_usage.view_all_active = true;
            true
        }
        Key::Enter => {
            open_all(host, tx);
            true
        }
        Key::Text(ref t) if t == " " => {
            open_all(host, tx);
            true
        }
        _ => false,
    }
}

/// Inline Go meter trigger rendered on the connected `opencode-go` row once an allowance is known.
/// While `State::open` is true, its dismiss scrim and anchored popover portal inline into
/// `opencode_ui::portal::POPOVERS` so they escape Settings' scrollport without separate overlay
/// layer rendering.
pub fn trigger<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    let key = &s.settings_pages().server.key;
    let go = s.settings_pages().go_usage.by_server.get(key)?;
    let open = s.settings_pages().go_usage.open;
    let now_ms = s.now_minute_ms();
    let mut btn = go_meter::trigger::<H>(p, TRIGGER_KEY, go, now_ms, open, |s: &mut H, tx: &mut Tx| {
        toggle(s, tx);
    });
    if open {
        let active = s.settings_pages().go_usage.view_all_active;
        let surface = go_meter::popover::<H>(
            p,
            "settings-go-usage-popover",
            go,
            now_ms,
            active,
            |s: &mut H| {
                s.settings_pages_mut().go_usage.view_all_active = true;
            },
            |s: &mut H, tx: &mut Tx| {
                open_all(s, tx);
            },
        )
        .on_press(|_: &mut H| {})
        .escape_band(EscapeBand::POPOVER)
        .on_escape(|s: &mut H, tx: &mut Tx| {
            tx.instant();
            close(s);
            tx.focus(TRIGGER_KEY, true);
        });
        let scrim = el()
            .key("settings-go-usage-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .focusable(false)
            .a11y_hidden()
            .on_press_tx(|s: &mut H, tx: &mut Tx| {
                tx.instant();
                close(s);
            });
        let placed = surface
            .anchored_fit(TRIGGER_KEY, Side::Bottom, Align::End, 6.0)
            .anchored_round();
        btn = btn
            .portal(opencode_ui::portal::POPOVERS, scrim)
            .portal(opencode_ui::portal::POPOVERS, placed);
    }
    Some(btn)
}
