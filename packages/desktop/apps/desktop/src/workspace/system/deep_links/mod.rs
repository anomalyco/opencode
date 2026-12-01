//! Links opened with the app (`App::on_open_url`), on the app's own scheme (`opencode-rune://`,
//! see `launch::product`). OpenCode Desktop's `opencode://` stays OpenCode Desktop's: Rune never
//! registers it, so such a link opens OpenCode Desktop, or nothing when only Rune is installed.
//!
//! - `open-project?directory=<folder>` (and the older `open?project=<folder>`) asks the user to
//!   confirm opening `<folder>` before adding it as a project (`opencode#65803`,
//!   `packages/app/src/shell/deep-links/{machine.ts,deep-links.tsx}`);
//!   `new-session?directory=<folder>&prompt=<text>` does the same with the prompt typed in, not
//!   sent. Links are asked about one at a time in arrival order and only local absolute folders
//!   (no UNC/network shares, no `.`/`..`, no control/bidi characters) are accepted.
//! - `notification/<id>?…` is a clicked notification (`rune_notify::click_from_url`): its
//!   session opens, the app coming forward, also when the click started it.
//! - `console/authorized?window=<id>` is the OpenCode Console's return link after a sign-in:
//!   the window that started it comes forward (Desktop's `consoleReturnWindow`).
//! - `session/<id>` (`opencode#64180`, `packages/app/src/shell/deep-links/{machine.ts,deep-links.tsx}`)
//!   opens the session from the app's own server, or the first other listed server that has it,
//!   without asking for folder confirmation.
//! - `new-window`, `new-session` and `session?id=<id>` are the jump list's (`jump_list`): a new
//!   window, a new session in the window in front, a session on the app's own server.

use rune::Tx;
use rune::machine::Effects;

mod dialog;
#[cfg(not(target_arch = "wasm32"))]
mod parse;

pub(crate) use dialog::{asking, decline_current, dialog, key};
#[cfg(not(target_arch = "wasm32"))]
use parse::{Jump, console_return, jump, project, session_link};

use crate::reconnect::ServerId;
use crate::{App, Source};

/// Overlay stack identifier for the deep-link folder confirmation dialog.
pub const DEEP_LINK_OVERLAY_ID: &str = "dialog.deep_link_open";

/// A folder link waiting for confirmation or for its server: the folder an `open-project` /
/// `new-session` link names, on the app's own server (`FolderDeepLink`, `machine.ts:8-10`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub server: ServerId,
    pub dir: String,
    /// `new-session`'s prompt, typed into the new session's composer, not sent.
    pub prompt: Option<String>,
}

/// Incoming deep link routed through the delivery machine (`DeepLink`, `machine.ts:8-14`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLink {
    Folder(Queued),
    Session { session_id: String },
}

/// Explicit confirmation phase for incoming folder deep links (`deep-links/machine.ts:16-23`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLinkConfirm {
    Idle { attempt: u64 },
    Asking { attempt: u64, link: Queued, queued: Vec<Queued> },
}

impl Default for DeepLinkConfirm {
    fn default() -> Self {
        Self::Idle { attempt: 0 }
    }
}

/// Links the system handed the app: folder links confirm one at a time, while session links
/// bypass confirmation; both wait until the window and server are ready (`machine.ts`,
/// `opencode#65803`, `opencode#64180`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeepLinks {
    confirm: DeepLinkConfirm,
    /// Accepted folder links and received session links waiting for readiness, oldest first.
    waiting: Vec<DeepLink>,
    /// A `new-session` link's prompt, until the session it opened shows its composer.
    prompt: Option<Pending>,
}

/// A `new-session` link's prompt on its way to the session the link opens.
#[derive(Clone, Debug, PartialEq)]
struct Pending {
    dir: String,
    prompt: String,
    /// When the link opened its project (`App::clock`).
    at: f64,
    /// The session on screen when it did: never the one the link opens, even in the same folder.
    before: Option<String>,
}

pub enum DeepLinkEvent {
    Received(DeepLink),
    Accepted { attempt: u64 },
    Declined { attempt: u64 },
    /// `server` is connected and the window is ready: waiting links can open.
    Ready { server: ServerId },
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeepLinkEffect {
    /// The window comes forward, as Desktop's `window.focus` command.
    Focus,
    /// Opens `dir` as a project with a new session on `server`, `prompt` typed into it.
    Open { server: ServerId, dir: String, prompt: Option<String> },
    /// Looks up `session_id` on the app's own server first, then listed servers, and opens it.
    OpenSession { session_id: String },
}

impl DeepLinks {
    pub fn step(&mut self, event: DeepLinkEvent, ready: impl Fn(&str) -> bool) -> Effects<DeepLinkEffect> {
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

fn advance_confirm(attempt: u64, mut queued: Vec<Queued>) -> DeepLinkConfirm {
    if queued.is_empty() {
        DeepLinkConfirm::Idle { attempt }
    } else {
        let link = queued.remove(0);
        DeepLinkConfirm::Asking { attempt: attempt.saturating_add(1), link, queued }
    }
}

/// Per-window explicit state machine for sequential cross-server session deep-link lookups
/// (`openSession`, `packages/app/src/shell/deep-links/deep-links.tsx:97-116`, `opencode#64180`).
#[derive(Default)]
pub(crate) struct SessionLookups {
    #[cfg(not(target_arch = "wasm32"))]
    state: LookupState,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum LookupState {
    #[default]
    Idle,
    Probing {
        rx: std::sync::mpsc::Receiver<Option<(opencode_kit::servers::ServerKey, String)>>,
        queued: std::collections::VecDeque<String>,
    },
}

pub(crate) static LOOKUPS: opencode_kernel::Slot<SessionLookups> = opencode_kernel::Slot::new();

/// `App::on_open_url`.
#[cfg(not(target_arch = "wasm32"))]
pub fn open(s: &mut App, url: &str, tx: &mut Tx) {
    if let Some(click) = rune_notify::click_from_url(url) {
        crate::notifications::clicked(s, &click);
        return;
    }
    if let Some(id) = console_return(url, crate::launch::product().scheme()) {
        match crate::windows::handle(&id) {
            Some(w) => w.focus(),
            None => rune_notify::bring_to_front(),
        }
        return;
    }
    match jump(url, crate::launch::product().scheme()) {
        Some(Jump::NewWindow) => {
            crate::windows::new_window(s);
            return;
        }
        Some(Jump::NewSession) => {
            rune_notify::bring_to_front();
            s.close_settings();
            s.new_session(tx);
            return;
        }
        Some(Jump::Session(id)) => {
            crate::notifications::clicked(s, &rune_notify::Click { id: String::new(), info: vec![("session".into(), id), ("server".into(), String::new())] });
            return;
        }
        None => {}
    }
    let product = crate::launch::product();
    let scheme = product.scheme();
    if let Some(session_id) = session_link(url, scheme) {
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
        _ => eprintln!("opencode-rune: ignored a link it doesn't open: {url}"),
    }
}

/// `App::on_open_url`: browsers deliver query parameters via `apps/web`, never OS URL schemes.
#[cfg(target_arch = "wasm32")]
pub fn open(_: &mut App, _: &str, _: &mut Tx) {}

/// Opens accepted links waiting for a server once it connects (from `poll`), and completes
/// in-flight cross-server session deep-link probes.
pub fn drain(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = type_prompt(s) | poll_session_lookups(s, tx);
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

fn run(s: &mut App, effects: Effects<DeepLinkEffect>, tx: &mut Tx) -> bool {
    let mut changed = false;
    for effect in effects {
        match effect {
            #[cfg(not(target_arch = "wasm32"))]
            DeepLinkEffect::Focus if s.live() => rune_notify::bring_to_front(),
            DeepLinkEffect::Focus => {}
            DeepLinkEffect::Open { server, dir, prompt } => {
                s.close_settings();
                crate::servers::runtime::switch(s, &opencode_kit::servers::ServerKey::new(&server));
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

/// Resolves `session_id` across servers (own server first, then listed servers in order) and opens
/// it (`openSession`, `packages/app/src/shell/deep-links/deep-links.tsx:97-116`, `opencode#64180`).
#[cfg(not(target_arch = "wasm32"))]
fn open_session(s: &mut App, session_id: String, tx: &mut Tx) -> bool {
    if !s.live() {
        let Some(key) = crate::servers::runtime::session_server_key(s, &session_id) else {
            return false;
        };
        s.close_settings();
        crate::servers::runtime::switch(s, &key);
        s.open(&session_id, tx);
        return true;
    }
    let start_probe = match &mut s.kernel.slots.get_mut(&LOOKUPS).state {
        LookupState::Probing { queued, .. } => {
            queued.push_back(session_id);
            None
        }
        LookupState::Idle => Some(session_id),
    };
    if let Some(id) = start_probe {
        let rx = spawn_session_probe(s, id);
        s.kernel.slots.get_mut(&LOOKUPS).state =
            LookupState::Probing { rx, queued: std::collections::VecDeque::new() };
    }
    false
}

#[cfg(target_arch = "wasm32")]
fn open_session(_: &mut App, _: String, _: &mut Tx) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_session_probe(
    s: &App,
    session_id: String,
) -> std::sync::mpsc::Receiver<Option<(opencode_kit::servers::ServerKey, String)>> {
    use opencode_kit::servers::ServerKey;
    let own = ServerKey::sidecar();
    let mut candidates = Vec::new();
    if let Some(server) = crate::servers::runtime::live_server_for_key(s, &own) {
        candidates.push((own.clone(), server));
    }
    for listed in crate::servers::runtime::listed() {
        if listed.key != own && !listed.signed_out {
            candidates.push((listed.key, listed.server));
        }
    }
    let waker = (*s.waker).clone();
    let (send, recv) = std::sync::mpsc::channel();
    let _ = rune::task::spawn("deep-link-session", move || {
        let path = format!("/api/session/{session_id}");
        let mut found = None;
        for (key, server) in candidates {
            if server.get(&path).is_ok() {
                found = Some((key, session_id.clone()));
                break;
            }
        }
        if found.is_none() {
            eprintln!("opencode-rune: [deep-links] no server has session {session_id}");
        }
        let _ = send.send(found);
        if let Some(w) = waker {
            w();
        }
    });
    recv
}

#[cfg(not(target_arch = "wasm32"))]
fn poll_session_lookups(s: &mut App, tx: &mut Tx) -> bool {
    let done = match &s.kernel.slots.get(&LOOKUPS).state {
        LookupState::Idle => return false,
        LookupState::Probing { rx, .. } => match rx.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        },
    };
    let Some(result) = done else { return false };
    let next = match &mut s.kernel.slots.get_mut(&LOOKUPS).state {
        LookupState::Probing { queued, .. } => queued.pop_front().map(|id| (id, std::mem::take(queued))),
        LookupState::Idle => None,
    };
    let next_state = match next {
        Some((id, queued)) => LookupState::Probing { rx: spawn_session_probe(s, id), queued },
        None => LookupState::Idle,
    };
    s.kernel.slots.get_mut(&LOOKUPS).state = next_state;
    if let Some((key, session_id)) = result
        && !crate::servers::runtime::signed_out(&key)
    {
        s.close_settings();
        crate::servers::runtime::switch(s, &key);
        s.open(&session_id, tx);
        return true;
    }
    false
}

#[cfg(target_arch = "wasm32")]
fn poll_session_lookups(_: &mut App, _: &mut Tx) -> bool {
    false
}

/// The server a link opens on: the app's own (a folder on this machine).
#[cfg(not(target_arch = "wasm32"))]
fn server_of(_: &App) -> Option<ServerId> {
    Some(opencode_kit::servers::ServerKey::SIDECAR.to_owned())
}

/// The servers the window has a half of that can take writes, gated on restore hydration in live
/// mode so links opened at startup aren't replaced when saved tabs hydrate
/// (`packages/app/src/shell/deep-links/deep-links.tsx:35-42`, `opencode#64180`).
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

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
        ("deep-link-confirm", open_deep_link_confirm),
        ("deep-link-confirm-prompt", open_deep_link_confirm_prompt),
        ("deep-link-session", open_deep_link_session),
    ]);
}
