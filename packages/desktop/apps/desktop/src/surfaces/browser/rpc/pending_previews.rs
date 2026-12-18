//! Explicit state machine for non-HTML `preview` RPC requests (invoked by `browser.tabs.open({ path })`).
//!
//! Matches official `packages/gui-plugins/src/browser/model.ts` (`entry.previews`, lines 40-41,
//! 307-310, 428-440), `packages/gui-plugins/src/file/renderer.tsx:666-672` (`files.sync(...,
//! { force: true })` + `layout.open(..., { background: true })`), and
//! `packages/app/src/runtime/plugin/host-apis.tsx:793-806`:
//! - When the target session is on screen with a known workspace directory, opens the file tab in
//!   the Files viewer immediately without stealing keyboard focus or switching narrow-screen view.
//! - When another session is on screen (or the session directory is not yet populated), queues
//!   distinct workspace-relative paths on the session attachment and flushes them as soon as the
//!   user returns to that session.

use std::collections::VecDeque;
use std::path::Path;

use browser_pane::policy::is_raw_unc_href;
use browser_pane::policy::preview::{is_html_path, preview_path_valid, relative_to_root, root_is_windows};
use opencode_kit::browser_rpc::{Outcome, failure_code};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use serde_json::json;

use super::session::SessionAttachment;
use crate::{App, Route};

/// Upper bound on queued off-screen file previews per session attachment.
const MAX_PENDING_PREVIEWS: usize = 64;

const REFUSED_MSG: &str = "The workspace file is outside this session's workspace or cannot be read.";
const MISSING_MSG: &str = "The workspace file no longer exists or cannot be read by this session.";

/// Non-HTML agent previews waiting for their session to come on screen.
#[derive(Default)]
pub(super) enum PendingPreviews {
    #[default]
    Empty,
    /// Non-empty FIFO queue of distinct workspace-relative paths.
    Queued(VecDeque<String>),
}

/// Inputs driving [`PendingPreviews`].
pub(super) enum PreviewEvent {
    /// Agent requested `preview` for a validated non-HTML workspace file.
    Requested { path: String, on_screen: bool, case_insensitive: bool },
    /// The attachment's session is on screen with a known workspace directory.
    SessionReady,
    /// The attachment was disposed.
    Reset,
}

/// Effects returned by [`PendingPreviews::step`] for the caller to run.
pub(super) enum PreviewEffect {
    None,
    Open(Vec<String>),
}

fn same_path(a: &str, b: &str, case_insensitive: bool) -> bool {
    if case_insensitive { a.eq_ignore_ascii_case(b) } else { a == b }
}

impl PendingPreviews {
    pub(super) fn has_queued(&self) -> bool {
        matches!(self, Self::Queued(_))
    }

    pub(super) fn step(&mut self, event: PreviewEvent) -> PreviewEffect {
        match event {
            PreviewEvent::Requested { path, on_screen: true, case_insensitive } => {
                let mut paths = match std::mem::take(self) {
                    Self::Empty => Vec::with_capacity(1),
                    Self::Queued(q) => q.into_iter().filter(|p| !same_path(p, &path, case_insensitive)).collect(),
                };
                paths.push(path);
                PreviewEffect::Open(paths)
            }
            PreviewEvent::Requested { path, on_screen: false, case_insensitive } => {
                // Keep original queue position on duplicate, matching official `model.ts:439`.
                match self {
                    Self::Empty => {
                        let mut q = VecDeque::with_capacity(1);
                        q.push_back(path);
                        *self = Self::Queued(q);
                    }
                    Self::Queued(q) => {
                        if !q.iter().any(|p| same_path(p, &path, case_insensitive)) {
                            if q.len() >= MAX_PENDING_PREVIEWS {
                                q.pop_front();
                            }
                            q.push_back(path);
                        }
                    }
                }
                PreviewEffect::None
            }
            PreviewEvent::SessionReady => match std::mem::take(self) {
                Self::Empty => PreviewEffect::None,
                Self::Queued(q) => PreviewEffect::Open(q.into_iter().collect()),
            },
            PreviewEvent::Reset => {
                *self = Self::Empty;
                PreviewEffect::None
            }
        }
    }
}

impl App {
    /// Crate-visible bridge for `surfaces::browser::preview` to read `BROWSER_RPC`'s recorded
    /// directory for `(key, sid)` without widening `BrowserRpcState::sessions` visibility.
    /// Callers running during `rpc` poll dispatch (while `sessions` is temporarily taken via
    /// `std::mem::take`) also forward `att.location.directory` via `fallback_dir`.
    pub(crate) fn browser_rpc_session_directory(&self, key: &ServerKey, sid: &str) -> Option<String> {
        self.kernel
            .slots
            .try_untracked(&super::BROWSER_RPC)
            .and_then(|st| st.sessions.get(&(key.clone(), sid.to_owned())))
            .map(|att| att.location.directory.as_str())
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
    }
}

fn session_dir(att: &SessionAttachment, app: &App) -> String {
    super::reconcile::session_directory_for(app, &att.server_key, &att.session_id, &att.location.directory)
}

fn workspace_uses_windows(dir: &str) -> bool {
    if dir.is_empty() { cfg!(windows) } else { root_is_windows(dir) }
}

/// Whether `raw_path` targets an HTML document after trimming, stripping `?`/`#`, and
/// percent-decoding any `file:` URL so encoded/trailing-space HTML paths never enter the
/// non-HTML Files path.
pub(super) fn is_html_preview_request(att: &SessionAttachment, app: &App, raw_path: &str) -> bool {
    let trimmed = raw_path.trim();
    let win_rules = workspace_uses_windows(&session_dir(att, app));
    if trimmed.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"))
        && let Some(decoded) = decode_file_url_for(trimmed, win_rules)
    {
        return is_html_path(&decoded);
    }
    let clean = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim();
    is_html_path(clean)
}

/// Whether `att`'s session is currently routed on screen on its own server with its workspace
/// directory populated (official `packages/gui-plugins/src/browser/model.ts:308, 433`).
pub(super) fn is_on_screen_ready(app: &App, att: &SessionAttachment) -> bool {
    matches!(&*app.route, Route::Session { server, id } if *server == att.server_key && id == &att.session_id)
        && if att.server_key == *crate::servers::runtime::active(app) {
            app.session(&att.session_id)
                .is_some_and(|info| !info.directory.is_empty())
        } else {
            !super::reconcile::session_directory_for(app, &att.server_key, &att.session_id, &att.location.directory)
                .is_empty()
        }
}

/// Decodes a `file://` URL using the workspace's OS rules (`win_rules`) rather than the client's
/// `cfg!(windows)`, accepting empty or `localhost` authority (`resolve-link.ts:97`) and rejecting
/// remote hosts, NUL bytes, and control characters.
fn decode_file_url_for(trimmed: &str, win_rules: bool) -> Option<String> {
    let rest = trimmed.get(..7).filter(|s| s.eq_ignore_ascii_case("file://")).map(|_| &trimmed[7..])?;
    let slash = rest.find('/')?;
    let auth = &rest[..slash];
    if !auth.is_empty() && !auth.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let raw = rest[slash..].split(['?', '#']).next().unwrap_or("");
    let bytes = raw.as_bytes();
    let mut decoded_bytes = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (bytes.get(i + 1).copied()? as char).to_digit(16)? as u8;
            let lo = (bytes.get(i + 2).copied()? as char).to_digit(16)? as u8;
            let b = (hi << 4) | lo;
            if b == 0 {
                return None;
            }
            decoded_bytes.push(b);
            i += 3;
        } else {
            decoded_bytes.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(decoded_bytes).ok()?;
    if decoded.chars().any(char::is_control) {
        return None;
    }
    if win_rules {
        let b = decoded.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            return Some(decoded[1..].to_owned());
        }
        return None;
    }
    decoded.starts_with('/').then_some(decoded)
}

fn normalize_absolute(raw: &str, win_rules: bool) -> Option<String> {
    let (prefix, rest) = if win_rules {
        let b = raw.as_bytes();
        if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || !matches!(b[2], b'/' | b'\\') {
            return None;
        }
        (&raw[..2], &raw[3..])
    } else {
        ("", raw.strip_prefix(['/', '\\'])?)
    };
    let mut out = String::with_capacity(raw.len() + 1);
    out.push_str(prefix);
    out.push('/');
    push_segments(&mut out, rest)?;
    Some(out)
}

/// Appends `path`'s `/` or `\` separated segments to `out` joined by `/`, dropping empty and `.`
/// segments and resolving `..` against segments already appended; `None` when `..` climbs above
/// `out`'s starting length. Writes in place, with no intermediate backslash-replaced copy or segment list.
fn push_segments(out: &mut String, path: &str) -> Option<()> {
    let base = out.len();
    for seg in path.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if out.len() == base {
                    return None;
                }
                let cut = out[base..].rfind('/').map_or(base, |i| base + i);
                out.truncate(cut);
            }
            other => {
                if out.len() > base {
                    out.push('/');
                }
                out.push_str(other);
            }
        }
    }
    Some(())
}

fn match_workspace_root(att: &SessionAttachment, app: &App, dir: &str, candidate: &str) -> Option<(String, String)> {
    if let Some(rel) = relative_to_root(candidate, dir) {
        return Some((dir.to_owned(), rel));
    }
    if att.server_key.is_sidecar() && att.server.is_local() {
        if let Some(pinned) = app.pinned_local_root(dir)
            && let Some(rel) = relative_to_root(candidate, &pinned)
        {
            return Some((pinned, rel));
        }
        for root in app.browser_file_roots_for(
            Some(&att.server_key),
            Some(&att.session_id),
            Some(att.location.directory.as_str()),
        ) {
            if let Some(rel) = relative_to_root(candidate, &root) {
                return Some((root, rel));
            }
        }
    }
    None
}

/// Normalizes and validates a non-HTML `preview` path against `att`'s session directory.
fn resolve_file_preview_path(att: &SessionAttachment, app: &App, raw_path: &str) -> Result<(String, String), &'static str> {
    let dir = session_dir(att, app);
    let win_rules = workspace_uses_windows(&dir);
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || is_raw_unc_href(trimmed) {
        return Err(REFUSED_MSG);
    }
    let (matched_root, rel) = if trimmed.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
        let local = decode_file_url_for(trimmed, win_rules).ok_or(REFUSED_MSG)?;
        let norm = normalize_absolute(&local, win_rules).ok_or(REFUSED_MSG)?;
        match_workspace_root(att, app, &dir, &norm).ok_or(REFUSED_MSG)?
    } else {
        let clean = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim();
        if clean.is_empty() || is_raw_unc_href(clean) {
            return Err(REFUSED_MSG);
        }
        if opencode_kit::path::is_absolute(clean) {
            let norm = normalize_absolute(clean, win_rules).ok_or(REFUSED_MSG)?;
            match_workspace_root(att, app, &dir, &norm).ok_or(REFUSED_MSG)?
        } else {
            let mut rel = String::with_capacity(clean.len());
            push_segments(&mut rel, clean).ok_or(REFUSED_MSG)?;
            if !preview_path_valid(&rel, win_rules) {
                return Err(REFUSED_MSG);
            }
            (dir, rel)
        }
    };
    // Defense in depth: never let a post-normalization HTML path enter the non-HTML Files path.
    if is_html_path(&rel) {
        return Err(REFUSED_MSG);
    }
    if att.server_key.is_sidecar() && att.server.is_local() && !matched_root.is_empty() && !Path::new(&matched_root).join(&rel).is_file() {
        return Err(MISSING_MSG);
    }
    Ok((matched_root, rel))
}

/// Handles a non-HTML `preview` RPC command: opens immediately when on screen, otherwise queues
/// until the user returns to `att`'s session.
pub(super) fn request(att: &mut SessionAttachment, app: &mut App, raw_path: &str, tx: &mut Tx) -> Outcome {
    let (_, rel) = match resolve_file_preview_path(att, app, raw_path) {
        Ok(resolved) => resolved,
        Err(msg) => return Outcome::fail(failure_code::PREVIEW_UNAVAILABLE, msg),
    };
    let on_screen = is_on_screen_ready(app, att);
    let case_insensitive = workspace_uses_windows(&session_dir(att, app));
    let effect = att.pending_previews.step(PreviewEvent::Requested {
        path: rel,
        on_screen,
        case_insensitive,
    });
    let _ = apply_effect(app, &att.session_id, effect, tx);
    Outcome::ok(json!({ "path": raw_path }), Vec::new())
}

/// Flushes any queued non-HTML previews once `att`'s session is routed on screen and ready.
pub(super) fn flush(att: &mut SessionAttachment, app: &mut App, tx: &mut Tx) -> bool {
    if !att.pending_previews.has_queued() || !is_on_screen_ready(app, att) {
        return false;
    }
    let effect = att.pending_previews.step(PreviewEvent::SessionReady);
    apply_effect(app, &att.session_id, effect, tx)
}

fn apply_effect(app: &mut App, sid: &str, effect: PreviewEffect, tx: &mut Tx) -> bool {
    match effect {
        PreviewEffect::None => false,
        PreviewEffect::Open(paths) => {
            for path in paths {
                open_preview_file(app, sid, &path, tx);
            }
            true
        }
    }
}

/// Opens `path` directly in the Files viewer with `background: true` semantics (keeping keyboard
/// focus and narrow-screen view) and refreshes any already-loaded copy so agent edits are not stale.
fn open_preview_file(app: &mut App, sid: &str, path: &str, tx: &mut Tx) {
    // Note: the Office plugin (`plugins/microsoft-office/init.js`) caches opened
    // `.docx`/`.xlsx`/`.pptx` documents by `(path, kind, directory)` independently of `ws.docs`.
    let force_refresh = crate::files::prepare_preview_reload(app, sid, path);
    app.keeping_keyboard(|s| {
        s.open_workspace_file_viewer(sid, path, false, None, false, tx);
    });
    if force_refresh {
        crate::files::read_file(app, sid, path, true);
    }
}
