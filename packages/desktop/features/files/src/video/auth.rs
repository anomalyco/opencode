//! Authenticated remote video downloads: an `Authorization` header read into an owner-only
//! `TempMediaFile` (or a signed ticket stream), never an `auth_token` query parameter.

use rustc_hash::FxHashMap;

use super::{FileVideo, remote_read_request};
use crate::FilesHost;

/// Mark a ticketed machine-file stream URL stale one minute before expiry so reloads near the
/// deadline fetch a working ticket (`packages/app/src/workspaces/files/model.tsx:239,254`, `opencode#68279`).
const TICKET_REFRESH_MARGIN_MS: u64 = 60_000;

/// Resolved media source for an authenticated remote video: either a signed ticket stream URL
/// (for paired-machine files, `opencode#68279`) or an authenticated `TempMediaFile` download.
pub(crate) enum AuthVideoSource {
    Stream { url: String, expires_in: Option<std::time::Duration> },
    Temp(opencode_kit::client::TempMediaFile),
}

type AuthVideoDone = (String, String, u64, String, Result<AuthVideoSource, String>);

/// Lifecycle of one authenticated remote video download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthVideoState { Loading { attempt: u64 }, Failed }

#[derive(Clone, Copy, Debug)]
enum AuthVideoEvent { Start, SpawnFailed { attempt: u64 }, Landed { attempt: u64, ok: bool }, Clear }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthVideoEffect { None, Spawn { attempt: u64 }, Install, FallbackRead }

fn step_auth_video(state: Option<AuthVideoState>, event: AuthVideoEvent, next: u64) -> (Option<AuthVideoState>, AuthVideoEffect) {
    match (state, event) {
        (None, AuthVideoEvent::Start) => (Some(AuthVideoState::Loading { attempt: next }), AuthVideoEffect::Spawn { attempt: next }),
        (
            Some(AuthVideoState::Loading { attempt }),
            AuthVideoEvent::SpawnFailed { attempt: a } | AuthVideoEvent::Landed { attempt: a, ok: false },
        ) if attempt == a => (Some(AuthVideoState::Failed), AuthVideoEffect::FallbackRead),
        (Some(AuthVideoState::Loading { attempt }), AuthVideoEvent::Landed { attempt: a, ok: true }) if attempt == a => (None, AuthVideoEffect::Install),
        (_, AuthVideoEvent::Clear) => (None, AuthVideoEffect::None),
        (state, _) => (state, AuthVideoEffect::None),
    }
}

/// Background authenticated remote video downloads (`Authorization` header -> owner-only
/// `TempMediaFile`, never `auth_token` query parameters).
pub(crate) struct AuthVideoDownloads {
    tx: std::sync::mpsc::Sender<AuthVideoDone>,
    rx: std::sync::mpsc::Receiver<AuthVideoDone>,
    states: FxHashMap<(String, String), AuthVideoState>,
    next: u64,
}

impl Default for AuthVideoDownloads {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self { tx, rx, states: FxHashMap::default(), next: 0 }
    }
}

impl AuthVideoDownloads {
    pub(crate) fn has_loading(&self) -> bool { self.states.values().any(|s| matches!(s, AuthVideoState::Loading { .. })) }

    fn step(&mut self, sid: &str, path: &str, event: AuthVideoEvent) -> AuthVideoEffect {
        let key = (sid.to_owned(), path.to_owned());
        let (next_state, effect) = step_auth_video(self.states.get(&key).copied(), event, self.next + 1);
        if matches!(effect, AuthVideoEffect::Spawn { .. }) { self.next += 1; }
        if let Some(s) = next_state { self.states.insert(key, s); } else { self.states.remove(&key); }
        effect
    }

    /// Starts downloading an authenticated remote video if not already loading or failed.
    /// Returns `true` if a download is running (newly started or already in flight), or `false`
    /// if spawning failed or the video already failed and should fall back to `read_file`.
    pub(crate) fn start(&mut self, server: &opencode_kit::client::Server, directory: &str, sid: &str, path: &str, waker: Option<rune::Waker>) -> bool {
        let AuthVideoEffect::Spawn { attempt } = self.step(sid, path, AuthVideoEvent::Start) else { return self.is_loading(sid, path) };
        let srv = server.clone();
        let server_base = server.base.clone();
        let (req, ext) = remote_read_request(directory, path);
        let (sid_owned, path_owned) = (sid.to_owned(), path.to_owned());
        let is_machine = crate::data::is_machine_file(path);
        let audio = super::is_audio(path);
        let tx = self.tx.clone();
        if std::thread::Builder::new()
            .name("opencode-auth-video".into())
            .spawn(move || {
                let guard = AuthVideoGuard {
                    tx,
                    waker,
                    sid: sid_owned,
                    path: path_owned,
                    attempt,
                    server_base,
                    done: false,
                };
                // Paired-machine videos on password-protected servers stream via signed ticket URLs
                // when supported, falling back to full authenticated download on failure (`opencode#68279`).
                // Native OS media players cannot resolve synthetic `*.p2p` virtual hosts, so
                // `p2p://` servers always download into a private temp file via `srv.agent()`.
                let res = if is_machine
                    && !srv.is_p2p()
                    && let Ok(ticket) = opencode_kit::async_task::block_on_fast(srv.machine_file_ticket(&guard.path))
                    && let Some(server_now_ms) = srv.head_ticket(&ticket.url)
                {
                    let expires_in = ticket.expires.map(|ms| {
                        let margin_ms = ms.saturating_sub(TICKET_REFRESH_MARGIN_MS);
                        let since_epoch = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok();
                        let now_ms = server_now_ms.unwrap_or_else(|| since_epoch().map_or(0, |d| d.as_millis() as u64));
                        std::time::Duration::from_millis(margin_ms.saturating_sub(now_ms))
                    });
                    Ok(AuthVideoSource::Stream { url: ticket.url, expires_in })
                } else if audio {
                    srv.download_audio_temp(&req, &ext).map(AuthVideoSource::Temp)
                } else {
                    srv.download_media_temp(&req, &ext).map(AuthVideoSource::Temp)
                };
                guard.finish(res);
            })
            .is_err()
        {
            self.step(sid, path, AuthVideoEvent::SpawnFailed { attempt });
            return false;
        }
        true
    }

    fn state_of(&self, sid: &str, path: &str) -> Option<AuthVideoState> {
        self.states.iter().find_map(|((s, p), &st)| (s == sid && p == path).then_some(st))
    }

    pub(crate) fn is_loading(&self, sid: &str, path: &str) -> bool { matches!(self.state_of(sid, path), Some(AuthVideoState::Loading { .. })) }
    pub(crate) fn has_failed(&self, sid: &str, path: &str) -> bool { self.state_of(sid, path) == Some(AuthVideoState::Failed) }

    pub(crate) fn clear(&mut self, sid: &str, path: &str) { self.step(sid, path, AuthVideoEvent::Clear); }
    pub(crate) fn forget_session(&mut self, sid: &str) { self.states.retain(|(s, _), _| s != sid); }
    /// Lock-free poll of completed downloads (`&self`), so `video::poll` never bumps `FILES`
    /// while downloads are in flight and always drops temp files for closed tabs/sessions.
    pub(crate) fn take(&self) -> Option<AuthVideoDone> { self.rx.try_recv().ok() }
    fn land(&mut self, sid: &str, path: &str, attempt: u64, ok: bool) -> AuthVideoEffect { self.step(sid, path, AuthVideoEvent::Landed { attempt, ok }) }
}

/// Installs every download that landed, or falls back to a plain read when it failed; returns
/// whether any open video or document changed.
pub(super) fn drain(host: &mut dyn FilesHost, tx: &mut rune::Tx) -> bool {
    let mut loaded_changed = false;
    while let Some((sid, path, attempt, server_base, res)) = host.files().auth_videos.take() {
        let waker = host.files().waker.clone();
        let audio = super::is_audio(&path);
        let clip = res.ok().and_then(|src| match src {
            AuthVideoSource::Stream { url, expires_in } => Some(FileVideo::with_ticket(&url, expires_in, audio, waker)),
            AuthVideoSource::Temp(temp) => FileVideo::with_temp(temp, audio, waker),
        });
        let effect = host.files_mut().auth_videos.land(&sid, &path, attempt, clip.is_some());
        if !host.files().sessions.contains_key(&sid) {
            continue;
        }
        let wrap = host.files().wrap;
        match effect {
            AuthVideoEffect::Install => {
                if let Some(clip) = clip
                    && let Some(ws) = host.files_mut().sessions.get_mut(&sid)
                {
                    let mut doc = wrap.doc(&path, "");
                    doc.set_binary(0);
                    ws.docs.insert(path.clone(), doc);
                    ws.docs_rev = ws.docs_rev.wrapping_add(1);
                    // A ticket or download finishes here instead of in poll::land_read.
                    let link = ws.link_opens.remove(&path);
                    ws.videos.insert(path.clone(), clip);
                    if let Some(link) = link {
                        crate::links::finish_file_link(host, &sid, &path, link, tx);
                    }
                    loaded_changed = true;
                }
            }
            AuthVideoEffect::FallbackRead => {
                let same_server = crate::watch::matches_live_server(host, &server_base);
                if same_server
                    && let Some(ws) = host.files_mut().sessions.get_mut(&sid)
                {
                    ws.docs.insert(path.clone(), wrap.doc(&path, ""));
                }
                if host.checked_out_active_session_id() == Some(sid.as_str()) && same_server {
                    crate::ops::read_file(host, &sid, &path, true);
                } else {
                    host.files_mut().reads.outdate(&sid, &path);
                }
                loaded_changed = true;
            }
            AuthVideoEffect::None | AuthVideoEffect::Spawn { .. } => {}
        }
    }
    loaded_changed
}

/// Delivers the finished download (or an interrupted fallback error) on drop so a worker unwind
/// never leaves [`AuthVideoDownloads`] wedged in [`AuthVideoState::Loading`].
struct AuthVideoGuard {
    tx: std::sync::mpsc::Sender<AuthVideoDone>,
    waker: Option<rune::Waker>,
    sid: String,
    path: String,
    attempt: u64,
    server_base: String,
    done: bool,
}

impl AuthVideoGuard {
    fn deliver(&mut self, res: Result<AuthVideoSource, String>) {
        self.done = true;
        let sid = std::mem::take(&mut self.sid);
        let path = std::mem::take(&mut self.path);
        let server_base = std::mem::take(&mut self.server_base);
        if self.tx.send((sid, path, self.attempt, server_base, res)).is_ok()
            && let Some(w) = self.waker.take()
        {
            w();
        }
    }

    fn finish(mut self, res: Result<AuthVideoSource, String>) {
        self.deliver(res);
    }
}

impl Drop for AuthVideoGuard {
    fn drop(&mut self) {
        if !self.done {
            self.deliver(Err("Video download interrupted".into()));
        }
    }
}
