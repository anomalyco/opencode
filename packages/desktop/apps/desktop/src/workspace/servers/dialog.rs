//! Add server and Edit server (Desktop's `DialogServer`, `servers/connect/dialog.tsx` and
//! `controller.ts`): a pairing link, or an address and password, and an optional name. The form's
//! machine ([`super::machine`]) decides; this file draws it in Desktop's dialog frame and runs its
//! effects: redeeming the link, checking the server, saving it.
//!
//! Desktop's `.settings-server-dialog` frame rules never match (the class lands on the dialog's
//! content, not its root), so the dialog is the default `Dialog fit`: 480 wide, a 16-point header,
//! a divider, the body 16 in (8 at its foot) and a 16-point footer.

use std::time::Duration;

use rune::{El, SecretInput, TextEdit, Tx, col, el, icon, row, secret_input, text};
use rune_kit::{ButtonVariant, TextInput};
use session_view::palette::Elevate;

use super::machine::{
    self, Effect, Error, Event, Field, Method, Original, Save, SecretString, State, Status, Target,
};
use super::pairing;
use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};
use opencode_i18n::t;

/// The dialog's open session: `state` and any redeemed pairing token live only while open, so
/// closing drops both and any late link-redeem completion is ignored.
#[derive(Default)]
enum Session {
    #[default]
    Closed,
    Open(Box<Open>),
}

struct Open {
    state: State,
    /// The code of the last link this form redeemed and what it got: the code is spent, so a retry
    /// after a failed check reuses its token (`useRedeemPairing`).
    redeemed: Option<(String, pairing::Pairing)>,
    /// Last `(servers::version, health::version, runtime::version)` synced into `state.target`.
    synced_stamp: (u64, u64, u64),
}

enum SessionEvent {
    Open(State),
    Step(Event),
    Redeemed { attempt: u64, code: String, paired: pairing::Pairing },
}

impl Session {
    fn is_open(&self) -> bool {
        matches!(self, Self::Open(_))
    }

    fn is_submitting(&self, attempt: u64) -> bool {
        self.state().is_some_and(|st| st.status == Status::Submitting { attempt })
    }

    fn owns_attempt(&self, attempt: u64) -> bool {
        self.state().is_some_and(|st| st.attempt == attempt && st.status != Status::Closed)
    }

    fn state(&self) -> Option<&State> {
        match self {
            Self::Closed => None,
            Self::Open(open) => Some(&open.state),
        }
    }

    /// Builds a redacted, zeroizing `SecretString` copy of the cached pairing token for `code`
    /// while retaining `open.redeemed` so a retry after a 75 s timeout (or sleep) does not lose a
    /// spent single-use pairing code while an earlier request is still blocked.
    fn redeemed_for(&self, code: &str) -> Option<(String, pairing::Pairing)> {
        let Self::Open(open) = self else { return None };
        let (saved, paired) = open.redeemed.as_ref()?;
        if saved.as_str() != code {
            return None;
        }
        let password = paired.password.expose_secret(|pw| SecretString::new(pw));
        Some((saved.clone(), pairing::Pairing { url: paired.url.clone(), password }))
    }

    fn step(&mut self, event: SessionEvent) -> Option<Vec<Effect>> {
        match (self, event) {
            (session, SessionEvent::Open(state)) => {
                *session = Self::Open(Box::new(Open { state, redeemed: None, synced_stamp: sync_stamp() }));
                None
            }
            (Self::Open(open), SessionEvent::Step(ev)) => Some(open.state.step(ev)),
            (Self::Open(open), SessionEvent::Redeemed { attempt, code, paired }) => {
                if open.state.attempt == attempt && open.state.status != Status::Closed {
                    open.redeemed = Some((code, paired));
                }
                None
            }
            (Self::Closed, _) => None,
        }
    }

    fn submit(&mut self, password: &str) -> Option<Vec<Effect>> {
        match self {
            Self::Open(open) => Some(open.state.submit(password)),
            Self::Closed => None,
        }
    }
}

/// The open form and its fields.
pub struct Dialog {
    session: Session,
    pub link: TextEdit,
    pub url: TextEdit,
    pub name: TextEdit,
    pub password: SecretInput,
}

impl Default for Dialog {
    fn default() -> Self {
        Self {
            session: Session::default(),
            link: TextEdit::default(),
            url: TextEdit::default(),
            name: TextEdit::default(),
            password: SecretInput::empty(),
        }
    }
}

impl Dialog {
    /// Drops the active session (wiping original password and redeemed token) and wipes + hides
    /// the non-`Clone` `SecretInput` buffer in place.
    fn close_session(&mut self) {
        self.session = Session::Closed;
        self.password.clear_and_hide();
        self.password.set_focused(false);
    }
}

impl Drop for Dialog {
    fn drop(&mut self) {
        self.close_session();
    }
}

pub const OVERLAY_ID: &str = "dialog.servers";

pub(crate) static DIALOG: opencode_kernel::Slot<Dialog> = opencode_kernel::Slot::new();

#[inline]
pub(crate) fn is_open_direct(s: &App) -> bool {
    s.kernel.slots.get(&DIALOG).session.is_open()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn is_open_direct_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&DIALOG).is_some_and(|d| d.session.is_open())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn saved_server_matches(url: &str, key: &opencode_kit::servers::ServerKey) -> bool {
    super::key_for_url(url) == *key && super::find(url, |_| ()).is_some()
}

/// Whether the Add/Edit server dialog is currently open (or showing its split placeholder).
pub fn is_open(s: &App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { is_open_direct(s) || crate::connect::split::servers::is_dialog_pending(s) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { is_open_direct(s) }
}

fn sync_stamp() -> (u64, u64, u64) {
    (super::version(), super::health::version(), super::runtime::version())
}

/// Opens Add server, or Edit server for saved server `url`.
pub fn open(s: &mut App, edit: Option<&str>, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let edit_key = edit.filter(|u| super::find(u, |_| ()).is_some()).map(super::key_for_url);
        crate::connect::split::servers::open_dialog(s, edit, edit_key, tx);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { open_impl(s, edit, tx); }
}

pub(crate) fn open_impl(s: &mut App, edit: Option<&str>, tx: &mut Tx) {
    tx.instant();
    let target = match edit.and_then(|url| super::find(url, original)) {
        Some(orig) => Target::Edit(orig),
        None => Target::Add,
    };
    let state = State::new(target);
    open_with_state(s, state);
}

/// Opens Add/re-authenticate dialog pre-filled with the page server's URL (for multi-server web
/// recovery when the page server returned 401).
pub(crate) fn open_page_server(s: &mut App, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::connect::split::servers::open_page_server(s, tx);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { open_page_server_impl(s, tx); }
}

pub(crate) fn open_page_server_impl(s: &mut App, tx: &mut Tx) {
    tx.instant();
    let mut state = State::new(Target::Add);
    if let Some(own) = super::runtime::own_server() {
        state.draft.url = own.base;
    }
    open_with_state(s, state);
}

fn open_with_state(s: &mut App, state: State) {
    let d = s.kernel.slots.get_mut(&DIALOG);
    d.link = TextEdit::new(&state.draft.link);
    d.url = TextEdit::new(&state.draft.url);
    d.name = TextEdit::new(&state.draft.name);
    d.password.clear_and_hide();
    if let Target::Edit(o) = &state.target
        && let Some(pw) = o.password.as_ref()
    {
        pw.expose_secret(|text| d.password.replace_str(text));
    }
    focus_primary(d, state.method);
    d.session.step(SessionEvent::Open(state));
    opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, None);
}

fn original(server: &super::Server) -> Original {
    let key = super::key_for_url(&server.url);
    Original {
        url: server.url.clone(),
        name: server.name.clone(),
        username: server.username.clone(),
        password: server.password.as_deref().map(SecretString::new),
        unauthorized: super::health::is_unauthorized(&key) || super::runtime::signed_out(&key),
    }
}

fn focus_primary(d: &mut Dialog, method: Method) {
    d.link.focused = method == Method::Link;
    d.url.focused = method == Method::Password;
    d.name.focused = false;
    d.password.set_focused(false);
}

/// Syncs an open Edit dialog when the server list, live health, or signed-out state changes.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { is_open_direct_untracked(s) && crate::connect::split::servers::poll_dialog(s, tx) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { poll_impl(s, tx) }
}

pub(crate) fn poll_impl(s: &mut App, tx: &mut Tx) -> bool {
    let stamp = sync_stamp();
    let needs_sync = s.kernel.slots.try_untracked(&DIALOG).is_some_and(|d| match &d.session {
        Session::Open(open) => matches!(open.state.target, Target::Edit(_)) && open.synced_stamp != stamp,
        Session::Closed => false,
    });
    if !needs_sync {
        return false;
    }
    if let Session::Open(open) = &mut s.kernel.slots.get_mut(&DIALOG).session {
        open.synced_stamp = stamp;
    }
    sync_impl(s, tx);
    true
}

/// The list or live health changed elsewhere: an edit follows its server, and closes once it's gone.
pub fn sync(s: &mut App, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if is_open_direct_untracked(s) { crate::connect::split::servers::sync_dialog(s, tx); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { sync_impl(s, tx); }
}

pub(crate) fn sync_impl(s: &mut App, tx: &mut Tx) {
    let Some(url) = s.kernel.slots.untracked(&DIALOG).session.state().and_then(|st| match &st.target {
        Target::Edit(current) => Some(current.url.clone()),
        Target::Add => None,
    }) else {
        return;
    };
    if let Session::Open(open) = &mut s.kernel.slots.get_mut(&DIALOG).session {
        open.synced_stamp = sync_stamp();
    }
    let now = super::find(&url, original);
    dispatch(s, Event::OriginalSynced(now), tx);
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    step_dialog(s, tx, |d| d.session.step(SessionEvent::Step(event)));
}

fn dispatch_attempt(s: &mut App, attempt: u64, event: Event, tx: &mut Tx) {
    if !s.kernel.slots.untracked(&DIALOG).session.is_submitting(attempt) {
        return;
    }
    dispatch(s, event, tx);
}

fn submit_form(s: &mut App, tx: &mut Tx) {
    step_dialog(s, tx, |d| d.password.expose_secret(|pw| d.session.submit(pw)));
}

fn step_dialog(s: &mut App, tx: &mut Tx, step: impl FnOnce(&mut Dialog) -> Option<Vec<Effect>>) {
    let effects = {
        let d = s.kernel.slots.get_mut(&DIALOG);
        let Some(before) = d.session.state().map(|st| (st.method, st.draft.url.clone(), st.draft.link.clone())) else {
            return;
        };
        let Some(effects) = step(d) else { return };
        // The machine moved an address from the link field to the address field.
        if let Some(state) = d.session.state() {
            let (method, url, link) = (state.method, state.draft.url.clone(), state.draft.link.clone());
            if before.0 != method || before.1 != url || before.2 != link {
                if d.url.text != url {
                    d.url = TextEdit::new(&url);
                }
                if d.link.text != link {
                    d.link = TextEdit::new(&link);
                }
                if before.0 != method {
                    focus_primary(d, method);
                }
            }
        }
        effects
    };
    tx.instant();
    for effect in effects {
        run(s, effect, tx);
    }
}

fn run(s: &mut App, effect: Effect, tx: &mut Tx) {
    match effect {
        Effect::ConnectHttp { attempt, http } => {
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground_async(async move {
                let health = super::check_secret(&http.url, http.username.as_deref(), http.password.as_ref(), Duration::from_secs(30)).await;
                let event = match health {
                    super::Health::Healthy => Event::SubmitSucceeded { attempt, http },
                    super::Health::Unauthorized => {
                        drop(http);
                        Event::SubmitFailed { attempt, error: Error::Unauthorized }
                    }
                    super::Health::Unreachable => {
                        drop(http);
                        Event::SubmitFailed { attempt, error: Error::ConnectionFailed }
                    }
                };
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    dispatch_attempt(s, attempt, event, tx);
                }) as Apply);
            });
        }
        Effect::ConnectLink { attempt, link, preferred } => {
            let retry_code = pairing::pairing_link(&link).map(|l| l.code);
            let last = retry_code
                .as_deref()
                .and_then(|c| s.kernel.slots.untracked(&DIALOG).session.redeemed_for(c));
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground_async(async move {
                let (event, redeemed) = pair(attempt, &link, preferred, last).await;
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    let (submitting, owns) = {
                        let session = &s.kernel.slots.untracked(&DIALOG).session;
                        (session.is_submitting(attempt), session.owns_attempt(attempt))
                    };
                    if !owns {
                        return;
                    }
                    let event = match (redeemed, retry_code, event) {
                        (Some((code, paired)), _, ev) => {
                            s.kernel.slots.get_mut(&DIALOG).session.step(SessionEvent::Redeemed { attempt, code, paired });
                            ev
                        }
                        (None, Some(code), Event::SubmitSucceeded { http, .. }) if !submitting => {
                            // Late success after a 75 s timeout / sleep: save the spent code's
                            // token so the user's next retry in this dialog reuses it without cloning.
                            if let Some(password) = http.password {
                                let paired = pairing::Pairing { url: http.url, password };
                                s.kernel.slots.get_mut(&DIALOG).session.step(SessionEvent::Redeemed { attempt, code, paired });
                            }
                            return;
                        }
                        (None, _, ev) => ev,
                    };
                    if submitting {
                        dispatch(s, event, tx);
                    }
                }) as Apply);
            });
        }
        // A backstop for a check that never answers; the checks above have their own timeouts.
        Effect::TimerStart { attempt } => {
            let deliver = s.deliverer();
            rune::task::spawn_after("server-check-timeout", Duration::from_millis(machine::CONNECT_TIMEOUT_MS), move || {
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    dispatch_attempt(s, attempt, Event::SubmitTimedOut { attempt }, tx);
                }) as Apply);
            })
            .ok();
        }
        Effect::TimerStop => {}
        // Settings' per-server pages follow the server saved (`onServerChange` selects it).
        Effect::Save(Save::Add(mut server)) => {
            if let Some((own, has_saved)) = page_server_target(&server.http.url) {
                if !has_saved || super::runtime::signed_out(&opencode_kit::servers::ServerKey::sidecar()) { apply_page_server_auth(s, &own, &server, tx); }
                if !has_saved { return; }
            }
            // Re-pairing an address already in the registry keeps its display name (#64139).
            if let Some(state) = s.kernel.slots.untracked(&DIALOG).session.state()
                && state.target == Target::Add
                && state.draft.name.trim().is_empty()
                && let Some(existing) = super::find(&server.http.url, |e| e.name.clone()).flatten()
            {
                server.name = Some(existing);
            }
            let key = super::key_for_url(&server.http.url);
            follow(s, &server.http.url);
            super::add(s, server);
            super::health::nudge(s, &key, tx);
        }
        // The edit moved the server: the registry keeps it at its new address only.
        Effect::Save(Save::Replace { original, server }) => {
            let old_key = super::key_for_url(&original);
            let new_key = super::key_for_url(&server.http.url);
            if let Some((mut old, _)) = super::remove(&original)
                && let Some(pw) = old.password.as_mut()
            {
                machine::wipe_string(pw);
            }
            if let Some((own, has_saved)) = page_server_target(&server.http.url) {
                if !has_saved {
                    s.remove_server_tabs_everywhere(&old_key, tx);
                    s.kernel.slots.get_mut(&crate::settings::SETTINGS_PAGES).server.key = opencode_kit::servers::ServerKey::sidecar();
                    apply_page_server_auth(s, &own, &server, tx);
                    return;
                }
                if super::runtime::signed_out(&opencode_kit::servers::ServerKey::sidecar()) { apply_page_server_auth(s, &own, &server, tx); }
            }
            follow(s, &server.http.url);
            super::add(s, server);
            super::health::nudge(s, &new_key, tx);
            if old_key != new_key {
                s.remove_server_tabs_everywhere(&old_key, tx);
            }
        }
        Effect::Close { .. } => {
            s.kernel.slots.get_mut(&DIALOG).close_session();
            opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
        }
    }
}

/// Settings' own server becomes the one saved at `url`.
fn follow(s: &mut App, url: &str) {
    if let Some(key) = pairing::normalize(url).and_then(|u| opencode_servers::ServerConn::http_server(&u)).map(|c| c.key()) {
        s.kernel.slots.get_mut(&crate::settings::SETTINGS_PAGES).server.key = key;
    }
}

fn page_server_target(url: &str) -> Option<(opencode_kit::client::Server, bool)> {
    let own = super::runtime::own_server().filter(|o| cfg!(target_arch = "wasm32") && super::runtime::same_endpoint_base(url, &o.base))?;
    let has_saved = super::list().iter().any(|x| super::runtime::same_endpoint_base(&x.url, &own.base));
    Some((own, has_saved))
}

/// Applies verified credentials in-place to the hosting page server (`ServerKey::sidecar()`)
/// without reloading the page or creating a duplicate `servers.json` entry.
pub(super) fn apply_page_server_auth(
    s: &mut App,
    own: &opencode_kit::client::Server,
    server: &machine::Saved,
    tx: &mut Tx,
) {
    #[cfg(target_arch = "wasm32")]
    if let Some(pw) = server.http.password.as_ref() {
        pw.expose_secret(|p| {
            opencode_kit::local_service::remember_page_password(&own.base, p);
            crate::page_sign_in::store_page_token(&own.base, p);
        });
    }
    let mut http = opencode_kit::servers::HttpBase {
        url: own.base.clone(),
        username: server.http.username.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned),
        password: server.http.password.as_ref().map(|pw| pw.expose_secret(str::to_owned)),
    };
    let next = http.apply_auth(opencode_kit::client::Server::anonymous(&own.base));
    if let Some(pw) = http.password.as_mut() {
        machine::wipe_string(pw);
    }
    super::runtime::set_sidecar(&next);
    super::runtime::poll(s, tx);
    super::health::nudge(s, &opencode_kit::servers::ServerKey::sidecar(), tx);
}

const LOOPBACK_PAIRING_ERROR: &str = "That server only listens on localhost, so this computer can’t reach it. Turn on Remote access in Settings → Devices on that server or run opencode pair --remote to connect from another computer.";

fn is_loopback_url(base: &str) -> bool {
    let authority = base.trim().split("://").nth(1).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').map_or(authority, |(h, _)| h)
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, p)| if p.parse::<u16>().is_ok() { h } else { authority })
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    host.eq_ignore_ascii_case("localhost")
        || (host.len() > 10 && host[host.len() - 10..].eq_ignore_ascii_case(".localhost"))
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
            std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
        })
}

enum PairPlan { Reuse(String, pairing::Pairing), Redeem(pairing::Link) }
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_pair(value: &str, last: Option<(String, pairing::Pairing)>) -> Result<PairPlan, Error> {
    let Some(mut link) = pairing::pairing_link(value) else {
        return Err(if pairing::legacy_pairing_link(value) { Error::Redeem(t!("server.connect.link.legacy").to_owned()) } else { Error::LinkInvalid });
    };
    let own_page_server = cfg!(target_arch = "wasm32")
        && super::runtime::own_server()
            .is_some_and(|own| link.urls.iter().any(|u| super::runtime::same_endpoint_base(u, &own.base)));
    if !own_page_server {
        if link.urls.iter().all(|u| is_loopback_url(u)) {
            return Err(Error::Redeem(LOOPBACK_PAIRING_ERROR.to_owned()));
        }
        link.urls.retain(|u| !is_loopback_url(u));
    }
    let Some((_, p)) = last.filter(|(code, _)| *code == link.code) else { return Ok(PairPlan::Redeem(link)) };
    // The same code again: an address the user edited since wins.
    let url = if link.urls.contains(&p.url) { p.url } else { link.urls.first().cloned().unwrap_or(p.url) };
    Ok(PairPlan::Reuse(link.code, pairing::Pairing { url, password: p.password }))
}
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_redeem(redeemed: pairing::Redeemed, link: pairing::Link) -> Result<(String, pairing::Pairing), Error> {
    match redeemed {
        pairing::Redeemed::Paired(p) => Ok((link.code, p)),
        pairing::Redeemed::Expired => Err(Error::Redeem(t!("server.connect.link.expired").to_owned())),
        pairing::Redeemed::Unreachable => Err(Error::Redeem(opencode_i18n::t!("server.connect.link.unreachable", url = link.urls.join(", ")))),
    }
}
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_pair(attempt: u64, code: String, paired: pairing::Pairing, health: super::Health) -> (Event, Option<(String, pairing::Pairing)>) {
    let error = match health {
        super::Health::Healthy => return (Event::SubmitSucceeded { attempt, http: machine::Http { url: paired.url, username: None, password: Some(paired.password) } }, None),
        super::Health::Unauthorized => Error::Unauthorized,
        super::Health::Unreachable => Error::ConnectionFailed,
    };
    (Event::SubmitFailed { attempt, error }, Some((code, paired)))
}
/// `controller.ts`'s `pair`: redeems the link (or reuses the token of the code it redeemed last),
/// then checks the server, the edited address first.
pub(super) async fn pair(attempt: u64, value: &str, preferred: Option<String>, last: Option<(String, pairing::Pairing)>) -> (Event, Option<(String, pairing::Pairing)>) {
    let plan = match prepare_pair(value, last) { Ok(p) => p, Err(error) => return (Event::SubmitFailed { attempt, error }, None) };
    let (code, paired) = match plan {
        PairPlan::Reuse(code, paired) => (code, paired),
        PairPlan::Redeem(link) => {
            let redeemed = pairing::redeem(&link).await;
            match finish_redeem(redeemed, link) { Ok(p) => p, Err(error) => return (Event::SubmitFailed { attempt, error }, None) }
        }
    };
    if let Some(url) = preferred.filter(|u| *u != paired.url) && super::check_secret(&url, None, Some(&paired.password), Duration::from_secs(30)).await == super::Health::Healthy {
        return finish_pair(attempt, code, pairing::Pairing { url, password: paired.password }, super::Health::Healthy);
    }
    let health = super::check_secret(&paired.url, None, Some(&paired.password), Duration::from_secs(30)).await;
    finish_pair(attempt, code, paired, health)
}

pub(crate) fn close(s: &mut App, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let cleared = crate::connect::split::servers::cancel_dialog(s);
        let had_direct = is_open_direct_untracked(s);
        if had_direct && let Some(m) = crate::connect::split::servers::ready_or_loaded(s) {
            (m.dialog_close)(s, tx);
            return;
        }
        if had_direct { s.kernel.slots.get_mut(&DIALOG).close_session(); }
        if cleared || had_direct {
            tx.instant();
            opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { close_impl(s, tx); }
}

pub(crate) fn close_impl(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Disposed, tx);
    s.kernel.slots.get_mut(&DIALOG).close_session();
    opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
}

fn error_words(e: &Error) -> String {
    match e {
        Error::LinkInvalid => t!("server.connect.link.invalid").to_owned(),
        Error::LinkLegacy => t!("server.connect.link.legacy").to_owned(),
        Error::AddressInvalid => t!("server.connect.address.invalid").to_owned(),
        Error::Redeem(words) => words.clone(),
        Error::Unauthorized => t!("rune.dialog.server.unauthorized").to_owned(),
        Error::ConnectionFailed => t!("dialog.server.add.error").to_owned(),
    }
}

/// The dialog, while it's open (or showing its `LazyView` placeholder while `connect` loads).
pub fn view(s: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::connect::split::servers::render_dialog_view(s, p, cx) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { view_impl(s, p, cx) }
}

#[allow(deprecated)]
pub(crate) fn view_impl(s: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    let d = s.kernel.slots.get(&DIALOG);
    let Some(state) = d.session.state() else { return Vec::new() };
    let v = machine::view(state);
    let k = &kit(p);
    let token = |name: &str, fallback| session_view::palette::token(p.dark, name).unwrap_or(fallback);
    let label = |words: &str| text(words.to_owned()).font(rune::TextStyle::new(13.0, 530.0).lh(16.0)).color(p.text);
    let hint = |words: &str| text(words.to_owned()).font(rune::TextStyle::new(13.0, 440.0).lh(20.0)).color(p.muted).wrap();
    let error_text = v.error.as_ref().map(error_words);
    let error = error_text.as_deref().map(|words| {
        text(words.to_owned())
            .font(rune::TextStyle::new(11.0, 440.0).lh(16.0))
            .color(token("state-fg-danger", p.danger))
            .wrap()
            .role("alert")
            .key("dialog-server-error")
    });
    let field = |key: &str,
                 edit: &TextEdit,
                 name: &str,
                 placeholder: &str,
                 invalid: bool,
                 pick: fn(&mut App) -> &mut TextEdit,
                 which: Field| {
        let mut input = TextInput::new(edit)
            .large()
            .width(None)
            .placeholder(placeholder.to_owned())
            .label(name.to_owned())
            .selection_style(p.field_selection)
            .invalid(invalid)
            .disabled(v.disabled)
            .on_edit(move |s: &mut App| pick(s))
            .on_change(move |s: &mut App, tx: &mut Tx| {
                let value = pick(s).text.clone();
                dispatch(s, Event::FieldChanged(which, value), tx);
            })
            .on_submit(|s: &mut App, tx: &mut Tx| submit_form(s, tx));
        if invalid && let Some(msg) = error_text.as_deref() {
            input = input.description(msg);
        }
        let built = input.build(k).key(key.to_owned());
        if invalid && error_text.is_some() {
            built.described_by("dialog-server-error")
        } else {
            built
        }
    };
    let group = |children: Vec<El>| col().w_full().min_w(0.0).gap(8.0).children(children);
    let mut body = col().key("dialog-server-form").w_full().min_w(0.0).gap(24.0);
    if v.signed_out {
        body = body.child(
            row().key("dialog-server-notice").role("status").w_full().gap(8.0).items_start().px(12.0).py(10.0).radius(6.0).border(1.0, p.border).border_layout().fill(p.layer1)
                .child(el().my(2.0).child(icon(crate::plugin_host::icons::resolve("", "lock"), 12.0).color(p.icon_muted)))
                .child(text(t!("dialog.server.signedOut")).font(rune::TextStyle::new(13.0, 440.0).lh(20.0)).color(p.text).wrap().grow(1.0).shrink().min_w(0.0)),
        );
    }
    let invalid = v.error.is_some();
    if state.method == Method::Password {
        let mut g = vec![label(t!("dialog.server.add.url")), field("dialog-server-url", &d.url, t!("dialog.server.add.url"), t!("dialog.server.add.placeholder"), invalid, |s| &mut s.kernel.slots.get_mut(&DIALOG).url, Field::Url)];
        g.extend(error);
        body = body.child(group(g));
    } else {
        let mut g = vec![label(t!("server.connect.link")), field("dialog-server-link", &d.link, t!("server.connect.link"), t!("server.connect.link.placeholder"), invalid, |s| &mut s.kernel.slots.get_mut(&DIALOG).link, Field::Link)];
        g.extend(error);
        body = body.child(group(g));
    }
    body = body.child(group(vec![label(t!("dialog.server.add.name")), field("dialog-server-name", &d.name, t!("dialog.server.add.name"), t!("dialog.server.add.namePlaceholder"), false, |s| &mut s.kernel.slots.get_mut(&DIALOG).name, Field::Name)]));
    if state.method == Method::Password {
        let password_field = secret_field(
            k,
            p.field_selection,
            &d.password,
            t!("dialog.server.add.password"),
            t!("dialog.server.add.passwordPlaceholder"),
            v.disabled,
            "dialog-server-password",
            |s| &mut s.kernel.slots.get_mut(&DIALOG).password,
            |s, tx| dispatch(s, Event::PasswordChanged, tx),
            submit_form,
        );
        body = body.child(group(vec![
            label(t!("dialog.server.add.password")),
            password_field,
            hint(t!("server.connect.password.hint")),
        ]));
    }
    // `ConnectMethodSwitch`: quiet, as a pairing link is the way in and the password the fallback.
    let (prompt, other, next) = match state.method {
        Method::Link => (t!("server.connect.password.prompt"), t!("server.connect.password.use"), Method::Password),
        Method::Password => (t!("server.connect.link.prompt"), t!("server.connect.link.use"), Method::Link),
    };
    let switch = crate::widgets::button(other, ButtonVariant::GhostMuted).disabled(v.disabled).on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::MethodChanged(next), tx)).build(k).key("dialog-server-method");
    // `ConnectMethodSwitch class="-mt-4"` (`servers/connect/dialog.tsx:205-209`): 8 under the fields, not 24.
    body = body.child(row().key("server-connect-method").w_full().min_h(28.0).mt(-16.0).gap(4.0).center_y().wrap().child(text(prompt).font(rune::TextStyle::new(13.0, 440.0).lh(20.0)).color(p.faint)).child(switch));
    let title = match state.target {
        Target::Add => t!("dialog.server.add.title"),
        Target::Edit(_) => t!("dialog.server.edit.title"),
    };
    let submit_label = if v.busy {
        t!("dialog.server.add.checking")
    } else if state.target == Target::Add {
        t!("dialog.server.add.button")
    } else {
        t!("common.save")
    };
    let cancel = crate::widgets::button(t!("common.cancel"), ButtonVariant::Neutral).disabled(v.disabled).on_press(|s: &mut App, tx: &mut Tx| close(s, tx)).build(k).key("dialog-server-cancel");
    let submit = crate::widgets::button(submit_label, ButtonVariant::Contrast).disabled(v.disabled).on_press(|s: &mut App, tx: &mut Tx| submit_form(s, tx)).build(k).key("dialog-server-submit");
    // The clip goes on a child: on the card it would clip the card's own shadow too.
    let card = col().w_full().clip_rounded(12.0)
        .child(row().key("dialog-server-header").w_full().padding(16.0).center_y().child(text(title).role("heading").level(2).font(rune::TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04)).color(p.text)))
        // `divider-v2`: a 1 point rule drawn at half its height (`scaleY(0.5)`).
        .child(rune::hairline(p.q.border_strong).w_full())
        .child(col().key("dialog-server-body").w_full().min_w(0.0).px(16.0).pt(16.0).pb(8.0).child(body))
        .child(row().key("dialog-server-footer").w_full().padding(16.0).gap(8.0).child(rune::spacer()).child(cancel).child(submit));
    // `<Dialog fit class="settings-server-dialog">` (`servers/connect/dialog.tsx`): the normal size.
    // A normal-size dialog sits on `bg-layer-01` (`overlays/dialog/dialog.css:27`).
    let card = col().radius(12.0).fill(p.layer1).elevate(p.overlay).child(card);
    let card = crate::widgets::sized(card, crate::widgets::DialogSize::Normal, crate::widgets::Fit::Content, crate::widgets::dialog_window(cx, s.effective_zoom()));
    let card = col().key("dialog-server").role("dialog").label(title).modal_tx(true, |s: &mut App, tx: &mut Tx| {
        close(s, tx);
    }).child(card);
    crate::widgets::modal("dialog-server-modal", p, card, None)
}

/// Single-line always-secure password input matching `rune_kit::TextInput::large().width(None)`
/// chrome while binding directly to the non-`Clone` `SecretInput` via `rune::secret_input` and
/// `El::on_secret_edit`.
#[allow(clippy::too_many_arguments)]
pub(super) fn secret_field(
    k: &rune_kit::Kit,
    selection: rune::SelectionStyle,
    secret: &SecretInput,
    label: &str,
    placeholder: &str,
    disabled: bool,
    key: &'static str,
    on_edit: fn(&mut App) -> &mut SecretInput,
    on_change: fn(&mut App, &mut Tx),
    on_submit: fn(&mut App, &mut Tx),
) -> El {
    let c = &k.c;
    let style = k.ty.ui_compact;
    let m = k.metrics.field.unwrap_or_else(|| rune_kit::FieldMetrics::kit(k));
    let height = m.large_height.max(style.line_px() + 12.0);
    let focused = secret.is_focused() && !disabled;
    let mut raw = secret_input(secret, style)
        .key("input").color(c.text_base).placeholder(placeholder.to_owned(), c.text_faint)
        .caret(c.text_base, k.selection()).selection_style(selection).grow(1.0).shrink().min_w(0.0);
    if !disabled { raw = raw.on_secret_edit(on_edit); }
    let field = rune_kit::headless::TextField::wrap(raw)
        .single_line().label(label.to_owned()).placeholder_text(placeholder.to_owned())
        .disabled(disabled).invalid(false).read_only(false).secure(true)
        .on_change(on_change).on_submit(on_submit).build();
    let value = row().key("value").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y().clip_rounded(0.0)
        .child(el().w((m.padding_x - 6.0).max(0.0))).child(field);
    let box_el = rune_kit::headless::TextField::textbox_container(row()).h(height).w_full().pr(m.padding_x).gap(8.0).child(value);
    let surface = k.hover_surface(
        box_el.radius(m.radius).token_motion(k.motion.control),
        c.bg_base,
        c.hover,
        false,
        !disabled && !focused,
    );
    let styled = if disabled {
        k.disabled_dim(k.elevate(surface, k.elevation.input()), true)
    } else if let Some(highlight) = k.forced {
        let b = surface.border(1.0, c.text_base);
        if focused { b.outline(2.0, 2.0, highlight) } else { b }
    } else if focused {
        surface.outline(m.focus_width, m.focus_offset, c.border_focus)
    } else {
        k.elevate(surface, k.elevation.input())
    };
    styled.key(key.to_owned())
}
