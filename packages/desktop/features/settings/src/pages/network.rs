//! Settings › Network: the proxy the app reaches the internet through, with one switch for its own
//! requests and one for the programs it starts (`crates/net-trust/src/proxy.rs`).
//!
//! The address comes first and the rest follows from it: with no address there is no proxy, so the
//! two switches and the bypass list stay out of the way until there is one.

use net_trust::proxy::Problem;
use opencode_i18n::{key, t};
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, TextEdit, Tx, col, el, text};

use super::{BODY, NAME_REGULAR, header, page, text_field};
use crate::host::SettingsHost;
use crate::preferences::{self, PreferenceKey, PreferencePage, PreferenceRow};
use crate::{Settings, list, setting, setting_with};

/// Example values, never a real host of anyone's.
const ADDRESS_PLACEHOLDER: &str = "http://127.0.0.1:8080";
const BYPASS_PLACEHOLDER: &str = "example.com, intranet.local";

/// Network's two fields, as typed.
#[derive(Default)]
pub struct Fields {
    pub address: TextEdit,
    pub bypass: TextEdit,
}

impl Fields {
    /// The fields for the saved proxy.
    pub fn from(s: &Settings) -> Fields {
        Fields { address: TextEdit::new(&s.proxy.address), bypass: TextEdit::new(&s.proxy.bypass) }
    }

    pub fn blur(&mut self) {
        self.address.focused = false;
        self.bypass.focused = false;
    }
}

/// Everything below the address only means something once there is one, in the page and in
/// Settings search alike.
fn has_address(s: &Settings, _: &dyn SettingsHost) -> bool {
    !s.proxy.address.trim().is_empty()
}

const API: PreferenceRow = PreferenceRow::switch(
    PreferencePage::Network,
    PreferenceKey::new("settings-proxy-api", "settings-proxy-api-switch"),
    key!("rune.settings.network.row.api.title"),
    key!("rune.settings.network.row.api.description"),
    |s| s.proxy.api,
    |s, on| s.proxy.api = on,
)
.keywords("proxy http https request update sign in")
.visible(has_address);

const SUBPROCESS: PreferenceRow = PreferenceRow::switch(
    PreferencePage::Network,
    PreferenceKey::new("settings-proxy-subprocess", "settings-proxy-subprocess-switch"),
    key!("rune.settings.network.row.subprocess.title"),
    key!("rune.settings.network.row.subprocess.description"),
    |s| s.proxy.subprocess,
    |s, on| s.proxy.subprocess = on,
)
.keywords("proxy http https socks server terminal command environment browser tab page")
.visible(has_address);

pub(crate) const PREFERENCES: &[PreferenceRow] = &[API, SUBPROCESS];

/// Saves the address as it is typed, as Appearance's font fields save theirs. An address only
/// takes effect once it parses, so a half-typed one changes nothing.
fn address_changed(s: &mut dyn SettingsHost, _tx: &mut Tx) {
    let typed = s.settings_pages().network.address.text.trim().to_owned();
    if s.settings().proxy.address == typed {
        return;
    }
    crate::change_settings(s, |st| st.proxy.address = typed);
}

fn bypass_changed(s: &mut dyn SettingsHost, _tx: &mut Tx) {
    let typed = s.settings_pages().network.bypass.text.trim().to_owned();
    if s.settings().proxy.bypass == typed {
        return;
    }
    crate::change_settings(s, |st| st.proxy.bypass = typed);
}

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let f = &s.settings_pages().network;
    let mut rows = vec![(
        "settings-proxy-address",
        setting_with(
            p,
            "settings-proxy-address",
            t!("rune.settings.network.row.address.title"),
            address_about(s, p),
            text_field::<H>(
                p,
                "settings-proxy-address-input",
                t!("rune.settings.network.row.address.title"),
                ADDRESS_PLACEHOLDER,
                &f.address,
                NAME_REGULAR,
                |st| &mut st.network.address,
                address_changed,
            ),
            false,
        ),
    )];
    // The switches say what the address is for, so they come straight after it; the bypass list
    // narrows what they already do.
    rows.extend(preferences::render_rows(s, p, PREFERENCES));
    if has_address(s.settings(), s) {
        rows.push((
            "settings-proxy-bypass",
            setting(
                p,
                "settings-proxy-bypass",
                t!("rune.settings.network.row.bypass.title"),
                t!("rune.settings.network.row.bypass.description"),
                text_field::<H>(
                    p,
                    "settings-proxy-bypass-input",
                    t!("rune.settings.network.row.bypass.title"),
                    BYPASS_PLACEHOLDER,
                    &f.bypass,
                    NAME_REGULAR,
                    |st| &mut st.network.bypass,
                    bypass_changed,
                ),
            ),
        ));
    }
    let card = list(p, "network-list", super::rows(s, p, 20.0, rows));
    page(p, "settings-network-page", header(p, t!("rune.settings.network.title"), t!("rune.settings.network.description")), card)
}

/// The address row's description, then what the address turns into or what is wrong with it once
/// the field is left, and `Restart to apply` while the app is still running on the proxy it
/// launched with.
fn address_about<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let mut block = col()
        .gap(6.0)
        .child(text(t!("rune.settings.network.row.address.description")).font(BODY).color(p.muted).wrap());
    // Typing passes through states no address parses from (`http:/`) and through schemes that
    // change meaning halfway (`socks` before `socks5`), so everything that reads the address waits
    // for the field to be left rather than flashing under every keystroke.
    let typing = s.settings_pages().network.address.focused;
    if !typing
        && let Some(problem) = s.settings().proxy.problem()
    {
        let reason = match problem {
            Problem::Scheme => t!("rune.settings.network.problem.scheme"),
            Problem::Socks4 => t!("rune.settings.network.problem.socks4"),
            Problem::Address => t!("rune.settings.network.problem.address"),
        };
        block = block.child(text(reason).key("setting-settings-proxy-address-problem").font(BODY).color(p.danger).wrap());
    }
    // A scheme that was left off, and `socks5` saved as `socks5h`: both change where host names
    // are looked up, so the address is shown back as it is really used.
    if !typing
        && let Some(used) = s.settings().proxy.used_as()
    {
        let line = format!("{} {used}", t!("rune.settings.network.row.address.usedAs"));
        block = block.child(text(line).key("setting-settings-proxy-address-used").font(BODY).color(p.muted).wrap());
    }
    if !typing && s.settings().proxy.subprocess && s.settings().proxy.is_socks() {
        block = block.child(
            text(t!("rune.settings.network.row.subprocess.socks"))
                .key("setting-settings-proxy-address-socks")
                .font(BODY)
                .color(p.muted)
                .wrap(),
        );
    }
    if let Some(restart) = restart_button::<H>(s, p) {
        block = block.child(el().pt(2.0).self_start().child(restart));
    }
    block
}

/// Agents already built and the local server already running keep the route they started on, so a
/// saved proxy that differs from the launch one offers a restart, as Appearance's renderer does.
#[cfg(not(target_arch = "wasm32"))]
fn restart_button<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    if !s.proxy_needs_restart() {
        return None;
    }
    Some(
        opencode_ui::widgets::button(t!("rune.settings.network.restart"), rune_kit::ButtonVariant::Neutral)
            .on_press(|s: &mut H, tx: &mut Tx| s.relaunch(tx))
            .build(&opencode_ui::palette::kit(p))
            .key("settings-proxy-restart"),
    )
}

#[cfg(target_arch = "wasm32")]
fn restart_button<H: SettingsHost + 'static>(_s: &H, _p: &Pal) -> Option<El> {
    None
}
