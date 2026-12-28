//! OpenCode's session terminals: persistent PTYs that live on the server's terminal service and
//! outlast every client (`packages/protocol/src/groups/persistent-pty.ts`,
//! `packages/client/src/solid/pty.ts`). Desktop lists and creates them per session, restores a
//! screen from a snapshot's checkpoint, then attaches over a WebSocket.

use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

use serde::de::MapAccess;
use serde_json::{Value, json};

use crate::async_task::BoxFuture;
use crate::client::{Server, encode_component, ws_base_and_query};
use crate::json::lenient::{
    DataList, KeyStr, SeqItem, StrictIgnored, StrictLenientI64, StrictLenientStr,
    StrictLenientString, StrictLenientU64, strict_map,
};
use crate::pty::PtyStatus;
use crate::wire_error::{WireError, WireKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistentPtyInfo {
    pub id: String,
    pub session_id: String,
    /// The shell's own title (OSC 0/2), or the one a user gave it.
    pub title: String,
    /// The title a user gave it, if any (`userTitle`).
    pub user_title: Option<String>,
    pub cwd: String,
    pub status: PtyStatus,
    /// The canonical grid every attachment renders at.
    pub size: (u16, u16),
    /// The byte offset just past the last output, where an attachment's replay ends.
    pub tail: i64,
    /// The oldest output byte the server still keeps (`output.head`): 0 while it has all of it.
    pub head: i64,
    /// The program it runs: the server's own shell unless the terminal was started with another.
    pub command: String,
}

/// What `GET /api/experimental/persistent-pty/:id/snapshot` restores a screen from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistentPtySnapshot {
    pub info: PersistentPtyInfo,
    /// VT bytes that redraw the screen and scrollback at `info.size`.
    pub checkpoint: Vec<u8>,
}

/// What a new terminal starts with (`PersistentPty.CreateInput`): its title, folder, grid, and the
/// program it runs instead of the user's shell.
#[derive(Clone, Debug, Default)]
pub struct TerminalCreate {
    title: String,
    cwd: Option<String>,
    size: Option<(u16, u16)>,
    command: Option<String>,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

impl TerminalCreate {
    pub fn new(title: impl Into<String>) -> Self {
        TerminalCreate { title: title.into(), ..TerminalCreate::default() }
    }

    /// The shell's working folder.
    pub fn cwd(mut self, cwd: Option<String>) -> Self {
        self.cwd = cwd;
        self
    }

    /// Its first grid, in columns and rows.
    pub fn size(mut self, size: Option<(u16, u16)>) -> Self {
        self.size = size;
        self
    }

    /// Runs `command` with `args` instead of the user's shell.
    pub fn command(mut self, command: Option<String>, args: Vec<String>) -> Self {
        self.command = command;
        self.args = args;
        self
    }

    /// The program it runs instead of the server's own shell, if any.
    pub fn program(&self) -> Option<&str> {
        self.command.as_deref().filter(|c| !c.is_empty())
    }

    /// Sets `key` to `value` in the shell's environment.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

pub fn parse_persistent_pty_info(v: &Value) -> Option<PersistentPtyInfo> {
    let d = v.get("data").filter(|d| d.is_object()).unwrap_or(v);
    let id = d["id"].as_str().filter(|id| !id.is_empty())?.to_owned();
    let dim = |k: &str| d["size"][k].as_u64().and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0);
    Some(PersistentPtyInfo {
        id,
        session_id: d["sessionID"].as_str().unwrap_or_default().to_owned(),
        title: d["title"].as_str().unwrap_or_default().to_owned(),
        user_title: d["userTitle"].as_str().map(str::to_owned),
        cwd: d["cwd"].as_str().unwrap_or_default().to_owned(),
        status: if d["status"].as_str() == Some("exited") { PtyStatus::Exited } else { PtyStatus::Running },
        size: (dim("cols").unwrap_or(80), dim("rows").unwrap_or(24)),
        tail: d["output"]["tail"].as_i64().unwrap_or(0),
        head: d["output"]["head"].as_i64().unwrap_or(-1),
        command: d["command"].as_str().unwrap_or_default().to_owned(),
    })
}

/// One attachment's id; the server tells attachments apart by it when they take control.
pub fn attachment_id() -> String {
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    #[cfg(not(target_arch = "wasm32"))]
    h.write_u32(std::process::id());
    // A page has no process id, and its hasher's keys can be the same in every page.
    #[cfg(target_arch = "wasm32")]
    h.write_u64(js_sys::Math::random().to_bits());
    format!("rune-{:016x}", h.finish())
}

/// A reply without the part asked for: the rare error path, kept out of line.
#[cold]
#[inline(never)]
fn missing(method: &'static str, path: &str, what: &str) -> WireError {
    WireError::new(method, path, WireKind::Shape(what.to_owned()))
}

struct ConnectTokenPlan<'a> {
    id: String,
    path: String,
    ws: String,
    existing_query: &'a str,
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn session_terminal_path(session_id: &str) -> String {
    format!("/api/experimental/session/{}/terminal", encode_component(session_id))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn pty_path(pty_id: &str, suffix: &str) -> String {
    format!("/api/experimental/persistent-pty/{}{suffix}", encode_component(pty_id))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_terminal_create(session_id: &str, input: &TerminalCreate) -> (String, Value) {
    let env: serde_json::Map<String, Value> = input.env.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
    let mut body = json!({ "args": input.args, "title": input.title, "env": env });
    if let Some(cwd) = input.cwd.as_ref().filter(|c| !c.is_empty()) {
        body["cwd"] = json!(cwd);
    }
    if let Some(command) = input.command.as_ref().filter(|c| !c.is_empty()) {
        body["command"] = json!(command);
    }
    if let Some((cols, rows)) = input.size {
        body["size"] = json!({ "cols": cols.max(1), "rows": rows.max(1) });
    }
    (session_terminal_path(session_id), body)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_terminal_rename(pty_id: &str, title: Option<&str>) -> (String, Value) {
    (pty_path(pty_id, ""), json!({ "title": title }))
}

fn parse_dim(v: Option<u64>, fallback: u16) -> u16 {
    v.and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0).unwrap_or(fallback)
}
struct WirePtySize { cols: u16, rows: u16 }
impl Default for WirePtySize { fn default() -> Self { Self { cols: 80, rows: 24 } } }
strict_map!('de, WirePtySize, WirePtySize::default(), |map| {
    let mut size = WirePtySize::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "cols" => size.cols = parse_dim(map.next_value::<StrictLenientU64>()?.0, 80),
            "rows" => size.rows = parse_dim(map.next_value::<StrictLenientU64>()?.0, 24),
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    Ok(size)
});
struct WirePtyOutput { tail: i64, head: i64 }
impl Default for WirePtyOutput { fn default() -> Self { Self { tail: 0, head: -1 } } }
strict_map!('de, WirePtyOutput, WirePtyOutput::default(), |map| {
    let mut out = WirePtyOutput::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "tail" => out.tail = map.next_value::<StrictLenientI64>()?.0.unwrap_or(0),
            "head" => out.head = map.next_value::<StrictLenientI64>()?.0.unwrap_or(-1),
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    Ok(out)
});
struct WirePtyFields(PersistentPtyInfo);
impl Default for WirePtyFields {
    fn default() -> Self {
        Self(PersistentPtyInfo {
            id: String::new(), session_id: String::new(), title: String::new(), user_title: None,
            cwd: String::new(), status: PtyStatus::Running, size: (80, 24), tail: 0, head: -1,
            command: String::new(),
        })
    }
}
impl WirePtyFields {
    fn read_field<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "id" => self.0.id = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "sessionID" => self.0.session_id = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "title" => self.0.title = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "userTitle" => self.0.user_title = map.next_value::<StrictLenientString>()?.0,
            "cwd" => self.0.cwd = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "status" => self.0.status = if map.next_value::<StrictLenientStr<'de>>()?.0.as_deref() == Some("exited") { PtyStatus::Exited } else { PtyStatus::Running },
            "size" => { let s = map.next_value::<WirePtySize>()?; self.0.size = (s.cols, s.rows); }
            "output" => { let o = map.next_value::<WirePtyOutput>()?; self.0.tail = o.tail; self.0.head = o.head; }
            "command" => self.0.command = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            _ => { map.next_value::<StrictIgnored>()?; }
        }
        Ok(())
    }
    fn finish(self) -> Option<PersistentPtyInfo> { (!self.0.id.is_empty()).then_some(self.0) }
}
struct WirePtyData(Option<WirePtyFields>);
strict_map!('de, WirePtyData, WirePtyData(None), |map| {
    let mut fields = WirePtyFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? { fields.read_field(&k, &mut map)?; }
    Ok(WirePtyData(Some(fields)))
});
struct WirePtyInfo(Option<PersistentPtyInfo>);
impl SeqItem for WirePtyInfo { type Out = PersistentPtyInfo; fn into_out(self) -> Option<Self::Out> { self.0 } }
strict_map!('de, WirePtyInfo, WirePtyInfo(None), |map| {
    let mut data = None;
    let mut flat = WirePtyFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "data" { data = map.next_value::<WirePtyData>()?.0; }
        else { flat.read_field(&k, &mut map)?; }
    }
    Ok(WirePtyInfo(data.unwrap_or(flat).finish()))
});
struct WireSnapshotData(Option<PersistentPtySnapshot>);
strict_map!('de, WireSnapshotData, WireSnapshotData(None), |map| {
    let mut info = None;
    let mut checkpoint = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "info" => info = map.next_value::<WirePtyInfo>()?.0,
            "checkpoint" => checkpoint = map.next_value::<StrictLenientStr<'de>>()?.0,
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    let Some(info) = info else { return Ok(WireSnapshotData(None)); };
    let checkpoint = checkpoint.as_deref().and_then(crate::model::base64_decode).unwrap_or_default();
    Ok(WireSnapshotData(Some(PersistentPtySnapshot { info, checkpoint })))
});
struct WireSnapshotRoot(Option<PersistentPtySnapshot>);
strict_map!('de, WireSnapshotRoot, WireSnapshotRoot(None), |map| {
    let mut snapshot = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "data" { snapshot = map.next_value::<WireSnapshotData>()?.0; }
        else { map.next_value::<StrictIgnored>()?; }
    }
    Ok(WireSnapshotRoot(snapshot))
});

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn parse_terminal_list_bytes(bytes: &[u8]) -> Result<Vec<PersistentPtyInfo>, String> {
    crate::json::from_slice::<DataList<WirePtyInfo>>(bytes).map(|r| r.0).map_err(|e| e.to_string())
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn parse_terminal_snapshot_bytes(bytes: &[u8]) -> Result<Option<PersistentPtySnapshot>, String> {
    crate::json::from_slice::<WireSnapshotRoot>(bytes).map(|r| r.0).map_err(|e| e.to_string())
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_terminal_info(method: &'static str, path: &str, res: Result<Value, WireError>) -> Result<PersistentPtyInfo, WireError> {
    let v = res?;
    parse_persistent_pty_info(&v).ok_or_else(|| missing(method, path, "missing terminal in reply"))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_terminal_remove(res: Result<Value, WireError>) -> Result<(), WireError> {
    res.map(|_| ())
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_connect_token<'a>(base: &'a str, pty_id: &str) -> Result<ConnectTokenPlan<'a>, WireError> {
    let id = encode_component(pty_id);
    let path = format!("/api/experimental/persistent-pty/{id}/connect-token");
    let (ws, existing_query) = ws_base_and_query(base)
        .map_err(|scheme| WireError::new("POST", &path, WireKind::Other(format!("unsupported URL scheme: {scheme}"))))?;
    Ok(ConnectTokenPlan { id, path, ws, existing_query })
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_connect_url(
    plan: &ConnectTokenPlan<'_>,
    res: Result<crate::client::http::Answer, WireError>,
    cursor: i64,
    attachment_id: &str,
    observer: bool,
) -> Result<String, WireError> {
    let (v, ..) = res?.json("POST", &plan.path)?;
    let ticket = v["data"]["ticket"]
        .as_str()
        .or_else(|| v["ticket"].as_str())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| missing("POST", &plan.path, "missing ticket in reply"))?;
    let sep = if plan.existing_query.is_empty() { "" } else { "&" };
    let role = if observer { "&role=observer" } else { "&takeover=true" };
    Ok(format!(
        "{}/api/experimental/persistent-pty/{}/connect?{}{sep}ticket={}&cursor={}&attachment_id={}{role}&input_protocol=1",
        plan.ws,
        plan.id,
        plan.existing_query,
        encode_component(ticket),
        cursor.max(0),
        encode_component(attachment_id),
    ))
}

// Cold terminal methods are outlined behind `BoxFuture` (`Pin<Box<dyn Future>>`, `+ Send` on
// native, `!Send`-compatible on `wasm32`) to keep duplicated `Server` HTTP futures out of callers.
impl Server {
    /// A session's terminals (`GET /api/experimental/session/:id/terminal`).
    pub async fn terminal_list(&self, session_id: &str) -> Result<Vec<PersistentPtyInfo>, WireError> {
        self.terminal_list_boxed(session_id).await
    }
    #[cold] #[inline(never)]
    fn terminal_list_boxed<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<Vec<PersistentPtyInfo>, WireError>> {
        Box::pin(async move {
            let path = session_terminal_path(session_id);
            self.get_json_with(&path, parse_terminal_list_bytes).await
        })
    }

    /// Starts the server's shell for a session (`POST /api/experimental/session/:id/terminal`).
    pub async fn terminal_create(&self, session_id: &str, input: &TerminalCreate) -> Result<PersistentPtyInfo, WireError> {
        self.terminal_create_boxed(session_id, input).await
    }
    #[cold] #[inline(never)]
    fn terminal_create_boxed<'a>(&'a self, session_id: &'a str, input: &'a TerminalCreate) -> BoxFuture<'a, Result<PersistentPtyInfo, WireError>> {
        Box::pin(async move {
            let (path, body) = prepare_terminal_create(session_id, input);
            let res = self.write("POST", &path, Some(body)).await;
            finish_terminal_info("POST", &path, res)
        })
    }

    /// Renames a terminal; `None` gives it back the shell's title (`PUT /api/experimental/persistent-pty/:id`).
    pub async fn terminal_rename(&self, pty_id: &str, title: Option<&str>) -> Result<PersistentPtyInfo, WireError> {
        self.terminal_rename_boxed(pty_id, title).await
    }
    #[cold] #[inline(never)]
    fn terminal_rename_boxed<'a>(&'a self, pty_id: &'a str, title: Option<&'a str>) -> BoxFuture<'a, Result<PersistentPtyInfo, WireError>> {
        Box::pin(async move {
            let (path, body) = prepare_terminal_rename(pty_id, title);
            let res = self.write("PUT", &path, Some(body)).await;
            finish_terminal_info("PUT", &path, res)
        })
    }

    /// Ends the shell and forgets the terminal (`DELETE /api/experimental/persistent-pty/:id`).
    pub async fn terminal_remove(&self, pty_id: &str) -> Result<(), WireError> {
        self.terminal_remove_boxed(pty_id).await
    }
    #[cold] #[inline(never)]
    fn terminal_remove_boxed<'a>(&'a self, pty_id: &'a str) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            let path = pty_path(pty_id, "");
            let res = self.write("DELETE", &path, None).await;
            drop(path);
            finish_terminal_remove(res)
        })
    }

    /// The screen to restore before attaching (`GET /api/experimental/persistent-pty/:id/snapshot`).
    pub async fn terminal_snapshot(&self, pty_id: &str) -> Result<PersistentPtySnapshot, WireError> {
        self.terminal_snapshot_boxed(pty_id).await
    }
    #[cold] #[inline(never)]
    fn terminal_snapshot_boxed<'a>(&'a self, pty_id: &'a str) -> BoxFuture<'a, Result<PersistentPtySnapshot, WireError>> {
        Box::pin(async move {
            let path = pty_path(pty_id, "/snapshot");
            self.get_json_with(&path, parse_terminal_snapshot_bytes)
                .await?
                .ok_or_else(|| missing("GET", &path, "missing terminal in reply"))
        })
    }

    /// Mints a single-use ticket and returns the `ws://` URL that attaches to a terminal from
    /// `cursor`, with framed input (`input_protocol=1`). An observer only watches; a controller
    /// takes over the size and the keyboard.
    pub async fn terminal_connect_url(&self, pty_id: &str, cursor: i64, attachment_id: &str, observer: bool) -> Result<String, WireError> {
        self.terminal_connect_url_boxed(pty_id, cursor, attachment_id, observer).await
    }
    #[cold] #[inline(never)]
    fn terminal_connect_url_boxed<'a>(&'a self, pty_id: &'a str, cursor: i64, attachment_id: &'a str, observer: bool) -> BoxFuture<'a, Result<String, WireError>> {
        Box::pin(async move {
            let plan = prepare_connect_token(&self.base, pty_id)?;
            let res = self
                .exchange("POST", &plan.path, Some(&b"{}"[..]), Some(Duration::from_secs(15)), &[("x-opencode-ticket", "1")])
                .await;
            finish_connect_url(&plan, res, cursor, attachment_id, observer)
        })
    }
}
