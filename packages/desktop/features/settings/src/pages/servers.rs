//! Saved servers on Settings › Link (`settings/servers/servers.tsx`, `servers/registry/row-menu.tsx`):
//! each server's connection (health, name, address, and row menu) heads its card ([`inventory`]).
//! Terminal shell, from the server's shells and written to its global config, sits on
//! Settings › Terminal and, with several servers, in a submenu of each reachable server's
//! `...` row menu (`anomalyco/opencode#63539`).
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
use opencode_servers::ServerConn;
use opencode_servers::health::{Health, Indicator, indicator, is_unauthorized};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, BODY_MED};
use rune::{Align, El, Tx, col, el, icon, row, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::select_cb;
use crate::host::{HttpServer, SettingsHost};
use crate::jobs::{SettingsJob, SettingsRequest};
use crate::setting;
use inventory::{Kind, Server};

const META: rune::TextStyle = rune::TextStyle::new(12.0, 440.0).lh(16.0);
const HIDDEN_BADGE: rune::TextStyle = rune::TextStyle::new(11.0, 530.0).lh(14.0);

/// What the page read: each server's shells and its global config's choice.
#[derive(Default)]
pub struct State {
    pub shells: HashMap<ServerKey, Shells>,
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
            request: SettingsRequest::LoadServerShells { key },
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

struct WireShellInfo(Option<String>);

strict_map!('de, WireShellInfo, WireShellInfo(None), |map| {
    let mut shell = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "shell" {
            shell = map.next_value::<StrictLenientString>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireShellInfo(shell))
});

enum WireShellConfigEntry {
    Directory,
    Document(Option<String>),
    Other,
}

strict_map!('de, WireShellConfigEntry, WireShellConfigEntry::Other, |map| {
    let mut ty = None;
    let mut shell = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = map.next_value::<StrictLenientStr<'de>>()?.0,
            "info" => shell = map.next_value::<WireShellInfo>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(match ty.as_deref() {
        Some("directory") => WireShellConfigEntry::Directory,
        Some("document") => WireShellConfigEntry::Document(shell),
        _ => WireShellConfigEntry::Other,
    })
});

struct WireGlobalShell(Option<String>);

impl<'de> Deserialize<'de> for WireGlobalShell {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireGlobalShell, WireGlobalShell(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireGlobalShell, A::Error> {
                strict_drain_map(map)?;
                Ok(WireGlobalShell(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireGlobalShell, A::Error> {
                let mut last: Option<String> = None;
                while let Some(entry) = seq.next_element::<WireShellConfigEntry>()? {
                    match entry {
                        WireShellConfigEntry::Directory => {
                            strict_drain_seq(seq)?;
                            break;
                        }
                        WireShellConfigEntry::Document(Some(shell)) => last = Some(shell),
                        WireShellConfigEntry::Document(None) | WireShellConfigEntry::Other => {}
                    }
                }
                Ok(WireGlobalShell(Some(last.unwrap_or_default())))
            }
        }
        d.deserialize_any(V)
    }
}

/// Streams `GET /api/config` JSON bytes directly into the global shell value without building a
/// `serde_json::Value` DOM (returning `None` for non-array roots).
pub fn parse_global_shell_bytes(bytes: &[u8]) -> Result<Option<String>, String> {
    opencode_kit::json::from_slice::<WireGlobalShell>(bytes)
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

/// `+ Add server`: opens the server dialog directly, or a menu including plugin-contributed
/// `server.add` items (such as SSH and WSL) when any exist.
pub(crate) fn add_button<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    const ANCHOR: &str = "settings-add-server";
    widgets::button(t!("dialog.server.add.button"), ButtonVariant::Neutral)
        .icon(&ic::PLUS)
        .expanded(s.popup().open_at(ANCHOR))
        .build(&kit(p))
        .menu_button(ANCHOR, |s: &mut H, tx: &mut Tx| {
            let items = s.server_add_menu_items();
            if items.is_empty() {
                return s.open_server_dialog(None, tx);
            }
            popup::open(s, build_add_server_menu(items), ANCHOR, tx, |s: &mut H, picked, tx| handle_add_pick(s, picked, tx));
        })
        .key(ANCHOR)
}

/// How a server's row sits on Settings › Link.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fold {
    /// The only server, or a disabled local one: nothing to pick.
    Fixed,
    Open,
    Shut,
}

/// One server's row on Settings › Link, and whether its linked devices show under it.
pub(crate) struct Entry {
    pub key: ServerKey,
    pub open: bool,
    /// Whether rows carry a disclosure chevron.
    pub folds: bool,
    pub header: El,
}

/// Every server's row for Settings › Link, kept for a single local server too so its status,
/// address and `...` menu (Disable local server) stay reachable. With several, pressing a row
/// makes it Settings' server, as the switcher does on other pages.
pub(crate) fn entries<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Vec<Entry> {
    let servers = inventory::list(s);
    let selected = inventory::selected(s).key;
    let disabled = s.local_server_disabled();
    let multi = servers.len() > 1;
    let pickable = |x: &Server| !(disabled && x.key.is_sidecar());
    let choice = servers.iter().filter(|x| pickable(x)).count() > 1;
    servers
        .iter()
        .map(|server| {
            let open = server.key == selected;
            let ready = server.availability.pages_connection().is_some();
            let fold = match (choice && pickable(server), open) {
                (false, _) => Fold::Fixed,
                (true, true) => Fold::Open,
                (true, false) => Fold::Shut,
            };
            let pick = (fold == Fold::Shut).then(|| {
                let key = server.key.clone();
                rune::TxHandler::new(move |s: &mut H, tx: &mut Tx| switcher::select(s, &key, tx))
            });
            let slot = Slot { fold, pick };
            Entry { key: server.key.clone(), open, folds: choice, header: connection_row(s, p, server, multi && ready, slot) }
        })
        .collect()
}

struct Slot {
    fold: Fold,
    pick: Option<rune::TxHandler>,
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

/// A 32 pt tile holding `glyph`, with `mark` pinned to its lower corner.
pub(crate) fn tile(p: &Pal, glyph: &'static rune::Icon, ink: rune::Color, mark: Option<rune::Color>) -> El {
    el().size(32.0, 32.0).shrink_by(0.0).radius(8.0).center().fill(p.layer2).box_shadow(Pal::ring_in(p.border))
        .child(icon(glyph, 16.0).color(ink))
        .children(mark.map(|c| {
            el().pin(None, None, Some(-3.0), Some(-3.0)).size(11.0, 11.0).radius(5.5).center().fill(p.layer1)
                .child(el().size(7.0, 7.0).radius(3.5).fill(c))
        }))
}

fn server_tile(p: &Pal, glyph: &'static rune::Icon, health: Option<&Health>) -> El {
    let dot = |c| tile(p, glyph, p.icon, Some(c));
    match indicator(health) {
        Indicator::Healthy => dot(widgets::status_ink(p, "connected")),
        Indicator::Unreachable => dot(widgets::status_ink(p, "failed")),
        Indicator::Unknown => dot(p.icon_faint),
        Indicator::Auth => tile(p, &ic::LOCK, p.icon_muted, None).role("status").label_static(t!("server.status.authentication")),
        Indicator::Incompatible => tile(p, &ic::WARNING, p.v1_icon_warning, None),
        Indicator::Connecting => el().size(32.0, 32.0).shrink_by(0.0).radius(8.0).center().fill(p.layer2).box_shadow(Pal::ring_in(p.border))
            .role("status").label_static(t!("server.status.connecting")).child(widgets::loader().size(14.0).build(&kit(p))),
    }
}

fn chevron(p: &Pal, fold: Fold) -> Option<El> {
    let glyph = match fold {
        Fold::Fixed => return None,
        Fold::Open => icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted),
        Fold::Shut => icon(&ic::CHEVRON_RIGHT, 16.0).mirror_in_rtl().color(p.icon_muted).group_color(p.icon),
    };
    Some(el().size(16.0, 16.0).shrink_by(0.0).mx(-2.0).center().child(glyph))
}

fn pick_target(p: &Pal, target: El, name: &str, fold: Fold, pick: Option<rune::TxHandler>) -> El {
    if fold == Fold::Fixed {
        return target;
    }
    let target = target.key("settings-server-pick").role("button").label(name.to_owned()).expanded(fold == Fold::Open);
    match pick {
        Some(pick) => target.focus_inset(p).hover_group_focus().on_press(pick),
        None => target,
    }
}

/// A server's row: its lead, which picks the server, beside its own actions.
#[inline(never)]
fn header_row(p: &Pal, frame: El, name: &str, lead: El, actions: Vec<El>, slot: Slot) -> El {
    let lead = row().grow(1.0).shrink().min_w(0.0).py(14.0).pl(16.0).gap(12.0).center_y().radius(8.0)
        .children(chevron(p, slot.fold)).child(lead);
    let frame = if slot.pick.is_some() { frame.radius(8.0).hover(p.hover) } else { frame };
    frame.w_full().pr(12.0).gap(12.0).center_y()
        .child(pick_target(p, lead, name, slot.fold, slot.pick))
        .child(row().gap(8.0).center_y().children(actions))
}

fn connection_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, server: &Server, shell_menu: bool, slot: Slot) -> El {
    let shell_key = shell_menu.then(|| server.key.clone());
    let hidden = s.server_is_hidden(&server.key);
    let frame = with_prefixed_key("settings-server-row-", server.key.as_str(), |k| row().key(k));
    match &server.kind {
        Kind::Plugin(rec) => {
            if let Some(drawn) = s.plugin_server_row(p, server.key.as_str()) {
                // The plugin owns the row's insides, so the chevron is its own target and a
                // press on the row's empty space falls through to the frame.
                let drawn = if hidden { drawn.opacity(0.6) } else { drawn };
                let toggle = chevron(p, slot.fold).map(|c| {
                    pick_target(p, row().size(24.0, 32.0).mx(-4.0).center().radius(6.0).child(c), &server.name, slot.fold, slot.pick.clone())
                });
                let frame = frame.w_full().px(16.0).py(14.0).min_h(60.0).gap(12.0).center_y()
                    .children(toggle)
                    .child(col().grow(1.0).shrink().min_w(0.0).child(drawn));
                return match slot.pick {
                    Some(pick) => frame.on_press(pick).focusable(false),
                    None => frame,
                };
            }
            let name = if rec.name.is_empty() { server.name.as_str() } else { rec.name.as_str() };
            let anchor = format!("settings-server-menu-{}", server.key.as_str());
            let open = s.popup().open_at(&anchor);
            let dots = server_dots::<H>(p, anchor, name, server.key.clone(), None, shell_key, open);
            let badge = hidden.then_some(("settings-server-hidden-badge", t!("settings.servers.hidden")));
            let lead = server_lead(p, &ic::SERVER, server.health.as_ref(), name.to_owned(), server.address(), badge, hidden);
            header_row(p, frame, name, lead, vec![dots], slot)
        }
        Kind::Http(http) => {
            let key = ServerConn::http_server(&http.url).map_or_else(|| ServerKey::new(&http.url), |c| c.key());
            let health = s.server_health(&key);
            let open = with_prefixed_key("settings-server-menu-", &http.url, |k| s.popup().open_at(k));
            let (lead, actions) = http_row_parts::<H>(p, http, health.as_ref(), shell_key, open, hidden);
            header_row(p, frame, &http.label(), lead, actions, slot)
        }
        Kind::Own { .. } => own_row::<H>(s, p, server, shell_key, hidden, slot),
    }
}
/// Radio-style Terminal shell submenu (`packages/app/src/servers/registry/row-menu.tsx` `ShellSubmenu`).
fn shell_submenu(opts: &[(String, String)], current: &str) -> Menu {
    let items = opts.iter().enumerate().map(|(i, (val, label))| {
        Item::new(format!("shell:{i}"), label.clone()).checked(val == current)
    });
    Menu::new(t!("settings.general.row.shell.title"))
        .min_width(172.0)
        .items(items)
        .hug()
}

fn handle_shell_pick(s: &mut dyn SettingsHost, picked: &str, shell_key: Option<&ServerKey>, opts: &[(String, String)], tx: &mut Tx) -> bool {
    let Some(idx) = picked.strip_prefix("shell:").and_then(|n| n.parse::<usize>().ok()) else {
        return false;
    };
    if let (Some(key), Some((value, _))) = (shell_key, opts.get(idx)) {
        tx.instant();
        set_shell(s, key, value);
    }
    true
}

fn build_server_menu(s: &dyn SettingsHost, server_key: &ServerKey, http_url: Option<&str>, shell_key: Option<&ServerKey>) -> (Menu, Vec<(String, String)>) {
    let is_own = server_key.is_sidecar();
    let local_disabled = is_own && s.local_server_disabled();
    let mut menu = Menu::new(t!("settings.section.server"))
        .align(Align::End)
        .gap(6.0)
        .group(t!("settings.section.server"))
        .item(Item::new("edit", t!("dialog.server.menu.edit")).enabled(http_url.is_some()));
    let opts = if let Some(key) = shell_key {
        let st = s.settings_pages().servers.shells.get(key).cloned().unwrap_or_default();
        let opts = options(&st);
        menu = menu.submenu("settings-shell-submenu", t!("settings.general.row.shell.title"), shell_submenu(&opts, &st.current));
        opts
    } else {
        Vec::new()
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
    (menu, opts)
}

fn handle_server_menu_pick(
    s: &mut dyn SettingsHost,
    server_key: &ServerKey,
    http_url: Option<&str>,
    shell_key: Option<&ServerKey>,
    opts: &[(String, String)],
    picked: Option<&str>,
    tx: &mut Tx,
) {
    match picked {
        Some(p) if handle_shell_pick(s, p, shell_key, opts, tx) => {}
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
    shell_key: Option<ServerKey>,
    open: bool,
) -> El {
    let anchor_open = anchor.clone();
    popup::dots_menu_button::<H>(p, anchor, format!("{}: {label}", t!("common.moreOptions")), 24.0, open, move |s: &mut H, tx: &mut Tx| {
        if let Some(key) = &shell_key
            && !s.settings_pages().servers.shells.contains_key(key)
        {
            s.spawn_job(SettingsJob::ForServer {
                server: key.clone(),
                request: SettingsRequest::LoadServerShells { key: key.clone() },
            });
        }
        let (menu, opts) = build_server_menu(s, &server_key, http_url.as_deref(), shell_key.as_ref());
        let (skey, url, key) = (server_key.clone(), http_url.clone(), shell_key.clone());
        popup::open(s, menu, anchor_open.clone(), tx, move |s: &mut H, picked, tx| {
            handle_server_menu_pick(s, &skey, url.as_deref(), key.as_ref(), &opts, picked, tx);
        });
    })
}

fn server_lead(p: &Pal, glyph: &'static rune::Icon, health: Option<&Health>, name: String, url: String, badge: Option<(&'static str, &'static str)>, dimmed: bool) -> El {
    let lead = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(12.0)
        .center_y()
        .child(server_tile(p, glyph, health))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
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
fn own_row_frame(p: &Pal, server: &Server, disabled: bool, hidden: bool, actions: Vec<El>, slot: Slot) -> El {
    let badge = if disabled {
        Some(("settings-server-disabled-badge", t!("rune.settings.servers.disabled")))
    } else if hidden {
        Some(("settings-server-hidden-badge", t!("settings.servers.hidden")))
    } else {
        None
    };
    let local = server.connection.as_ref().is_none_or(|c| c.is_local_builtin());
    let glyph = if local { &ic::MONITOR } else { &ic::SERVER };
    let lead = server_lead(p, glyph, server.health.as_ref(), server.name.clone(), server.address(), badge, hidden || disabled);
    header_row(p, row().key("settings-server-local"), &server.name, lead, actions, slot)
}
#[allow(deprecated)]
fn own_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, server: &Server, shell_key: Option<ServerKey>, hidden: bool, slot: Slot) -> El {
    let disabled = s.local_server_disabled();
    let forced = s.local_server_forced_disabled();
    let open = s.popup().open_at("settings-server-menu");
    let dots = server_dots::<H>(p, "settings-server-menu".to_owned(), &server.name, server.key.clone(), None, shell_key, open);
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
    own_row_frame(p, server, disabled, hidden, enable.into_iter().chain([dots]).collect(), slot)
}

fn open_edit_http(s: &mut dyn SettingsHost, url: &str, tx: &mut Tx) {
    s.open_server_dialog(Some(url), tx);
}

/// A server added by address (`ServerConnectionRow`'s own row), inside its card's padding.
pub fn http_row<H: SettingsHost + PopupHost + 'static>(p: &Pal, server: &HttpServer, health: Option<&Health>) -> El {
    let (lead, actions) = http_row_parts::<H>(p, server, health, None, false, false);
    row().w_full().gap(12.0).center_y().child(lead).child(row().gap(8.0).center_y().children(actions))
}

#[inline(never)]
fn http_lead(p: &Pal, server: &HttpServer, health: Option<&Health>, hidden: bool) -> El {
    let badge = hidden.then_some(("settings-server-hidden-badge", t!("settings.servers.hidden")));
    let address = if opencode_kit::client::parse_p2p_url(&server.url).is_some() {
        "P2P".to_owned()
    } else {
        server.url.clone()
    };
    server_lead(p, &ic::SERVER, health, server.label(), address, badge, hidden)
}

#[allow(deprecated)]
fn http_row_parts<H: SettingsHost + PopupHost + 'static>(p: &Pal, server: &HttpServer, health: Option<&Health>, shell_key: Option<ServerKey>, open: bool, hidden: bool) -> (El, Vec<El>) {    let anchor = format!("settings-server-menu-{}", server.url);
    let server_key = ServerConn::http_server(&server.url).map_or_else(|| ServerKey::new(&server.url), |c| c.key());
    let dots = server_dots::<H>(p, anchor, server.name.as_deref().unwrap_or(&server.url), server_key, Some(server.url.clone()), shell_key, open);
    let authenticate = is_unauthorized(health).then(|| {
        let url = server.url.clone();
        let btn = widgets::button(t!("server.action.authenticate"), ButtonVariant::Neutral)
            .size(rune_kit::ButtonSize::Small)
            .on_press(move |s: &mut H, tx: &mut Tx| open_edit_http(s, &url, tx))
            .build(&kit(p));
        with_prefixed_key("settings-server-authenticate-", &server.url, |k| btn.key(k))
    });
    (http_lead(p, server, health, hidden), authenticate.into_iter().chain([dots]).collect())
}

/// Desktop's `SettingsServerSwitcher` on a per-server page's header ([`switcher::view`]).
pub fn switcher<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    switcher::view(s, p)
}
