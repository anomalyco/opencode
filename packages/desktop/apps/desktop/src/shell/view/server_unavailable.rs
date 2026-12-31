//! What a session or draft tab shows instead of itself while its server can't serve it (`session/server-unavailable-panel.tsx`): `ServerUnavailablePanel`
//! (unreachable, or an incompatible version) and `ServerSignedOutPanel` (the server refused our credentials). A plugin server's own cover (`PluginServerCover`) is the plugin host's.

use std::borrow::Cow;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_servers::health::{self, Health};
use rune::{El, Tx, col, icon, row, text, text_static};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use crate::App;
use crate::palette::Pal;
use crate::servers::runtime;

/// `text-16-medium`: 16 on 28.8 at 530.
const TITLE: rune::TextStyle = rune::TextStyle::new(16.0, 530.0).lh(28.8);
/// The panel's body, 13 on 24 at 440 (`text-13-regular` inherits the page's line height).
const BODY: rune::TextStyle = rune::TextStyle::new(13.0, 440.0).lh(24.0);
/// The session id: IBM Plex Mono 13 at 530 on 16.
const ID: rune::TextStyle = rune::TextStyle::new(13.0, 530.0).mono().lh(16.0);

/// Why a route's server can't serve it (`ServerUnavailablePanel`'s `reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason { Unreachable, Incompatible }

/// What covers a routed session or draft before its own page (`route.tsx:93-135`, `new-session/route.tsx:42-102`): the plugin's cover, then signed out, then an incompatible server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover { SignedOut, Incompatible }

/// The cover over a route on `server`, if any.
pub fn cover(server: &ServerKey) -> Option<Cover> {
    if runtime::signed_out(server) { Some(Cover::SignedOut) } else { health::is_incompatible(runtime::health(server).as_ref()).then_some(Cover::Incompatible) }
}

/// Whether `server`'s health says nothing answers it (`unreachable | stopped`), so a session it hasn't given shows the unreachable panel.
pub fn unreachable(server: &ServerKey) -> bool {
    // One registry read (it clones the `Health`), shared by both checks.
    let h = runtime::health(server);
    matches!(h, Some(Health::Stopped)) || health::is_failed(h.as_ref()) && !runtime::signed_out(server)
}

/// How a session or draft state panel dismisses itself: closes a root/draft tab, or returns from a
/// child session back to its parent session without closing the parent tab.
#[derive(Clone, Copy, Debug)]
pub enum Dismiss<'a> {
    CloseTab(&'a str),
    BackToParent { child: &'a str, parent: &'a str },
}

/// The panel for `cover` over a route on `server`; `close` names the tab its Close tab button closes.
pub fn panel(p: &Pal, cover: Cover, server: &ServerKey, close: Option<&str>) -> El {
    match cover {
        Cover::SignedOut => signed_out(p, server),
        Cover::Incompatible => unavailable(p, Reason::Incompatible, server, close.map(Dismiss::CloseTab)),
    }
}

/// `SessionStatePanel`'s frame: centred, 24 in from the sides, 168 clear below, 16 up (`h-full px-6 pb-42 -mt-4 ... gap-4`).
fn frame(key: &str, children: Vec<El>) -> El {
    col().key(key).grow(1.0).w_full().min_h(0.0).px(24.0).pb(168.0 + 32.0).items_center().justify_center().gap(16.0).children(children)
}

fn cow_text(content: Cow<'static, str>) -> El {
    match content {
        Cow::Borrowed(s) => text_static(s),
        Cow::Owned(s) => text(s),
    }
}

fn heading(p: &Pal, title: &'static str, description: Cow<'static, str>) -> El {
    col().items_center().gap(8.0)
        .child(text_static(title).font(TITLE).color(p.text).max_w(448.0).wrap().align(rune::Align::Center))
        .child(cow_text(description).font(BODY).color(p.v1_text_weak).max_w(448.0).wrap().align(rune::Align::Center))
}

fn dismiss_button(p: &Pal, dismiss: Dismiss<'_>) -> El {
    let kit = crate::palette::kit(p);
    match dismiss {
        Dismiss::CloseTab(tab) => {
            let tab = tab.to_owned();
            crate::widgets::button(t!("session.error.notFound.closeTab"), ButtonVariant::Neutral)
                .icon(&ic::XMARK_SMALL)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if s.session_list_surface() {
                        s.go_home(tx);
                    } else {
                        s.close_tab(&tab, tx);
                    }
                })
                .build(&kit)
                .key("session-state-close")
        }
        Dismiss::BackToParent { child, parent } => {
            let (child, parent) = (child.to_owned(), parent.to_owned());
            crate::widgets::button(t!("session.child.backToParent"), ButtonVariant::Neutral)
                .icon(&ic::ARROW_LEFT)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    crate::session_state::return_to_parent(s, &child, &parent, tx);
                })
                .build(&kit)
                .key("session-state-back")
        }
    }
}

/// `ServerUnavailablePanel`: the hexagonal warning in the danger ink, why, an actionable
/// recovery control ("Sign in / Reload" on SSO/proxy interception or "Reconnect" on unreachable),
/// and Close tab (or Main session for a child route).
pub fn unavailable(p: &Pal, reason: Reason, server: &ServerKey, dismiss: Option<Dismiss<'_>>) -> El {
    let name = runtime::label(server);
    let intercepted = reason == Reason::Unreachable && is_server_intercepted(server);
    let (key, title, description) = match reason {
        Reason::Unreachable if intercepted => (
            "session-unreachable",
            t!("session.error.signedOut"),
            Cow::Borrowed(t!("rune.session.interceptedCopy")),
        ),
        Reason::Unreachable => (
            "session-unreachable",
            t!("session.error.unreachable"),
            Cow::Owned(t!("session.error.unreachable.description", server = name)),
        ),
        Reason::Incompatible => {
            let version = health::version(runtime::health(server).as_ref()).unwrap_or("1").to_owned();
            ("session-incompatible", t!("session.error.incompatible"), Cow::Owned(t!("session.error.incompatible.description", server = name, version = version)))
        }
    };
    let mut children = vec![icon(&ic::OUTLINE_HEXAGONAL_WARNING, 20.0).color(p.danger), heading(p, title, description)];
    let mut actions = Vec::new();
    if reason == Reason::Unreachable {
        let action = Recovery::for_unavailable(server, intercepted);
        let btn = crate::widgets::button(action.label(), ButtonVariant::Neutral)
            .on_press(move |s: &mut App, tx: &mut Tx| action.run(s, tx))
            .build(&crate::palette::kit(p))
            .key("session-state-recover");
        actions.push(btn);
    }
    if let Some(d) = dismiss {
        actions.push(dismiss_button(p, d));
    }
    if actions.len() == 1 {
        children.extend(actions);
    } else if !actions.is_empty() {
        children.push(row().key("session-state-actions").gap(8.0).center_y().children(actions));
    }
    frame(key, children)
}

/// How the user recovers from a signed-out or SSO-intercepted server in [`signed_out`],
/// [`signed_out_status`], [`unavailable`], and Home's server auth action so no server kind ends
/// at a bare non-interactive label or "Close tab" dead end.
#[derive(Clone, Debug)]
enum Recovery {
    /// A server saved in `servers.json`: open Edit server to update its password or pairing link.
    EditSaved(String),
    /// The browser page's own server (`apps/web`): drop the saved password and show sign-in again.
    PageSignIn,
    /// The browser page hit an SSO/Cloudflare Access login wall or redirect: reload the page to
    /// complete interactive sign-in (falling back to reconnect/health nudge if reload unavailable).
    PageReload(ServerKey),
    /// A plugin-contributed server: run the plugin's authenticate/reconnect handler, falling back to Settings › Servers if none exists.
    Plugin(ServerKey),
    /// The app's managed local sidecar (`ServerKey::sidecar()`): re-discover `service.json` and reconnect/restart the local background service.
    ReconnectLocal,
    /// Wake reconnects and nudge health directly for `server`.
    Reconnect(ServerKey),
    /// An explicit `--server` / `OPENCODE_SERVER_URL` or unlisted server not in `servers.json`: nudge health and open Settings › Servers so the user can inspect or add it.
    OpenServerSettings(ServerKey),
}

impl Recovery {
    fn for_server(server: &ServerKey) -> Self {
        let intercepted = is_server_intercepted(server);
        match saved_url(server) {
            Some(url)
                if !(intercepted
                    && can_reload_page()
                    && crate::page_sign_in::is_page_server(&url)) =>
            {
                Self::EditSaved(url)
            }
            _ if intercepted && can_reload_page() => Self::PageReload(server.clone()),
            _ if server.is_sidecar() && crate::page_sign_in::can_sign_out() => Self::PageSignIn,
            _ if server.is_sidecar() && is_managed_sidecar() => Self::ReconnectLocal,
            _ if !server.is_sidecar() && is_plugin_server(server) => Self::Plugin(server.clone()),
            _ => Self::OpenServerSettings(server.clone()),
        }
    }

    fn for_unavailable(server: &ServerKey, intercepted: bool) -> Self {
        if intercepted {
            if can_reload_page() {
                return Self::PageReload(server.clone());
            }
            return Self::for_server(server);
        }
        if server.is_sidecar() && is_managed_sidecar() {
            Self::ReconnectLocal
        } else {
            Self::Reconnect(server.clone())
        }
    }

    fn label(&self) -> Cow<'static, str> {
        match self {
            Self::PageReload(_) => Cow::Owned(format!("{} / {}", t!("rune.browser.prompt.auth.signIn"), t!("rune.browser.menu.reload"))),
            Self::EditSaved(_) | Self::PageSignIn | Self::Plugin(_) => Cow::Borrowed(t!("session.error.signedOut.signIn")),
            Self::ReconnectLocal | Self::Reconnect(_) | Self::OpenServerSettings(_) => Cow::Borrowed(t!("project.start.reconnect")),
        }
    }

    fn run(&self, s: &mut App, tx: &mut Tx) {
        match self {
            Self::EditSaved(url) => crate::servers::dialog::open(s, Some(url), tx),
            Self::PageSignIn => {
                if crate::servers::registry::list(s).len() > 1 {
                    crate::servers::dialog::open_page_server(s, tx);
                } else {
                    crate::page_sign_in::sign_out();
                }
            }
            Self::PageReload(key) => {
                tx.instant();
                if !reload_page() {
                    wake(s, key, tx);
                }
            }
            Self::Plugin(key) => {
                tx.instant();
                if !crate::plugin_host::servers::reauthenticate(s, key.as_str(), tx) { open_server_settings(s, key, tx); }
            }
            Self::ReconnectLocal => {
                tx.instant();
                wake(s, &ServerKey::sidecar(), tx);
                if crate::launch::offline(s) { crate::launch::retry(s, tx); }
            }
            Self::Reconnect(key) => {
                tx.instant();
                wake(s, key, tx);
            }
            Self::OpenServerSettings(key) => { tx.instant(); open_server_settings(s, key, tx) }
        }
    }
}

fn is_server_intercepted(server: &ServerKey) -> bool {
    if let Some(listed) = runtime::listed().into_iter().find(|l| l.key == *server)
        && let Some(http) = listed.conn.http()
        && opencode_kit::servers::probe::is_intercepted(&http.url)
    {
        return true;
    }
    opencode_kit::servers::probe::is_intercepted(server.as_str())
        || (server.is_sidecar()
            && crate::arg("--server")
                .is_some_and(|url| opencode_kit::servers::probe::is_intercepted(&url)))
}

#[cfg(target_arch = "wasm32")]
fn can_reload_page() -> bool {
    web_sys::window().is_some()
}

#[cfg(not(target_arch = "wasm32"))]
fn can_reload_page() -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
fn reload_page() -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(window) = web_sys::window() else { return false };
    crate::terminal::flush_persisted();
    crate::storage::flush(opencode_storage::FlushReason::Close, false);
    if let Ok(reauth) = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeReauthPage"))
        && let Ok(func) = reauth.dyn_into::<js_sys::Function>()
        && func.call0(&window).is_ok()
    {
        return true;
    }
    let Ok(loc) = js_sys::Reflect::get(&window, &JsValue::from_str("location")) else { return false };
    let Ok(reload) = js_sys::Reflect::get(&loc, &JsValue::from_str("reload")) else { return false };
    let Ok(func) = reload.dyn_into::<js_sys::Function>() else { return false };
    func.call0(&loc).is_ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn reload_page() -> bool {
    false
}

/// Wakes every reconnect loop and nudges `key`'s health check.
fn wake(s: &mut App, key: &ServerKey, tx: &mut Tx) {
    opencode_kit::client::Server::wake_reconnects();
    crate::servers::health::nudge(s, key, tx);
}

/// [`wake`], then Settings › Servers so the user can inspect `key`.
fn open_server_settings(s: &mut App, key: &ServerKey, tx: &mut Tx) {
    wake(s, key, tx);
    s.open_settings_page(crate::settings::pages::Page::Servers, tx);
}

/// Runs the appropriate sign-in or reconnect recovery action for a signed-out `server`.
pub fn recover_signed_out(s: &mut App, server: &ServerKey, tx: &mut Tx) {
    Recovery::for_server(server).run(s, tx);
}

#[cfg(not(target_arch = "wasm32"))]
fn is_managed_sidecar() -> bool { crate::servers::sidecar::managed() }
#[cfg(target_arch = "wasm32")]
fn is_managed_sidecar() -> bool { false }

fn is_plugin_server(key: &ServerKey) -> bool {
    runtime::listed().iter().any(|l| l.key == *key && matches!(l.conn, opencode_servers::ServerConn::Plugin { .. })) || crate::plugin_host::servers::can_authenticate(key.as_str())
}

/// `ServerSignedOutPanel`: the lock, signed out, and an actionable recovery button (Sign in again / Sign in / Reload for saved/plugin/page servers, Reconnect for the local sidecar or unlisted servers).
pub fn signed_out(p: &Pal, server: &ServerKey) -> El {
    let name = runtime::label(server);
    let description = if is_server_intercepted(server) {
        Cow::Borrowed(t!("rune.session.interceptedCopy"))
    } else {
        Cow::Owned(t!("session.error.signedOut.description", server = name))
    };
    let action = Recovery::for_server(server);
    let button = crate::widgets::button(action.label(), ButtonVariant::Neutral);
    frame("session-signed-out", vec![
        icon(&ic::LOCK, 20.0).color(p.icon_muted),
        heading(p, t!("session.error.signedOut"), description),
        button.on_press(move |s: &mut App, tx: &mut Tx| action.run(s, tx)).build(&crate::palette::kit(p)).key("session-signed-out-sign-in"),
    ])
}

/// The session header's word for a signed-out server whose session stays on screen: what [`signed_out`] says, in one line, with its recovery action as a clickable link.
pub fn signed_out_status(p: &Pal, server: &ServerKey) -> El {
    let label = text_static(t!("session.error.signedOut")).font(crate::view::UI_SMALL).color(p.faint);
    let action = Recovery::for_server(server);
    let link = cow_text(action.label()).key("connection-sign-in").role("button").font(crate::view::UI_SMALL).color(p.text);
    row().key("connection-status").gap(6.0).center_y().child(label).child(link.on_press(move |s: &mut App, tx: &mut Tx| action.run(s, tx)))
}

/// The header's status label when the active server's link is not live: quiet native text
/// (matching [`signed_out_status`]), with a small monochrome spinner while reconnecting.
pub(crate) fn link_status(p: &Pal, kind: runtime::LinkStatusKind, key: &ServerKey) -> El {
    let kit = crate::palette::kit(p);
    let plain = |words: &str, spin: bool| {
        let label = text(words.to_owned()).font(crate::view::UI_SMALL).color(p.faint);
        if !spin {
            return label.key("connection-status");
        }
        row()
            .key("connection-status")
            .role("status")
            .label(words)
            .gap(6.0)
            .center_y()
            .child(opencode_ui::widgets::loader().size(12.0).color(p.icon_faint).build(&kit))
            .child(label)
    };
    match kind {
        runtime::LinkStatusKind::SignedOut => signed_out_status(p, key),
        runtime::LinkStatusKind::Incompatible => plain(t!("session.error.incompatible"), false),
        runtime::LinkStatusKind::Intercepted => plain(t!("rune.session.interceptedCopy"), false),
        runtime::LinkStatusKind::Offline => plain(t!("rune.session.offlineCopy"), false),
        runtime::LinkStatusKind::Slow => plain(t!("rune.session.slowCopy"), true),
        runtime::LinkStatusKind::Reconnecting => plain(t!("rune.session.reconnecting"), true),
    }
}

/// Native composer-dock tray shown directly above the prompt box when the active server's link
/// is reconnecting, offline, intercepted, slow, signed out, or incompatible.
pub(crate) fn connection_tray(s: &App, p: &Pal, max_w: f32) -> Option<El> {
    let kind = runtime::active_link_status_kind(s)?;
    let key = s.checkout.active_untracked().clone();
    let kit = crate::palette::kit(p);
    const TUCK: f32 = 9.0;

    let (lead, title, retry_action, sign_in_action) = match kind {
        runtime::LinkStatusKind::Reconnecting => (
            opencode_ui::widgets::loader().size(13.0).color(p.icon_muted).build(&kit),
            t!("rune.session.reconnecting"),
            true,
            false,
        ),
        runtime::LinkStatusKind::Slow => (
            opencode_ui::widgets::loader().size(13.0).color(p.icon_muted).build(&kit),
            t!("rune.fork.slow"),
            false,
            false,
        ),
        runtime::LinkStatusKind::Offline => (
            rune::el().size(6.0, 6.0).radius(3.0).fill(p.danger),
            t!("session.error.unreachable"),
            true,
            false,
        ),
        runtime::LinkStatusKind::Intercepted => (
            rune::el().size(6.0, 6.0).radius(3.0).fill(p.warning),
            t!("session.error.signedOut"),
            true,
            true,
        ),
        runtime::LinkStatusKind::SignedOut => (
            icon(&ic::LOCK, 13.0).color(p.icon_muted),
            t!("session.error.signedOut"),
            false,
            true,
        ),
        runtime::LinkStatusKind::Incompatible => (
            rune::el().size(6.0, 6.0).radius(3.0).fill(p.danger),
            t!("session.error.incompatible"),
            false,
            false,
        ),
    };

    let action = if sign_in_action {
        let act = Recovery::for_server(&key);
        let label = act.label();
        Some(
            row()
                .key("connection-tray-sign-in")
                .role("button")
                .label(label.clone())
                .h(24.0)
                .px(8.0)
                .center()
                .radius(4.0)
                .hover(p.hover)
                .press(p.pressed)
                .on_press(move |s: &mut App, tx: &mut Tx| act.run(s, tx))
                .child(cow_text(label).font(crate::view::UI_MED).color(p.text)),
        )
    } else if retry_action {
        let retry_key = key.clone();
        let label = t!("rune.home.noServer.retryShort");
        Some(
            row()
                .key("connection-tray-retry")
                .role("button")
                .label_static(label)
                .help(t!("rune.home.noServer.retry"))
                .h(24.0)
                .px(8.0)
                .center()
                .radius(4.0)
                .hover(p.hover)
                .press(p.pressed)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    opencode_kit::client::Server::wake_reconnects();
                    crate::servers::health::nudge(s, &retry_key, tx);
                })
                .child(text_static(label).font(crate::view::UI_MED).color(p.muted)),
        )
    } else {
        None
    };

    let base = row()
        .key("connection-tray")
        .role("status")
        .label_static(title)
        .w_full()
        .max_w(max_w)
        .pl(12.0)
        .pr(6.0)
        .pt(6.0)
        .gap(8.0)
        .radius(10.0)
        .center_y()
        .child(lead)
        .child(text_static(title).font(crate::view::UI_MED).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate())
        .children(action);

    Some(if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(base.mb(6.0).pb(6.0), opencode_ui::glass::GlassTier::Composer)
    } else {
        base.mb(-TUCK)
            .pb(TUCK + 6.0)
            .fill(p.bg_base)
            .box_shadow(Pal::ring_in(p.border))
    })
}

/// The `servers.json` address of server `key`, when it was added by address.
fn saved_url(key: &ServerKey) -> Option<String> {
    crate::servers::list().into_iter().find(|x| opencode_servers::ServerConn::http_server(&x.url).is_some_and(|c| c.key() == *key)).map(|x| x.url)
}

/// `SessionNotFoundPanel`: the server's name and the session's id, and Close tab (or Main session for a child route).
pub fn not_found(p: &Pal, server: &ServerKey, id: &str, dismiss: Dismiss<'_>) -> El {
    let ident = col().items_center().gap(4.0).child(text(runtime::label(server)).font(BODY).color(p.text))
        .child(text(id).font(ID).color(p.v1_text_base).fill(p.text.alpha(0.08)).radius(4.0).px(4.0).py(2.0));
    let heading = heading(p, t!("session.error.notFound"), Cow::Borrowed(t!("session.error.notFound.description")));
    frame("session-not-found", vec![heading, ident, dismiss_button(p, dismiss)])
}
