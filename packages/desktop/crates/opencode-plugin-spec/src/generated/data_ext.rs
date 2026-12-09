//! Data the host and plugins pass each other (part 2).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![allow(unused_imports)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::*;
use crate::{ColorSpec, impl_record};

/// One terminal of a session, as its tab lists it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalInfo {
    /// The server's id for it.
    pub id: String,
    /// Its title, as the shell or a rename set it. Empty before the server names it.
    pub title: String,
    /// Its place among the session's terminals, from 1: what a default title says.
    pub number: i64,
    /// Listed only to hold a restored tab until the server lists the session's terminals.
    pub hidden: bool,
}
impl_record!(TerminalInfo, ["id", "title", "number", "hidden"], [], []);

/// How `Workspace.OpenFile` opens a file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenFileOptions {
    /// Opens it in the preview tab, which the next preview replaces, instead of a kept one.
    pub preview: Option<bool>,
    /// The first line to select and scroll into view, from 1.
    pub start_line: Option<i64>,
    /// The last line to select. Defaults to `startLine`.
    pub end_line: Option<i64>,
}
impl_record!(OpenFileOptions, ["preview", "startLine", "endLine"], [], []);

/// The terminal tab `Terminal.OpenAsync` showed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOpened {
    /// The terminal's id; `null | undefined` when the session has none and can't start one.
    pub id: Option<String>,
    /// Where a session's first terminal opens (Settings > Terminal): `side` or `bottom`.
    pub placement: String,
}
impl_record!(TerminalOpened, ["id", "placement"], [], []);

/// A page to open.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserOpenSpec {
    /// The URL, or a local `:port`. Defaults to `about:blank`.
    pub url: String,
    /// The session whose side region gets the page's tab. Defaults to the routed session.
    pub session_id: Option<String>,
    /// Opens the tab without moving the keyboard: focus stays where it is.
    pub background: Option<bool>,
    /// The side-region pane (`side`, `split`, or `bottom`) to open the page's tab in.
    pub pane: Option<String>,
}
impl_record!(BrowserOpenSpec, ["url", "sessionId", "background", "pane"], [], []);

/// Where to show a page's tab.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserShowOptions {
    /// The session whose side region shows it. Defaults to the routed session.
    pub session_id: Option<String>,
    /// Selects the tab without moving the keyboard.
    pub background: Option<bool>,
}
impl_record!(BrowserShowOptions, ["sessionId", "background"], [], []);

/// One page of a session, as its tab lists it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserTabInfo {
    /// The host's id for it.
    pub id: String,
    /// Its address; empty for a blank page.
    pub url: String,
    /// Its title; empty before the page names itself.
    pub title: String,
    /// The page exists. A stored tab the engine never opened in this run is listed, not open.
    pub open: bool,
}
impl_record!(BrowserTabInfo, ["id", "url", "title", "open"], [], []);

/// Where the browser engine stands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserEngine {
    /// Its state.
    pub state: BrowserEngineState,
    /// Why it failed, for `failed`.
    pub message: Option<String>,
    /// The engine that runs (or last ran) keeps a page's downloads for `BrowserTab.Files`; false before one has run, and for an engine from before downloads.
    pub downloads: bool,
    /// The engine that runs (or last ran) confines frame and sub-resource requests to the page's URL policy; false before one has run, and for an engine from before URL policy.
    pub policy: bool,
}
impl_record!(BrowserEngine, ["state", "message", "downloads", "policy"], [], []);

/// An element the user picked in a page with the element picker.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserPick {
    /// The page.
    pub tab_id: String,
    /// The element's `@eN` reference.
    pub r#ref: String,
    /// A CSS selector for it.
    pub selector: String,
}
impl_record!(BrowserPick, ["tabId", "ref", "selector"], [], []);

/// Where the app updater stands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterState {
    /// The phase.
    pub phase: UpdaterPhase,
    /// The available version.
    pub version: Option<String>,
    /// Download progress, 0 to 1.
    pub progress: Option<f64>,
    /// The release notes, as Markdown.
    pub notes: Option<String>,
    /// Why it failed.
    pub error: Option<String>,
}
impl_record!(UpdaterState, ["phase", "version", "progress", "notes", "error"], [], []);

/// A QR code's module matrix.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrCode {
    /// Modules per side.
    pub size: i64,
    /// `size * size` modules, row by row: true is dark.
    #[serde(deserialize_with = "crate::lenient::seq")]
    pub modules: Vec<bool>,
    /// Its dark modules inside a 4-module quiet zone, as an icon `ui.icon` draws crisp at any size in its color.
    pub icon: String,
}
impl_record!(QrCode, ["size", "modules", "icon"], [], []);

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
}
impl_record!(McpCallContext, ["sessionId", "directory"], [], []);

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
}
impl_record!(ServerEventOptions, ["server"], [], []);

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
