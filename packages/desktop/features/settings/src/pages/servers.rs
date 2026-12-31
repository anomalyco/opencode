//! Settings › Server / Servers (`settings/servers/servers.tsx`, `servers/registry/row-menu.tsx`):
//! with one server, its connection (health, name, address, and row menu) and its preferences
//! (Auto-compaction threshold, written to its global config); with more, one card per server
//! ([`inventory`]), with each reachable server's Terminal shell and Auto-compaction threshold
//! pickers in submenus of its `...` row menu (`anomalyco/opencode#63539`). The selected server's
//! Terminal shell row is drawn on Settings › Terminal ([`selected_shell_row`]).

pub mod compaction;
pub mod inventory;
pub mod switcher;
pub mod unavailable;

use std::collections::HashMap;

use opencode_i18n::t;
use opencode_kit::json::__serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{
    KeyStr, SeqItem, StrictIgnored, StrictLenientBool, StrictLenientStr, StrictLenientString,
    StrictOptSeq, lenient_arms, strict_drain_map, strict_drain_seq, strict_map,
};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_servers::ServerConn;
use opencode_servers::health::{Health, Indicator, indicator, is_unauthorized};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, PopupHost};
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, BODY_MED};
use rune::{Align, El, Tx, col, el, icon, row, rule, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::{ghost_menu_button, header_with, page_with, select_cb};
use crate::host::{HttpServer, SettingsHost};
use crate::jobs::{SettingsJob, SettingsRequest};
use crate::{list, setting};
use compaction::{Buffer, WireCompaction};
use inventory::{Kind, Server};

const META: rune::TextStyle = rune::TextStyle::new(11.0, 440.0).lh(14.0);
const HIDDEN_BADGE: rune::TextStyle = rune::TextStyle::new(11.0, 530.0).lh(14.0);

/// What the page read: each server's shells and its global config's choices.
#[derive(Default)]
pub struct State {
    pub shells: HashMap<ServerKey, Shells>,
    pub compaction: HashMap<ServerKey, Buffer>,
}

/// One server's shells (`ConfigShellOption`: path, name, acceptable) and its configured one.
#[derive(Clone, Debug, Default)]
pub struct Shells {
    pub list: Vec<(String, String, bool)>,
    pub current: String,
}

/// Settings' own server (`SettingsSurface.server`): the one its per-server pages show, which
/// the switcher changes inside Settings alone, and the Retry of the page shown while it can't be
/// reached with its timer.
pub struct Scope {
    pub key: ServerKey,
    pub retry: opencode_servers::settings::Retry,
    pub wait: unavailable::Wait,
}

impl Default for Scope {
    fn default() -> Scope {
        Scope {
            key: ServerKey::sidecar(),
            retry: opencode_servers::settings::Retry::new(ServerKey::sidecar()),
            wait: unavailable::Wait::Off,
        }
    }
}

/// How many servers Settings lists.
pub fn count(s: &dyn SettingsHost) -> usize {
    inventory::list(s).len()
}

/// Reads each reachable server's shells and config.
pub fn load(s: &mut dyn SettingsHost) {
    let keys: Vec<ServerKey> = inventory::list(s)
        .into_iter()
        .filter(|x| x.availability.pages_connection().is_some())
        .map(|x| x.key)
        .collect();
    for key in keys {
        s.spawn_job(SettingsJob::ForServer {
            server: key.clone(),
            request: SettingsRequest::LoadServerPreferences { key },
        });
    }
}

struct WireShell(Option<(String, String, bool)>);

impl SeqItem for WireShell {
    type Out = (String, String, bool);
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireShell, WireShell(None), |map| {
    let (mut path, mut name, mut acceptable) = (None, None, None);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "path" => path = map.next_value::<StrictLenientString>()?.0,
            "name" => name = map.next_value::<StrictLenientString>()?.0,
            "acceptable" => acceptable = map.next_value::<StrictLenientBool>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireShell(path.zip(name).map(|(p, n)| (p, n, acceptable.unwrap_or(true)))))
});

/// Streams `GET /api/config/shell` JSON bytes directly into `(path, name, acceptable)` rows without
/// building a `serde_json::Value` DOM.
pub fn parse_shells_bytes(bytes: &[u8]) -> Result<Option<Vec<(String, String, bool)>>, String> {
    opencode_kit::json::from_slice::<StrictOptSeq<WireShell>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

#[derive(Default)]
struct WireGlobalInfo {
    shell: Option<String>,
    compaction: Option<Buffer>,
}

strict_map!('de, WireGlobalInfo, WireGlobalInfo::default(), |map| {
    let mut out = WireGlobalInfo::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "shell" => out.shell = map.next_value::<StrictLenientString>()?.0,
            "compaction" => out.compaction = map.next_value::<WireCompaction>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

enum WireGlobalConfigEntry {
    Directory,
    Document(WireGlobalInfo),
    Other,
}

strict_map!('de, WireGlobalConfigEntry, WireGlobalConfigEntry::Other, |map| {
    let mut ty = None;
    let mut info = WireGlobalInfo::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = map.next_value::<StrictLenientStr<'de>>()?.0,
            "info" => info = map.next_value::<WireGlobalInfo>()?,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(match ty.as_deref() {
        Some("directory") => WireGlobalConfigEntry::Directory,
        Some("document") => WireGlobalConfigEntry::Document(info),
        _ => WireGlobalConfigEntry::Other,
    })
});

struct WireGlobalPreferences(Option<(String, Buffer)>);

impl<'de> Deserialize<'de> for WireGlobalPreferences {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireGlobalPreferences, WireGlobalPreferences(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireGlobalPreferences, A::Error> {
                strict_drain_map(map)?;
                Ok(WireGlobalPreferences(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireGlobalPreferences, A::Error> {
                let (mut shell, mut compaction) = (None, None);
                while let Some(entry) = seq.next_element::<WireGlobalConfigEntry>()? {
                    match entry {
                        WireGlobalConfigEntry::Directory => {
                            strict_drain_seq(seq)?;
                            break;
                        }
                        WireGlobalConfigEntry::Document(info) => {
                            shell = info.shell.or(shell);
                            compaction = info.compaction.or(compaction);
                        }
                        WireGlobalConfigEntry::Other => {}
                    }
                }
                Ok(WireGlobalPreferences(Some((shell.unwrap_or_default(), compaction.unwrap_or_default()))))
            }
        }
        d.deserialize_any(V)
    }
}

/// Streams `GET /api/config` JSON bytes directly into the global shell and compaction buffer, each
/// the last document's before the first folder's, without building a `serde_json::Value` DOM
/// (returning `None` for non-array roots).
pub fn parse_global_preferences_bytes(bytes: &[u8]) -> Result<Option<(String, Buffer)>, String> {
    opencode_kit::json::from_slice::<WireGlobalPreferences>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

/// `createShellOptions`: Auto first, then each shell by its name (its path where two share one),
/// "(terminal only)" after one the agent can't use, and the configured one when unlisted.
fn options(st: &Shells) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), t!("settings.general.row.shell.autoDefault").to_owned())];
    for (path, name, acceptable) in &st.list {
        let ambiguous = st.list.iter().filter(|(_, n, _)| n == name).count() > 1;
        let value = if ambiguous { path.clone() } else { name.clone() };
        let shown = if ambiguous { path.clone() } else { name.clone() };
        out.push((value, if *acceptable { shown } else { format!("{shown} ({})", t!("settings.general.row.shell.terminalOnly")) }));
    }
    if !st.current.is_empty() && !out.iter().any(|(v, _)| *v == st.current) {
        out.push((st.current.clone(), st.current.clone()));
    }
    out
}

/// Sets server `key`'s shell in its global config; the choice goes back if the write fails.
fn set_shell(s: &mut dyn SettingsHost, key: &ServerKey, value: &str) {
    let st = s.settings_pages_mut().servers.shells.entry(key.clone()).or_default();
    let previous = std::mem::replace(&mut st.current, value.to_owned());
    s.spawn_job(SettingsJob::ForServer {
        server: key.clone(),
        request: SettingsRequest::SetServerShell {
            key: key.clone(),
            value: value.to_owned(),
            previous,
        },
    });
}

/// Sets server `key`'s compaction buffer in its global config; the choice goes back if the write fails.
fn set_compaction(s: &mut dyn SettingsHost, key: &ServerKey, value: Buffer) {
    let previous = s.settings_pages_mut().servers.compaction.insert(key.clone(), value.clone()).unwrap_or_default();
    s.spawn_job(SettingsJob::ForServer {
        server: key.clone(),
        request: SettingsRequest::SetServerCompaction { key: key.clone(), value, previous },
    });
}

pub(crate) fn apply_loaded(
    host: &mut dyn SettingsHost,
    key: ServerKey,
    list: Option<Vec<(String, String, bool)>>,
    current: Option<String>,
    compaction: Option<Buffer>,
    tx: &mut Tx,
) {
    tx.instant();
    let servers = &mut host.settings_pages_mut().servers;
    if let Some(compaction) = compaction {
        servers.compaction.insert(key.clone(), compaction);
    }
    let st = servers.shells.entry(key).or_default();
    if let Some(list) = list {
        st.list = list;
    }
    if let Some(current) = current {
        st.current = current;
    }
}

pub(crate) fn apply_shell_saved(host: &mut dyn SettingsHost, key: ServerKey, previous: String, failed: Option<WireError>, tx: &mut Tx) {
    if let Some(e) = failed {
        tx.instant();
        host.settings_pages_mut().servers.shells.entry(key).or_default().current = previous;
        host.toast_failed_wire(t!("common.requestFailed").into(), &e);
    } else {
        host.on_server_shell_changed(&key);
    }
}

pub(crate) fn apply_compaction_saved(host: &mut dyn SettingsHost, key: ServerKey, previous: Buffer, failed: Option<WireError>, tx: &mut Tx) {
    if let Some(e) = failed {
        tx.instant();
        host.settings_pages_mut().servers.compaction.insert(key, previous);
        host.toast_failed_wire(t!("common.requestFailed").into(), &e);
    }
}

/// Desktop's `ServerHealthIndicator` drawn for `health`.
pub fn status_indicator(p: &Pal, health: Option<&Health>) -> El {
    status_mark(p, indicator(health))
}

/// The health mark itself: 6 wide and 14 tall, or 16 for incompatible warning.
pub fn status_mark(p: &Pal, ind: Indicator) -> El {
    let dot = |color| el().size(6.0, 6.0).my(3.5).radius(3.0).fill(color);
    let slot = || row().w(6.0).h(14.0).center().role("status");
    match ind {
        Indicator::Healthy => dot(widgets::status_ink(p, "connected")),
        Indicator::Unreachable => dot(widgets::status_ink(p, "failed")),
        Indicator::Unknown => dot(p.icon_faint),
        Indicator::Auth => slot().label_static(t!("server.status.authentication")).child(icon(&ic::LOCK, 12.0).color(p.icon_muted)),
        Indicator::Connecting => slot().label_static(t!("server.status.connecting")).child(widgets::loader().size(12.0).build(&kit(p))),
        Indicator::Incompatible => icon(&ic::WARNING, 16.0).color(p.v1_icon_warning),
    }
}

fn handle_add_pick(s: &mut dyn SettingsHost, picked: Option<&str>, tx: &mut Tx) {
    match picked {
        Some("add") => s.open_server_dialog(None, tx),
        Some(key) => s.run_server_add_menu_item(key, tx),
        None => {}
    }
}

#[inline(never)]
fn build_add_server_menu(items: Vec<(String, String)>) -> Menu {
    Menu::new(t!("dialog.server.add.button")).align(Align::End).gap(4.0).min_width(160.0)
        .item(Item::new("add", t!("dialog.server.add.button")))
        .items(items.into_iter().map(|(key, title)| Item::new(key, title)))
}

#[inline(never)]
fn servers_single_sections(p: &Pal, conn_row: El, pref_rows: Option<Vec<El>>) -> Vec<El> {
    let mut out = vec![super::section(p, "settings-server-connection", Some(t!("settings.server.section.connection")), card(p, vec![conn_row]))];
    if let Some(rows) = pref_rows {
        out.push(super::section(p, "settings-server-preferences", Some(t!("settings.tab.preferences")), list(p, "settings-server-preferences-list", rows)));
    }
    out
}

#[inline(never)]
fn servers_multi_card(s: &dyn SettingsHost, p: &Pal, server: &Server, ready: bool, row: El) -> El {
    let selected = &s.settings_pages().server.key;
    let reveal = |target: &str| crate::search::reveal_of(s, target);
    let row = if !ready {
        row
    } else if server.key == *selected {
        super::revealed(p, reveal("settings-shell").or_else(|| reveal("settings-compaction")), 20.0, row)
    } else {
        let key = server.key.as_str();
        let lit = with_prefixed_key("settings-shell:", key, reveal).or_else(|| with_prefixed_key("settings-compaction:", key, reveal));
        super::revealed(p, lit, 20.0, row)
    };
    with_prefixed_key("settings-server-", server.key.as_str(), |k| col().key(k))
        .role("region")
        .label(server.name.clone())
        .w_full()
        .child(card(p, vec![row]))
}

#[inline(never)]
fn servers_page_frame(s: &dyn SettingsHost, p: &Pal, single: bool, add: El, sections: Vec<El>) -> El {
    let title = if single { t!("settings.section.server") } else { t!("settings.tab.servers") };
    let body = col().w_full().gap(32.0).children(sections).children(s.plugin_sections_for_page(p, "servers"));
    page_with(p, "settings-servers-page", header_with(p, title, t!("settings.servers.description"), Some(add)), body, true)
}

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let servers = inventory::list(s);
    let open = s.popup().open_at("settings-add-server");
    let add = ghost_menu_button(p, "settings-add-server", t!("dialog.server.add.button"), Some(&ic::PLUS), true, true, open, move |s: &mut H, tx: &mut Tx| {
        let items = s.server_add_menu_items();
        if items.is_empty() {
            return s.open_server_dialog(None, tx);
        }
        popup::open(s, build_add_server_menu(items), "settings-add-server", tx, |s: &mut H, picked, tx| handle_add_pick(s, picked, tx));
    });
    let single = servers.len() <= 1;
    let sections = if single {
        match servers.first() {
            Some(own) => {
                let conn = connection_row(s, p, own, false);
                let prefs = own.availability.pages_connection().is_some().then(|| super::rows(s, p, 20.0, vec![("settings-compaction", compaction_row(s, p, own))]));
                servers_single_sections(p, conn, prefs)
            }
            None => Vec::new(),
        }
    } else {
        servers.iter().map(|server| {
            let ready = server.availability.pages_connection().is_some();
            servers_multi_card(s, p, server, ready, connection_row(s, p, server, ready))
        }).collect()
    };
    servers_page_frame(s, p, single, add, sections)
}

/// Terminal shell row for the currently selected reachable server, rendered on Settings › Terminal.
pub(crate) fn selected_shell_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Option<(&'static str, El)> {
    let server = inventory::selected(s);
    server.availability.pages_connection()?;
    let st = s.settings_pages().servers.shells.get(&server.key).cloned().unwrap_or_default();
    let key = server.key.clone();
    let control = with_prefixed_key("settings-shell-select-", server.key.as_str(), |anchor| {
        select_cb(s, p, anchor, t!("settings.general.row.shell.title"), options(&st), &st.current, move |s, value, _| set_shell(s, &key, value))
    });
    let desc = if count(s) > 1 {
        format!("{} ({})", t!("settings.general.row.shell.description"), server.name)
    } else {
        t!("settings.general.row.shell.description").to_owned()
    };
    Some(("settings-shell", setting(p, "settings-shell", t!("rune.settings.terminal.row.shell"), &desc, control)))
}

fn compaction_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, server: &Server) -> El {
    let current = s.settings_pages().servers.compaction.get(&server.key).cloned().unwrap_or_default();
    let opts = compaction::options(&current);
    let labels = opts.iter().map(|b| (b.id(), b.label())).collect();
    let key = server.key.clone();
    let title = t!("rune.settings.server.row.compaction.title");
    let control = with_prefixed_key("settings-compaction-select-", server.key.as_str(), |anchor| {
        select_cb(s, p, anchor, title, labels, &current.id(), move |s, id, _| {
            if let Some(value) = opts.iter().find(|b| b.id() == id) {
                set_compaction(s, &key, value.clone());
            }
        })
    });
    setting(p, "settings-compaction", title, t!("rune.settings.server.row.compaction.description"), control)
}

fn card(p: &Pal, rows: Vec<El>) -> El {
    let n = rows.len();
    rows.into_iter().enumerate().fold(
        col().key("settings-server-list").w_full().px(20.0).radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border_muted)),
        |l, (at, r)| if at + 1 < n { l.child(r.pb(16.0)).child(rule(0.5, p.border)).child(el().h(16.0)) } else { l.child(r) },
    )
}

fn status_badge(p: &Pal, key: &'static str, label: &'static str) -> El {
    row()
        .key(key)
        .h(18.0)
        .px(5.0)
        .center()
        .radius(4.0)
        .fill(p.layer2)
        .box_shadow(Pal::ring_in(p.border))
        .child(text(label).font(HIDDEN_BADGE).color(p.muted))
}

#[inline(never)]
fn plugin_fallback_row_frame(p: &Pal, server: &Server, name: &str, hidden: bool, dots: El) -> El {
    let badge = hidden.then_some(("settings-server-hidden-badge", t!("settings.servers.hidden")));
    row().w_full().gap(16.0).center_y()
        .child(server_lead(p, server.health.as_ref(), name.to_owned(), server.address(), badge, hidden))
        .child(dots)
}

#[inline(never)]
fn server_row_wrap(server_key: &ServerKey, inner: El) -> El {
    with_prefixed_key("settings-server-row-", server_key.as_str(), |k| col().key(k)).w_full().py(20.0).child(inner)
}

fn connection_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, server: &Server, prefs_menu: bool) -> El {
    let prefs_key = prefs_menu.then(|| server.key.clone());
    let hidden = s.server_is_hidden(&server.key);
    match &server.kind {
        Kind::Plugin(rec) => {
            let inner = match s.plugin_server_row(p, server.key.as_str()) {
                Some(drawn) => if hidden { drawn.opacity(0.6) } else { drawn },
                None => {
                    let name = if rec.name.is_empty() { server.name.as_str() } else { rec.name.as_str() };
                    let anchor = format!("settings-server-menu-{}", server.key.as_str());
                    let open = s.popup().open_at(&anchor);
                    let dots = server_dots::<H>(p, anchor, name, server.key.clone(), None, prefs_key, open);
                    plugin_fallback_row_frame(p, server, name, hidden, dots)
                }
            };
            server_row_wrap(&server.key, inner)
        }
        Kind::Http(http) => {
            let key = ServerConn::http_server(&http.url).map_or_else(|| ServerKey::new(&http.url), |c| c.key());
            let health = s.server_health(&key);
            let open = with_prefixed_key("settings-server-menu-", &http.url, |k| s.popup().open_at(k));
            server_row_wrap(&server.key, http_row_with::<H>(p, http, health.as_ref(), prefs_key, open, hidden))
        }
        Kind::Own { .. } => own_row::<H>(s, p, server, prefs_key, hidden),
    }
}

/// What the row menu's preference submenus offer, in their rows' order.
#[derive(Default)]
struct Picks {
    shells: Vec<(String, String)>,
    compaction: Vec<Buffer>,
}

/// Radio-style preference submenu, its rows `<prefix>:<index>` (`packages/app/src/servers/registry/row-menu.tsx`
/// `ShellSubmenu`).
fn radio_submenu(title: &'static str, prefix: &str, rows: impl Iterator<Item = (String, bool)>) -> Menu {
    let items = rows.enumerate().map(|(i, (label, on))| Item::new(format!("{prefix}:{i}"), label).checked(on));
    Menu::new(title).min_width(172.0).items(items).hug()
}

fn handle_shell_pick(s: &mut dyn SettingsHost, picked: &str, prefs_key: Option<&ServerKey>, opts: &[(String, String)], tx: &mut Tx) -> bool {
    let Some(idx) = picked.strip_prefix("shell:").and_then(|n| n.parse::<usize>().ok()) else {
        return false;
    };
    if let (Some(key), Some((value, _))) = (prefs_key, opts.get(idx)) {
        tx.instant();
        set_shell(s, key, value);
    }
    true
}

fn handle_compaction_pick(s: &mut dyn SettingsHost, picked: &str, prefs_key: Option<&ServerKey>, opts: &[Buffer], tx: &mut Tx) -> bool {
    let Some(idx) = picked.strip_prefix("compaction:").and_then(|n| n.parse::<usize>().ok()) else {
        return false;
    };
    if let (Some(key), Some(value)) = (prefs_key, opts.get(idx)) {
        tx.instant();
        set_compaction(s, key, value.clone());
    }
    true
}

fn build_server_menu(s: &dyn SettingsHost, server_key: &ServerKey, http_url: Option<&str>, prefs_key: Option<&ServerKey>) -> (Menu, Picks) {
    let is_own = server_key.is_sidecar();
    let local_disabled = is_own && s.local_server_disabled();
    let mut menu = Menu::new(t!("settings.section.server"))
        .align(Align::End)
        .gap(6.0)
        .group(t!("settings.section.server"))
        .item(Item::new("edit", t!("dialog.server.menu.edit")).enabled(http_url.is_some()));
    let picks = if let Some(key) = prefs_key {
        let pages = &s.settings_pages().servers;
        let st = pages.shells.get(key).cloned().unwrap_or_default();
        let shells = options(&st);
        let current = pages.compaction.get(key).cloned().unwrap_or_default();
        let compaction = compaction::options(&current);
        let shell_title = t!("settings.general.row.shell.title");
        let compaction_title = t!("rune.settings.server.row.compaction.title");
        menu = menu
            .submenu("settings-shell-submenu", shell_title, radio_submenu(shell_title, "shell", shells.iter().map(|(v, l)| (l.clone(), *v == st.current))))
            .submenu("settings-compaction-submenu", compaction_title, radio_submenu(compaction_title, "compaction", compaction.iter().map(|b| (b.label(), *b == current))));
        Picks { shells, compaction }
    } else {
        Picks::default()
    };
    if !local_disabled {
        if s.server_is_hidden(server_key) {
            menu = menu.item(Item::new("show", t!("server.menu.show")));
        } else if s.server_can_hide(server_key) {
            menu = menu.item(Item::new("hide", t!("server.menu.hide")));
        }
    }
    if is_own && s.can_toggle_local_server() {
        if local_disabled {
            menu = menu.item(Item::new("enable-local", t!("rune.server.menu.enableLocal")).enabled(!s.local_server_forced_disabled()));
        } else {
            menu = menu.item(Item::new("disable-local", t!("rune.server.menu.disableLocal")));
        }
    }
    let plugin_items = s.server_row_menu_items(server_key.as_str());
    if !plugin_items.is_empty() {
        menu = menu.separator();
        for (key, title, enabled) in plugin_items {
            menu = menu.item(Item::new(format!("plugin:{key}"), title).enabled(enabled));
        }
    }
    if http_url.is_some() {
        menu = menu.separator().item(Item::new("remove", format!("{}…", t!("dialog.server.menu.remove"))));
    }
    let sign_out = match http_url {
        Some(url) => s.is_page_server(url),
        None => is_own && s.can_page_sign_out(),
    };
    let menu = if sign_out { menu.separator().item(Item::new("sign-out", t!("rune.web.signOut"))) } else { menu };
    (menu, picks)
}

fn handle_server_menu_pick(
    s: &mut dyn SettingsHost,
    server_key: &ServerKey,
    http_url: Option<&str>,
    prefs_key: Option<&ServerKey>,
    picks: &Picks,
    picked: Option<&str>,
    tx: &mut Tx,
) {
    match picked {
        Some(p) if handle_shell_pick(s, p, prefs_key, &picks.shells, tx) || handle_compaction_pick(s, p, prefs_key, &picks.compaction, tx) => {}
        Some(p) if let Some(item_key) = p.strip_prefix("plugin:") => s.run_server_row_menu_item(item_key, server_key.as_str(), tx),
        Some("show") => {
            tx.instant();
            s.set_server_hidden(server_key, false, tx);
        }
        Some("hide") => {
            tx.instant();
            s.set_server_hidden(server_key, true, tx);
        }
        Some("disable-local") => s.set_disable_local_server(true, tx),
        Some("enable-local") => s.set_disable_local_server(false, tx),
        Some("sign-out") => s.page_sign_out(),
        Some("edit") => {
            if let Some(url) = http_url {
                s.open_server_dialog(Some(url), tx);
            }
        }
        Some("remove") => {
            if let Some(url) = http_url {
                s.ask_remove_http_server(url, tx);
            }
        }
        _ => {}
    }
}

fn server_dots<H: SettingsHost + PopupHost + 'static>(
    p: &Pal,
    anchor: String,
    label: &str,
    server_key: ServerKey,
    http_url: Option<String>,
    prefs_key: Option<ServerKey>,
    open: bool,
) -> El {
    let anchor_open = anchor.clone();
    popup::dots_menu_button::<H>(p, anchor, format!("{}: {label}", t!("common.moreOptions")), 20.0, open, move |s: &mut H, tx: &mut Tx| {
        if let Some(key) = &prefs_key
            && !s.settings_pages().servers.shells.contains_key(key)
        {
            s.spawn_job(SettingsJob::ForServer {
                server: key.clone(),
                request: SettingsRequest::LoadServerPreferences { key: key.clone() },
            });
        }
        let (menu, picks) = build_server_menu(s, &server_key, http_url.as_deref(), prefs_key.as_ref());
        let (skey, url, key) = (server_key.clone(), http_url.clone(), prefs_key.clone());
        popup::open(s, menu, anchor_open.clone(), tx, move |s: &mut H, picked, tx| {
            handle_server_menu_pick(s, &skey, url.as_deref(), key.as_ref(), &picks, picked, tx);
        });
    })
}

fn server_lead(p: &Pal, health: Option<&Health>, name: String, url: String, badge: Option<(&'static str, &'static str)>, dimmed: bool) -> El {
    let lead = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(10.0)
        .items_start()
        .child(status_indicator(p, health))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(6.0)
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .min_w(0.0)
                        .child(text(name).font(BODY_MED.lh(16.0)).color(p.text).truncate().shrink().min_w(0.0))
                        .children(badge.map(|(k, label)| status_badge(p, k, label))),
                )
                .children((!url.is_empty()).then(|| text(url).font(META).color(p.muted).truncate())),
        );
    if dimmed { lead.opacity(0.6) } else { lead }
}

#[inline(never)]
fn own_row_frame(p: &Pal, server: &Server, disabled: bool, hidden: bool, enable: Option<El>, dots: El) -> El {
    let badge = if disabled {
        Some(("settings-server-disabled-badge", t!("rune.settings.servers.disabled")))
    } else if hidden {
        Some(("settings-server-hidden-badge", t!("settings.servers.hidden")))
    } else {
        None
    };
    row().key("settings-server-local").w_full().py(20.0).gap(16.0).center_y()
        .child(server_lead(p, server.health.as_ref(), server.name.clone(), server.address(), badge, hidden || disabled))
        .child(row().gap(8.0).center_y().children(enable).child(dots))
}

#[allow(deprecated)]
fn own_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, server: &Server, prefs_key: Option<ServerKey>, hidden: bool) -> El {
    let disabled = s.local_server_disabled();
    let forced = s.local_server_forced_disabled();
    let open = s.popup().open_at("settings-server-menu");
    let dots = server_dots::<H>(p, "settings-server-menu".to_owned(), &server.name, server.key.clone(), None, prefs_key, open);
    let enable = (disabled && s.can_toggle_local_server()).then(|| {
        let mut btn = widgets::button(t!("rune.server.menu.enableLocal"), ButtonVariant::Neutral)
            .size(rune_kit::ButtonSize::Small)
            .disabled(forced)
            .on_press(|s: &mut H, tx: &mut Tx| s.set_disable_local_server(false, tx))
            .build(&kit(p))
            .key("settings-server-enable-local");
        if forced {
            btn = btn.help(t!("rune.settings.servers.localForcedDisabled"));
        }
        btn
    });
    own_row_frame(p, server, disabled, hidden, enable, dots)
}

fn open_edit_http(s: &mut dyn SettingsHost, url: &str, tx: &mut Tx) {
    s.open_server_dialog(Some(url), tx);
}

/// A server added by address (`ServerConnectionRow`'s own row), inside its card's padding.
#[allow(deprecated)]
pub fn http_row<H: SettingsHost + PopupHost + 'static>(p: &Pal, server: &HttpServer, health: Option<&Health>) -> El {
    http_row_with::<H>(p, server, health, None, false, false)
}

#[inline(never)]
fn http_row_frame(p: &Pal, server: &HttpServer, health: Option<&Health>, hidden: bool, authenticate: Option<El>, dots: El) -> El {
    let badge = hidden.then_some(("settings-server-hidden-badge", t!("settings.servers.hidden")));
    row().w_full().gap(16.0).center_y()
        .child(server_lead(p, health, server.label(), server.url.clone(), badge, hidden))
        .child(row().gap(8.0).center_y().children(authenticate).child(dots))
}

#[allow(deprecated)]
fn http_row_with<H: SettingsHost + PopupHost + 'static>(p: &Pal, server: &HttpServer, health: Option<&Health>, prefs_key: Option<ServerKey>, open: bool, hidden: bool) -> El {
    let anchor = format!("settings-server-menu-{}", server.url);
    let server_key = ServerConn::http_server(&server.url).map_or_else(|| ServerKey::new(&server.url), |c| c.key());
    let dots = server_dots::<H>(p, anchor, server.name.as_deref().unwrap_or(&server.url), server_key, Some(server.url.clone()), prefs_key, open);
    let authenticate = is_unauthorized(health).then(|| {
        let url = server.url.clone();
        let btn = widgets::button(t!("server.action.authenticate"), ButtonVariant::Neutral)
            .size(rune_kit::ButtonSize::Small)
            .on_press(move |s: &mut H, tx: &mut Tx| open_edit_http(s, &url, tx))
            .build(&kit(p));
        with_prefixed_key("settings-server-authenticate-", &server.url, |k| btn.key(k))
    });
    http_row_frame(p, server, health, hidden, authenticate, dots)
}

/// Desktop's `SettingsServerSwitcher` on a per-server page's header ([`switcher::view`]).
pub fn switcher<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    switcher::view(s, p)
}
