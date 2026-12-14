//! Session revert and fork operations on [`Server`] (`packages/app/src/session/{revert,fork}.ts`,
//! `packages/app/src/composer/submit.ts`).

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::client::{Prompt, Server, encode_component, export_filename};
use crate::model::{self, Delivery, ModelRef, Pending, SessionInfo};
use crate::wire_error::{WireError, WireKind};

/// `REVERT_TIMEOUT_MS = 30_000` (`packages/app/src/session/revert.ts`).
const REVERT_TIMEOUT: Duration = Duration::from_secs(30);
/// `FORK_TIMEOUT_MS = 30_000` (`packages/app/src/session/fork.ts`).
const FORK_TIMEOUT: Duration = Duration::from_secs(30);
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
    #[serde(rename = "systemPrompts", skip_serializing_if = "Vec::is_empty")]
    system_prompts: Vec<Value>,
}

#[derive(Serialize)]
struct FormReplyBody<'a> {
    answer: &'a Value,
}

impl Server {
    /// Runs `command` in the session's directory; the server reports it as `shell.*` events.
    /// Blocks until the command finishes (`packages/app/src/composer/submit.ts`), with no 15 s cap.
    pub fn shell(&self, session: &str, id: Option<&str>, command: &str) -> Result<(), WireError> {
        let path = format!("/api/session/{session}/shell");
        let body = serde_json::to_vec(&ShellBody { command, id })
            .map_err(|e| WireError::new("POST", &path, WireKind::Other(e.to_string())))?;
        self.write_raw("POST", &path, Some(body), None).map(|_| ())
    }

    /// `session.update` with a title: the body is `{"title": …}` and nothing else.
    /// An empty title asks the server to regenerate the title with a model call (90 s timeout,
    /// `packages/app/src/session/commands/regenerate-title-machine.ts:4`).
    pub fn rename_session(&self, session: &str, title: &str) -> Result<(), WireError> {
        let timeout = if title.is_empty() { Duration::from_secs(90) } else { Duration::from_secs(15) };
        self.write_within("PATCH", &format!("/api/session/{session}"), Some(serde_json::json!({ "title": title })), timeout).map(|_| ())
    }

    /// `worktree.remove`: deletes the worktree `directory` of `project`, waiting up to 60 s when
    /// non-forced (`WORKSPACE_DELETE_TIMEOUT_MS`) or 120 s when forced (`WORKSPACE_REMOVE_TIMEOUT_MS`).
    pub fn remove_worktree_force(&self, project: &str, directory: &str, force: bool) -> Result<(), WireError> {
        let body = serde_json::json!({ "projectID": project, "directory": directory, "force": force });
        let timeout = Duration::from_secs(if force { 120 } else { 60 });
        self.write_within("DELETE", "/api/worktree", Some(body), timeout).map(|_| ())
    }

    /// Marks `session` read up to `idle` (`POST /api/session/:id/view`, Desktop's `session.view`).
    pub fn view(&self, session: &str, idle: i64) -> Result<(), WireError> {
        self.write("POST", &format!("/api/session/{session}/view"), Some(serde_json::json!({ "idle": idle }))).map(|_| ())
    }

    /// Replaces `session`'s metadata (`PATCH /api/session/:id` with `{ metadata }`).
    pub fn set_metadata(&self, session: &str, metadata: Value) -> Result<(), WireError> {
        self.write("PATCH", &format!("/api/session/{session}"), Some(serde_json::json!({ "metadata": metadata }))).map(|_| ())
    }

    /// Archives `session` (`PATCH /api/session/:id` with `{ archived: true }`, Desktop's `session.update`).
    pub fn archive(&self, session: &str) -> Result<(), WireError> {
        self.write("PATCH", &format!("/api/session/{session}"), Some(serde_json::json!({ "archived": true }))).map(|_| ())
    }

    /// Brings `session` back from the archive (`PATCH /api/session/:id` with `{ archived: false }`).
    pub fn unarchive(&self, session: &str) -> Result<(), WireError> {
        self.write("PATCH", &format!("/api/session/{session}"), Some(serde_json::json!({ "archived": false }))).map(|_| ())
    }

    /// Waits for `session`'s active run to settle (`POST /api/experimental/session/:id/wait`).
    pub fn wait(&self, session: &str) -> Result<(), WireError> {
        self.write_within("POST", &format!("/api/experimental/session/{session}/wait"), None, REVERT_TIMEOUT).map(|_| ())
    }

    /// Moves `session` to `directory` (`POST /api/session/:id/move`), waiting up to 30 s
    /// (Desktop's `WORKSPACE_MOVE_TIMEOUT_MS`).
    pub fn move_session(&self, session: &str, directory: &str) -> Result<(), WireError> {
        self.move_session_within(session, directory, Duration::from_secs(30))
    }

    /// [`Server::move_session`], waiting up to `timeout`: the server answers once the destination
    /// has started, which a folder that boots its providers and MCP servers first can take longer.
    pub fn move_session_within(&self, session: &str, directory: &str, timeout: Duration) -> Result<(), WireError> {
        self.write_within("POST", &format!("/api/session/{session}/move"), Some(serde_json::json!({ "directory": directory })), timeout).map(|_| ())
    }

    /// Stages a revert at `message` (`POST /api/session/:id/revert/stage`).
    pub fn revert_stage(&self, session: &str, message: &str) -> Result<Value, WireError> {
        self.write_within("POST", &format!("/api/session/{session}/revert/stage"), Some(serde_json::json!({ "messageID": message })), REVERT_TIMEOUT)
    }

    /// Desktop's rewind sequence: `interrupt`, `wait`, then `revert/stage` at `message`.
    pub fn revert_to(&self, session: &str, message: &str) -> Result<Value, WireError> {
        self.interrupt(session)?;
        self.wait(session)?;
        self.revert_stage(session, message)
    }

    /// Clears a staged revert (`DELETE /api/session/:id/revert`), restoring reverted messages.
    pub fn revert_clear(&self, session: &str) -> Result<(), WireError> {
        self.write_within("DELETE", &format!("/api/session/{session}/revert"), None, REVERT_TIMEOUT).map(|_| ())
    }

    /// Commits a staged revert (`POST /api/session/:id/revert/commit`).
    pub fn revert_commit(&self, session: &str) -> Result<(), WireError> {
        self.write_within("POST", &format!("/api/session/{session}/revert/commit"), None, REVERT_TIMEOUT).map(|_| ())
    }

    /// Desktop's take-back of an unanswered prompt after Stop (`session/revert.ts:293-304`): `wait`,
    /// since the interrupt is acknowledged before the run settles and staging a busy session
    /// fails; `revert/stage` at `message` with `files: false`, since the model called no tool
    /// and any file that changed meanwhile is the user's own edit; then `revert/commit`.
    pub fn take_back(&self, session: &str, message: &str) -> Result<(), WireError> {
        self.wait(session)?;
        let stage = serde_json::json!({ "messageID": message, "files": false });
        self.write_within("POST", &format!("/api/session/{session}/revert/stage"), Some(stage), REVERT_TIMEOUT)?;
        self.revert_commit(session)
    }

    /// Pre-work for sending `prompt` from a staged revert (`composer/submit.ts`): switches agent,
    /// commits the staged revert, and switches model synchronously on the session lane.
    pub(crate) fn prepare_from_revert(&self, session: &str, prompt: &Prompt) -> Result<(), WireError> {
        if prompt.delivery != Some(Delivery::Queue)
            && let Some(agent) = &prompt.agent
        {
            self.switch_agent(session, agent)?;
        }
        self.revert_commit(session)?;
        if prompt.delivery != Some(Delivery::Queue)
            && let Some(m) = &prompt.model
        {
            self.switch_model(session, m)?;
        }
        Ok(())
    }

    /// Sends `prompt` from a staged revert (`composer/submit.ts`): switches agent, commits the
    /// staged revert, switches model, then sends the prompt or command.
    pub fn send_from_revert(&self, session: &str, prompt: &Prompt) -> Result<Option<String>, WireError> {
        self.prepare_from_revert(session, prompt)?;
        if prompt.command.is_some() {
            return self.write_bytes(&format!("/api/session/{session}/command"), prompt.command_body().to_string().into_bytes(), crate::client::Expect::Command).map(|_| None);
        }
        let prompt = self.with_mentions(None, session, prompt);
        let v = self.write_bytes(&format!("/api/session/{session}/prompt"), prompt.body_bytes(), crate::client::Expect::Prompt(prompt.id.as_deref()))?;
        Ok(v["data"]["id"].as_str().map(str::to_owned))
    }

    /// `session.compact` (`packages/app/src/session/commands/use-session-commands.tsx:256-261`,
    /// `packages/client/src/solid/data.ts:1948-1972`): switches to the selected composer `model`
    /// first when present, then asks the server to summarize the session with client-minted `id`.
    pub fn compact(&self, session: &str, id: &str, model: Option<&ModelRef>) -> Result<(), WireError> {
        if let Some(m) = model {
            self.switch_model(session, m)?;
        }
        let body = if id.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::json!({ "id": id })
        };
        self.write("POST", &format!("/api/session/{session}/compact"), Some(body)).map(|_| ())
    }

    /// Exports session info, messages and optional prompt changes, oldest first in pages of
    /// 200, with the file name it gives it. Shrinks page `limit` (`200 -> 50 -> 10 -> 1`, raising
    /// the single-message inline budget to `SINGLE_MESSAGE_INLINE_LIMIT` at `limit == 1`) when a
    /// screenshot-heavy page exceeds `MESSAGE_INLINE_LIMIT` (32 MiB), without sending
    /// `X-OpenCode-Capabilities: experimental-media-uri` so exports stay self-contained.
    pub fn export_session(&self, session: &str, prompts: bool) -> Result<(String, String), WireError> {
        let mut v = self.get_json(&format!("/api/session/{session}"), None, Duration::from_secs(60)).map(|(v, _)| v)?;
        let info = if let Some(data) = v.as_object_mut().and_then(|m| m.remove("data")) {
            data
        } else {
            v
        };
        let mut messages = Vec::new();
        let mut system_prompts = Vec::new();
        let mut cursor: Option<String> = None;
        let mut cursor_retried = false;
        'pages: loop {
            let mut page_limit: usize = 200;
            let (path, mut page) = loop {
                let path = match (prompts, &cursor) {
                    (true, Some(c)) => format!("/api/experimental/session/{session}/export?limit={page_limit}&after={}", encode_component(c)),
                    (true, None) => format!("/api/experimental/session/{session}/export?limit={page_limit}"),
                    (false, Some(c)) => format!("/api/session/{session}/message?limit={page_limit}&cursor={}", encode_component(c)),
                    (false, None) => format!("/api/session/{session}/message?limit={page_limit}&order=asc"),
                };
                match self.read_inline_page(&path, page_limit == 1) {
                    Ok(v) => break (path, v),
                    Err(e) if cursor.is_some() && !cursor_retried && e.is_invalid_cursor_error() => {
                        cursor = None;
                        cursor_retried = true;
                        messages.clear();
                        system_prompts.clear();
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
            let rows = if prompts {
                let Some(data) = page.get_mut("data") else {
                    return Err(WireError::new("GET", &path, WireKind::Shape("missing export page".into())));
                };
                cursor = data["next"].as_str().map(str::to_owned);
                if let Some(changes) = data.get_mut("systemPrompts").and_then(Value::as_array_mut) {
                    system_prompts.append(changes);
                }
                data.get_mut("messages").and_then(Value::as_array_mut)
            } else {
                cursor = page["cursor"]["next"].as_str().map(str::to_owned);
                page["data"].as_array_mut()
            };
            let Some(rows) = rows else {
                return Err(WireError::new("GET", &path, WireKind::Shape("missing message list".into())));
            };
            messages.append(rows);
            if cursor.is_none() {
                break;
            }
        }
        let name = export_filename(&info, session);
        let json = serde_json::to_string_pretty(&ExportPayload { info: &info, messages: &messages, system_prompts })
            .map_err(|e| WireError::new("GET", &format!("/api/session/{session}/message"), WireKind::Other(e.to_string())))?;
        Ok((name, json))
    }

    /// Forks `session` before `before` (`POST /api/session/:id/fork`).
    pub fn fork_session(&self, session: &str, before: Option<&str>) -> Result<SessionInfo, WireError> {
        let body = match before {
            Some(id) => serde_json::json!({ "before": id }),
            None => serde_json::json!({}),
        };
        let path = format!("/api/session/{session}/fork");
        let v = self.write_within("POST", &path, Some(body), FORK_TIMEOUT)?;
        let info = model::parse_session(v.get("data").unwrap_or(&v));
        if info.id.is_empty() { Err(WireError::new("POST", &path, WireKind::Shape("no session in the reply".into()))) } else { Ok(info) }
    }

    /// Replies to structured form `form` in `session` (`POST /api/session/:id/form/:form/reply`).
    /// For global MCP elicitations (`session == "global"`), attaches `x-opencode-directory`
    /// with percent-encoded `directory` (`packages/client/src/solid/data.ts:2320-2352`).
    pub fn reply_form_in(&self, session: &str, form: &str, answer: Value, directory: Option<&str>) -> Result<(), WireError> {
        let path = format!("/api/session/{session}/form/{form}/reply");
        let body = serde_json::to_vec(&FormReplyBody { answer: &answer })
            .map_err(|e| WireError::new("POST", &path, WireKind::Other(e.to_string())))?;
        self.write_form("POST", &path, Some(&body), session, directory)
    }

    /// Cancels structured form `form` in `session` (`DELETE /api/session/:id/form/:form`).
    /// For global MCP elicitations (`session == "global"`), attaches `x-opencode-directory`
    /// (`packages/client/src/solid/data.ts:2320-2352`).
    pub fn cancel_form_in(&self, session: &str, form: &str, directory: Option<&str>) -> Result<(), WireError> {
        let path = format!("/api/session/{session}/form/{form}");
        self.write_form("DELETE", &path, None, session, directory)
    }

    fn write_form(&self, method: &'static str, path: &str, body: Option<&[u8]>, session: &str, directory: Option<&str>) -> Result<(), WireError> {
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
        let answer = self.exchange(method, path, body, Some(Duration::from_secs(15)), headers)?;
        answer.json(method, path).map(|_| ())
    }

    /// Open global forms (such as MCP elicitations with `sessionID == "global"`) for `directory`
    /// (`GET /api/form?location[directory]=…`, `packages/client/src/solid/data.ts:2320-2352`).
    pub fn pending_global_forms(&self, directory: Option<&str>) -> Result<Vec<Pending>, WireError> {
        let path = format!("/api/form{}", crate::integration::location_query(directory));
        let v = self.get(&path)?;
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
    }

    /// Reads a session list (such as [`crate::client::SESSION_INDEX_PATH`]), streaming raw UTF-8
    /// JSON bytes directly into `Vec<SessionInfo>` without building intermediate `Value` DOMs.
    pub fn fetch_sessions(&self, path: &str) -> Result<Vec<SessionInfo>, WireError> {
        self.get_json_within_with(path, SESSION_GET_TIMEOUT, SessionInfo::parse_sessions_bytes)
    }

    /// Reads one session (`GET /api/session/:id`), streaming raw UTF-8 JSON bytes directly into
    /// [`SessionInfo`] without building an intermediate `Value` DOM.
    pub fn fetch_session(&self, id: &str) -> Result<SessionInfo, WireError> {
        let path = format!("/api/session/{}", encode_component(id));
        self.get_json_within_with(&path, SESSION_GET_TIMEOUT, SessionInfo::parse_session_bytes)
            .map(|opt| opt.unwrap_or_else(SessionInfo::empty_wire))
    }

    /// Every direct subagent session of `session`, newest first, in pages of 200 (Desktop's
    /// `listChildren`), streaming each page directly without building intermediate `Value` DOMs.
    pub fn fetch_children(&self, session: &str) -> Result<Vec<SessionInfo>, WireError> {
        const PAGE: usize = 200;
        let mut out = Vec::new();
        let mut path = format!("/api/session?parentID={}&order=desc&limit={PAGE}", encode_component(session));
        loop {
            let (sessions, next) = self.get_json_within_with(
                &path,
                SESSION_GET_TIMEOUT,
                SessionInfo::parse_sessions_page_bytes,
            )?;
            let full = sessions.len() >= PAGE;
            out.extend(sessions);
            match next {
                Some(cursor) if full => {
                    path = format!("/api/session?cursor={}&limit={PAGE}", encode_component(&cursor));
                }
                _ => return Ok(out),
            }
        }
    }
}

