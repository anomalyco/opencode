use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use opencode_api::client::Client;
use opencode_api::generated::{
    AbsolutePath, LocationGetInput, LocationPublicRef, LocationQueryInput, MessageListInput, SessionCreateInput,
    SessionForkInput, SessionGetInput, SessionID, SessionInfo, SessionListInput, SessionListInputOrder,
    SessionRemoveInput, SessionUpdateInput, SessionsCursor,
};
use opencode_util::{json_object, lock};
use serde_json::{Value, json};

use crate::capabilities::{self, CHILD_SESSION_UPDATES, Capabilities};
use crate::catalog::Catalogs;
use crate::child;
use crate::client::{check, decode_session_id, is_declared};
use crate::config_option::{config_options, mode_state, resolve_change};
use crate::connection::{Connection, Responded};
use crate::directories;
use crate::error::Failure;
use crate::paths::fs_resolve;
use crate::replay;
use crate::sessions::{Attached, Sessions};
use crate::turn::Turns;

const AUTH_METHOD_ID: &str = "opencode-login";

/// `cwd`, the session, additional directories, and MCP servers of `session/new`, `load`, `resume`,
/// and `fork`.
#[derive(Debug, Clone, Default)]
pub struct Setup {
    pub cwd: String,
    pub session_id: String,
    pub additional_directories: Vec<String>,
    pub mcp_servers: Vec<Value>,
}

pub struct Service {
    pub client: Client,
    pub connection: Connection,
    pub catalogs: Arc<Catalogs>,
    pub sessions: Arc<Sessions>,
    pub capabilities: Arc<Mutex<Capabilities>>,
    pub turns: Arc<Turns>,
    pub version: String,
    /// Sessions this connection created and has not prompted. Clients often open a session and close it without
    /// prompting; closing removes those instead of keeping an empty session.
    pub unprompted: Mutex<HashSet<String>>,
}

impl Service {
    pub fn initialize(&self, params: &Value) -> Value {
        let client = params.get("clientCapabilities");
        *lock(&self.capabilities) = capabilities::parse(client);
        let terminal = client
            .and_then(|client| client.get("auth"))
            .and_then(|auth| auth.get("terminal"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let terminal_auth = client.and_then(|client| client.get("_meta")).and_then(|meta| meta.get("terminal-auth"))
            == Some(&Value::Bool(true));
        let auth = json_object! {
            "description": "Run `opencode auth login` in the terminal",
            "name": "Login with opencode",
            "id": AUTH_METHOD_ID,
            "type"?: terminal.then_some("terminal"),
            "args"?: terminal.then_some(["--login"]),
            "_meta"?: terminal_auth.then(|| json!({
                "terminal-auth": { "command": "opencode", "args": ["auth", "login"], "label": "OpenCode Login" },
            })),
        };
        json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "mcpCapabilities": { "http": true, "sse": false },
                "promptCapabilities": { "embeddedContext": true, "image": true },
                "sessionCapabilities": {
                    "additionalDirectories": {},
                    "close": {},
                    "delete": {},
                    "fork": {},
                    "list": {},
                    "resume": {},
                    "title": {},
                },
                "_meta": { (CHILD_SESSION_UPDATES): true },
            },
            "authMethods": [auth],
            "_meta": { "steering": { "supported": true } },
            "agentInfo": { "name": "OpenCode", "version": self.version },
        })
    }

    pub fn authenticate(&self, method_id: &str) -> Result<Value, Failure> {
        if method_id != AUTH_METHOD_ID {
            return Err(Failure::UnknownAuthMethod { method_id: method_id.to_owned() });
        }
        Ok(json!({}))
    }

    pub async fn new_session(&self, setup: Setup, responded: Responded) -> Result<Value, Failure> {
        let directories = directories::parse(&setup.cwd, &setup.additional_directories)?;
        let mcp_servers = supported_mcp_servers(&setup.mcp_servers)?;
        // Load first so a catalog failure leaves no session.
        self.catalogs.get(&setup.cwd).await?;
        let (permissions, metadata) = directories::grant(&directories);
        let created = check(
            self.client
                .session_create(&SessionCreateInput {
                    location: Some(Some(LocationPublicRef { directory: AbsolutePath(setup.cwd.clone()) })),
                    permissions: permissions.map(Some),
                    metadata: metadata.map(Some),
                    ..SessionCreateInput::default()
                })
                .await,
        )?;
        let (attached, options, modes) = self.sessions.attach(&created, &setup.cwd, &mcp_servers, responded).await?;
        lock(&self.unprompted).insert(attached.id.clone());
        Ok(json!({ "sessionId": attached.id, "configOptions": options, "modes": modes }))
    }

    pub async fn load_session(&self, setup: Setup, responded: Responded) -> Result<Value, Failure> {
        let directories = directories::parse(&setup.cwd, &setup.additional_directories)?;
        let mcp_servers = supported_mcp_servers(&setup.mcp_servers)?;
        let session = self.get_session(&setup.session_id, &setup.cwd).await?;
        directories::activate(&self.client, &session, &directories).await?;
        let (attached, _, _) =
            self.sessions.attach(&session, &session.location.directory.0, &mcp_servers, responded).await?;
        let capabilities = *lock(&self.capabilities);
        let loaded = async {
            replay::history(&self.client, &self.connection, &attached, &capabilities).await?;
            self.current_state(&attached).await
        }
        .await;
        match loaded {
            Ok((options, modes)) => Ok(json!({ "configOptions": options, "modes": modes })),
            Err(failure) => {
                self.sessions.release(&attached).await;
                Err(failure)
            }
        }
    }

    pub async fn list_sessions(&self, cwd: Option<String>, cursor: Option<String>) -> Result<Value, Failure> {
        let directory = cwd.map(|cwd| directories::parse_cwd(&cwd).map(AbsolutePath)).transpose()?;
        let page = check(
            self.client
                .session_list(&SessionListInput {
                    directory,
                    order: Some(SessionListInputOrder::Desc),
                    limit: Some(100),
                    cursor: cursor.filter(|cursor| !cursor.is_empty()).map(SessionsCursor),
                    ..SessionListInput::default()
                })
                .await,
        )?;
        let sessions: Vec<Value> = page
            .data
            .iter()
            .map(|session| {
                let additional = directories::list(session);
                let meta = session.parent_id.as_ref().map(|parent_id| {
                    json!({
                        (child::META_KEY): json_object! {
                            "id": session.id.0,
                            "parentID": parent_id.0,
                            "title"?: session.title.as_ref().filter(|title| !title.is_empty()),
                        },
                    })
                });
                json_object! {
                    "sessionId": session.id.0,
                    "cwd": session.location.directory.0,
                    "additionalDirectories"?: (!additional.is_empty()).then_some(additional),
                    "title": title(session),
                    "updatedAt": iso(session.time.updated),
                    "_meta"?: meta,
                }
            })
            .collect();
        let next = page.cursor.next.as_ref().and_then(Option::as_ref).filter(|next| !next.0.is_empty());
        Ok(json_object! { "sessions": sessions, "nextCursor"?: next.map(|next| &next.0) })
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<Value, Failure> {
        lock(&self.unprompted).remove(session_id);
        self.turns.cancel(session_id).await;
        if let Ok(id) = decode_session_id(session_id) {
            let result = self.client.session_remove(&SessionRemoveInput { session_id: SessionID(id) }).await;
            match result {
                Err(error) if is_declared(&error, "SessionNotFoundError") => {}
                result => check(result)?,
            }
        }
        self.sessions.detach(session_id).await;
        self.turns.detach(session_id);
        Ok(json!({}))
    }

    pub async fn resume_session(&self, setup: Setup, responded: Responded) -> Result<Value, Failure> {
        let directories = directories::parse(&setup.cwd, &setup.additional_directories)?;
        let mcp_servers = supported_mcp_servers(&setup.mcp_servers)?;
        let session = self.get_session(&setup.session_id, &setup.cwd).await?;
        directories::activate(&self.client, &session, &directories).await?;
        let (_, options, modes) =
            self.sessions.attach(&session, &session.location.directory.0, &mcp_servers, responded).await?;
        Ok(json!({ "configOptions": options, "modes": modes }))
    }

    pub async fn close_session(&self, session_id: &str) -> Result<Value, Failure> {
        self.turns.close(session_id).await?;
        self.sessions.detach(session_id).await;
        self.turns.detach(session_id);
        self.discard_unprompted(session_id).await;
        Ok(json!({}))
    }

    /// Removes a session closed without a prompt, unless another client of the server used it.
    async fn discard_unprompted(&self, session_id: &str) {
        if !lock(&self.unprompted).remove(session_id) {
            return;
        }
        let result = async {
            let session_id = SessionID(decode_session_id(session_id)?);
            let messages = check(
                self.client
                    .message_list(&MessageListInput {
                        session_id: session_id.clone(),
                        limit: Some(1),
                        ..MessageListInput::default()
                    })
                    .await,
            )?;
            if messages.data.is_empty() {
                check(self.client.session_remove(&SessionRemoveInput { session_id }).await)?;
            }
            Ok::<_, Failure>(())
        }
        .await;
        if let Err(failure) = result {
            log::warn!(cause = format!("{failure:?}").as_str(); "ACP could not remove an unused session");
        }
    }

    /// `_session/steering` (an interim extension until ACP has native mid-turn steering).
    pub async fn steer(&self, session_id: &str, prompt: &[Value]) -> Result<Value, Failure> {
        self.turns.steer(session_id, prompt).await
    }

    pub async fn fork_session(&self, setup: Setup, responded: Responded) -> Result<Value, Failure> {
        let directories = directories::parse(&setup.cwd, &setup.additional_directories)?;
        let mcp_servers = supported_mcp_servers(&setup.mcp_servers)?;
        let session = self.get_session(&setup.session_id, &setup.cwd).await?;
        let forked =
            check(self.client.session_fork(&SessionForkInput { session_id: session.id.clone(), before: None }).await)?;
        // Forks inherit the source's grants; replace them with this request's.
        directories::activate(&self.client, &forked, &directories).await?;
        let (attached, options, modes) =
            self.sessions.attach(&forked, &forked.location.directory.0, &mcp_servers, responded).await?;
        Ok(json!({ "sessionId": attached.id, "configOptions": options, "modes": modes }))
    }

    pub async fn set_config_option(&self, session_id: &str, config_id: &str, value: &Value) -> Result<Value, Failure> {
        let attached = self.sessions.require(session_id)?;
        let Some(value) = value.as_str() else {
            return Err(Failure::InvalidConfigOption { config_id: config_id.to_owned() });
        };
        self.with_reload(&attached, config_id, value).await?;
        Ok(json!({ "configOptions": self.current_options(&attached).await? }))
    }

    pub async fn set_mode(&self, session_id: &str, mode_id: &str) -> Result<Value, Failure> {
        let attached = self.sessions.require(session_id)?;
        self.with_reload(&attached, "mode", mode_id).await?;
        Ok(json!({}))
    }

    pub async fn set_title(&self, session_id: &str, title: String) -> Result<Value, Failure> {
        let session_id = decode_session_id(session_id)?;
        let title = title.trim().to_owned();
        if title.is_empty() {
            return Err(Failure::invalid_request("Title must not be empty", Some("title")));
        }
        check(
            self.client
                .session_update(&SessionUpdateInput {
                    session_id: SessionID(session_id),
                    title: Some(title.clone()),
                    ..SessionUpdateInput::default()
                })
                .await,
        )?;
        Ok(json!({ "title": title }))
    }

    /// Sends a prompt; the turn registered before this future runs.
    pub fn prompt(
        &self,
        session_id: String,
        prompt: Vec<Value>,
        cancel: &tokio_util::sync::CancellationToken,
        responded: Responded,
    ) -> BoxFuture<'static, Result<Value, Failure>> {
        lock(&self.unprompted).remove(&session_id);
        match self.turns.start(session_id, prompt, cancel, responded) {
            Ok(result) => Box::pin(async move {
                result.await.unwrap_or_else(|_| {
                    Err(Failure::Defect { name: None, detail: "ACP turn ended without a response".to_owned() })
                })
            }),
            Err(failure) => Box::pin(async move { Err(failure) }),
        }
    }

    async fn current_options(&self, attached: &Attached) -> Result<Vec<Value>, Failure> {
        Ok(config_options(&self.catalogs.get(&attached.cwd).await?, &attached.selection()))
    }

    async fn current_state(&self, attached: &Attached) -> Result<(Vec<Value>, Value), Failure> {
        let catalog = self.catalogs.get(&attached.cwd).await?;
        let selection = attached.selection();
        Ok((config_options(&catalog, &selection), mode_state(&catalog, &selection)))
    }

    async fn with_reload(&self, attached: &Arc<Attached>, config_id: &str, value: &str) -> Result<(), Failure> {
        match self.select(attached, config_id, value).await {
            Err(Failure::InvalidModel { .. } | Failure::InvalidMode { .. } | Failure::InvalidEffort { .. }) => {
                self.catalogs.reload(&attached.cwd).await?;
                self.select(attached, config_id, value).await
            }
            result => result,
        }
    }

    async fn select(&self, attached: &Arc<Attached>, config_id: &str, value: &str) -> Result<(), Failure> {
        let catalog = self.catalogs.get(&attached.cwd).await?;
        let change = resolve_change(&catalog, &attached.selection(), config_id, value)?;
        self.sessions.select(attached, change).await
    }

    async fn get_session(&self, session_id: &str, cwd: &str) -> Result<SessionInfo, Failure> {
        let id = decode_session_id(session_id)?;
        let session = check(self.client.session_get(&SessionGetInput { session_id: SessionID(id) }).await)?;
        if fs_resolve(cwd) == fs_resolve(&session.location.directory.0) {
            return Ok(session);
        }
        // A session moved into a worktree keeps the client's original cwd, which names the same project.
        let location = check(
            self.client
                .location_get(&LocationGetInput {
                    location: Some(LocationQueryInput { directory: Some(cwd.to_owned()) }),
                })
                .await,
        )?;
        if location.project.id.0 != "global" && location.project.id == session.project_id {
            return Ok(session);
        }
        Err(Failure::SessionDirectoryMismatch {
            session_id: session_id.to_owned(),
            cwd: cwd.to_owned(),
            directory: session.location.directory.0,
        })
    }
}

fn supported_mcp_servers(servers: &[Value]) -> Result<Vec<Value>, Failure> {
    let supported: Vec<Value> = servers
        .iter()
        .filter(|server| match server.get("type") {
            None => true,
            Some(kind) => kind == "http",
        })
        .cloned()
        .collect();
    if supported.len() < servers.len() {
        return Err(Failure::invalid_request("Only stdio and HTTP MCP servers are supported", Some("mcpServers")));
    }
    Ok(supported)
}

/// `withTimestampedFallback`.
fn title(session: &SessionInfo) -> String {
    if let Some(title) = &session.title {
        return title.clone();
    }
    let kind = if session.parent_id.is_some() { "Child" } else { "New" };
    format!("{kind} session - {}", iso(session.time.created))
}

/// `Date.prototype.toISOString`.
fn iso(millis: f64) -> String {
    #[allow(clippy::cast_possible_truncation)]
    opencode_util::time::iso(millis as i64).unwrap_or_default()
}
