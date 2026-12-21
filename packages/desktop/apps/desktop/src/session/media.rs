//! The displayed session alone owns a snapshot. Requests run in server jobs, never during paint.
//! A failed, disabled, oversized or unsupported listing leaves the existing client resolver in charge.

use opencode_kernel::Slot;
use opencode_kit::{client::Server, servers::ServerKey};
use opencode_search::query::percent_encode;
use session_view::media::index::{ReplyAsset, ReplyIndex};

use crate::{App, servers::runtime};

pub(crate) static INDEX: Slot<State> = Slot::new();

#[derive(Default)]
pub(crate) struct State {
    revision: u64,
    phase: Phase,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Reading(Key),
    RefreshAfterRead(Key),
    Ready(Key, ReplyIndex),
    Unavailable(Key),
}

struct Key {
    server: ServerKey,
    session: Box<str>,
}

impl Key {
    fn matches(&self, server: &ServerKey, session: &str) -> bool {
        runtime::same_peer_key(&self.server, server) && self.session.as_ref() == session
    }
}

enum Event<'a> {
    Show(&'a ServerKey, &'a str),
    Refresh,
    Loaded(u64, Option<ReplyIndex>),
    Leave,
}

impl State {
    fn key(&self) -> Option<&Key> {
        match &self.phase {
            Phase::Idle => None,
            Phase::Reading(key) | Phase::RefreshAfterRead(key) | Phase::Ready(key, _) | Phase::Unavailable(key) => {
                Some(key)
            }
        }
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        self.key().map_or(0, |k| k.session.len())
            + match &self.phase {
                Phase::Ready(_, index) => index.estimated_bytes(),
                _ => 0,
            }
    }

    // Only a Show transition launches I/O. Events arriving during a page walk coalesce into one refresh.
    fn step(&mut self, event: Event<'_>) -> Option<u64> {
        match event {
            Event::Leave => self.phase = Phase::Idle,
            Event::Show(server, session) => {
                self.revision = self.revision.wrapping_add(1);
                self.phase = Phase::Reading(Key {
                    server: server.clone(),
                    session: session.into(),
                });
                return Some(self.revision);
            }
            Event::Refresh => {
                self.phase = match std::mem::take(&mut self.phase) {
                    Phase::Reading(key) | Phase::RefreshAfterRead(key) => Phase::RefreshAfterRead(key),
                    _ => Phase::Idle,
                };
            }
            Event::Loaded(ticket, result) => {
                if ticket != self.revision {
                    return None;
                }
                self.phase = match std::mem::take(&mut self.phase) {
                    Phase::Reading(key) => match result {
                        Some(rows) => Phase::Ready(key, rows),
                        None => Phase::Unavailable(key),
                    },
                    Phase::RefreshAfterRead(_) => Phase::Idle,
                    other => other,
                };
            }
        }
        None
    }
}

pub(crate) fn index<'a>(app: &'a App, session: &str) -> Option<&'a ReplyIndex> {
    match &app.kernel.slots.untracked(&INDEX).phase {
        Phase::Ready(key, rows) if key.matches(runtime::active(app), session) => Some(rows),
        _ => None,
    }
}

pub(crate) fn version(app: &App, session: &str) -> u64 {
    if !app.settings.transcript_media() {
        return 0;
    }
    let revision = if index(app, session).is_some() {
        app.kernel.slots.untracked(&INDEX).revision
    } else {
        0
    };
    let width = session_view::TimelineHost::reply_media_width(app);
    (revision << 32) | u64::from(width.to_bits())
}

pub(crate) fn invalidate(app: &mut App, session: Option<&str>) {
    let Some(key) = app.kernel.slots.untracked(&INDEX).key() else {
        return;
    };
    if runtime::same_peer_key(&key.server, runtime::active(app)) && session.is_none_or(|sid| key.session.as_ref() == sid) {
        app.kernel.slots.get_mut(&INDEX).step(if session.is_none() {
            Event::Leave
        } else {
            Event::Refresh
        });
    }
}

/// Clears the cached reply-media index for `server` on permanent removal, or unwinds an in-flight
/// read after connection replacement so [`poll`] fetches it again cleanly.
pub(crate) fn forget_server(app: &mut App, server: &ServerKey, permanent: bool) {
    let clear = app.kernel.slots.try_untracked(&INDEX).is_some_and(|state| {
        let matches_server = state.key().is_some_and(|key| runtime::same_peer_key(&key.server, server));
        matches_server && (permanent || matches!(state.phase, Phase::Reading(_) | Phase::RefreshAfterRead(_)))
    });
    if clear {
        app.kernel.slots.get_mut(&INDEX).step(Event::Leave);
    }
}

pub(crate) fn poll(app: &mut App) -> bool {
    let shown = app
        .settings
        .transcript_media()
        .then(|| app.active_session_id())
        .flatten()
        .filter(|_| app.live_server_ref().is_some())
        .and_then(|id| app.displayed_session(id));
    let state = app.kernel.slots.untracked(&INDEX);
    let Some(session) = shown else {
        if state.key().is_some() {
            app.kernel.slots.get_mut(&INDEX).step(Event::Leave);
        }
        return false;
    };
    let server = runtime::active(app);
    if state.key().is_some_and(|key| key.matches(server, session)) {
        return false;
    }
    let server = server.clone();
    let session = session.to_owned();
    let Some(ticket) = app.kernel.slots.get_mut(&INDEX).step(Event::Show(&server, &session)) else {
        return false;
    };
    app.job_async(move |srv| async move {
        let rows = load(&srv, &session).await;
        Box::new(move |app: &mut App, tx: &mut rune::Tx| {
            let state = app.kernel.slots.untracked(&INDEX);
            if state.revision != ticket || !matches!(state.phase, Phase::Reading(_) | Phase::RefreshAfterRead(_)) {
                return;
            }
            app.kernel.slots.get_mut(&INDEX).step(Event::Loaded(ticket, rows));
            tx.instant();
        }) as crate::jobs::Apply
    });
    false
}

async fn load(server: &Server, session: &str) -> Option<ReplyIndex> {
    let id = percent_encode(session);
    let base = format!("/api/experimental/session/{id}/asset?source=reply&type=image&type=video&type=audio&limit=128");
    let mut url = base.clone();
    let mut rows = ReplyIndex::default();
    for _ in 0..8 {
        let page = server.get(&url).await.ok()?;
        for row in page["data"].as_array()? {
            let message = row["messageID"].as_str()?;
            let text = row["text"].as_str()?;
            let path = row["path"].as_str()?;
            if text.is_empty() || path.is_empty() { continue; }
            // A path from another machine must not be interpreted on the active server.
            if row["environmentID"].as_str() != Some("local") {
                return None;
            }
            rows.insert(
                message,
                ReplyAsset {
                    text: text.into(),
                    path: path.into(),
                },
            );
        }
        if rows.estimated_bytes() > 1024 * 1024 {
            return None;
        }
        let Some(cursor) = page["cursor"]["next"].as_str() else {
            return Some(rows);
        };
        url = format!("{base}&cursor={}", percent_encode(cursor));
    }
    None
}
