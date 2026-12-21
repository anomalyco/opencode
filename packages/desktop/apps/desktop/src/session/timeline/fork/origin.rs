//! Resolve the displayed fork's source without retaining plugin metadata on every
//! session. Only the archived source knows which conversation owns a Side Question.

use std::cell::RefCell;

use opencode_i18n::t;
use opencode_kernel::Slot;
use opencode_kit::client::Incoming;
use opencode_kit::model::{SessionInfo, parse_session};
use opencode_search::query::percent_encode;
use rune::{Tracked, Tx};
use serde_json::Value;
use session_view::timeline::ForkSource;

use crate::jobs::Apply;
use crate::{App, Source, plugin_host};

pub(crate) static ORIGIN: Slot<RefCell<Lookup>> = Slot::new();

/// The revision of the displayed route and its server checkout. Returning to
/// a conversation starts a fresh read, even if its title is already known.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Visit(u64, u64);

/// Identify the current visit in window `app` without subscribing to global session changes.
fn visit(app: &App) -> Visit {
    Visit(Tracked::version(&app.route), app.checkout.version())
}

/// A single lookup belongs to the visible source, never to a similarly titled chat.
#[derive(Default)]
pub(crate) struct Lookup {
    current: Option<(Visit, Box<str>, State)>,
}

enum State {
    Reading,
    Conversation,
    SideQuestion(Question),
    Missing,
    Retry,
}

/// A branch's preceding side tab is distinct from its owning conversation.
#[derive(Clone)]
struct Question {
    owner: Box<str>,
    instance: Box<str>,
    preceding: Option<Box<str>>,
}

enum Event<'a> {
    Read(Visit, &'a str),
    Received(Visit, &'a str, State),
    Retry,
}

impl Lookup {
    /// Read only the result for `id` on the same `page` that requested it.
    fn state(&self, page: Visit, id: &str) -> Option<&State> {
        let (at, source, state) = self.current.as_ref()?;
        (*at == page && &**source == id).then_some(state)
    }

    /// Apply `event`, returning whether the caller should start a new source read.
    fn step(&mut self, event: Event<'_>) -> bool {
        match event {
            Event::Read(page, id) if !matches!(self.state(page, id), Some(State::Reading)) => {
                self.current = Some((page, id.into(), State::Reading));
                return true;
            }
            Event::Received(page, id, result) => {
                if let Some((at, source, state)) = &mut self.current
                    && *at == page && &**source == id && matches!(state, State::Reading)
                {
                    *state = result;
                }
            }
            Event::Retry => self.current = None,
            _ => {}
        }
        false
    }
}

/// Count only the identifiers kept for the current breadcrumb in `app`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn estimated_bytes(app: &App) -> usize {
    let Some(slot) = app.kernel.slots.try_untracked(&ORIGIN) else { return 0 };
    let lookup = slot.borrow();
    let Some((_, id, state)) = &lookup.current else { return 0 };
    id.len() + match state {
        State::SideQuestion(chat) => chat.owner.len() + chat.instance.len() + chat.preceding.as_deref().map_or(0, str::len),
        _ => 0,
    }
}

/// Match the Side Question association in `plugins/btw/conversation.js` against
/// `info` and its original server record `raw`. An ordinary fork can inherit
/// the tag, and a chat started in an empty conversation has no fork at all.
fn association(info: &SessionInfo, raw: &Value) -> Option<Question> {
    let tag = &raw["metadata"]["sideQuestion"];
    let owner = tag["origin"].as_str()?;
    let instance = tag["instance"].as_str()?;
    let source = tag["source"].as_str().filter(|s| !s.is_empty()).unwrap_or(owner);
    if !info.is_archived() || info.parent.is_some() || tag["sessionID"].as_str() != Some(info.id.as_str())
        || owner.is_empty() || owner == info.id.as_str() || !instance.starts_with("sq-")
        || (!raw["fork"].is_null() && info.fork_source() != Some(source))
    {
        return None;
    }
    Some(Question {
        owner: owner.into(),
        instance: instance.into(),
        preceding: tag["sourceInstance"].as_str().map(Box::from),
    })
}

/// Read `id` once for `page` on `app`'s server. Parse its association before
/// the ordinary session decoder discards third-party metadata.
fn read(app: &App, page: Visit, id: &str) {
    if !app.kernel.slots.untracked(&ORIGIN).borrow_mut().step(Event::Read(page, id)) { return; }
    let id = id.to_owned();
    app.job_async(move |server| async move {
        let (state, reply) = match server.get(&format!("/api/session/{}", percent_encode(&id))).await {
            Ok(body) if body["data"]["id"].as_str() == Some(&id) => {
                let raw = &body["data"];
                let info = parse_session(raw);
                let state = association(&info, raw).map_or(State::Conversation, State::SideQuestion);
                (state, Some(Incoming::Info(info)))
            }
            Err(e) if e.is_session_not_found() => (State::Missing, Some(Incoming::LookupMissing(id.clone()))),
            _ => (State::Retry, None),
        };
        Box::new(move |app: &mut App, tx: &mut Tx| {
            if visit(app) != page || crate::session_state::is_missing(app, &id) { return; }
            app.kernel.slots.get_mut(&ORIGIN).get_mut().step(Event::Received(page, &id, state));
            if let Some(reply) = reply { crate::incoming::reply(app, reply, tx); }
        }) as Apply
    });
}

/// The timeline stamp borrows names; only a visible row needs owned, localized words.
#[derive(Hash)]
pub(crate) enum SourceRef<'a> {
    Conversation(&'a str, &'a str),
    SideQuestion(&'a str, &'a str),
    Resolving(&'a str, u64),
    Retry(&'a str),
    Missing,
}

impl From<SourceRef<'_>> for ForkSource {
    /// Format `source` for the shared timeline without exposing any panel identifiers.
    fn from(source: SourceRef<'_>) -> Self {
        match source {
            SourceRef::Conversation(id, title) => Self::Known { id: id.into(), title: title.into() },
            SourceRef::SideQuestion(id, title) => {
                // Match plugins/btw/titles.js for older names and repeated prefixes.
                // Only a verified Side Question gets the viewer's localized prefix.
                let mut title = title.trim();
                while let Some((kind, topic)) = title.split_once(':')
                    && (kind.eq_ignore_ascii_case("Side Question") || kind.eq_ignore_ascii_case("Side chat"))
                {
                    title = topic.trim_start();
                }
                let title = opencode_ui::style::single_line_title(title, t!("rune.session.untitled"));
                // Older servers may return an unbounded preview. Match the
                // 40-character topic in plugins/btw/titles.js before localization.
                let title = if let Some((end, _)) = title.char_indices().nth(39)
                    && title[end..].chars().nth(1).is_some()
                {
                    std::borrow::Cow::Owned(format!("{}…", title[..end].trim_end()))
                } else {
                    title
                };
                Self::Continued { id: id.into(), label: t!("rune.session.sideQuestionSource", title = title.as_ref()) }
            }
            SourceRef::Resolving(..) => Self::Resolving,
            SourceRef::Retry(id) => Self::Retry { id: id.into() },
            SourceRef::Missing => Self::Missing,
        }
    }
}

/// Resolve `session`'s source in `app`. Only the visible row passes `load`;
/// calculating its stamp must not issue requests or start the Side Question plugin.
pub(crate) fn resolve<'a>(app: &'a App, session: &str, load: bool) -> Option<SourceRef<'a>> {
    let id = app.session_untracked(session).filter(|i| i.parent.is_none())?.fork_source().filter(|&id| id != session)?;
    if crate::session_state::is_missing(app, id) { return Some(SourceRef::Missing); }
    let server = crate::servers::runtime::active(app);
    let parent = app.session_untracked(id)
        .or_else(|| app.inbox_archived().iter().find(|a| a.id == id))
        .or_else(|| app.kernel.slots.untracked(&crate::mentions::MENTIONS)
            .found_session_matching(server, id, crate::servers::runtime::same_peer_key));
    if matches!(Tracked::untracked(&app.source), Source::Fixture) {
        return Some(parent.map_or(SourceRef::Missing, |p| SourceRef::Conversation(id, &p.title)));
    }
    if let Some(p) = parent.filter(|p| !p.is_archived() && p.created > 0) {
        return Some(SourceRef::Conversation(id, &p.title));
    }
    let page = visit(app);
    let state = app.kernel.slots.untracked(&ORIGIN).borrow();
    Some(match (state.state(page, id), parent) {
        (Some(State::SideQuestion(_)), Some(p)) => SourceRef::SideQuestion(id, &p.title),
        (Some(State::Conversation), Some(p)) => SourceRef::Conversation(id, &p.title),
        (Some(State::Retry), _) => SourceRef::Retry(id),
        (Some(State::Missing), _) => SourceRef::Missing,
        _ => {
            drop(state);
            if load { read(app, page, id); }
            SourceRef::Resolving(id, page.0)
        }
    })
}

/// Follow `id` from `app`'s current timeline in `tx`. Never send an unresolved
/// or archived side record to the main conversation opener.
pub(crate) fn open(app: &mut App, id: &str, tx: &mut Tx) {
    let Some(session) = app.active_session_id() else { return };
    match resolve(app, session, false) {
        Some(SourceRef::Conversation(source, _)) if source == id => app.open_mentioned(id, tx),
        Some(SourceRef::Retry(source)) if source == id => {
            app.kernel.slots.get_mut(&ORIGIN).get_mut().step(Event::Retry);
        }
        Some(SourceRef::SideQuestion(source, _)) if source == id => {
            let page = visit(app);
            let chat = {
                let lookup = app.kernel.slots.untracked(&ORIGIN).borrow();
                let Some(State::SideQuestion(chat)) = lookup.state(page, id) else { return };
                chat.clone()
            };
            if app.session_untracked(&chat.owner).is_some_and(|owner| owner.created > 0) {
                reveal(app, id, &chat, tx);
                return;
            }
            // A copy can live in a different working directory. A placeholder
            // inheriting that folder would bind the editor to the wrong drafts.
            let id = id.to_owned();
            app.job_async(move |server| async move {
                let owner = server.fetch_session(&chat.owner).await;
                Box::new(move |app: &mut App, tx: &mut Tx| {
                    if visit(app) != page { return; }
                    if let Ok(info) = owner && info.id.as_str() == &*chat.owner {
                        crate::incoming::reply(app, Incoming::Info(info), tx);
                        reveal(app, &id, &chat, tx);
                    } else {
                        unavailable(app);
                    }
                }) as Apply
            });
        }
        _ => {}
    }
}

/// Report an unavailable owner or plugin in `app` without opening a substitute session.
fn unavailable(app: &mut App) {
    crate::status_toast::say(app, t!("rune.session.sideQuestionUnavailable"), "");
}

/// Switch `app` to the owner of `chat` and restore its exact saved record `id`
/// in transaction `tx`. The browser may still be downloading the plugin.
fn reveal(app: &mut App, id: &str, chat: &Question, tx: &mut Tx) {
    if !plugin_host::ensure_plugin_running(app, "btw") {
        #[cfg(target_arch = "wasm32")]
        {
            let id = id.to_owned();
            if plugin_host::runtime::psbc_web::queue_callback_if_loading(app, "btw", move |app, tx| {
                open(app, &id, tx);
            }) { return; }
        }
        return unavailable(app);
    }
    let Some(side) = app.session_untracked(id) else { return unavailable(app) };
    let Some(owner) = app.session_untracked(&chat.owner) else { return unavailable(app) };
    if !app.plugins.is_builtin_plugin("btw") || crate::session_state::is_missing(app, id)
        || crate::session_state::is_missing(app, &chat.owner) || owner.parent.is_some()
        || owner.project != side.project || owner.directory != side.directory || owner.workspace_id() != side.workspace_id()
    {
        return unavailable(app);
    }
    let row = serde_json::json!({
        "id": chat.instance, "sessionID": id, "title": side.title,
        "created": side.created, "updated": side.updated, "source": chat.preceding,
    });
    app.open(&chat.owner, tx);
    plugin_host::native::side::return_to(app, &chat.owner, row, tx);
}
