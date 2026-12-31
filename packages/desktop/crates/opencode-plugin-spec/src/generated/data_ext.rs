//! Data the host and plugins pass each other (part 2).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![allow(unused_imports)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::*;
use crate::{ColorSpec, impl_record};

/// A snapshot of the current clip from `Audio.Position`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPosition {
    /// Playback position in seconds.
    pub time: f64,
    /// Clip length in seconds, or 0 until known.
    pub duration: f64,
    /// Playback speed multiplier, including while paused.
    pub rate: f64,
}
impl_record!(AudioPosition, ["time", "duration", "rate"], [], []);

/// Options for `Audio.SpeakAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioSpeakOptions {
    /// Optional platform voice name.
    pub voice: Option<String>,
    /// Speech rate multiplier (1.0 is normal speed).
    pub rate: Option<f64>,
}
impl_record!(AudioSpeakOptions, ["voice", "rate"], [], []);

/// Options for `Audio.PlayFileAsync` and `Audio.PlayBytesAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPlayOptions {
    /// Audio gain in `[0, 1]`. Defaults to 1.
    pub volume: Option<f64>,
}
impl_record!(AudioPlayOptions, ["volume"], [], []);

/// An installed OS text-to-speech voice returned by `Audio.VoicesAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioVoice {
    /// Platform voice identifier accepted by `Audio.SpeakAsync`.
    pub id: String,
    /// Human-readable voice name.
    pub name: String,
    /// Voice locale tag, such as `en-US` or `en_US`.
    pub locale: String,
}
impl_record!(AudioVoice, ["id", "name", "locale"], [], []);

/// An audio capture device returned by `Audio.ListInputDevicesAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioInputDevice {
    /// Device identifier accepted by `Audio.StartCaptureAsync`.
    pub id: String,
    /// Human-readable microphone name.
    pub name: String,
    /// Whether this is the system default input device.
    pub is_default: bool,
}
impl_record!(AudioInputDevice, ["id", "name", "isDefault"], [], []);

/// Options for `Audio.StartCaptureAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioCaptureOptions {
    /// Optional input device id from `Audio.ListInputDevicesAsync`. Defaults to the system default microphone.
    pub device_id: Option<String>,
    /// Target sample rate in Hz (clamped to 8000..48000). Defaults to 16000.
    pub sample_rate: Option<i64>,
    /// Target channel count (1 mono or 2 stereo). Defaults to 1.
    pub channels: Option<i64>,
    /// Output buffer encoding (`wav` or `pcm16`). Defaults to `wav`.
    pub format: Option<AudioCaptureFormat>,
    /// Maximum recording duration in seconds (clamped to 1..600). Defaults to 120.
    pub max_seconds: Option<i64>,
}
impl_record!(AudioCaptureOptions, ["deviceId", "sampleRate", "channels", "format", "maxSeconds"], [], []);

/// One line of the plugin console.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleLine {
    /// The plugin that wrote it.
    pub plugin: String,
    /// How serious it is.
    pub level: ConsoleLevel,
    /// What it says. An error's traceback follows its first line.
    pub message: String,
    /// The `.js` file the message names, such as `init.js`.
    pub file: Option<String>,
    /// The line in `file`.
    pub line: Option<i64>,
    /// A `file://` link to that line, when the plugin runs from a folder.
    pub href: Option<String>,
    /// How many times it was written in a row.
    pub count: i64,
}
impl_record!(ConsoleLine, ["plugin", "level", "message", "file", "line", "href", "count"], [], []);

/// What `Console.Eval` gave back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleEvalResult {
    /// It ran without an error.
    pub ok: bool,
    /// Its value as text.
    pub value: Option<String>,
    /// The error it raised.
    pub error: Option<String>,
}
impl_record!(ConsoleEvalResult, ["ok", "value", "error"], [], []);

/// A plugin's live costs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMetrics {
    /// JavaScript heap in KB.
    pub memory_kb: f64,
    /// The last render's cost in microseconds.
    pub render_us: f64,
    /// Share of memo lookups that reused their subtree, 0 to 1.
    pub memo_hit_rate: f64,
}
impl_record!(PluginMetrics, ["memoryKb", "renderUs", "memoHitRate"], [], []);

/// One tab an instance panel lists.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelTab {
    /// The instance id.
    pub instance: String,
    /// The accessible name, and the label without a `label` render.
    pub title: String,
    /// Listed before every other tab, never closed or dragged.
    pub pinned: Option<bool>,
    /// Struck through, such as a deleted file.
    pub missing: Option<bool>,
    /// The workspace file the tab shows.
    pub file: Option<String>,
    /// Its icon, instead of the panel's. A tab showing `file` defaults to the file's type icon.
    pub icon: Option<String>,
    /// A launcher tab: the next preview replaces it, and closing it keeps nothing in Recently closed.
    pub transient: Option<bool>,
    /// Drags between panes. Defaults to true.
    pub draggable: Option<bool>,
    /// Selected when the selected tab closes.
    pub fallback: Option<bool>,
    /// Listed but not drawn in the strip: it holds a restored selection until the panel can show it.
    pub hidden: Option<bool>,
}
impl_record!(PanelTab, ["instance", "title", "pinned", "missing", "file", "icon", "transient", "draggable", "fallback", "hidden"], [], []);

/// What a titlebar item shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TitlebarItemView {
    /// The visible label.
    pub label: String,
    /// The accessible name, when it differs from the label.
    pub title: Option<String>,
    /// Its icon. Defaults to a download arrow.
    pub icon: Option<String>,
    /// Shows a spinner and disables it.
    pub busy: Option<bool>,
    /// Shows it pressed.
    pub pressed: Option<bool>,
}
impl_record!(TitlebarItemView, ["label", "title", "icon", "busy", "pressed"], [], []);

/// Current window route reported by `App.Route()` and `App.RouteChanged`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteInfo {
    /// One of `"home"`, `"draft"`, `"session"`, `"automations"`, or `"settings"`.
    pub kind: String,
    /// Active server key, when applicable.
    pub server: Option<String>,
    /// Active session id on `"session"` route.
    pub session_id: Option<String>,
    /// Workspace directory, when applicable.
    pub directory: Option<String>,
    /// Active settings page id when `kind` is `"settings"`.
    pub settings_page: Option<String>,
}
impl_record!(RouteInfo, ["kind", "server", "sessionId", "directory", "settingsPage"], [], []);

/// Ownership annotation set via `Sessions.SetOwner(sessionId, spec)`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOwnerSpec {
    /// Hide this session from the sidebar session/tab list while owned.
    pub hide_from_list: Option<bool>,
    /// Optional custom icon name stored with ownership metadata for future sidebar icon rendering.
    pub icon: Option<String>,
    /// Optional short badge label for owned session rows.
    pub badge: Option<String>,
}
impl_record!(SessionOwnerSpec, ["hideFromList", "icon", "badge"], [], []);

/// Payload fired by `Composer.Submitted` when a prompt is submitted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerSubmittedEvent {
    /// Target session id, if submitting inside a session.
    pub session_id: Option<String>,
    /// Workspace directory of the composer.
    pub directory: Option<String>,
    /// Submit mode (`"default"`, `"alternate"`, `"in-place"`, or `"queue-first"`).
    pub mode: String,
}
impl_record!(ComposerSubmittedEvent, ["sessionId", "directory", "mode"], [], []);

/// Context passed to `MentionProviderSpec.query`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionProviderContext {
    /// Active session id, if any.
    pub session_id: Option<String>,
    /// Active composer workspace directory, if any.
    pub directory: Option<String>,
}
impl_record!(MentionProviderContext, ["sessionId", "directory"], [], []);

/// One suggestion returned by `MentionProviderSpec.query`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionItem {
    /// Stable id within the provider.
    pub id: String,
    /// Primary display label.
    pub label: String,
    /// Optional muted secondary detail.
    pub description: Option<String>,
    /// Text inserted into the composer (defaults to `@<label>`).
    pub text: Option<String>,
    /// Optional structured note automatically attached on selection.
    pub note: Option<String>,
}
impl_record!(MentionItem, ["id", "label", "description", "text", "note"], [], []);

/// One row of the menu a composer pill opens.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerPillRow {
    /// Its id within the pill.
    pub id: String,
    /// Its text.
    pub label: String,
    /// Its icon.
    pub icon: Option<String>,
    /// Colors its icon.
    pub tone: Option<Tone>,
    /// Muted text at its end.
    pub detail: Option<String>,
}
impl_record!(ComposerPillRow, ["id", "label", "icon", "tone", "detail"], ["run"], []);

/// What a composer pill shows above one session's composer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerPillView {
    /// The capsule's text.
    pub label: String,
    /// The capsule's icon.
    pub icon: Option<String>,
    /// Colors the icon.
    pub tone: Option<Tone>,
    /// The accessible name, when it differs from `label`. It names the popover `renderMenu` fills, which has no heading of the host's.
    pub title: Option<String>,
    /// The menu it opens, when the pill has no `renderMenu`.
    #[serde(default, deserialize_with = "crate::lenient::opt_seq")]
    pub rows: Option<Vec<ComposerPillRow>>,
}
impl_record!(ComposerPillView, ["label", "icon", "tone", "title", "rows"], [], []);

/// An MCP tool result with an image: a text part and the image.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImage {
    /// The text part, such as JSON metadata.
    pub text: String,
    /// The image, base64-encoded.
    pub image: String,
    /// Its type, such as `image/png`.
    pub mime_type: String,
}
impl_record!(McpImage, ["text", "image", "mimeType"], [], []);

/// Where an MCP tool call comes from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpCallContext {
    /// The session whose agent called it.
    pub session_id: String,
    /// That session's workspace folder.
    pub directory: String,
    /// The open or routed session in the window handling the call (an ancestor or sibling session when a subagent is not itself open).
    pub target_session_id: String,
}
impl_record!(McpCallContext, ["sessionId", "directory", "targetSessionId"], [], []);

/// A window tab (session or draft).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabInfo {
    /// The tab's unique id in this window.
    pub id: String,
    /// Whether the tab holds a session or a draft.
    pub kind: TabKind,
    /// Its display title.
    pub title: String,
    /// The server key (`ServerInfo.key`, `local` for the app's own server).
    pub server: String,
    /// Its workspace folder.
    pub directory: String,
    /// The session id, or `null | undefined` for a draft tab.
    pub session_id: Option<String>,
    /// Whether this tab is currently active in the window.
    pub active: bool,
}
impl_record!(TabInfo, ["id", "kind", "title", "server", "directory", "sessionId", "active"], [], []);

/// Which session or draft tab to open with `Tabs.Open`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabOpenSpec {
    /// Target server key (`ServerInfo.key`, `local` for the app's own server). Defaults to the window's current server.
    pub server: Option<String>,
    /// Session id to open or focus. When omitted, opens a new draft tab.
    pub session_id: Option<String>,
    /// Workspace folder for a new draft tab.
    pub directory: Option<String>,
    /// Whether to focus the opened tab. Defaults to true.
    pub focus: Option<bool>,
}
impl_record!(TabOpenSpec, ["server", "sessionId", "directory", "focus"], [], []);

/// Options for `Server.RequestAsync`, `Server.PairAsync`, and `Server.RpcAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRequestOptions {
    /// Target server key (`ServerInfo.key`, `local` for the app's own server). Defaults to the window's active server.
    pub server: Option<String>,
    /// Optional workspace directory scope sent as the request location.
    pub directory: Option<String>,
    /// Optional extra HTTP request headers (authorization and hop-by-hop headers are ignored).
    pub headers: Option<BTreeMap<String, String>>,
    /// Optional request timeout in seconds, clamped to 1..300.
    pub timeout: Option<f64>,
}
impl_record!(ServerRequestOptions, ["server", "directory", "headers", "timeout"], [], []);

/// Options for `Server.Resource`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerResourceOptions {
    /// Target server key (`ServerInfo.key`, `local` for the app's own server). Defaults to the window's active server.
    pub server: Option<String>,
}
impl_record!(ServerResourceOptions, ["server"], [], []);

/// Options for `Server.OnEvent`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerEventOptions {
    /// Filter events to this server key (`ServerInfo.key`, `local` for the app's own server, or `*` for all connected servers). When omitted, only events from the window's active server fire.
    pub server: Option<String>,
    /// When true (and `server` is omitted), deliver events from all connected servers (`server: "*"`).
    pub all_servers: Option<bool>,
}
impl_record!(ServerEventOptions, ["server", "allServers"], [], []);

/// Options for `Sessions.List`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListOptions {
    /// Filter to sessions on this server key (`ServerInfo.key`, `local` for the app's own server, or `*` for all connected servers). Defaults to the active server.
    pub server: Option<String>,
    /// Filter to sessions in this workspace folder.
    pub directory: Option<String>,
}
impl_record!(SessionListOptions, ["server", "directory"], [], []);

/// A quote card attached to the active composer with `Composer.AttachQuote`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerQuoteSpec {
    /// The quoted text.
    pub text: String,
    /// Optional label shown on the quote card.
    pub label: Option<String>,
    /// Optional source name read by the model.
    pub source: Option<String>,
    /// Optional source message id.
    pub message_id: Option<String>,
    /// Whether to focus the composer after attaching. Defaults to true.
    pub focus: Option<bool>,
}
impl_record!(ComposerQuoteSpec, ["text", "label", "source", "messageId", "focus"], [], []);

/// Options for `Dialog.ConfirmAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogConfirmSpec {
    /// The dialog heading.
    pub title: String,
    /// Optional body text.
    pub body: Option<String>,
    /// Label for the confirm button. Defaults to Confirm.
    pub confirm_label: Option<String>,
    /// Label for the cancel button. Defaults to Cancel.
    pub cancel_label: Option<String>,
    /// Styles the confirm button as destructive.
    pub destructive: Option<bool>,
}
impl_record!(DialogConfirmSpec, ["title", "body", "confirmLabel", "cancelLabel", "destructive"], [], []);

/// Options for `Dialog.AlertAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogAlertSpec {
    /// The dialog heading.
    pub title: String,
    /// Optional body text.
    pub body: Option<String>,
    /// Label for the acknowledgement button. Defaults to OK.
    pub ok_label: Option<String>,
}
impl_record!(DialogAlertSpec, ["title", "body", "okLabel"], [], []);

/// Options for `Dialog.PromptAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogPromptSpec {
    /// The dialog heading.
    pub title: String,
    /// Optional body text.
    pub body: Option<String>,
    /// Initial text in the input field.
    pub initial: Option<String>,
    /// Placeholder text when the field is empty.
    pub placeholder: Option<String>,
    /// Label for the confirm button. Defaults to OK.
    pub confirm_label: Option<String>,
    /// Label for the cancel button. Defaults to Cancel.
    pub cancel_label: Option<String>,
    /// Masks entered characters for passwords, tokens, and secrets.
    pub secret: Option<bool>,
}
impl_record!(DialogPromptSpec, ["title", "body", "initial", "placeholder", "confirmLabel", "cancelLabel", "secret"], [], []);

/// One choice in `Dialog.SelectAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogSelectOption {
    /// The value returned when picked.
    pub value: String,
    /// The primary label.
    pub label: String,
    /// Optional secondary description.
    pub description: Option<String>,
    /// Optional group heading shown above contiguous options with the same group.
    pub group: Option<String>,
}
impl_record!(DialogSelectOption, ["value", "label", "description", "group"], [], []);

/// Options for `Dialog.SelectAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogSelectSpec {
    /// The dialog heading.
    pub title: String,
    /// Optional body text.
    pub body: Option<String>,
    /// The choices to present.
    #[serde(deserialize_with = "crate::lenient::seq")]
    pub options: Vec<DialogSelectOption>,
    /// Initially selected option value.
    pub value: Option<String>,
    /// Optional filter input placeholder; shows a live search box above the options list when set.
    pub placeholder: Option<String>,
}
impl_record!(DialogSelectSpec, ["title", "body", "options", "value", "placeholder"], [], []);

/// Read-only summary of a session's workspace changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffSummary {
    /// The session whose changes are reported, or `null | undefined` when no session is active.
    pub session_id: Option<String>,
    /// How the change read stands.
    pub status: DiffStatus,
    /// What the diff compares.
    pub source: DiffSource,
    /// Number of changed files.
    pub files: i64,
    /// Total added lines.
    pub added: i64,
    /// Total removed lines.
    pub removed: i64,
    /// Whether any changed files exist.
    pub dirty: bool,
}
impl_record!(DiffSummary, ["sessionId", "status", "source", "files", "added", "removed", "dirty"], [], []);

/// An active selection range: 0-based UTF-8 byte offsets for `Editor.Selection`/`SetSelection`, and 0-based UTF-16 code-unit offsets for `Editor.SelectionUtf16`/`SetSelectionUtf16` and `Composer.Selection`/`SetSelection`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorSelection {
    /// 0-based start UTF-8 byte offset (inclusive).
    pub start: i64,
    /// 0-based end UTF-8 byte offset (exclusive).
    pub stop: i64,
}
impl_record!(EditorSelection, ["start", "stop"], [], []);

/// Options for `WebSocket.Connect`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsConnectOptions {
    /// Additional HTTP headers sent on the upgrade handshake.
    pub headers: Option<BTreeMap<String, String>>,
    /// WebSocket subprotocols requested via `Sec-WebSocket-Protocol`.
    #[serde(default, deserialize_with = "crate::lenient::opt_seq")]
    pub protocols: Option<Vec<String>>,
}
impl_record!(WsConnectOptions, ["headers", "protocols"], [], []);

/// Options for `Workspace.WriteFileAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteFileOptions {
    /// Create missing parent directories inside the workspace before writing.
    pub create_dirs: Option<bool>,
}
impl_record!(WriteFileOptions, ["createDirs"], [], []);

/// Outcome of `Workspace.WriteFileAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteFileResult {
    /// True when the file was written atomically.
    pub ok: bool,
    /// Why the write failed or was refused.
    pub error: Option<String>,
}
impl_record!(WriteFileResult, ["ok", "error"], [], []);

/// One directory entry returned by `Workspace.ListDirAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    /// File or directory name.
    pub name: String,
    /// Workspace-relative path using `/` separators.
    pub path: String,
    /// True when the entry is a directory.
    pub is_dir: bool,
    /// File size in bytes (0 for directories).
    pub size: f64,
    /// Last modified timestamp in milliseconds since Unix epoch.
    pub modified: f64,
}
impl_record!(DirEntry, ["name", "path", "isDir", "size", "modified"], [], []);

/// Metadata returned by `Workspace.StatAsync`. On remote/`wasm32` `/api/fs/list` fallback, `size` and `modified` are unavailable and reported as `0`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatResult {
    /// True when the path exists inside the active workspace.
    pub exists: bool,
    /// True when the path is a directory.
    pub is_dir: bool,
    /// File size in bytes.
    pub size: f64,
    /// Last modified timestamp in milliseconds since Unix epoch.
    pub modified: f64,
}
impl_record!(StatResult, ["exists", "isDir", "size", "modified"], [], []);

/// Options for `Workspace.SearchFilesAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchFilesOptions {
    /// Maximum number of matching paths to return (defaults to 100).
    pub limit: Option<i64>,
}
impl_record!(SearchFilesOptions, ["limit"], [], []);

/// Options for `Workspace.PickFileAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickFileOptions {
    /// Native dialog title.
    pub title: Option<String>,
    /// Allow choosing multiple files.
    pub multiple: Option<bool>,
    /// Allowed file extensions without leading dots (e.g. `{ "json", "txt" }`).
    #[serde(default, deserialize_with = "crate::lenient::opt_seq")]
    pub extensions: Option<Vec<String>>,
}
impl_record!(PickFileOptions, ["title", "multiple", "extensions"], [], []);

/// Options for `Workspace.PickDirectoryAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickDirectoryOptions {
    /// Native dialog title.
    pub title: Option<String>,
}
impl_record!(PickDirectoryOptions, ["title"], [], []);

/// Capabilities declared by a server-managed plugin.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerPluginFeatures {
    /// Runs server-side hooks or tools.
    pub server: bool,
    /// Contributes TUI surfaces.
    pub tui: bool,
    /// Exposes RPC endpoints.
    pub rpc: bool,
    /// Contributes desktop/web GUI plugins.
    pub gui: bool,
}
impl_record!(ServerPluginFeatures, ["server", "tui", "rpc", "gui"], [], []);

/// One server plugin entry returned by `Plugins.ListAsync` or `Plugins.CheckUpdatesAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerPluginInfo {
    /// Plugin identifier.
    pub id: String,
    /// Display label.
    pub label: String,
    /// Origin kind (`builtin`, `package`, `local`, `sdk`, or server-provided kind).
    pub source: String,
    /// Package target specifier to pass to `Plugins.UpdateAsync`, when sourced from a package.
    pub target: Option<String>,
    /// Installed package version, when sourced from a package.
    pub version: Option<String>,
    /// True when a newer package version is available.
    pub outdated: bool,
    /// True while the server is updating this package.
    pub updating: Option<bool>,
    /// Runtime status (`active`, `failed`, or server-provided status).
    pub state: String,
    /// Failure description when `state` is `failed`.
    pub error: Option<String>,
    /// Capabilities declared by the plugin.
    pub features: ServerPluginFeatures,
}
impl_record!(ServerPluginInfo, ["id", "label", "source", "target", "version", "outdated", "updating", "state", "error", "features"], [], []);

/// Options for `Embeds.CreateAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedCreateOptions {
    /// Initial URL (`https://`, loopback `http://127.0.0.1` / `http://localhost`, `about:blank`, or `data:text/html`).
    pub url: Option<String>,
    /// Inline HTML document rendered inside an isolated private context.
    pub html: Option<String>,
    /// Initial title shown before the document sets one.
    pub title: Option<String>,
    /// Initial logical viewport width in points.
    pub width: Option<f64>,
    /// Initial logical viewport height in points.
    pub height: Option<f64>,
    /// Optional background color (semantic token or hex) painted behind the embed surface before first load.
    pub background_color: Option<ColorSpec>,
    /// Optional initial CSS injected into the embed once its document loads.
    pub css: Option<String>,
}
impl_record!(EmbedCreateOptions, ["url", "html", "title", "width", "height", "backgroundColor", "css"], [], []);

/// Current state of an embedded web surface returned by `Embeds.State`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedState {
    /// Embed lifecycle phase.
    pub status: String,
    /// Current document URL.
    pub url: String,
    /// Current document title.
    pub title: String,
    /// Whether a navigation or reload is currently in progress.
    pub loading: bool,
    /// Whether back history navigation is available.
    pub can_go_back: bool,
    /// Whether forward history navigation is available.
    pub can_go_forward: bool,
    /// Last policy refusal or page load error, when present.
    pub error: Option<String>,
}
impl_record!(EmbedState, ["status", "url", "title", "loading", "canGoBack", "canGoForward", "error"], [], []);

/// Optional placement and chrome overrides for `Windows.Open`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowOpenOptions {
    /// Overrides the window title when opening.
    pub title: Option<String>,
    /// Outer X position in logical desktop points.
    pub x: Option<f64>,
    /// Outer Y position in logical desktop points.
    pub y: Option<f64>,
    /// Initial logical content width in points.
    pub width: Option<f64>,
    /// Initial logical content height in points.
    pub height: Option<f64>,
    /// Overrides always-on-top state when opening.
    pub always_on_top: Option<bool>,
    /// Overrides click-through passthrough when opening.
    pub click_through: Option<bool>,
}
impl_record!(WindowOpenOptions, ["title", "x", "y", "width", "height", "alwaysOnTop", "clickThrough"], [], []);

/// Status entry for one contributed window returned by `Windows.List`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    /// Window contribution id.
    pub id: String,
    /// Current window title.
    pub title: String,
    /// Whether the window is currently open.
    pub open: bool,
    /// Whether the window currently holds OS focus.
    pub focused: bool,
}
impl_record!(WindowInfo, ["id", "title", "open", "focused"], [], []);

/// One ordered user or assistant turn returned by `Timeline.Turns`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSummary {
    /// Stable turn identifier.
    pub id: String,
    /// Message id anchoring this turn in the session transcript.
    pub message_id: String,
    /// Whether this turn is a user prompt or an assistant reply.
    pub role: TurnRole,
    /// Plain text summary of the turn.
    pub text: String,
    /// Epoch timestamp in milliseconds, or 0 when unknown.
    pub timestamp: f64,
    /// Number of steps in this turn.
    pub steps: i64,
    /// Whether this turn has finished.
    pub completed: bool,
}
impl_record!(TurnSummary, ["id", "messageId", "role", "text", "timestamp", "steps", "completed"], [], []);

/// Options for `Timeline.ScrollToMessage`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineScrollOptions {
    /// When true, briefly pulse-highlights the target message after scrolling.
    pub highlight: Option<bool>,
}
impl_record!(TimelineScrollOptions, ["highlight"], [], []);

/// Options for `Composer.SetGhostText`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GhostTextOptions {
    /// Visual style for the ghost text. Defaults to `"suggestion"`.
    pub kind: Option<GhostTextKind>,
}
impl_record!(GhostTextOptions, ["kind"], [], []);

/// File line-range attachment passed to `Composer.AttachFile`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerFileAttachmentSpec {
    /// Workspace-relative or absolute file path.
    pub path: String,
    /// Optional 1-based starting line number.
    pub start_line: Option<i64>,
    /// Optional 1-based ending line number.
    pub stop_line: Option<i64>,
    /// Optional comment attached to the file reference.
    pub comment: Option<String>,
    /// Optional short snippet preview shown on the attachment card.
    pub preview: Option<String>,
    /// Origin label (`"file"` or `"review"`).
    pub origin: Option<String>,
}
impl_record!(ComposerFileAttachmentSpec, ["path", "startLine", "stopLine", "comment", "preview", "origin"], [], []);

/// Structured note attachment passed to `Composer.AttachNote`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerNoteAttachmentSpec {
    /// Note comment body sent to the model.
    pub text: String,
    /// Optional short card title.
    pub title: Option<String>,
    /// Optional link target revealed when clicking the card.
    pub href: Option<String>,
    /// Optional origin identifier (defaults to the plugin id).
    pub origin: Option<String>,
}
impl_record!(ComposerNoteAttachmentSpec, ["text", "title", "href", "origin"], [], []);

/// Fields updated by `Composer.UpdateAttachment`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerAttachmentPatch {
    /// Replacement comment text.
    pub comment: Option<String>,
    /// Replacement preview snippet.
    pub preview: Option<String>,
}
impl_record!(ComposerAttachmentPatch, ["comment", "preview"], [], []);

/// An inline draft comment stored on the active session (`Comments.List`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftComment {
    /// Unique draft comment id.
    pub id: String,
    /// Workspace-relative file path.
    pub file: String,
    /// 1-based starting line number.
    pub start_line: i64,
    /// 1-based ending line number.
    pub stop_line: i64,
    /// Draft comment body.
    pub comment: String,
    /// Diff side (`"old"` or `"new"`), when attached to a diff.
    pub side: Option<CommentSide>,
}
impl_record!(DraftComment, ["id", "file", "startLine", "stopLine", "comment", "side"], [], []);

/// Input for `Comments.Add`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftCommentSpec {
    /// Workspace-relative file path.
    pub file: String,
    /// 1-based starting line number.
    pub start_line: i64,
    /// 1-based ending line number.
    pub stop_line: i64,
    /// Draft comment body.
    pub comment: String,
    /// Optional diff side (`"old"` or `"new"`).
    pub side: Option<CommentSide>,
}
impl_record!(DraftCommentSpec, ["file", "startLine", "stopLine", "comment", "side"], [], []);

/// One file entry passed to `Diff.FromFiles`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomDiffFile {
    /// Display file path.
    pub path: String,
    /// Original file text before changes.
    pub before: Option<String>,
    /// Modified file text after changes.
    pub after: Option<String>,
    /// Optional explicit file status; inferred from `before` and `after` when omitted.
    pub status: Option<CustomDiffFileStatus>,
}
impl_record!(CustomDiffFile, ["path", "before", "after", "status"], [], []);

/// The host-resolved OpenCode CLI command and leading arguments (`App.CliCommand`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliCommand {
    /// Executable path or command name.
    pub program: String,
    /// Leading arguments to pass before subcommands.
    #[serde(deserialize_with = "crate::lenient::seq")]
    pub args: Vec<String>,
}
impl_record!(CliCommand, ["program", "args"], [], []);

/// A server's network endpoint without credentials (`Servers.Endpoint`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerEndpointInfo {
    /// The server's key (`local`, `<plugin>:<id>`, or address).
    pub key: String,
    /// The server's base URL (never includes credentials).
    pub url: String,
    /// True when the server runs on this machine and shares its local filesystem.
    pub same_machine: bool,
}
impl_record!(ServerEndpointInfo, ["key", "url", "sameMachine"], [], []);

/// A short-lived device pairing code returned by `Server.PairAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCode {
    /// Single-use pairing code.
    pub code: String,
    /// Lifetime of the code in seconds.
    pub expires_in: i64,
}
impl_record!(PairingCode, ["code", "expiresIn"], [], []);

/// Options for `Workspace.CreateDirAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDirOptions {
    /// Create missing parent directories inside the workspace.
    pub recursive: Option<bool>,
}
impl_record!(CreateDirOptions, ["recursive"], [], []);

/// Options for `Workspace.DeleteFileAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteFileOptions {
    /// Recursively delete a directory and its contents.
    pub recursive: Option<bool>,
}
impl_record!(DeleteFileOptions, ["recursive"], [], []);

/// Options for `Workspace.RenameFileAsync`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameFileOptions {
    /// Allow overwriting an existing file at the destination path.
    pub overwrite: Option<bool>,
}
impl_record!(RenameFileOptions, ["overwrite"], [], []);

/// Options for `Images.Load` and `Images.LoadWorkspace`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageLoadOptions {
    /// Optional maximum width or height in pixels; larger raster images are downscaled off the UI thread.
    pub max_size: Option<i64>,
}
impl_record!(ImageLoadOptions, ["maxSize"], [], []);
