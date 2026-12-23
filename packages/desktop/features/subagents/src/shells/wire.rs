//! Wire formatting, response parsing, and off-thread HTTP execution for background shell requests.

use opencode_kit::async_task::BoxFuture;
use opencode_kit::client::{JobEndpoint, Server};
use opencode_kit::json::lenient::{KeyStr, StrictIgnored, StrictLenientString, StrictLenientU64, strict_map};
use opencode_kit::model::{JobInfo, JobListScope};
use opencode_kit::wire_error::{WireError, WireKind};
use serde_json::Value;

use crate::activity::{EndInfo, EndStatus};
use super::Shell;
use super::tail::Page;

/// A background server request scheduled by the host.
#[derive(Clone, Debug)]
pub enum SubagentJob {
    /// Run `request` against the live [`Server`] via [`execute_request`], then deliver the
    /// resulting [`SubagentReply`] via [`super::apply_reply`].
    ///
    /// When `sync_if_headless` is `true` and the host is headless (startup snapshot in [`super::list`]),
    /// the host executes `request` inline and applies the reply immediately so frame 1 already
    /// sees the listed shells.
    Server { request: SubagentRequest, sync_if_headless: bool },
}

/// Off-thread server work executed by [`execute_request`].
#[derive(Clone, Debug)]
pub enum SubagentRequest {
    ListShells { scope: String, directory: String },
    ReadPanelOutput { scope: String, panel_attempt: u64, id: String, directory: String, attempt: u64, cursor: u64 },
    ReadFollowOutput { scope: String, id: String, directory: String, generation: u64, attempt: u64, cursor: u64 },
    LoadEnded { scope: String, id: String, directory: String, attempt: u64 },
    Stop { scope: String, attempt: u64, target: StopTarget },
    /// Running jobs on the server or in one session tree.
    ListJobs { attempt: u64, scope: JobListScope },
}

/// What a Stop ends.
#[derive(Clone, Debug)]
pub enum StopTarget {
    Shell { id: String, directory: String },
    /// A subagent stops with everything its tree still runs: tracked background jobs and
    /// best-effort subagent job IDs cancelled first, background shells in its subtree removed,
    /// then running sessions in its subtree interrupted deepest-first (`stop-tree.ts`,
    /// `packages/app/src/session/composer/region.tsx`'s `stop`).
    Subagent {
        /// Running sessions in the subagent's subtree to interrupt, deepest descendants first.
        sessions: Vec<String>,
        /// Tracked running jobs in the subagent's tree (`GET /api/experimental/job`).
        jobs: Vec<String>,
        /// Subagent session IDs not present in `jobs`, cancelled best-effort (older servers
        /// without `/api/experimental/job` return `Unsupported`, which is non-fatal).
        fallback_jobs: Vec<String>,
        /// Running background shells `(id, directory)` owned by sessions in the subtree.
        shells: Vec<(String, String)>,
    },
    /// A background job cancelled by its id: a Code Mode script, or an image or video generation.
    Job { job: String },
}

/// Outcome of `GET /api/experimental/job` for [`SubagentReply::Jobs`].
#[derive(Clone, Debug)]
pub enum JobListReply {
    Supported(Vec<JobInfo>),
    /// Server answered 404/405/501 (not `SessionNotFoundError`): older server without jobs.
    Unsupported,
    /// Transient transport error or missing session; does not mark the server unsupported.
    Failed,
}

/// Result of a [`SubagentRequest`], applied on the UI thread by [`super::apply_reply`].
#[derive(Clone, Debug)]
pub enum SubagentReply {
    Listed { scope: String, directory: String, shells: Vec<Shell> },
    PanelOutput { scope: String, panel_attempt: u64, id: String, attempt: u64, page: Result<Page, bool> },
    FollowOutput { scope: String, id: String, generation: u64, attempt: u64, page: Result<Page, bool> },
    Ended { scope: String, attempt: u64, info: Option<EndInfo> },
    Stopped { scope: String, attempt: u64, ok: bool, reconcile: bool },
    Jobs { attempt: u64, result: JobListReply },
    None,
}

/// Whether `err` means the shell itself is gone (`ShellNotFoundError` on `GET /api/shell/:id/output`,
/// `packages/server/src/handlers/shell.ts`) rather than a retryable `LocationNotFoundError` or transport error.
fn is_shell_missing(err: &WireError) -> bool {
    matches!(
        &err.kind,
        WireKind::Status { status: 404, tag: Some(tag), .. }
            if tag == "ShellNotFoundError"
    )
}

/// Whether `err` means the session itself is already gone (`SessionNotFoundError`).
fn is_session_missing(err: &WireError) -> bool {
    matches!(
        &err.kind,
        WireKind::Status { status: 404, tag: Some(tag), .. }
            if tag == "SessionNotFoundError"
    )
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn stop_subagent(
    srv: &Server,
    sessions: Vec<String>,
    jobs: Vec<String>,
    fallback_jobs: Vec<String>,
    shells: Vec<(String, String)>,
) -> BoxFuture<'_, bool> {
    Box::pin(async move {
        // Cancel background jobs before interrupting sessions so a finishing job
        // cannot wake the subagent back up mid-stop (`session/stop-tree.ts`).
        let mut ok = true;
        for job in &jobs {
            ok &= matches!(srv.cancel_job(job).await, Ok(JobEndpoint::Supported(())));
        }
        for job in &fallback_jobs {
            // A subagent's durable job ID is its child session ID (`subagent-job.ts`);
            // older servers without `/api/experimental/job` return `Unsupported`.
            ok &= srv.cancel_job(job).await.is_ok();
        }
        for (id, directory) in &shells {
            let path = shell_path(id, directory);
            ok &= match srv.write("DELETE", &path, None).await {
                Ok(_) => true,
                Err(e) if is_shell_missing(&e) => true,
                Err(_) => false,
            };
        }
        for session in &sessions {
            ok &= match srv.interrupt(session).await {
                Ok(_) => true,
                Err(e) if is_session_missing(&e) => true,
                Err(_) => false,
            };
        }
        ok
    })
}

/// Executes shell and stop [`SubagentRequest`] variants off the UI thread against the live
/// [`Server`] without calling [`Server::list_jobs`]. Returns [`SubagentReply::None`] for
/// [`SubagentRequest::ListJobs`].
pub async fn execute_shell_request(srv: &Server, request: SubagentRequest) -> SubagentReply {
    match request {
        SubagentRequest::ListShells { scope, directory } => {
            let path = format!("/api/shell?{}", location(&directory));
            match srv.get(&path).await {
                Ok(v) => SubagentReply::Listed { scope, shells: parse_list(&v, &directory), directory },
                Err(_) => SubagentReply::None,
            }
        }
        SubagentRequest::ReadPanelOutput { scope, panel_attempt, id, directory, attempt, cursor } => {
            let path = shell_output_path(&id, &directory, cursor);
            let page = srv.get_json_with(&path, parse_page_bytes).await.map(|p| p.0).map_err(|e| is_shell_missing(&e));
            SubagentReply::PanelOutput { scope, panel_attempt, id, attempt, page }
        }
        SubagentRequest::ReadFollowOutput { scope, id, directory, generation, attempt, cursor } => {
            let path = shell_output_path(&id, &directory, cursor);
            let page = srv.get_json_with(&path, parse_page_bytes).await.map(|p| p.0).map_err(|e| is_shell_missing(&e));
            SubagentReply::FollowOutput { scope, id, generation, attempt, page }
        }
        SubagentRequest::LoadEnded { scope, id, directory, attempt } => {
            let path = shell_path(&id, &directory);
            let info = srv.get(&path).await.ok().map(|v| {
                let d = v.get("data").unwrap_or(&v);
                // A shell still running when asked was removed by a Stop.
                let status = match d["status"].as_str() {
                    Some("exited") => EndStatus::Exited,
                    Some("timeout") => EndStatus::Timeout,
                    _ => EndStatus::Killed,
                };
                EndInfo { status, exit: d["exit"].as_i64(), completed: d["time"]["completed"].as_i64() }
            });
            SubagentReply::Ended { scope, attempt, info }
        }
        SubagentRequest::Stop { scope, attempt, target } => {
            let reconcile = matches!(target, StopTarget::Subagent { .. });
            let ok = match target {
                StopTarget::Shell { id, directory } => srv.write("DELETE", &shell_path(&id, &directory), None).await.is_ok(),
                StopTarget::Subagent { sessions, jobs, fallback_jobs, shells } => {
                    stop_subagent(srv, sessions, jobs, fallback_jobs, shells).await
                }
                StopTarget::Job { job } => matches!(srv.cancel_job(&job).await, Ok(JobEndpoint::Supported(()))),
            };
            SubagentReply::Stopped { scope, attempt, ok, reconcile }
        }
        SubagentRequest::ListJobs { .. } => SubagentReply::None,
    }
}

/// Executes a [`SubagentRequest`] off the UI thread against the live [`Server`].
pub async fn execute_request(srv: &Server, request: SubagentRequest) -> SubagentReply {
    match request {
        SubagentRequest::ListJobs { attempt, scope } => {
            let result = match srv.list_jobs(&scope.query()).await {
                Ok(JobEndpoint::Supported(jobs)) => JobListReply::Supported(jobs),
                Ok(JobEndpoint::Unsupported) => JobListReply::Unsupported,
                Err(_) => JobListReply::Failed,
            };
            SubagentReply::Jobs { attempt, result }
        }
        other => execute_shell_request(srv, other).await,
    }
}

fn location(directory: &str) -> String { format!("location%5Bdirectory%5D={}", encode_component(directory)) }

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn shell_path(id: &str, directory: &str) -> String {
    format!("/api/shell/{}?{}", encode_component(id), location(directory))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn shell_output_path(id: &str, directory: &str, cursor: u64) -> String {
    format!("/api/shell/{}/output?{}&cursor={cursor}", encode_component(id), location(directory))
}

/// Percent-encodes a URL path segment or query parameter value.
fn encode_component(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

// Reserved sentinel honored by `serde_json::Value` when the workspace's `raw_value` feature is
// enabled (at any nesting depth, including ignored/unknown objects; mirrors
// `opencode-storage/src/native/search/index.rs`). Every byte is printable ASCII with no short JSON
// escape, so any matching key contains the literal token or a `\u00XX` escape.
const RAW_VALUE_TOKEN: &str = "$serde_json::private::RawValue";

fn empty_page() -> Page { Page { output: String::new(), cursor: 0, size: 0 } }

struct WirePageFields(Page);
impl Default for WirePageFields {
    fn default() -> Self { Self(empty_page()) }
}

strict_map!('de, WirePageFields, WirePageFields::default(), |map| {
    let mut page = empty_page();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "output" => page.output = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "cursor" => page.cursor = map.next_value::<StrictLenientU64>()?.0.unwrap_or(0),
            "size" => page.size = map.next_value::<StrictLenientU64>()?.0.unwrap_or(0),
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    Ok(WirePageFields(page))
});

struct WirePage(Page);
impl Default for WirePage {
    fn default() -> Self { Self(empty_page()) }
}

strict_map!('de, WirePage, WirePage::default(), |map| {
    let mut data = None;
    let mut flat = empty_page();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "data" => {
                flat.output = String::new();
                data = Some(map.next_value::<WirePageFields>()?.0);
            }
            "output" if data.is_none() => flat.output = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "cursor" if data.is_none() => flat.cursor = map.next_value::<StrictLenientU64>()?.0.unwrap_or(0),
            "size" if data.is_none() => flat.size = map.next_value::<StrictLenientU64>()?.0.unwrap_or(0),
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    Ok(WirePage(data.unwrap_or(flat)))
});

#[cold]
#[inline(never)]
fn parse_page_value_cold(bytes: &[u8]) -> Result<WirePage, String> {
    opencode_kit::json::from_slice::<Value>(bytes).map(|v| WirePage(page_of(&v))).map_err(|e| e.to_string())
}

/// Streams `GET /api/shell/:id/output` JSON directly into a [`Page`] without an intermediate
/// `serde_json::Value` DOM, preserving `opencode_kit::json::from_slice::<Value>` + [`page_of`]
/// parity (lone-surrogate sanitization, strict validation, `data` precedence over flat fields even
/// when `data` is `null` or non-object, last-key-wins duplicate keys, and cold `Value` fallback).
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn parse_page_bytes(bytes: &[u8]) -> Result<WirePage, String> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return parse_page_value_cold(bytes);
    };
    if text.contains(RAW_VALUE_TOKEN) || text.contains("\\u00") {
        return parse_page_value_cold(bytes);
    }
    opencode_kit::json::from_str::<WirePage>(text).map_err(|e| e.to_string())
}

fn page_of(v: &Value) -> Page {
    let d = v.get("data").unwrap_or(v);
    Page { output: d["output"].as_str().unwrap_or("").to_owned(), cursor: d["cursor"].as_u64().unwrap_or(0), size: d["size"].as_u64().unwrap_or(0) }
}

pub(super) fn parse_list(v: &Value, directory: &str) -> Vec<Shell> {
    let dir = v["location"]["directory"].as_str().unwrap_or(directory);
    v["data"].as_array().into_iter().flatten().filter(|i| i["status"] == "running").filter_map(|i| parse(i, dir)).collect()
}

pub(super) fn parse(info: &Value, directory: &str) -> Option<Shell> {
    Some(Shell {
        id: info["id"].as_str()?.to_owned(),
        session: info["metadata"]["sessionID"].as_str().unwrap_or("").to_owned(),
        call: info["metadata"]["callID"].as_str().unwrap_or("").to_owned(),
        command: info["command"].as_str().unwrap_or("").to_owned(),
        started: info["time"]["started"].as_i64().unwrap_or(0),
        directory: directory.to_owned(),
    })
}
