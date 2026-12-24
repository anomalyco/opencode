//! Session revert and fork operations on [`Server`] (`packages/app/src/session/{revert,fork}.ts`,
//! `packages/app/src/composer/submit.ts`).

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::async_task::BoxFuture;
use crate::client::{Inline, Prepared, Prompt, Server, encode_component, export_filename};
use crate::model::{self, Delivery, ModelRef, Pending, SessionInfo};
use crate::wire_error::{WireError, WireKind};

/// `REVERT_TIMEOUT_MS = 30_000` (`packages/app/src/session/revert.ts`).
const REVERT_TIMEOUT: Duration = Duration::from_secs(30);
/// The server commits a fork even when its client stops waiting, and copying a long history can take
/// minutes, so this only bounds a server that never answers. Matches `TIMEOUT_SECS` in
/// `opencode-runtime`'s fork machine.
const FORK_TIMEOUT: Duration = Duration::from_secs(600);
/// Default HTTP GET timeout matching `Server::get` (`client.rs`).
const SESSION_GET_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Serialize)]
struct ShellBody<'a> {
    command: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
}

#[derive(Serialize)]
struct ExportPayload<'a> {
    info: &'a Value,
    messages: &'a [Value],
}

#[derive(Serialize)]
struct FormReplyBody<'a> {
    answer: &'a Value,
}

impl Server {
    /// Runs `command` in the session's directory; the server reports it as `shell.*` events.
    /// Waits until the command finishes (`packages/app/src/composer/submit.ts`), with no 15 s cap.
    pub async fn shell(&self, session: &str, id: Option<&str>, command: &str) -> Result<(), WireError> {
        self.shell_boxed(session, id, command).await
    }

    #[cold]
    #[inline(never)]
    fn shell_boxed<'a>(&'a self, session: &'a str, id: Option<&'a str>, command: &'a str) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            let path = format!("/api/session/{session}/shell");
            let body = serde_json::to_vec(&ShellBody { command, id })
                .map_err(|e| WireError::new("POST", &path, WireKind::Other(e.to_string())))?;
            self.write_raw("POST", &path, Some(body), None).await.map(|_| ())
        })
    }

    /// `session.update` with a title: the body is `{"title": …}` and nothing else.
    /// An empty title asks the server to regenerate the title with a model call (90 s timeout,
    /// `packages/app/src/session/commands/regenerate-title-machine.ts:4`).
    pub async fn rename_session(&self, session: &str, title: &str) -> Result<(), WireError> {
        let timeout = if title.is_empty() { Duration::from_secs(90) } else { Duration::from_secs(15) };
        self.write_within("PATCH", &format!("/api/session/{session}"), Some(serde_json::json!({ "title": title })), timeout).await.map(|_| ())
    }

    /// `worktree.remove`: deletes the worktree `directory` of `project`, waiting up to 60 s when
    /// non-forced (`WORKSPACE_DELETE_TIMEOUT_MS`) or 120 s when forced (`WORKSPACE_REMOVE_TIMEOUT_MS`).
    pub async fn remove_worktree_force(&self, project: &str, directory: &str, force: bool) -> Result<(), WireError> {
        let body = serde_json::json!({ "projectID": project, "directory": directory, "force": force });
        let timeout = Duration::from_secs(if force { 120 } else { 60 });
        self.write_within("DELETE", "/api/worktree", Some(body), timeout).await.map(|_| ())
    }

    /// Marks `session` read up to `idle` (`POST /api/session/:id/view`, Desktop's `session.view`).
    pub async fn view(&self, session: &str, idle: i64) -> Result<(), WireError> {
        self.write("POST", &format!("/api/session/{session}/view"), Some(serde_json::json!({ "idle": idle }))).await.map(|_| ())
    }

    /// Replaces `session`'s metadata (`PATCH /api/session/:id` with `{ metadata }`).
    pub async fn set_metadata(&self, session: &str, metadata: Value) -> Result<(), WireError> {
        self.write("PATCH", &format!("/api/session/{session}"), Some(serde_json::json!({ "metadata": metadata }))).await.map(|_| ())
    }

    /// Archives `session` (`PATCH /api/session/:id` with `{ archived: true }`, Desktop's `session.update`).
    pub async fn archive(&self, session: &str) -> Result<(), WireError> {
        self.write("PATCH", &format!("/api/session/{session}"), Some(serde_json::json!({ "archived": true }))).await.map(|_| ())
    }

    /// Brings `session` back from the archive (`PATCH /api/session/:id` with `{ archived: false }`).
    pub async fn unarchive(&self, session: &str) -> Result<(), WireError> {
        self.write("PATCH", &format!("/api/session/{session}"), Some(serde_json::json!({ "archived": false }))).await.map(|_| ())
    }

    /// Waits for `session`'s active run to settle (`POST /api/experimental/session/:id/wait`).
    pub async fn wait(&self, session: &str) -> Result<(), WireError> {
        self.write_within("POST", &format!("/api/experimental/session/{session}/wait"), None, REVERT_TIMEOUT).await.map(|_| ())
    }

    /// Moves `session` to `directory` (`POST /api/session/:id/move`), waiting up to 30 s
    /// (Desktop's `WORKSPACE_MOVE_TIMEOUT_MS`).
    pub async fn move_session(&self, session: &str, directory: &str) -> Result<(), WireError> {
        self.move_session_within(session, directory, Duration::from_secs(30)).await
    }

    /// [`Server::move_session`], waiting up to `timeout`: the server answers once the destination
    /// has started, which a folder that boots its providers and MCP servers first can take longer.
    pub async fn move_session_within(&self, session: &str, directory: &str, timeout: Duration) -> Result<(), WireError> {
        self.write_within("POST", &format!("/api/session/{session}/move"), Some(serde_json::json!({ "directory": directory })), timeout).await.map(|_| ())
    }

    /// Stages a revert at `message` (`POST /api/session/:id/revert/stage`).
    pub async fn revert_stage(&self, session: &str, message: &str) -> Result<Value, WireError> {
        self.write_within("POST", &format!("/api/session/{session}/revert/stage"), Some(serde_json::json!({ "messageID": message })), REVERT_TIMEOUT).await
    }

    /// Desktop's rewind sequence: `interrupt`, `wait`, then `revert/stage` at `message`.
    pub async fn revert_to(&self, session: &str, message: &str) -> Result<Value, WireError> {
        self.revert_to_boxed(session, message).await
    }

    #[cold]
    #[inline(never)]
    fn revert_to_boxed<'a>(&'a self, session: &'a str, message: &'a str) -> BoxFuture<'a, Result<Value, WireError>> {
        Box::pin(async move {
            self.interrupt(session).await?;
            self.wait(session).await?;
            self.revert_stage(session, message).await
        })
    }

    /// Clears a staged revert (`DELETE /api/session/:id/revert`), restoring reverted messages.
    pub async fn revert_clear(&self, session: &str) -> Result<(), WireError> {
        self.write_within("DELETE", &format!("/api/session/{session}/revert"), None, REVERT_TIMEOUT).await.map(|_| ())
    }

    /// Commits a staged revert (`POST /api/session/:id/revert/commit`).
    pub async fn revert_commit(&self, session: &str) -> Result<(), WireError> {
        self.write_within("POST", &format!("/api/session/{session}/revert/commit"), None, REVERT_TIMEOUT).await.map(|_| ())
    }

    /// Pre-work for sending `prompt` from a staged revert (`composer/submit.ts`): switches agent,
    /// commits the staged revert, and switches model synchronously on the session lane.
    pub(crate) async fn prepare_from_revert(&self, session: &str, prompt: &Prompt) -> Result<Prepared, WireError> {
        self.prepare_from_revert_boxed(session, prompt).await
    }

    #[cold]
    #[inline(never)]
    fn prepare_from_revert_boxed<'a>(&'a self, session: &'a str, prompt: &'a Prompt) -> BoxFuture<'a, Result<Prepared, WireError>> {
        Box::pin(async move {
            // The reverted message may be the last reference to its media. Read it before
            // committing so the replacement carries its own bytes, like a fresh paste.
            let mut restored = std::borrow::Cow::Borrowed(prompt);
            for (index, file) in prompt.files.iter().enumerate() {
                let Some(hash) = model::media_hash(&file.uri) else { continue };
                restored.to_mut().files[index].inline = Some(Inline {
                    mime: file.mime.clone().unwrap_or_else(|| "application/octet-stream".into()),
                    bytes: self.media(hash).await?.into(),
                });
            }
            let request = self.prepare(session, &restored).await;
            if prompt.delivery != Some(Delivery::Queue)
                && let Some(agent) = &prompt.agent
            {
                self.switch_agent(session, agent).await?;
            }
            self.revert_commit(session).await?;
            if prompt.delivery != Some(Delivery::Queue)
                && let Some(m) = &prompt.model
            {
                self.switch_model(session, m).await?;
            }
            Ok(request)
        })
    }

    /// Sends `prompt` from a staged revert (`composer/submit.ts`): switches agent, commits the
    /// staged revert, switches model, then sends the prompt or command.
    pub async fn send_from_revert(&self, session: &str, prompt: &Prompt) -> Result<Option<String>, WireError> {
        let request = self.prepare_from_revert_boxed(session, prompt).await?;
        self.post_prepared(session, prompt, request).await
    }

    /// `session.compact` (`packages/app/src/session/commands/use-session-commands.tsx:256-261`,
    /// `packages/client/src/solid/data.ts:1948-1972`): switches to the selected composer `model`
    /// first when present, then asks the server to summarize the session with client-minted `id`.
    pub async fn compact(&self, session: &str, id: &str, model: Option<&ModelRef>) -> Result<(), WireError> {
        self.compact_boxed(session, id, model).await
    }

    #[cold]
    #[inline(never)]
    fn compact_boxed<'a>(&'a self, session: &'a str, id: &'a str, model: Option<&'a ModelRef>) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            if let Some(m) = model {
                self.switch_model(session, m).await?;
            }
            let body = if id.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::json!({ "id": id })
            };
            self.write("POST", &format!("/api/session/{session}/compact"), Some(body)).await.map(|_| ())
        })
    }

    /// Retries `session`'s last failed turn (`POST /api/experimental/session/:id/retry`),
    /// switching to the selected composer `model` first when present.
    pub async fn retry(&self, session: &str, model: Option<&ModelRef>) -> Result<(), WireError> {
        self.retry_boxed(session, model).await
    }

    #[cold]
    #[inline(never)]
    fn retry_boxed<'a>(&'a self, session: &'a str, model: Option<&'a ModelRef>) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            if let Some(m) = model {
                self.switch_model(session, m).await?;
            }
            self.write("POST", &format!("/api/experimental/session/{session}/retry"), None).await.map(|_| ())
        })
    }

    /// Fetches session `info` and every message page for an export, messages oldest first in
    /// pages of 200. Shrinks page `limit` (`200 -> 50 -> 10 -> 1`, raising the single-message
    /// inline budget to `SINGLE_MESSAGE_INLINE_LIMIT` at `limit == 1`) when a screenshot-heavy
    /// page exceeds `MESSAGE_INLINE_LIMIT` (32 MiB), without sending
    /// `X-OpenCode-Capabilities: experimental-media-uri` so exports stay self-contained.
    pub async fn export_payload(&self, session: &str) -> Result<(Value, Vec<Value>), WireError> {
        self.export_payload_boxed(session).await
    }

    #[cold]
    #[inline(never)]
    fn export_payload_boxed<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Result<(Value, Vec<Value>), WireError>> {
        Box::pin(async move {
            let mut v = self.get_json(&format!("/api/session/{session}"), None, Duration::from_secs(60)).await.map(|(v, _)| v)?;
            let info = if let Some(data) = v.as_object_mut().and_then(|m| m.remove("data")) {
                data
            } else {
                v
            };
            let mut messages = Vec::new();
            let mut cursor: Option<String> = None;
            let mut cursor_retried = false;
            'pages: loop {
                let mut page_limit: usize = 200;
                let (path, mut page) = loop {
                    // A cursor carries its order; the server refuses both together.
                    let path = match &cursor {
                        Some(c) => format!("/api/session/{session}/message?limit={page_limit}&cursor={}", encode_component(c)),
                        None => format!("/api/session/{session}/message?limit={page_limit}&order=asc"),
                    };
                    match self.read_inline_page(&path, page_limit == 1).await {
                        Ok(v) => break (path, v),
                        Err(e) if cursor.is_some() && !cursor_retried && e.is_invalid_cursor_error() => {
                            cursor = None;
                            cursor_retried = true;
                            messages.clear();
                            continue 'pages;
                        }
                        Err(e) if matches!(e.kind, WireKind::TooLarge { .. } | WireKind::PartialOutput { .. }) && page_limit > 1 => {
                            page_limit = match page_limit {
                                200 => 50,
                                50 => 10,
                                _ => 1,
                            };
                        }
                        Err(e) => return Err(e),
                    }
                };
                let Some(rows) = page["data"].as_array_mut() else {
                    return Err(WireError::new("GET", &path, WireKind::Shape("missing message list".into())));
                };
                messages.append(rows);
                cursor = page["cursor"]["next"].as_str().map(str::to_owned);
                if cursor.is_none() {
                    break;
                }
            }
            Ok((info, messages))
        })
    }

    /// What Desktop's Export saves: `{ info, messages }`, with the file name it gives it.
    pub async fn export_session(&self, session: &str) -> Result<(String, String), WireError> {
        self.export_session_boxed(session).await
    }

    #[cold]
    #[inline(never)]
    fn export_session_boxed<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Result<(String, String), WireError>> {
        Box::pin(async move {
            let (info, messages) = self.export_payload_boxed(session).await?;
            let name = export_filename(&info, session);
            let json = serde_json::to_string_pretty(&ExportPayload { info: &info, messages: &messages })
                .map_err(|e| WireError::new("GET", &format!("/api/session/{session}/message"), WireKind::Other(e.to_string())))?;
            Ok((name, json))
        })
    }

    /// Forks `session` before `before` (`POST /api/session/:id/fork`).
    pub async fn fork_session(&self, session: &str, before: Option<&str>) -> Result<SessionInfo, WireError> {
        self.fork_session_boxed(session, before).await
    }

    #[cold]
    #[inline(never)]
    fn fork_session_boxed<'a>(&'a self, session: &'a str, before: Option<&'a str>) -> BoxFuture<'a, Result<SessionInfo, WireError>> {
        Box::pin(async move {
            let body = match before {
                Some(id) => serde_json::json!({ "before": id }),
                None => serde_json::json!({}),
            };
            let path = format!("/api/session/{session}/fork");
            let v = self.write_within("POST", &path, Some(body), FORK_TIMEOUT).await?;
            let info = model::parse_session(v.get("data").unwrap_or(&v));
            if info.id.is_empty() { Err(WireError::new("POST", &path, WireKind::Shape("no session in the reply".into()))) } else { Ok(info) }
        })
    }

    /// Replies to structured form `form` in `session` (`POST /api/session/:id/form/:form/reply`).
    /// For global MCP elicitations (`session == "global"`), attaches `x-opencode-directory`
    /// with percent-encoded `directory` (`packages/client/src/solid/data.ts:2320-2352`).
    pub async fn reply_form_in(&self, session: &str, form: &str, answer: Value, directory: Option<&str>) -> Result<(), WireError> {
        self.reply_form_in_boxed(session, form, answer, directory).await
    }

    #[cold]
    #[inline(never)]
    fn reply_form_in_boxed<'a>(&'a self, session: &'a str, form: &'a str, answer: Value, directory: Option<&'a str>) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            let path = format!("/api/session/{session}/form/{form}/reply");
            let body = serde_json::to_vec(&FormReplyBody { answer: &answer })
                .map_err(|e| WireError::new("POST", &path, WireKind::Other(e.to_string())))?;
            self.write_form("POST", &path, Some(&body), session, directory).await
        })
    }

    /// Cancels structured form `form` in `session` (`DELETE /api/session/:id/form/:form`).
    /// For global MCP elicitations (`session == "global"`), attaches `x-opencode-directory`
    /// (`packages/client/src/solid/data.ts:2320-2352`).
    pub async fn cancel_form_in(&self, session: &str, form: &str, directory: Option<&str>) -> Result<(), WireError> {
        let path = format!("/api/session/{session}/form/{form}");
        self.write_form("DELETE", &path, None, session, directory).await
    }

    #[cold]
    #[inline(never)]
    fn write_form<'a>(&'a self, method: &'static str, path: &'a str, body: Option<&'a [u8]>, session: &'a str, directory: Option<&'a str>) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            let encoded_dir = (session == "global")
                .then(|| directory.filter(|d| !d.is_empty()).map(crate::client::encode_component))
                .flatten();
            let header_buf;
            let headers: &[(&str, &str)] = match encoded_dir.as_deref() {
                Some(dir) => {
                    header_buf = [("x-opencode-directory", dir)];
                    &header_buf
                }
                None => &[],
            };
            let answer = self.exchange(method, path, body, Some(Duration::from_secs(15)), headers).await?;
            answer.json(method, path).map(|_| ())
        })
    }

    /// Open global forms (such as MCP elicitations with `sessionID == "global"`) for `directory`
    /// (`GET /api/form?location[directory]=…`, `packages/client/src/solid/data.ts:2320-2352`).
    pub async fn pending_global_forms(&self, directory: Option<&str>) -> Result<Vec<Pending>, WireError> {
        self.pending_global_forms_boxed(directory).await
    }

    #[inline(never)]
    fn pending_global_forms_boxed<'a>(&'a self, directory: Option<&'a str>) -> BoxFuture<'a, Result<Vec<Pending>, WireError>> {
        Box::pin(async move {
            let path = format!("/api/form{}", crate::integration::location_query(directory));
            let v = self.get(&path).await?;
            let fallback_dir = v["location"]["directory"]
                .as_str()
                .filter(|d| !d.is_empty())
                .or_else(|| directory.filter(|d| !d.is_empty()));
            Ok(v["data"]
                .as_array()
                .or_else(|| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    let mut parsed = model::parse_form(item)?;
                    if parsed.session() != "global" {
                        return None;
                    }
                    if let Pending::Form { directory: dir, .. } = &mut parsed
                        && dir.is_none()
                        && let Some(d) = fallback_dir
                    {
                        *dir = Some(d.to_owned());
                    }
                    Some(parsed)
                })
                .collect())
        })
    }

    /// Reads a session list (such as [`crate::client::SESSION_INDEX_PATH`]), streaming raw UTF-8
    /// JSON bytes directly into `Vec<SessionInfo>` without building intermediate `Value` DOMs.
    pub async fn fetch_sessions(&self, path: &str) -> Result<Vec<SessionInfo>, WireError> {
        self.fetch_sessions_boxed(path).await
    }

    #[inline(never)]
    fn fetch_sessions_boxed<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Vec<SessionInfo>, WireError>> {
        Box::pin(async move {
            self.get_json_within_with(path, SESSION_GET_TIMEOUT, SessionInfo::parse_sessions_bytes).await
        })
    }

    /// Reads one session (`GET /api/session/:id`), streaming raw UTF-8 JSON bytes directly into
    /// [`SessionInfo`] without building an intermediate `Value` DOM.
    pub async fn fetch_session(&self, id: &str) -> Result<SessionInfo, WireError> {
        self.fetch_session_boxed(id).await
    }

    #[inline(never)]
    fn fetch_session_boxed<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<SessionInfo, WireError>> {
        Box::pin(async move {
            let path = format!("/api/session/{}", encode_component(id));
            self.get_json_within_with(&path, SESSION_GET_TIMEOUT, SessionInfo::parse_session_bytes)
                .await
                .map(|opt| opt.unwrap_or_else(SessionInfo::empty_wire))
        })
    }

    /// SSE activity can trigger an individual read even for sessions excluded from
    /// the index. An older server without the experimental endpoint only has ordinary forks.
    pub(crate) async fn listed_session(&self, id: &str) -> Result<Option<SessionInfo>, WireError> {
        let info = self.fetch_session(id).await?;
        if info.fork_source().is_some() {
            match self.get(&format!("/api/experimental/session/{}/side/metadata", encode_component(id))).await {
                Ok(meta) if meta["data"]["mainSessionID"].is_string() => return Ok(None),
                Err(e) if e.status() != Some(404) => return Err(e),
                _ => {}
            }
        }
        Ok(Some(info))
    }

    /// Every direct subagent session of `session`, newest first, in pages of 200 (Desktop's
    /// `listChildren`), streaming each page directly without building intermediate `Value` DOMs.
    pub async fn fetch_children(&self, session: &str) -> Result<Vec<SessionInfo>, WireError> {
        self.fetch_children_boxed(session).await
    }

    #[inline(never)]
    fn fetch_children_boxed<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Result<Vec<SessionInfo>, WireError>> {
        Box::pin(async move {
            const PAGE: usize = 200;
            let mut out = Vec::new();
            let mut path = format!("/api/session?parentID={}&order=desc&limit={PAGE}", encode_component(session));
            loop {
                let (sessions, next) = self.get_json_within_with(
                    &path,
                    SESSION_GET_TIMEOUT,
                    SessionInfo::parse_sessions_page_bytes,
                ).await?;
                let full = sessions.len() >= PAGE;
                out.extend(sessions);
                match next {
                    Some(cursor) if full => {
                        path = format!("/api/session?cursor={}&limit={PAGE}", encode_component(&cursor));
                    }
                    _ => return Ok(out),
                }
            }
        })
    }
}

