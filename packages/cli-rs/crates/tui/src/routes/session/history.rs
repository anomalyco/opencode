//! Readers of a whole session that work from the loaded messages and ask the server for older ones only when the
//! loaded ones cannot answer, a page at a time from the store's cursor, so none needs the whole session loaded.

use std::future::Future;
use std::ops::ControlFlow;

use opencode_api::client::Client;
use opencode_api::error::Error;
use opencode_api::generated::{MessageListInput, MessageListInputType, MessageListOutput};
use opencode_store::State;

use crate::prelude::*;

/// The newest message before the staged revert that `pick` takes (`messagesBeforeRevert().findLast(pick)`), fed
/// newest first in parts: the loaded messages, then pages of older ones.
pub struct Latest<T> {
    /// The revert boundary while it is still ahead.
    boundary: Option<String>,
    /// What `pick` took past the boundary: the answer if the session turns out not to hold it.
    past: Option<T>,
}

impl<T> Latest<T> {
    pub fn new(boundary: Option<&str>) -> Self {
        Self { boundary: boundary.map(str::to_owned), past: None }
    }

    /// Feeds `messages`, newest first, until `pick` takes one before the boundary.
    pub fn feed<'a>(
        &mut self,
        messages: impl IntoIterator<Item = &'a SessionMessageInfo>,
        mut pick: impl FnMut(&SessionMessageInfo) -> Option<T>,
    ) -> Option<T> {
        for message in messages {
            match &self.boundary {
                Some(boundary) if message.id() == boundary => self.boundary = None,
                Some(_) if self.past.is_none() => self.past = pick(message),
                Some(_) => {}
                None => {
                    if let Some(found) = pick(message) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }

    /// The answer once every message was fed without one: what `pick` took past a boundary the session lacks.
    pub fn end(self) -> Option<T> {
        self.boundary.and(self.past)
    }
}

/// [`Latest`] over the loaded messages: their answer, or what it still needs and the cursor to the older ones, with
/// whether its pages list oldest first (none to list the session from its newest message).
pub enum Scan<T> {
    Found(Option<T>),
    Older(Latest<T>, Option<(String, bool)>),
}

/// Whether the loaded messages of `session` run from the newest one back to where [`State::older_messages`] lists on.
/// When they do not (the reader paged away from the tail), a reader of the whole session lists it from the server.
pub fn reaches_tail(state: &State, session: &SessionID) -> bool {
    !state.has_newer_messages(session)
}

/// The prompts waiting in the inbox of `session`, as the rows they show as at the tail, oldest first.
pub fn pending_rows(state: &State, session: &SessionID) -> Vec<SessionMessageInfo> {
    state.pending(session).iter().filter_map(opencode_store::inbox::row).collect()
}

impl<T> Scan<T> {
    /// Scans `messages`, the loaded ones, before `boundary`; `cursor` leads to older ones, if any.
    pub fn new(
        messages: &[SessionMessageInfo],
        boundary: Option<&str>,
        cursor: Option<(&str, bool)>,
        pick: fn(&SessionMessageInfo) -> Option<T>,
    ) -> Self {
        let mut latest = Latest::new(boundary);
        match (latest.feed(messages.iter().rev(), pick), cursor) {
            (None, Some((cursor, asc))) => Self::Older(latest, Some((cursor.to_owned(), asc))),
            (None, None) => Self::Found(latest.end()),
            (found, _) => Self::Found(found),
        }
    }

    /// [`Scan::new`] over what the store holds of `session`.
    pub fn of(state: &State, session: &SessionID, pick: fn(&SessionMessageInfo) -> Option<T>) -> Self {
        let revert = state.session(session).and_then(|info| info.revert.as_ref());
        let boundary = revert.map(|revert| revert.message_id.as_str());
        if !reaches_tail(state, session) {
            // The prompts in the inbox are newer than any message, as their rows at the tail are.
            let mut latest = Latest::new(boundary);
            let found = boundary.is_none().then(|| latest.feed(pending_rows(state, session).iter().rev(), pick));
            return match found.flatten() {
                Some(found) => Self::Found(Some(found)),
                None => Self::Older(latest, None),
            };
        }
        Self::new(state.messages(session), boundary, state.older_messages(session), pick)
    }

    /// The answer, reading the older messages from `pages` while it needs them. `kind` is the one type `pick`
    /// takes, if any: the pages keep only it once the boundary is behind.
    pub async fn finish(
        self,
        pages: &impl Pages,
        session: &SessionID,
        kind: Option<MessageListInputType>,
        pick: fn(&SessionMessageInfo) -> Option<T>,
    ) -> Result<Option<T>, Error> {
        let (mut latest, cursor) = match self {
            Self::Found(found) => return Ok(found),
            Self::Older(latest, cursor) => (latest, cursor),
        };
        let kind = kind.filter(|_| latest.boundary.is_none());
        let found = older(pages, session, cursor, kind, |page| {
            latest.feed(&page, pick).map_or(ControlFlow::Continue(()), ControlFlow::Break)
        });
        Ok(found.await?.or_else(|| latest.end()))
    }
}

/// Calls `then` with the answer of `scan` for `session`: at once when the loaded messages hold it, or once the server
/// has listed the older ones it needs (see [`Scan::finish`]); a failed list shows its error instead.
pub fn answer<T: Send + 'static>(
    tui: &Tui,
    session: &SessionID,
    scan: Scan<T>,
    kind: Option<MessageListInputType>,
    pick: fn(&SessionMessageInfo) -> Option<T>,
    then: impl FnOnce(&Tui, Option<T>) + 'static,
) {
    let scan = match scan {
        Scan::Found(found) => return then(tui, found),
        scan => scan,
    };
    // Older prompts keep their files as `media:` refs, which a restore reads back, rather than their bytes.
    let (client, session) = (tui.data.remote().media().clone(), session.clone());
    tui.app.spawn(
        async move { scan.finish(&client, &session, kind, pick).await },
        bind!(tui, |tui, _, result| match result {
            Ok(found) => then(&tui, found),
            Err(error) => tui.toasts.error(error.tui_message()),
        }),
    );
}

/// The server's `session.message.list`, as [`older`] reads it.
pub trait Pages {
    fn page(&self, input: MessageListInput) -> impl Future<Output = Result<MessageListOutput, Error>> + Send + 'static;
}

impl Pages for Client {
    fn page(&self, input: MessageListInput) -> impl Future<Output = Result<MessageListOutput, Error>> + Send + 'static {
        let client = self.clone();
        async move { client.message_list(&input).await }
    }
}

/// Feeds `feed` the messages of `session` older than its loaded ones, a page at a time and newest first, from the
/// store's `cursor` (`State::older_messages`), or from the newest without one, until it breaks or none are left.
/// `kind` keeps one type of message.
pub async fn older<T>(
    pages: &impl Pages,
    session: &SessionID,
    mut cursor: Option<(String, bool)>,
    kind: Option<MessageListInputType>,
    mut feed: impl FnMut(Vec<SessionMessageInfo>) -> ControlFlow<T>,
) -> Result<Option<T>, Error> {
    loop {
        let (data, next) = page(pages, session, cursor, kind.clone()).await?;
        if let ControlFlow::Break(found) = feed(data) {
            return Ok(Some(found));
        }
        let Some(next) = next else { return Ok(None) };
        cursor = Some(next);
    }
}

/// One page of [`older`]: its messages, newest first, and the cursor of the next page, if any. A cursor whose pages
/// list oldest first lists on from `previous`.
pub async fn page(
    pages: &impl Pages,
    session: &SessionID,
    cursor: Option<(String, bool)>,
    kind: Option<MessageListInputType>,
) -> Result<(Vec<SessionMessageInfo>, Option<(String, bool)>), Error> {
    let asc = cursor.as_ref().is_some_and(|(_, asc)| *asc);
    let input = MessageListInput {
        session_id: session.clone(),
        limit: Some(200),
        cursor: cursor.map(|(cursor, _)| cursor),
        r#type: kind,
        order: None,
    };
    let page = pages.page(input).await?;
    let next = if asc { page.cursor.previous } else { page.cursor.next };
    let next = next.flatten().filter(|_| !page.data.is_empty());
    let mut data = page.data;
    if asc {
        data.reverse();
    }
    Ok((data, next.map(|next| (next, asc))))
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;
    use opencode_api::generated::SessionMessagesResponseCursor;

    use super::super::actions::{prompt, reply};
    use super::*;
    use crate::dialogs::timeline::{older_prompts, prompts};

    /// v2.4.6 `session.message.list` over a session, oldest first, from a cursor: the messages before it, newest first,
    /// of the type asked for. A cursor is the index of the message it follows, and a page holds two at most, so the
    /// readers follow cursors.
    struct Server(Vec<SessionMessageInfo>);

    impl Pages for Server {
        fn page(
            &self,
            input: MessageListInput,
        ) -> impl Future<Output = Result<MessageListOutput, Error>> + Send + 'static {
            assert!(input.order.is_none(), "v2.4.6 refuses an order with a cursor");
            let end: usize = input.cursor.expect("a page older than the loaded ones").parse().unwrap();
            let kind = |message: &SessionMessageInfo| match message {
                SessionMessageInfo::User(_) => MessageListInputType::User,
                SessionMessageInfo::Assistant(_) => MessageListInputType::Assistant,
                _ => MessageListInputType::Compaction,
            };
            let page: Vec<_> = (0..end)
                .rev()
                .filter(|&index| input.r#type.as_ref().is_none_or(|kept| *kept == kind(&self.0[index])))
                .take(2)
                .collect();
            let next = page.last().map(usize::to_string);
            let data = page.into_iter().map(|index| self.0[index].clone()).collect();
            std::future::ready(Ok(MessageListOutput {
                data,
                cursor: SessionMessagesResponseCursor { previous: None, next: Some(next) },
            }))
        }
    }

    /// Message `index` of a session: a prompt, a blank prompt, a reply, a reply without text, or a compaction.
    fn message(kind: usize, index: usize) -> SessionMessageInfo {
        let (id, time) = (format!("msg_{index}"), json!({ "created": index }));
        let reply = |content: Value| json!({ "type": "assistant", "id": id, "agent": "a", "model": { "providerID": "p", "id": "m" }, "time": time, "content": content });
        serde_json::from_value(match kind {
            0 => json!({ "type": "user", "id": id, "text": "prompt", "time": time }),
            1 => json!({ "type": "user", "id": id, "text": " ", "time": time }),
            2 => reply(json!([{ "type": "text", "text": "reply" }])),
            3 => reply(json!([])),
            _ => json!({ "type": "compaction", "id": id, "status": "completed", "reason": "auto", "summary": "sum", "time": time }),
        })
        .unwrap()
    }

    /// Undo's prompt, the reply `messages.copy` copies and the timeline's prompts, with only `history[loaded..]` loaded.
    fn read(
        history: &[SessionMessageInfo],
        boundary: Option<&str>,
        loaded: usize,
    ) -> (Option<String>, Option<String>, Vec<Prompt>) {
        let (server, session) = (Server(history.to_vec()), SessionID("ses".to_owned()));
        let cursor = (loaded > 0).then(|| loaded.to_string());
        let scan =
            |pick| Scan::new(&history[loaded..], boundary, cursor.as_deref().map(|cursor| (cursor, false)), pick);
        let undo = scan(prompt).finish(&server, &session, Some(MessageListInputType::User), prompt);
        let copy = Scan::new(&history[loaded..], boundary, cursor.as_deref().map(|cursor| (cursor, false)), reply)
            .finish(&server, &session, None, reply);
        let timeline = match &cursor {
            Some(cursor) => {
                older_prompts(&server, &session, Some((cursor.clone(), false)), prompts(&history[loaded..]))
                    .now_or_never()
                    .unwrap()
                    .unwrap()
            }
            None => prompts(history),
        };
        let undo = undo.now_or_never().unwrap().unwrap().map(|user| user.id.0);
        (undo, copy.now_or_never().unwrap().unwrap(), timeline)
    }

    type Prompt = crate::dialogs::timeline::Prompt;

    /// Over every session of up to five messages, any revert boundary (none, each message, one the session lacks) and
    /// any older part left unloaded, the readers answer as they do with the whole session loaded.
    #[test]
    fn a_partly_loaded_session_reads_as_the_whole() {
        for length in 0..=5u32 {
            for code in 0..5usize.pow(length) {
                let history: Vec<_> =
                    (0..length as usize).map(|index| message(code / 5usize.pow(index as u32) % 5, index)).collect();
                let boundaries = [None, Some("msg_gone".to_owned())].into_iter();
                for boundary in boundaries.chain(history.iter().map(|message| Some(message.id().to_owned()))) {
                    let whole = read(&history, boundary.as_deref(), 0);
                    for loaded in 1..=history.len() {
                        assert_eq!(read(&history, boundary.as_deref(), loaded), whole, "{code} {boundary:?} {loaded}");
                    }
                }
            }
        }
    }

    /// Undo takes the last prompt with text before the boundary, or in the whole session for a boundary it lacks.
    #[test]
    fn undo_takes_the_last_prompt_before_the_boundary() {
        let history: Vec<_> =
            [0, 2, 1, 0, 2].into_iter().enumerate().map(|(index, kind)| message(kind, index)).collect();
        let undo = |boundary| read(&history, boundary, 4).0;
        assert_eq!(undo(None).as_deref(), Some("msg_3"));
        assert_eq!(undo(Some("msg_3")).as_deref(), Some("msg_0"));
        assert_eq!(undo(Some("msg_gone")).as_deref(), Some("msg_3"));
    }
}
