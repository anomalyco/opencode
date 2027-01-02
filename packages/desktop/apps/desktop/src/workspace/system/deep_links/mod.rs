//! Links opened with the app (`App::on_open_url`) use `launch::product`'s scheme:
//! `opencode://` on stable and `opencode-rune://` on dev.
//!
//! - `open-project?directory=<folder>` (and the older `open?project=<folder>`) asks the user to
//!   confirm opening `<folder>` before adding it as a project (`opencode#65803`,
//!   `packages/app/src/shell/deep-links/{machine.ts,deep-links.tsx}`);
//!   `new-session?directory=<folder>&prompt=<text>` does the same with the prompt typed in, not
//!   sent. Links are asked about one at a time in arrival order and only local absolute folders
//!   (no UNC/network shares, no `.`/`..`, no control/bidi characters) are accepted.
//! - `notification/<id>?…` is a clicked notification (`rune_notify::click_from_url`): its
//!   session opens, the app coming forward, also when the click started it.
//! - `console/authorized` and `go/activated` (each with an optional `?window=<id>`) are OpenCode
//!   Console's return links after sign-in or Go activation: the named window (or the main window)
//!   comes forward, and `go/activated` refreshes catalogs and invalidates cached Go usage.
//! - `session/<id>` (`opencode#64180`, `packages/app/src/shell/deep-links/{machine.ts,deep-links.tsx}`)
//!   opens the session from the app's own server, or the first other listed server that has it,
//!   without asking for folder confirmation.
//! - `new-window`, `new-session` and `session?id=<id>` are the jump list's (`jump_list`): a new
//!   window, a new session in the window in front, a session on the app's own server. On
//!   Windows a jump list made by OpenCode Desktop (Electron) starts the app with
//!   `--opencode-task=new-window` or `--opencode-task=new-session` instead (`task`): the same two
//!   entries, at launch and in a launch handed to the running app, until Rune's own list replaces it.

use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::machine::Effects;

mod dialog;
#[cfg(not(target_arch = "wasm32"))]
mod parse;
mod session;
#[cfg(windows)]
mod task;

pub(crate) use dialog::{asking, decline_current, decline_current_ready, dialog, dialog_ready, key};
pub(crate) use session::LOOKUPS;
#[cfg(not(target_arch = "wasm32"))]
use session::{open_session, poll_session_lookups};
#[cfg(windows)]
pub(crate) use task::{open_args, take_startup};
#[cfg(not(target_arch = "wasm32"))]
use parse::{ConsoleReturn, Jump, console_return, jump, pair_code, project};

use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::Source;
#[cfg(not(target_arch = "wasm32"))]
use crate::reconnect::ServerId;

/// Overlay stack identifier for the deep-link folder confirmation dialog.
pub const DEEP_LINK_OVERLAY_ID: &str = "dialog.deep_link_open";

/// A folder link waiting for confirmation or for its server: the folder an `open-project` /
/// `new-session` link names, on the app's own server (`FolderDeepLink`, `machine.ts:8-10`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub server: ServerId,
    pub dir: String,
    /// `new-session`'s prompt, typed into the new session's composer, not sent.
    pub prompt: Option<String>,
}

/// Incoming deep link routed through the delivery machine (`DeepLink`, `machine.ts:8-14`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLink {
    Folder(Queued),
    Session { session_id: String },
}

/// Explicit confirmation phase for incoming folder deep links (`deep-links/machine.ts:16-23`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLinkConfirm {
    Idle { attempt: u64 },
    Asking { attempt: u64, link: Queued, queued: Vec<Queued> },
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for DeepLinkConfirm {
    fn default() -> Self {
        Self::Idle { attempt: 0 }
    }
}

/// Links the system handed the app: folder links confirm one at a time, while session links
/// bypass confirmation; both wait until the window and server are ready (`machine.ts`,
/// `opencode#65803`, `opencode#64180`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeepLinks {
    confirm: DeepLinkConfirm,
    /// Accepted folder links and received session links waiting for readiness, oldest first.
    waiting: Vec<DeepLink>,
    /// A `new-session` link's prompt, until the session it opened shows its composer.
    prompt: Option<Pending>,
}

/// A `new-session` link's prompt on its way to the session the link opens.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq)]
struct Pending {
    dir: String,
    prompt: String,
    /// When the link opened its project (`App::clock`).
    at: f64,
    /// The session on screen when it did: never the one the link opens, even in the same folder.
    before: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
pub enum DeepLinkEvent {
    Received(DeepLink),
    Accepted { attempt: u64 },
    Declined { attempt: u64 },
    /// `server` is connected and the window is ready: waiting links can open.
    Ready { server: ServerId },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, PartialEq, Eq)]
pub enum DeepLinkEffect {
    /// The window comes forward, as Desktop's `window.focus` command.
    Focus,
    /// Opens `dir` as a project with a new session on `server`, `prompt` typed into it.
    Open { server: ServerId, dir: String, prompt: Option<String> },
    /// Looks up `session_id` on the app's own server first, then listed servers, and opens it.
    OpenSession { session_id: String },
}

#[cfg(not(target_arch = "wasm32"))]
impl DeepLinks {
    /// Approximate heap bytes owned by queued/asking deep links and pending prompt handoffs.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let queued_bytes = |q: &Queued| {
            q.server
                .capacity()
                .saturating_add(q.dir.capacity())
                .saturating_add(q.prompt.as_ref().map_or(0, String::capacity))
        };
        let mut total = self.waiting.capacity().saturating_mul(size_of::<DeepLink>());
        if let DeepLinkConfirm::Asking { link, queued, .. } = &self.confirm {
            total = total
                .saturating_add(queued_bytes(link))
                .saturating_add(queued.capacity().saturating_mul(size_of::<Queued>()));
            for q in queued {
                total = total.saturating_add(queued_bytes(q));
            }
        }
        for link in &self.waiting {
            match link {
                DeepLink::Folder(q) => total = total.saturating_add(queued_bytes(q)),
                DeepLink::Session { session_id } => {
                    total = total.saturating_add(session_id.capacity());
                }
            }
        }
        if let Some(p) = &self.prompt {
            total = total
                .saturating_add(p.dir.capacity())
                .saturating_add(p.prompt.capacity())
                .saturating_add(p.before.as_ref().map_or(0, String::capacity));
        }
        total
    }

    #[inline]
    pub fn step(&mut self, event: DeepLinkEvent, ready: impl Fn(&str) -> bool) -> Effects<DeepLinkEffect> {
        self.step_inner(event, &ready)
    }

    #[inline(never)]
    fn step_inner(&mut self, event: DeepLinkEvent, ready: &dyn Fn(&str) -> bool) -> Effects<DeepLinkEffect> {
        let mut effects = Effects::none();
        match event {
            DeepLinkEvent::Received(DeepLink::Folder(link)) => {
                effects.push(DeepLinkEffect::Focus);
                match &mut self.confirm {
                    DeepLinkConfirm::Asking { queued, .. } => queued.push(link),
                    DeepLinkConfirm::Idle { attempt } => {
                        let next_attempt = attempt.saturating_add(1);
                        self.confirm = DeepLinkConfirm::Asking { attempt: next_attempt, link, queued: Vec::new() };
                    }
                }
                return effects;
            }
            DeepLinkEvent::Received(DeepLink::Session { session_id }) => {
                effects.push(DeepLinkEffect::Focus);
                self.waiting.push(DeepLink::Session { session_id });
            }
            DeepLinkEvent::Accepted { attempt } => {
                let current = std::mem::take(&mut self.confirm);
                match current {
                    DeepLinkConfirm::Asking { attempt: cur, link, queued } if cur == attempt => {
                        self.confirm = advance_confirm(attempt, queued);
                        self.waiting.push(DeepLink::Folder(link));
                    }
                    other => {
                        self.confirm = other;
                        return effects;
                    }
                }
            }
            DeepLinkEvent::Declined { attempt } => {
                let current = std::mem::take(&mut self.confirm);
                match current {
                    DeepLinkConfirm::Asking { attempt: cur, queued, .. } if cur == attempt => {
                        self.confirm = advance_confirm(attempt, queued);
                    }
                    other => self.confirm = other,
                }
                return effects;
            }
            DeepLinkEvent::Ready { .. } => {}
        }
        // In order, and one `new-session` prompt at a time: while one waits for its session,
        // folder links behind it wait too, or the session the next one opens would take that
        // prompt and the next prompt would replace it.
        let queue = std::mem::take(&mut self.waiting);
        let mut held = self.prompt.is_some();
        let mut later = Vec::new();
        for link in queue {
            match link {
                DeepLink::Folder(q) => {
                    if held || !ready(&q.server) {
                        later.push(DeepLink::Folder(q));
                        continue;
                    }
                    held = q.prompt.is_some();
                    effects.push(DeepLinkEffect::Open { server: q.server, dir: q.dir, prompt: q.prompt });
                }
                DeepLink::Session { session_id } => {
                    if !ready(opencode_kit::servers::ServerKey::SIDECAR) {
                        later.push(DeepLink::Session { session_id });
                        continue;
                    }
                    effects.push(DeepLinkEffect::OpenSession { session_id });
                }
            }
        }
        self.waiting = later;
        effects
    }

    pub fn is_waiting(&self) -> bool { !self.waiting.is_empty() }

    pub fn asking(&self) -> Option<(u64, &Queued)> {
        match &self.confirm {
            DeepLinkConfirm::Asking { attempt, link, .. } => Some((*attempt, link)),
            DeepLinkConfirm::Idle { .. } => None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn advance_confirm(attempt: u64, mut queued: Vec<Queued>) -> DeepLinkConfirm {
    if queued.is_empty() {
        DeepLinkConfirm::Idle { attempt }
    } else {
        let link = queued.remove(0);
        DeepLinkConfirm::Asking { attempt: attempt.saturating_add(1), link, queued }
    }
}

/// A message may have been written by a different build. Only session addresses
/// are portable; never dispatch other app actions from Markdown.
pub(crate) fn message_session(url: &str) -> Option<&str> {
    session::link_id(url, &["opencode-rune", "opencode", "rune"])
}

pub(crate) fn open_message_session(s: &mut App, id: &str, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    open_session(s, id.to_owned(), tx);
    #[cfg(target_arch = "wasm32")]
    s.open_mentioned(id, tx);
}

#[cfg(not(target_arch = "wasm32"))]
fn notification_click_from_url(url: &str, scheme: &str) -> Option<rune_notify::Click> {
    #[cfg(windows)]
    {
        rune_notify::click_from_url(url)
            .or_else(|| rune_notify::click_from_url_with_scheme(url, scheme))
            .filter(|click| parse::is_valid_notification_id(&click.id))
    }
    #[cfg(not(windows))]
    {
        let _ = scheme;
        rune_notify::click_from_url(url).filter(|click| parse::is_valid_notification_id(&click.id))
    }
}

/// `App::on_open_url`.
#[cfg(not(target_arch = "wasm32"))]
pub fn open(s: &mut App, url: &str, tx: &mut Tx) {
    let product = crate::launch::product();
    let scheme = product.scheme();
    if let Some(click) = notification_click_from_url(url, scheme) {
        crate::notifications::clicked(s, &click);
        // Poll immediately instead of waiting for `tick::poll`: `notifications.poll` carries
        // `SKIP_QUIET`, so an idle/background window could otherwise stall handling the click.
        let _ = crate::notifications::poll(s, tx);
        if let Some(win_id) = click.get("window")
            && win_id != s.window.id
            && let Some(app) = crate::windows::app_handle_of(win_id)
        {
            app.update_if(|win, tx| crate::notifications::poll(win, tx));
        }
        return;
    }
    if let Some(code) = pair_code(url, scheme) {
        if s.live() {
            s.activate_window(None);
        }
        crate::servers::dialog::open_pair(s, &code, tx);
        return;
    }
    if let Some(ret) = console_return(url, scheme) {
        run_console_return(s, ret);
        return;
    }
    if let Some(jump) = jump(url, scheme) {
        run_jump(s, jump, tx);
        return;
    }
    if let Some(session_id) = session::link_id(url, &[scheme]).map(str::to_owned) {
        let ready = ready_servers(s);
        let effects = s
            .services
            .deep_links
            .step(DeepLinkEvent::Received(DeepLink::Session { session_id }), |server| ready.iter().any(|r| r == server));
        run(s, effects, tx);
        return;
    }
    match (project(url, scheme), server_of(s)) {
        (Some((dir, prompt)), Some(server)) => {
            let ready = ready_servers(s);
            let effects = s
                .services
                .deep_links
                .step(DeepLinkEvent::Received(DeepLink::Folder(Queued { server, dir, prompt })), |server| ready.iter().any(|r| r == server));
            run(s, effects, tx);
        }
        _ => eprintln!("opencode-rune: ignored a link it doesn't open: {}", redact_for_log(url)),
    }
}

/// Strips any query string (`?…`) and fragment (`#…`) before logging an unhandled deep link so
/// prompts, tokens, or callback parameters never leak into stderr or exported logs.
#[cfg(not(target_arch = "wasm32"))]
fn redact_for_log(url: &str) -> &str {
    url.trim().split(['?', '#']).next().unwrap_or("")
}

/// Reveals and focuses the window named by an OpenCode Console return link, falling back to the
/// most recently focused main window (or `s` when none other is open). On `GoActivated`, also
/// refreshes catalogs and invalidates cached Go usage on that window.
#[cfg(not(target_arch = "wasm32"))]
fn run_console_return(s: &mut App, ret: ConsoleReturn) {
    let (window, apply): (Option<String>, fn(&mut App)) = match ret {
        ConsoleReturn::Authorized(window) => (window, |win| win.activate_window(None)),
        ConsoleReturn::GoActivated(window) => (window, |win| {
            win.activate_window(None);
            refresh_after_go_activated(win);
        }),
    };
    if let Some(id) = window {
        if id == s.window.id {
            apply(s);
            return;
        }
        if let Some(app) = crate::windows::app_handle_of(&id) {
            app.update(move |win, _| apply(win));
            return;
        }
    }
    with_main_window(s, apply);
}

/// Runs `f` on the most recently focused main window, or `s` when none other is open.
#[cfg(not(target_arch = "wasm32"))]
fn with_main_window(s: &mut App, f: fn(&mut App)) {
    if let Some((id, _, app)) = crate::windows::focused_main()
        && id != s.window.id
    {
        app.update(move |win, _| f(win));
        return;
    }
    f(s);
}

/// Reveals and focuses the most recently focused main window, or `s` when none other is open.
#[cfg(windows)]
fn activate_main(s: &mut App) {
    with_main_window(s, |win| win.activate_window(None));
}

/// Refreshes integration, provider, and model catalogs and invalidates cached Go usage so newly
/// activated OpenCode Go models appear immediately on return from OpenCode Console.
#[cfg(not(target_arch = "wasm32"))]
fn refresh_after_go_activated(s: &mut App) {
    if !crate::connect::ConnectHost::server_connected(s) {
        return;
    }
    if let Source::Live { server, .. } = rune::Tracked::untracked(&s.source) {
        server.invalidate_inflight_gets();
    }
    crate::connect::picker_reads::refresh_lists(
        s,
        &[
            crate::connect::PickerList::Integrations,
            crate::connect::PickerList::Providers,
            crate::connect::PickerList::Models,
        ],
    );
    let server = crate::servers::runtime::active(s).clone();
    crate::settings::on_invalidate(s, crate::settings::SettingsInvalidation::GoUsage(&server));
}

/// Opens a new session in window `s` and brings it to the front.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn run_new_session_here(s: &mut App, tx: &mut Tx) {
    s.activate_window(None);
    s.close_settings();
    s.new_session(tx);
}

/// What a jump list entry does: a new window, a new session in the window in front, or a session.
#[cfg(not(target_arch = "wasm32"))]
fn run_jump(s: &mut App, jump: Jump, tx: &mut Tx) {
    match jump {
        Jump::NewWindow => {
            crate::windows::new_window(s);
        }
        Jump::NewSession => {
            if let Some((id, _, app)) = crate::windows::focused_main()
                && id != s.window.id
            {
                app.update(|win, tx| {
                    run_new_session_here(win, tx);
                });
                return;
            }
            run_new_session_here(s, tx);
        }
        Jump::Session(id) => {
            crate::notifications::clicked(s, &rune_notify::Click { id: String::new(), info: vec![("session".into(), id), ("server".into(), String::new())] });
        }
    }
}

/// Whether any incoming deep link, prompt handoff, session lookup, or jump-list task is pending.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn has_pending(s: &App) -> bool {
    if s.services.deep_links.is_waiting()
        || s.services.deep_links.asking().is_some()
        || s.services.deep_links.prompt.is_some()
    {
        return true;
    }
    if s.kernel.slots.try_untracked(&LOOKUPS).is_some_and(session::SessionLookups::is_active) {
        return true;
    }
    #[cfg(windows)]
    if task::has_pending() {
        return true;
    }
    false
}

/// Opens accepted links waiting for a server once it connects (from `poll`), and completes
/// in-flight cross-server session deep-link probes.
#[cfg(not(target_arch = "wasm32"))]
pub fn drain(s: &mut App, tx: &mut Tx) -> bool {
    (crate::location_missing::split::eager_module().deep_links_drain)(s, tx)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn drain_ready(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = type_prompt(s) | poll_session_lookups(s, tx);
    #[cfg(windows)]
    {
        changed |= task::run_startup(s, tx);
    }
    if !s.services.deep_links.is_waiting() {
        return changed;
    }
    if let Some(p) = &s.services.deep_links.prompt {
        tx.wake_after(std::time::Duration::from_secs_f64((p.at + 30.0 - *s.clock).max(0.0) + 0.05));
    }
    let ready = ready_servers(s);
    let Some(server) = ready.first().cloned() else { return changed };
    let effects = s.services.deep_links.step(DeepLinkEvent::Ready { server }, |server| ready.iter().any(|r| r == server));
    changed |= run(s, effects, tx);
    changed
}

#[cfg(not(target_arch = "wasm32"))]
fn run(s: &mut App, effects: Effects<DeepLinkEffect>, tx: &mut Tx) -> bool {
    let mut changed = false;
    for effect in effects {
        match effect {
            DeepLinkEffect::Focus if s.live() => s.activate_window(None),
            DeepLinkEffect::Focus => {}
            DeepLinkEffect::Open { server, dir, prompt } => {
                let key = opencode_kit::servers::ServerKey::new(&server);
                s.close_settings();
                crate::servers::runtime::switch(s, &key);
                let before = match &*s.route {
                    crate::Route::Session { id, .. } => Some(id.clone()),
                    _ => None,
                };
                s.open_project_dir(&dir, true, tx);
                if let Some(prompt) = prompt {
                    s.services.deep_links.prompt = Some(Pending { dir, prompt, at: *s.clock, before });
                }
                changed = true;
            }
            DeepLinkEffect::OpenSession { session_id } => {
                changed |= open_session(s, session_id, tx);
            }
        }
    }
    changed
}

/// The server a link opens on: the app's own (a folder on this machine).
#[cfg(not(target_arch = "wasm32"))]
fn server_of(_: &App) -> Option<ServerId> {
    Some(opencode_kit::servers::ServerKey::SIDECAR.to_owned())
}

/// The servers the window has a half of that can take writes, gated on restore hydration in live
/// mode so links opened at startup aren't replaced when saved tabs hydrate
/// (`packages/app/src/shell/deep-links/deep-links.tsx:35-42`, `opencode#64180`).
#[cfg(not(target_arch = "wasm32"))]
fn ready_servers(s: &mut App) -> Vec<ServerId> {
    if s.live() && !s.kernel.slots.get(&crate::restore::RESTORE).hydrated() {
        return Vec::new();
    }
    let can_write = |s: &mut App| matches!(&*s.source, Source::Live { writes: Some(_), .. } | Source::Fixture);
    s.checkout.keys().into_iter().filter(|k| crate::servers::runtime::with_server(s, k, can_write).unwrap_or(false)).map(|k| k.as_str().to_owned()).collect()
}

/// A `new-session` link's prompt goes into the composer of the session it opened, once that
/// session shows (the project opens through the server first). Dropped after 30 s, or when the
/// composer already holds something.
#[cfg(not(target_arch = "wasm32"))]
fn type_prompt(s: &mut App) -> bool {
    let Some(Pending { dir, prompt, at, before }) = s.services.deep_links.prompt.clone() else { return false };
    if *s.clock - at > 30.0 {
        s.services.deep_links.prompt = None;
        return false;
    }
    let crate::Route::Session { id, .. } = &*s.route else { return false };
    let same = |a: &str, b: &str| a.trim_end_matches(['/', '\\']).eq_ignore_ascii_case(b.trim_end_matches(['/', '\\']));
    if before.as_deref() == Some(id.as_str()) || !s.session(id).is_some_and(|i| same(&i.directory, &dir)) {
        return false;
    }
    s.services.deep_links.prompt = None;
    if !s.composer.text.is_empty() {
        return false;
    }
    *s.composer = rune::TextEdit::new(prompt);
    true
}

/// Links the system handed the app (always empty on `wasm32`, where browsers deliver query
/// parameters via `apps/web` rather than OS URL schemes).
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeepLinks;

#[cfg(all(target_arch = "wasm32", any(feature = "perf-monitor", rune_wasm_split)))]
impl DeepLinks {
    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub(crate) const fn estimated_bytes(&self) -> usize {
        0
    }

    #[cfg(rune_wasm_split)]
    #[inline]
    pub(crate) const fn has_waiting_or_prompt(&self) -> bool {
        false
    }
}

/// `App::on_open_url`: browsers deliver query parameters via `apps/web`, never OS URL schemes.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn open(_: &mut App, _: &str, _: &mut Tx) {}

/// Whether any incoming deep link, prompt handoff, session lookup, or jump-list task is pending.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) const fn has_pending(_: &App) -> bool {
    false
}

/// Opens accepted links waiting for a server once it connects (no-op on `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn drain(_: &mut App, _: &mut Tx) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn drain_ready(_: &mut App, _: &mut Tx) -> bool {
    false
}

// Keep `location_missing::split`'s `composer_guards` vtable fields and split-only lazy helpers
// referenced on `wasm32` without editing `location_missing/split/*` (zero runtime code).
#[cfg(target_arch = "wasm32")]
const _: () = {
    fn keep_vtable(m: crate::location_missing::split::ComposerGuardsModule) {
        let _dialog = m.deep_links_dialog;
        let _decline = m.deep_links_decline_current;
        let _drain = m.deep_links_drain;
    }
    let _keep = keep_vtable;
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const _: () = {
    let _pending = crate::location_missing::split::lazy::has_pending_deep_link;
    let _drain = crate::location_missing::split::lazy::request_deep_links_drain;
    let _dialog = crate::location_missing::split::lazy::render_deep_link_dialog;
    let _allowed = crate::location_missing::split::lazy::server_key_allowed;
};

#[cfg(not(target_arch = "wasm32"))]
mod scenes {
    use super::{DeepLink, DeepLinkEvent, Queued};
    use crate::App;

    fn open_deep_link_confirm(s: &mut App) {
        crate::scenes::open_scene(s);
        let server = opencode_kit::servers::ServerKey::SIDECAR.to_owned();
        let _ = s.services.deep_links.step(
            DeepLinkEvent::Received(DeepLink::Folder(Queued {
                server: server.clone(),
                dir: "/Users/dev/untrusted-repo".into(),
                prompt: None,
            })),
            |_| true,
        );
        let _ = s.services.deep_links.step(
            DeepLinkEvent::Received(DeepLink::Folder(Queued {
                server,
                dir: "/Users/dev/second-repo".into(),
                prompt: None,
            })),
            |_| true,
        );
    }

    fn open_deep_link_confirm_prompt(s: &mut App) {
        crate::scenes::open_scene(s);
        let server = opencode_kit::servers::ServerKey::SIDECAR.to_owned();
        let _ = s.services.deep_links.step(
            DeepLinkEvent::Received(DeepLink::Folder(Queued {
                server,
                dir: "/Users/dev/untrusted-repo".into(),
                prompt: Some("  fix \u{202e}the build\nline two\nline three\nline four\nline five hidden  ".into()),
            })),
            |_| true,
        );
    }

    /// Exercises `opencode#64180` session deep link: receives `session/ses_fx0003...` without
    /// opening the folder confirmation dialog and lets `drain` resolve and open it on first tick.
    fn open_deep_link_session(s: &mut App) {
        crate::scenes::open_scene(s);
        let _ = s.services.deep_links.step(
            DeepLinkEvent::Received(DeepLink::Session {
                session_id: "ses_fx0003aaaaaaaaaaaaaaaaaa".into(),
            }),
            |_| false,
        );
    }

    /// Exercises `opencode#67608` not-found toast when a `session/<id>` deep link matches no server.
    fn open_deep_link_session_not_found(s: &mut App) {
        crate::scenes::open_scene(s);
        let _ = s.services.deep_links.step(
            DeepLinkEvent::Received(DeepLink::Session {
                session_id: "ses_missing_9999999999999999".into(),
            }),
            |_| false,
        );
    }

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
        ("deep-link-confirm", open_deep_link_confirm),
        ("deep-link-confirm-prompt", open_deep_link_confirm_prompt),
        ("deep-link-session", open_deep_link_session),
        ("deep-link-session-not-found", open_deep_link_session_not_found),
    ]);
}
