//! Permission requests and completed edit diffs for the ACP client.

mod unified;

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use futures_util::stream::{self, StreamExt};
use opencode_api::client::Client;
use opencode_api::generated::{
    LocationGetInput, LocationQueryInput, PermissionAskedData, PermissionReply, PermissionReplyInput, SessionGetInput,
    SessionID,
};
use opencode_api::tool::{ExternalDirectoryInput, SearchInput, ToolInput, ToolKind, WebFetchInput, WebSearchInput};
use opencode_util::path::{Flavor, realpath};
use serde::Serialize;
use serde_json::{Value, json};

use crate::child;
use crate::client::{check, decode_session_id, is_declared};
use crate::connection::Connection;
use crate::directories;
use crate::error::Failure;
use crate::paths::{fs_resolve, resolve_lexical, windows_path};
use crate::tools::{DiffSource, absolute_path, locations, patch, patch_hunks, pending_tool_call, tool_kind};
use crate::translate::Tool;
use crate::update::{Diff, Kind, Location, Meta, ToolCall, ToolCallContent, Update};

pub struct Input {
    pub client: Client,
    pub connection: Connection,
    pub ask: PermissionAskedData,
    pub client_session_id: String,
    pub cwd: String,
    pub tool: Option<Tool>,
    pub child: Option<Arc<child::Session>>,
}

/// The tool call of a permission request.
#[derive(Serialize)]
struct Asked<'a> {
    #[serde(flatten)]
    call: ToolCall<'a>,
    #[serde(rename = "_meta", skip_serializing_if = "Meta::is_empty")]
    meta: Meta<'a>,
}

/// Asks the client and returns the decision: `once`, `always`, or `reject`.
pub async fn ask(input: &Input) -> Result<String, Failure> {
    let ask = &input.ask;
    let tool_name = input.tool.as_ref().map_or(ask.action.as_str(), |tool| tool.name.as_str());
    let tool_input = input
        .tool
        .as_ref()
        .map_or_else(|| Arc::new(ask.metadata.clone().unwrap_or_default()), |tool| tool.input.clone());
    let fields = ToolInput::map(&tool_input);
    // Previews read the target files from disk. An external_directory ask is the user deciding whether those files may be
    // touched at all, so reading them for its preview would expose their contents before that approval.
    let previews = if ask.action == "external_directory" {
        Vec::new()
    } else {
        permission_previews(&PreviewContext::new(input), tool_name, fields, ask.metadata.as_ref()).await
    };
    let tool_id = input.tool.as_ref().and(ask.source.as_ref()).map_or(ask.id.as_str(), |source| source.id.as_str());
    let tool_call_id = child::tool_call_id(input.child.as_deref(), tool_id);
    let title = permission_title(tool_name, fields, ask.metadata.as_ref(), &previews, &input.cwd)
        .filter(|title| !title.is_empty())
        .map(|title| child::prefix_title(input.child.as_deref(), &title))
        .or_else(|| input.child.as_ref().and_then(|child| child.title.clone()));
    let mut call = pending_tool_call(Cow::Owned(tool_call_id), tool_name, &tool_input, title.as_deref(), &input.cwd);
    if input.tool.is_none() {
        call.name = None;
        call.raw_input = None;
    }
    call.locations = permission_locations(tool_name, fields, input, &input.cwd);
    call.content = permission_content(ask.message.as_deref(), previews);
    let meta = Meta { child: input.child.clone(), ..Meta::default() };
    let mut options = vec![json!({ "optionId": "once", "kind": "allow_once", "name": "Allow once" })];
    if ask.save.as_ref().is_some_and(|save| !save.is_empty()) {
        options.push(json!({ "optionId": "always", "kind": "allow_always", "name": "Always allow" }));
    }
    options.push(json!({ "optionId": "reject", "kind": "reject_once", "name": "Reject" }));
    let result = input
        .connection
        .request(
            "session/request_permission",
            json!({
                "sessionId": input.client_session_id,
                "toolCall": Asked { call, meta },
                "options": options,
            }),
        )
        .await?;
    let outcome = result.get("outcome");
    let selected = (outcome.and_then(|outcome| outcome.get("outcome")).and_then(Value::as_str) == Some("selected"))
        .then(|| outcome.and_then(|outcome| outcome.get("optionId")).and_then(Value::as_str))
        .flatten();
    Ok(match selected {
        Some(decision @ ("once" | "always")) => decision.to_owned(),
        _ => "reject".to_owned(),
    })
}

pub async fn respond(input: &Input, decision: &str) -> Result<(), Failure> {
    let result = input
        .client
        .permission_reply(&PermissionReplyInput {
            session_id: input.ask.session_id.clone(),
            request_id: input.ask.id.clone(),
            decision: match decision {
                "once" => PermissionReply::Once,
                "always" => PermissionReply::Always,
                _ => PermissionReply::Reject,
            },
            message: None,
        })
        .await;
    match result {
        Err(error) if is_declared(&error, "PermissionNotFoundError") => Ok(()),
        result => check(result),
    }
}

/// Adds full-file diffs to a completed edit's update.
pub async fn add_completed_diffs(update: &mut Update<'_>, source: Option<&DiffSource>, cwd: &str) {
    let Some(source) = source else { return };
    let Kind::ToolCallUpdate(call) = &mut update.kind else { return };
    // A script lists each change it made, some without a diff, and the same file more than once; rebuilding them from
    // the file on disk would show its final text for every change.
    let kind = tool_kind(&source.tool_name);
    if kind == ToolKind::Execute {
        return;
    }
    let hunks = if kind == ToolKind::Patch { patch_hunks(ToolInput::map(&source.input)) } else { Vec::new() };
    for file in decode_files(source.metadata.as_ref().and_then(|metadata| metadata.get("files"))) {
        if let Some(diff) = completed_diff(&file, &hunks, cwd).await {
            call.content.get_or_insert_default().push(ToolCallContent::Diff(diff));
        }
    }
}

async fn completed_diff(file: &FileDiff, hunks: &[patch::Hunk], cwd: &str) -> Option<Diff> {
    let path = absolute_path(&file.file, cwd);
    let new_text = if file.status == FileStatus::Deleted { String::new() } else { read_text(&path).await? };
    if file.status == FileStatus::Added {
        return Some(Diff { path, old_text: None, new_text });
    }
    let recorded = unified::parse_first(&file.patch)?;
    if let Some(old_text) = unified::apply(&new_text, &unified::reverse(&recorded)) {
        return Some(Diff { path, old_text: Some(old_text), new_text });
    }
    // Core trims indentation from patch-tool diffs, so rebuild those from its hunks and keep them if the ranges agree.
    let chunks = hunks.iter().find_map(|hunk| match hunk {
        patch::Hunk::Update { path: from, move_path, chunks }
            if absolute_path(move_path.as_deref().unwrap_or(from), cwd) == path =>
        {
            Some((from, chunks))
        }
        _ => None,
    });
    let (from, chunks) = chunks?;
    if chunks.iter().any(|chunk| chunk.old_lines.is_empty() || chunk.new_lines.is_empty()) {
        return None;
    }
    let reversed: Vec<patch::Chunk> = chunks
        .iter()
        .map(|chunk| patch::Chunk {
            old_lines: chunk.new_lines.clone(),
            new_lines: chunk.old_lines.clone(),
            ..chunk.clone()
        })
        .collect();
    let rebuilt = patch::derive(from, &reversed, &new_text).ok()?;
    (unified::structured_ranges(&rebuilt, &new_text) == unified::ranges(&recorded)).then_some(Diff {
        path,
        old_text: Some(rebuilt),
        new_text,
    })
}

// A plugin's permission hook can explain why it asks; show that reason above any previews.
fn permission_content(message: Option<&str>, previews: Vec<Diff>) -> Vec<ToolCallContent<'_>> {
    message
        .filter(|message| !message.is_empty())
        .map(Cow::Borrowed)
        .map(ToolCallContent::text)
        .into_iter()
        .chain(previews.into_iter().map(ToolCallContent::Diff))
        .collect()
}

struct PreviewContext<'a> {
    client: &'a Client,
    client_session_id: &'a str,
    cwd: &'a str,
    roots: tokio::sync::OnceCell<Vec<String>>,
}

impl<'a> PreviewContext<'a> {
    fn new(input: &'a Input) -> Self {
        Self {
            client: &input.client,
            client_session_id: &input.client_session_id,
            cwd: &input.cwd,
            roots: tokio::sync::OnceCell::new(),
        }
    }

    async fn roots(&self) -> &[String] {
        self.roots.get_or_init(|| async { preview_roots(self.client, self.client_session_id, self.cwd).await }).await
    }

    async fn preview_text(&self, file: &str) -> Option<String> {
        preview_text(file, self.roots().await).await
    }
}

// Core trims the patch tool's diffs for display, which breaks `applyPatch`, so its previews come from its own hunks.
// Each file or hunk fails on its own, so one skipped preview leaves the others.
async fn permission_previews(
    context: &PreviewContext<'_>,
    tool_name: &str,
    input: ToolInput<'_>,
    metadata: Option<&crate::update::Input>,
) -> Vec<Diff> {
    if tool_kind(tool_name) == ToolKind::Patch {
        return patch_previews(context, input).await;
    }
    let files = decode_files(metadata.and_then(|metadata| metadata.get("files")));
    stream::iter(files)
        .map(|file| async move { file_preview(context, file).await })
        .buffered(PREVIEW_CONCURRENCY)
        .filter_map(|preview| async move { preview })
        .collect()
        .await
}

async fn file_preview(context: &PreviewContext<'_>, file: FileDiff) -> Option<Diff> {
    let path = absolute_path(&file.file, context.cwd);
    let old_text = if file.status == FileStatus::Added { None } else { Some(context.preview_text(&path).await?) };
    let files = unified::parse(&file.patch)?;
    // `applyPatch` throws on a patch of more than one file.
    let [hunks] = files.as_slice() else { return None };
    let new_text = unified::apply(old_text.as_deref().unwrap_or_default(), hunks)?;
    Some(Diff { path, old_text, new_text })
}

async fn patch_previews(context: &PreviewContext<'_>, input: ToolInput<'_>) -> Vec<Diff> {
    stream::iter(patch_hunks(input))
        .map(|hunk| async move { hunk_preview(context, hunk).await })
        .buffered(PREVIEW_CONCURRENCY)
        .filter_map(|preview| async move { preview })
        .collect()
        .await
}

async fn hunk_preview(context: &PreviewContext<'_>, hunk: patch::Hunk) -> Option<Diff> {
    let path = absolute_path(hunk.path(), context.cwd);
    match hunk {
        patch::Hunk::Add { contents, .. } => Some(Diff { path, old_text: None, new_text: contents }),
        patch::Hunk::Delete { .. } => {
            let old_text = context.preview_text(&path).await?;
            Some(Diff { old_text: Some(old_text), path, new_text: String::new() })
        }
        patch::Hunk::Update { path: from, move_path, chunks } => {
            let old_text = context.preview_text(&path).await?;
            let derived = patch::derive(&from, &chunks, &old_text).ok()?;
            let target = move_path.map_or(path, |target| absolute_path(&target, context.cwd));
            Some(Diff { path: target, old_text: Some(old_text), new_text: derived })
        }
    }
}

const PREVIEW_CONCURRENCY: usize = 8;
const PREVIEW_MAX_BYTES: u64 = 1024 * 1024;

// The directories core treats as inside the session, so their files never need an external_directory approval: the
// session's cwd, the client's additional directories, and the project root unless it is a filesystem root. A lookup that
// fails leaves its directories out, which only drops previews.
async fn preview_roots(client: &Client, client_session_id: &str, cwd: &str) -> Vec<String> {
    let (project, additional) = tokio::join!(
        async {
            let location = client
                .location_get(&LocationGetInput {
                    location: Some(LocationQueryInput { directory: Some(cwd.to_owned()) }),
                })
                .await
                .ok()?;
            Some(location.project.directory.0)
        },
        async {
            let session_id = decode_session_id(client_session_id).ok()?;
            let session = client.session_get(&SessionGetInput { session_id: SessionID(session_id) }).await.ok()?;
            Some(directories::list(&session))
        },
    );
    let mut roots: Vec<String> = Vec::new();
    for directory in [Some(cwd.to_owned()), project].into_iter().flatten().chain(additional.unwrap_or_default()) {
        let resolved = fs_resolve(&directory);
        if resolved != Flavor::NATIVE.root(&resolved) && !roots.contains(&resolved) {
            roots.push(resolved);
        }
    }
    roots
}

// Previews are built before the user answers, so they only read regular files of bounded size whose real path, after
// symlinks, stays inside one of the session's directories. Anything else fails, and its preview is left out.
async fn preview_text(file: &str, roots: &[String]) -> Option<String> {
    let target = real_path(file)?;
    if !roots.iter().any(|root| contains(root, &target)) {
        return None;
    }
    let target = std::path::PathBuf::from(target);
    tokio::task::spawn_blocking(move || read_preview(&target)).await.ok().flatten()
}

fn real_path(path: &str) -> Option<String> {
    let resolved = resolve_lexical(&windows_path(Flavor::NATIVE, path));
    let real = realpath(Path::new(&resolved))?;
    Some(real.to_string_lossy().into_owned())
}

/// `FSUtil.contains`: whether `child` is `parent` or inside it.
fn contains(parent: &str, child: &str) -> bool {
    !Flavor::NATIVE.outside(&Flavor::NATIVE.relative(parent, child))
}

fn read_preview(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = open_preview(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > PREVIEW_MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(PREVIEW_MAX_BYTES + 1);
    limited.read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > PREVIEW_MAX_BYTES {
        return None;
    }
    Some(decode_text(&bytes))
}

#[cfg(unix)]
fn open_preview(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
}

#[cfg(not(unix))]
fn open_preview(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().read(true).open(path)
}

fn permission_title(
    tool_name: &str,
    fields: ToolInput,
    metadata: Option<&crate::update::Input>,
    previews: &[Diff],
    cwd: &str,
) -> Option<String> {
    // A skipped preview still counts: a patch touching two files is a two-file ask even when one has no preview.
    let patched = if tool_kind(tool_name) == ToolKind::Patch { patch_hunks(fields).len() } else { 0 };
    let listed = decode_files(metadata.and_then(|metadata| metadata.get("files"))).len();
    let files = previews.len().max(patched).max(listed);
    if files > 1 {
        return Some(format!("{files} files"));
    }
    let dir = ExternalDirectoryInput(fields);
    match tool_kind(tool_name) {
        ToolKind::ExternalDirectory => {
            dir.description().str().or(dir.command().str()).or(dir.parent_dir().str()).map(str::to_owned)
        }
        ToolKind::WebFetch => WebFetchInput(fields).url().str().map(str::to_owned),
        ToolKind::WebSearch => WebSearchInput(fields).query().str().map(str::to_owned),
        ToolKind::Grep | ToolKind::Glob => SearchInput(fields).pattern().str().map(str::to_owned),
        ToolKind::Read | ToolKind::Edit | ToolKind::Write | ToolKind::Patch => fields
            .file_path()
            .map(str::to_owned)
            .or_else(|| previews.first().map(|preview| preview.path.clone()))
            .or_else(|| {
                let hunk = patch_hunks(fields).into_iter().next()?;
                let target = match &hunk {
                    patch::Hunk::Update { move_path: Some(move_path), .. } => move_path.clone(),
                    _ => hunk.path().to_owned(),
                };
                Some(absolute_path(&target, cwd))
            }),
        _ => None,
    }
}

fn permission_locations(tool_name: &str, fields: ToolInput, input: &Input, cwd: &str) -> Vec<Location> {
    let found = locations(tool_name, fields, cwd);
    if !found.is_empty() || !matches!(input.ask.action.as_str(), "read" | "edit" | "external_directory") {
        return found;
    }
    let paths = input
        .ask
        .resources
        .iter()
        .map(|resource| resource.strip_suffix("/*").unwrap_or(resource))
        .filter(|path| !path.is_empty() && !path.contains(['*', '?']))
        .map(|path| Some(absolute_path(path, cwd)));
    crate::tools::location_from(cwd, paths)
}

/// `Bun.file(path).text()`: UTF-8 with replacement characters and without a leading BOM.
async fn read_text(path: &str) -> Option<String> {
    let bytes = tokio::fs::read(path).await.ok()?;
    Some(decode_text(&bytes))
}

fn decode_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

/// One `FileDiff.Info`.
struct FileDiff {
    file: String,
    patch: String,
    status: FileStatus,
}

#[derive(PartialEq)]
enum FileStatus {
    Added,
    Deleted,
    Modified,
}

/// `Schema.decodeUnknownOption(Schema.Array(FileDiff.Info))`, with an invalid value as no files.
fn decode_files(value: Option<&Value>) -> Vec<FileDiff> {
    let Some(items) = value.and_then(Value::as_array) else { return Vec::new() };
    items.iter().map(decode_file).collect::<Option<Vec<_>>>().unwrap_or_default()
}

fn decode_file(value: &Value) -> Option<FileDiff> {
    let count =
        |key: &str| value.get(key).and_then(Value::as_f64).is_some_and(|number| number >= 0.0 && number.fract() == 0.0);
    let status = match value.get("status")?.as_str()? {
        "added" => FileStatus::Added,
        "deleted" => FileStatus::Deleted,
        "modified" => FileStatus::Modified,
        _ => return None,
    };
    if !count("additions") || !count("deletions") || value.get("more").is_some_and(|more| more != &json!(true)) {
        return None;
    }
    Some(FileDiff {
        file: value.get("file")?.as_str()?.to_owned(),
        patch: value.get("patch")?.as_str()?.to_owned(),
        status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_content_prepends_non_empty_reason() {
        let reason = json!({ "type": "content", "content": { "type": "text", "text": "Flagged by policy" } });
        assert_eq!(
            serde_json::to_value(permission_content(Some("Flagged by policy"), vec![])).unwrap(),
            json!([reason])
        );
        let diff = Diff { path: "/a".into(), old_text: Some("old".into()), new_text: "new".into() };
        let with_diff = serde_json::to_value(permission_content(Some("Flagged by policy"), vec![diff])).unwrap();
        assert_eq!(with_diff, json!([reason, { "type": "diff", "path": "/a", "oldText": "old", "newText": "new" }]));
        assert!(permission_content(Some(""), vec![]).is_empty());
        assert!(permission_content(None, vec![]).is_empty());
    }
}
