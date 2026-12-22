//! The terminal's server calls that used to hold the window: listing a session's terminals and
//! starting one. Each is a [`TerminalJob`] run off the UI thread; its answer lands as a
//! [`TerminalReply`] on a later frame. A server that takes seconds to answer (a remote one, a
//! slow link) no longer stops the window from answering for that long.
//!
//! As Desktop (`packages/gui-plugins/src/terminal/machine.ts`): no tab shows while a create is
//! out, the tab is added when it succeeds, and a second ask joins the one in flight.

use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use opencode_kit::client::Server;
use opencode_kit::json::__serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientStr, lenient_arms, strict_drain_map, strict_drain_seq,
};
use opencode_kit::persistent_pty::{PersistentPtyInfo, TerminalCreate};
use opencode_kit::pty::PtyStatus;
use rune::Tx;

use crate::{PaneTarget, TerminalJob, TerminalReply, TerminalSurfaceHost, integration, ops, panel_key, persist};

/// The call a session's terminals wait for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Call {
    #[default]
    Idle,
    /// The server is listing them: which there are isn't known yet.
    Listing,
    /// The server is starting one.
    Creating,
}

/// What shows a terminal once the server has started it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum After {
    /// Its tab opens in `pane` of `session`'s side panel and takes the keyboard (New terminal).
    Pane { session: String, pane: Option<PaneTarget> },
    /// Its tab opens in `session`'s side panel, the keyboard staying where it is (a plugin's open).
    Side { session: String },
    Nothing,
}

/// What [`launch`] needs from the host, read on the UI thread.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    /// `WSLENV` for a server on this Windows computer.
    #[cfg(not(target_arch = "wasm32"))]
    wslenv: Option<String>,
    /// The shells the user turned marks on for.
    marks: Vec<String>,
    /// The server's shell, when it was asked before.
    shell: Option<Option<String>>,
    #[cfg(not(target_arch = "wasm32"))]
    env_shell: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    integration_dir: Option<PathBuf>,
}

pub fn launch_inputs(host: &dyn TerminalSurfaceHost, srv: &Server) -> Launch {
    Launch {
        #[cfg(not(target_arch = "wasm32"))]
        wslenv: (srv.is_local() && cfg!(windows)).then(|| integration::wslenv(&host.env_var("WSLENV").unwrap_or_default())),
        marks: host.terminal_marks().to_vec(),
        shell: host.terminal().server_shells.borrow().get(&srv.base).cloned(),
        #[cfg(not(target_arch = "wasm32"))]
        env_shell: host.env_var("SHELL"),
        #[cfg(not(target_arch = "wasm32"))]
        integration_dir: host.shell_integration_dir(),
    }
}

/// What a new terminal on `srv` runs: `command` with `args`, or the server's own shell, with
/// that shell's marks when the user turned them on (`integration`; bash's only from a
/// server on this computer, which can read the script's file); and on this Windows computer
/// `WSLENV` carrying `COLORTERM` into WSL. Also the server's shell when this had to ask for it
/// (`GET /api/config/shell`), for the host to keep: so not on the UI thread.
pub async fn launch(srv: &Server, l: &Launch, create: TerminalCreate, command: Option<String>, args: Vec<String>) -> (TerminalCreate, Option<Option<String>>) {
    #[cfg(not(target_arch = "wasm32"))]
    let create = match &l.wslenv {
        Some(v) => create.env("WSLENV", v.clone()),
        None => create,
    };
    if l.marks.is_empty() {
        return (create.command(command, args), None);
    }
    let mut asked = None;
    #[cfg(not(target_arch = "wasm32"))]
    let env_shell = l.env_shell.as_deref();
    #[cfg(target_arch = "wasm32")]
    let env_shell = None;
    let program = match &command {
        Some(c) if !c.is_empty() => args.is_empty().then(|| c.clone()),
        _ => match &l.shell {
            Some(known) => known.clone(),
            None => {
                let shell = server_shell(srv, env_shell).await;
                asked = Some(shell.clone());
                shell
            }
        },
    };
    #[cfg(not(target_arch = "wasm32"))]
    let integration_dir = l.integration_dir.as_deref();
    #[cfg(target_arch = "wasm32")]
    let integration_dir = None;
    let marked = program.as_deref().and_then(|p| {
        let shell = integration::Shell::of(p).filter(|sh| l.marks.iter().any(|m| m == sh.id()))?;
        if shell.reads_a_file() && !srv.is_local() {
            return None;
        }
        integration::launch(shell, p, integration_dir)
    });
    match marked {
        Some((command, args)) => (create.command(Some(command), args), asked),
        None => (create.command(command, args), asked),
    }
}

/// Drops cached server shell detection for `base` (or all servers when `None`) so the next
/// terminal launch re-reads `GET /api/config` and `GET /api/config/shell`.
pub fn invalidate_server_shell(host: &dyn TerminalSurfaceHost, base: Option<&str>) {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_invalidate_shell(host, base); }
    #[cfg(not(target_arch = "wasm32"))] { invalidate_server_shell_impl(host, base); }
}

pub(crate) fn invalidate_server_shell_impl(host: &dyn TerminalSurfaceHost, base: Option<&str>) {
    let mut shells = host.terminal().server_shells.borrow_mut();
    match base {
        Some(base) => {
            shells.remove(base);
        }
        None => shells.clear(),
    }
}

struct ConfigInfoShell(Option<String>);

impl<'de> Deserialize<'de> for ConfigInfoShell {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(ConfigInfoShell, ConfigInfoShell(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(ConfigInfoShell(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut shell = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "shell" {
                        shell = map
                            .next_value::<StrictLenientStr<'de>>()?
                            .0
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(ConfigInfoShell(shell))
            }
        }
        d.deserialize_any(V)
    }
}

enum ConfigEntry {
    Other,
    Directory,
    Document(Option<String>),
}

impl<'de> Deserialize<'de> for ConfigEntry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(ConfigEntry, ConfigEntry::Other);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(ConfigEntry::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                #[derive(Clone, Copy)]
                enum Kind {
                    Other,
                    Document,
                    Directory,
                }
                let mut kind = Kind::Other;
                let mut shell = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "type" => {
                            kind = match map.next_value::<StrictLenientStr<'de>>()?.0.as_deref() {
                                Some("directory") => Kind::Directory,
                                Some("document") => Kind::Document,
                                _ => Kind::Other,
                            };
                        }
                        "info" => {
                            shell = map.next_value::<ConfigInfoShell>()?.0;
                        }
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(match kind {
                    Kind::Directory => ConfigEntry::Directory,
                    Kind::Document => ConfigEntry::Document(shell),
                    Kind::Other => ConfigEntry::Other,
                })
            }
        }
        d.deserialize_any(V)
    }
}

fn parse_config_entries<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Option<String>, A::Error> {
    let mut stopped = false;
    let mut shell = None;
    while !stopped {
        let Some(entry) = seq.next_element::<ConfigEntry>()? else {
            return Ok(shell);
        };
        match entry {
            ConfigEntry::Directory => stopped = true,
            ConfigEntry::Document(Some(s)) => shell = Some(s),
            ConfigEntry::Document(None) | ConfigEntry::Other => {}
        }
    }
    strict_drain_seq(seq)?;
    Ok(shell)
}

struct ConfigEntriesSeq(Option<String>);

impl<'de> Deserialize<'de> for ConfigEntriesSeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(ConfigEntriesSeq, ConfigEntriesSeq(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Ok(ConfigEntriesSeq(parse_config_entries(seq)?))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(ConfigEntriesSeq(None))
            }
        }
        d.deserialize_any(V)
    }
}

struct ConfiguredShellEnvelope(Option<String>);

impl<'de> Deserialize<'de> for ConfiguredShellEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(ConfiguredShellEnvelope, ConfiguredShellEnvelope(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Ok(ConfiguredShellEnvelope(parse_config_entries(seq)?))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut shell = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        shell = map.next_value::<ConfigEntriesSeq>()?.0;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(ConfiguredShellEnvelope(shell))
            }
        }
        d.deserialize_any(V)
    }
}

fn parse_configured_shell_bytes(bytes: &[u8]) -> Result<Option<String>, String> {
    opencode_kit::json::from_slice::<ConfiguredShellEnvelope>(bytes)
        .map(|v| v.0)
        .map_err(|e| e.to_string())
}

struct ShellEntry(Option<(String, String)>);

impl<'de> Deserialize<'de> for ShellEntry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(ShellEntry, ShellEntry(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(ShellEntry(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name = None;
                let mut path = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "name" => name = map.next_value::<StrictLenientStr<'de>>()?.0,
                        "path" => path = map.next_value::<StrictLenientStr<'de>>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                let pair = match (name, path) {
                    (Some(n), Some(p)) if p.as_bytes().get(1) == Some(&b':') => {
                        Some((n.into_owned(), p.into_owned()))
                    }
                    _ => None,
                };
                Ok(ShellEntry(pair))
            }
        }
        d.deserialize_any(V)
    }
}

fn parse_listed_shells_seq<'de, A: SeqAccess<'de>>(
    mut seq: A,
) -> Result<Vec<(String, String)>, A::Error> {
    let mut out = Vec::new();
    while let Some(ShellEntry(item)) = seq.next_element::<ShellEntry>()? {
        if let Some(pair) = item {
            out.push(pair);
        }
    }
    Ok(out)
}

struct ListedShellsSeq(Vec<(String, String)>);

impl<'de> Deserialize<'de> for ListedShellsSeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(ListedShellsSeq, ListedShellsSeq(Vec::new()));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Ok(ListedShellsSeq(parse_listed_shells_seq(seq)?))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(ListedShellsSeq(Vec::new()))
            }
        }
        d.deserialize_any(V)
    }
}

struct ListedShellsEnvelope(Vec<(String, String)>);

impl<'de> Deserialize<'de> for ListedShellsEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(ListedShellsEnvelope, ListedShellsEnvelope(Vec::new()));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Ok(ListedShellsEnvelope(parse_listed_shells_seq(seq)?))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut listed = Vec::new();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        listed = map.next_value::<ListedShellsSeq>()?.0;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(ListedShellsEnvelope(listed))
            }
        }
        d.deserialize_any(V)
    }
}

fn parse_listed_shells_bytes(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    opencode_kit::json::from_slice::<ListedShellsEnvelope>(bytes)
        .map(|v| v.0)
        .map_err(|e| e.to_string())
}

/// Reads the server's configured global `shell` from `GET /api/config` (the last global document
/// before the first directory entry, matching `packages/core/src/shell/select.ts:190-200`),
/// streaming raw JSON bytes without constructing a `serde_json::Value` DOM.
async fn configured_shell(srv: &Server) -> Option<String> {
    srv.get_json_with("/api/config", parse_configured_shell_bytes)
        .await
        .ok()
        .flatten()
}

/// The shell `srv` starts a terminal in, matching `ShellSelect` (`packages/core/src/shell/select.ts:190-200`):
/// the server's configured global `shell` (`GET /api/config`) first, else `SHELL` when it names one
/// (known only for a local Windows server sharing this process's environment), else the first of
/// its shells (`GET /api/config/shell`: PowerShell 7, Windows PowerShell, Git Bash, cmd).
async fn server_shell(srv: &Server, env_shell: Option<&str>) -> Option<String> {
    let listed = srv
        .get_json_with("/api/config/shell", parse_listed_shells_bytes)
        .await
        .unwrap_or_default();
    if let Some(configured) = configured_shell(srv).await {
        if configured.contains(['\\', '/']) || configured.as_bytes().get(1) == Some(&b':') {
            if let Some((_, path)) = listed.iter().find(|(_, p)| p.eq_ignore_ascii_case(&configured)) {
                return Some(path.clone());
            }
            return (srv.is_local()
                && cfg!(windows)
                && configured.as_bytes().get(1) == Some(&b':')
                && Path::new(&configured).is_file())
            .then_some(configured);
        }
        let bare = configured
            .len()
            .checked_sub(4)
            .filter(|&i| configured.is_char_boundary(i) && configured[i..].eq_ignore_ascii_case(".exe"))
            .map_or(configured.as_str(), |i| &configured[..i]);
        return listed
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(&configured) || n.eq_ignore_ascii_case(bare))
            .map(|(_, p)| p.clone());
    }
    let from_env = env_shell
        .filter(|s| srv.is_local() && cfg!(windows) && !s.is_empty())
        .and_then(|s| {
            let path = Path::new(s);
            if path.is_absolute() {
                return path.is_file().then(|| s.to_owned());
            }
            let name = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
            listed.iter().find(|(n, _)| *n == name).map(|(_, p)| p.clone())
        });
    from_env.or_else(|| listed.first().map(|(_, p)| p.clone()))
}

/// Whether workspace `ws_key`'s terminals are being listed: what it has isn't known yet, so
/// nothing is started or toggled until the answer.
pub fn listing(host: &dyn TerminalSurfaceHost, ws_key: &str) -> bool {
    host.terminal().workspaces.get(ws_key).is_some_and(|ws| ws.call == Call::Listing)
}

/// Asks the server for session `session`'s terminals; `order` and `active` are the saved ones.
pub fn list(host: &mut dyn TerminalSurfaceHost, ws_key: &str, session: String, stored: persist::StoredWorkspace) {
    let order = stored.all.iter().map(|p| p.id.clone()).collect();
    host.spawn_job(TerminalJob::List { ws: ws_key.to_owned(), session, order, active: stored.active });
}

/// Asks the server to start a terminal for `session`; a second ask while one is out joins it.
pub fn create(host: &mut dyn TerminalSurfaceHost, srv: &Server, ws_key: &str, session: String, create: TerminalCreate, after: After) {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_create(host, srv, ws_key, session, create, after); }
    #[cfg(not(target_arch = "wasm32"))] { create_impl(host, srv, ws_key, session, create, after); }
}

pub(crate) fn create_impl(host: &mut dyn TerminalSurfaceHost, srv: &Server, ws_key: &str, session: String, create: TerminalCreate, after: After) {
    let launch = launch_inputs(host, srv);
    let Some(ws) = host.terminal_mut().workspaces.get_mut(ws_key) else { return };
    if ws.call != Call::Idle {
        return;
    }
    ws.failure = None;
    ws.call = Call::Creating;
    host.spawn_job(TerminalJob::Create { ws: ws_key.to_owned(), session, create, launch, after });
}

/// Retries loading/starting terminals for an empty failed workspace (Retry button on `ws.failure`).
pub fn retry(host: &mut dyn TerminalSurfaceHost, ws_key: &str, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_retry(host, ws_key, tx); }
    #[cfg(not(target_arch = "wasm32"))] { retry_impl(host, ws_key, tx); }
}

pub(crate) fn retry_impl(host: &mut dyn TerminalSurfaceHost, ws_key: &str, tx: &mut Tx) {
    if host
        .terminal()
        .workspaces
        .get(ws_key)
        .is_none_or(|ws| !ws.tabs.is_empty() || ws.call != Call::Idle)
    {
        return;
    }
    host.terminal_mut().workspaces.remove(ws_key);
    if let Some(sid) = host.active_session_id().map(str::to_owned)
        && ops::terminal_workspace_key_for_session(host, &sid) == ws_key
    {
        #[cfg(target_arch = "wasm32")]
        crate::split_bridge::surface_first_terminal(host, tx);
        #[cfg(not(target_arch = "wasm32"))]
        crate::side_ops::first_terminal(host, tx);
    } else {
        persist::ensure_terminal_workspace_hydrated_impl(host, ws_key);
    }
    tx.instant();
}

/// The server's part of [`list`], off the UI thread.
pub async fn list_now(srv: &Server, ws: String, session: &str, order: Vec<String>, active: Option<String>) -> TerminalReply {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_list_now(srv, ws, session, order, active).await }
    #[cfg(not(target_arch = "wasm32"))] { list_now_impl(srv, ws, session, order, active).await }
}

pub(crate) async fn list_now_impl(srv: &Server, ws: String, session: &str, order: Vec<String>, active: Option<String>) -> TerminalReply {
    let result = srv.terminal_list(session).await.map_err(|e| e.to_string());
    TerminalReply::Listed { ws, order, active, result }
}

/// The server's part of [`create`], off the UI thread.
pub async fn create_now(srv: &Server, ws: String, session: &str, create: TerminalCreate, l: &Launch, after: After) -> TerminalReply {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_create_now(srv, ws, session, create, l, after).await }
    #[cfg(not(target_arch = "wasm32"))] { create_now_impl(srv, ws, session, create, l, after).await }
}

pub(crate) async fn create_now_impl(srv: &Server, ws: String, session: &str, create: TerminalCreate, l: &Launch, after: After) -> TerminalReply {
    let (create, shell) = launch(srv, l, create, None, Vec::new()).await;
    let plain = create.program().is_none();
    let result = srv.terminal_create(session, &create).await.map_err(|e| e.to_string());
    TerminalReply::Created { ws, plain, shell, after, result }
}

/// The session's terminals as the server listed them, in the saved order; one that arrived
/// meanwhile (another client's, a plugin's) stays.
pub fn listed(host: &mut dyn TerminalSurfaceHost, ws_key: &str, order: &[String], active: Option<String>, result: Result<Vec<PersistentPtyInfo>, String>, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_listed(host, ws_key, order, active, result, tx); }
    #[cfg(not(target_arch = "wasm32"))] { listed_impl(host, ws_key, order, active, result, tx); }
}

pub(crate) fn listed_impl(host: &mut dyn TerminalSurfaceHost, ws_key: &str, order: &[String], active: Option<String>, result: Result<Vec<PersistentPtyInfo>, String>, tx: &mut Tx) {
    let srv = ops::live_terminals(host)
        .map(|(srv, _)| srv)
        .filter(|srv| ws_key.split_once('\0').is_some_and(|(s, _)| s == srv.base));
    let have: Vec<String> = host.terminal().workspaces.get(ws_key).map(|ws| ws.tabs.iter().map(|t| t.id.clone()).collect()).unwrap_or_default();
    let (tabs, failure) = match (result, srv) {
        // The window left the server meanwhile: nothing of it is attached.
        (_, None) => (Vec::new(), None),
        (Err(e), _) => (Vec::new(), Some(e)),
        (Ok(mut list), Some(srv)) => {
            list.retain(|info| info.status == PtyStatus::Running && !have.contains(&info.id));
            let rank = |id: &str| order.iter().position(|p| p == id).unwrap_or(usize::MAX);
            // One `O(order)` rank per item instead of per comparison; stable like `sort_by_key`.
            list.sort_by_cached_key(|info| rank(&info.id));
            let h: &dyn TerminalSurfaceHost = &*host;
            (list.into_iter().filter_map(|info| ops::persistent_tab(h, srv.clone(), info).ok()).collect(), None)
        }
    };
    let Some(ws) = host.terminal_mut().workspaces.get_mut(ws_key) else { return };
    ws.call = Call::Idle;
    drop(ws.tabs.splice(0..0, tabs));
    ws.failure = failure.filter(|_| ws.tabs.is_empty());
    #[cfg(target_arch = "wasm32")]
    let prev_active = ws.active.clone();
    ws.active = active.filter(|id| ws.tabs.iter().any(|t| &t.id == id)).or_else(|| ws.active.take()).or_else(|| ws.tabs.first().map(|t| t.id.clone()));
    #[cfg(target_arch = "wasm32")]
    if ws.active != prev_active {
        crate::split_bridge::cancel_on_tab_change(ws_key);
    }
    tx.instant();
}

/// The terminal the server started joins its session's terminals, active, and shows as `after`
/// says; a failed start shows in the panel when the session has no other terminal.
pub fn created(host: &mut dyn TerminalSurfaceHost, ws_key: &str, plain: bool, shell: Option<Option<String>>, after: After, result: Result<PersistentPtyInfo, String>, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_created(host, ws_key, plain, shell, after, result, tx); }
    #[cfg(not(target_arch = "wasm32"))] { created_impl(host, ws_key, plain, shell, after, result, tx); }
}

pub(crate) fn created_impl(host: &mut dyn TerminalSurfaceHost, ws_key: &str, plain: bool, shell: Option<Option<String>>, after: After, result: Result<PersistentPtyInfo, String>, tx: &mut Tx) {
    if let Some(ws) = host.terminal_mut().workspaces.get_mut(ws_key) {
        ws.call = Call::Idle;
    }
    let Some((srv, _)) = ops::live_terminals(host)
        .filter(|(srv, _)| ws_key.split_once('\0').is_some_and(|(s, _)| s == srv.base))
    else {
        return;
    };
    if let Some(shell) = shell {
        host.terminal().server_shells.borrow_mut().insert(srv.base.clone(), shell);
    }
    // A terminal started as the server's own: its program is that server's shell (which the
    // marks then start), whatever was guessed before.
    if plain
        && let Ok(info) = &result
        && !info.command.is_empty()
    {
        host.terminal().server_shells.borrow_mut().insert(srv.base.clone(), Some(info.command.clone()));
    }
    let id = match result {
        Ok(info) => {
            let id = info.id.clone();
            // The server's event may have brought it already.
            let here = host.terminal().workspaces.get(ws_key).is_some_and(|ws| ws.tabs.iter().any(|t| t.id == id));
            let tab = if here { Ok(None) } else { ops::persistent_tab(host, srv, info).map(Some) };
            tab.map(|tab| (id, tab))
        }
        Err(e) => Err(e),
    };
    let id = match id {
        Ok((id, tab)) => {
            let Some(ws) = host.terminal_mut().workspaces.get_mut(ws_key) else { return };
            ws.failure = None;
            ws.tabs.extend(tab);
            #[cfg(target_arch = "wasm32")]
            if ws.active.as_deref() != Some(id.as_str()) {
                crate::split_bridge::cancel_on_tab_change(ws_key);
            }
            ws.active = Some(id.clone());
            id
        }
        Err(e) => {
            if let Some(ws) = host.terminal_mut().workspaces.get_mut(ws_key)
                && ws.tabs.is_empty()
            {
                ws.failure = Some(e.clone());
            }
            host.toast_fail(opencode_i18n::t!("plugin.terminal.create.failed").to_owned(), e);
            tx.instant();
            return;
        }
    };
    if host.is_checked_out_server_routed() {
        let key = panel_key(&id);
        let routed = |host: &dyn TerminalSurfaceHost, session: &str| host.active_session_id() == Some(session);
        match after {
            After::Pane { session, pane } => {
                host.show_pane_tab(&session, &key, pane, tx);
                if routed(host, &session) {
                    ops::focus_terminal_surface(host);
                }
            }
            After::Side { session } => host.keeping_keyboard(&mut |h: &mut dyn TerminalSurfaceHost| h.show_side_tab(&session, &key, None)),
            After::Nothing => {}
        }
    }
    persist::queue_terminal_save_impl(host);
    tx.instant();
}
