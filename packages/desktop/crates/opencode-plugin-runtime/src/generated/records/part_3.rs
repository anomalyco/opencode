//! Static property keys, field decoders, and directional encoders for bound contract records (part 3).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal, data_from_pairs, val_from_pairs};

/// Static property keys for `ServerPluginFeatures` (zero dynamic key interning).
pub mod server_plugin_features {
    use rune_psychoscript::bridge::Key;
    pub const KEY_SERVER: Key = Key::new("server");
    pub const KEY_TUI: Key = Key::new("tui");
    pub const KEY_RPC: Key = Key::new("rpc");
    pub const KEY_GUI: Key = Key::new("gui");
}

impl EncodeData for spec::ServerPluginFeatures {
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (server_plugin_features::KEY_SERVER.as_str(), Some(self.server.encode_data())),
            (server_plugin_features::KEY_TUI.as_str(), Some(self.tui.encode_data())),
            (server_plugin_features::KEY_RPC.as_str(), Some(self.rpc.encode_data())),
            (server_plugin_features::KEY_GUI.as_str(), Some(self.gui.encode_data())),
        ])
    }
}

/// Static property keys for `ServerPluginInfo` (zero dynamic key interning).
pub mod server_plugin_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_LABEL: Key = Key::new("label");
    pub const KEY_SOURCE: Key = Key::new("source");
    pub const KEY_TARGET: Key = Key::new("target");
    pub const KEY_VERSION: Key = Key::new("version");
    pub const KEY_OUTDATED: Key = Key::new("outdated");
    pub const KEY_UPDATING: Key = Key::new("updating");
    pub const KEY_STATE: Key = Key::new("state");
    pub const KEY_ERROR: Key = Key::new("error");
    pub const KEY_FEATURES: Key = Key::new("features");
}

impl EncodeData for spec::ServerPluginInfo {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (server_plugin_info::KEY_ID.as_str(), Some(self.id.encode_data())),
            (server_plugin_info::KEY_LABEL.as_str(), Some(self.label.encode_data())),
            (server_plugin_info::KEY_SOURCE.as_str(), Some(self.source.encode_data())),
            (server_plugin_info::KEY_TARGET.as_str(), match self.target { Some(v) => Some(v.encode_data()), None => None }),
            (server_plugin_info::KEY_VERSION.as_str(), match self.version { Some(v) => Some(v.encode_data()), None => None }),
            (server_plugin_info::KEY_OUTDATED.as_str(), Some(self.outdated.encode_data())),
            (server_plugin_info::KEY_UPDATING.as_str(), match self.updating { Some(v) => Some(v.encode_data()), None => None }),
            (server_plugin_info::KEY_STATE.as_str(), Some(self.state.encode_data())),
            (server_plugin_info::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
            (server_plugin_info::KEY_FEATURES.as_str(), Some(self.features.encode_data())),
        ])
    }
}

/// Static property keys for `ServerResponse` (zero dynamic key interning).
pub mod server_response {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OK: Key = Key::new("ok");
    pub const KEY_STATUS: Key = Key::new("status");
    pub const KEY_JSON: Key = Key::new("json");
    pub const KEY_TEXT: Key = Key::new("text");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeData for spec::ServerResponse {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (server_response::KEY_OK.as_str(), Some(self.ok.encode_data())),
            (server_response::KEY_STATUS.as_str(), Some(self.status.encode_data())),
            (server_response::KEY_JSON.as_str(), match self.json { Some(v) => Some(v.encode_data()), None => None }),
            (server_response::KEY_TEXT.as_str(), Some(self.text.encode_data())),
            (server_response::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
        ])
    }
}

/// Static property keys for `Session` (zero dynamic key interning).
pub mod session {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_SERVER_ID: Key = Key::new("serverId");
    pub const KEY_DIRECTORY: Key = Key::new("directory");
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_PARENT_ID: Key = Key::new("parentId");
    pub const KEY_PROJECT_ID: Key = Key::new("projectId");
    pub const KEY_AGENT: Key = Key::new("agent");
    pub const KEY_VARIANT: Key = Key::new("variant");
    pub const KEY_BUSY: Key = Key::new("busy");
    pub const KEY_VERSION: Key = Key::new("version");
    pub const KEY_MESSAGES_VERSION: Key = Key::new("messagesVersion");
    pub const KEY_COST: Key = Key::new("cost");
    pub const KEY_USAGE: Key = Key::new("usage");
    pub const KEY_USAGE_PROVIDER_ID: Key = Key::new("usageProviderId");
    pub const KEY_USAGE_MODEL_ID: Key = Key::new("usageModelId");
    pub const KEY_USAGE_MESSAGE_ID: Key = Key::new("usageMessageId");
    pub const KEY_WINDOW_START: Key = Key::new("windowStart");
    pub const KEY_USAGE_CREATED: Key = Key::new("usageCreated");
    pub const KEY_PROVIDER_ID: Key = Key::new("providerId");
    pub const KEY_MODEL_ID: Key = Key::new("modelId");
    pub const KEY_CREATED: Key = Key::new("created");
    pub const KEY_UPDATED: Key = Key::new("updated");
    pub const KEY_MESSAGES: Key = Key::new("messages");
    pub const KEY_LAST_ERROR_STATUS: Key = Key::new("lastErrorStatus");
    pub const KEY_STATUS: Key = Key::new("status");
}

impl EncodeVal for spec::Session {
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (session::KEY_ID, Some(self.id.encode_val(ctx))),
            (session::KEY_SERVER_ID, Some(self.server_id.encode_val(ctx))),
            (session::KEY_DIRECTORY, Some(self.directory.encode_val(ctx))),
            (session::KEY_TITLE, Some(self.title.encode_val(ctx))),
            (session::KEY_PARENT_ID, match self.parent_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_PROJECT_ID, match self.project_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_AGENT, match self.agent { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_VARIANT, match self.variant { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_BUSY, Some(self.busy.encode_val(ctx))),
            (session::KEY_VERSION, Some(self.version.encode_val(ctx))),
            (session::KEY_MESSAGES_VERSION, Some(self.messages_version.encode_val(ctx))),
            (session::KEY_COST, Some(self.cost.encode_val(ctx))),
            (session::KEY_USAGE, match self.usage { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_USAGE_PROVIDER_ID, match self.usage_provider_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_USAGE_MODEL_ID, match self.usage_model_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_USAGE_MESSAGE_ID, match self.usage_message_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_WINDOW_START, match self.window_start { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_USAGE_CREATED, match self.usage_created { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_PROVIDER_ID, match self.provider_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_MODEL_ID, match self.model_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_CREATED, match self.created { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_UPDATED, match self.updated { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_MESSAGES, match self.messages { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_LAST_ERROR_STATUS, match self.last_error_status { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (session::KEY_STATUS, match self.status { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `SessionUsage` (zero dynamic key interning).
pub mod session_usage {
    use rune_psychoscript::bridge::Key;
    pub const KEY_INPUT: Key = Key::new("input");
    pub const KEY_OUTPUT: Key = Key::new("output");
    pub const KEY_REASONING: Key = Key::new("reasoning");
    pub const KEY_CACHE_READ: Key = Key::new("cacheRead");
    pub const KEY_CACHE_WRITE: Key = Key::new("cacheWrite");
}

impl EncodeVal for spec::SessionUsage {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (session_usage::KEY_INPUT, Some(self.input.encode_val(ctx))),
            (session_usage::KEY_OUTPUT, Some(self.output.encode_val(ctx))),
            (session_usage::KEY_REASONING, Some(self.reasoning.encode_val(ctx))),
            (session_usage::KEY_CACHE_READ, Some(self.cache_read.encode_val(ctx))),
            (session_usage::KEY_CACHE_WRITE, Some(self.cache_write.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `StatResult` (zero dynamic key interning).
pub mod stat_result {
    use rune_psychoscript::bridge::Key;
    pub const KEY_EXISTS: Key = Key::new("exists");
    pub const KEY_IS_DIR: Key = Key::new("isDir");
    pub const KEY_SIZE: Key = Key::new("size");
    pub const KEY_MODIFIED: Key = Key::new("modified");
}

impl EncodeData for spec::StatResult {
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (stat_result::KEY_EXISTS.as_str(), Some(self.exists.encode_data())),
            (stat_result::KEY_IS_DIR.as_str(), Some(self.is_dir.encode_data())),
            (stat_result::KEY_SIZE.as_str(), Some(self.size.encode_data())),
            (stat_result::KEY_MODIFIED.as_str(), Some(self.modified.encode_data())),
        ])
    }
}

/// Static property keys for `TabInfo` (zero dynamic key interning).
pub mod tab_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_KIND: Key = Key::new("kind");
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_SERVER: Key = Key::new("server");
    pub const KEY_DIRECTORY: Key = Key::new("directory");
    pub const KEY_SESSION_ID: Key = Key::new("sessionId");
    pub const KEY_ACTIVE: Key = Key::new("active");
}

impl EncodeVal for spec::TabInfo {
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (tab_info::KEY_ID, Some(self.id.encode_val(ctx))),
            (tab_info::KEY_KIND, Some(self.kind.encode_val(ctx))),
            (tab_info::KEY_TITLE, Some(self.title.encode_val(ctx))),
            (tab_info::KEY_SERVER, Some(self.server.encode_val(ctx))),
            (tab_info::KEY_DIRECTORY, Some(self.directory.encode_val(ctx))),
            (tab_info::KEY_SESSION_ID, match self.session_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (tab_info::KEY_ACTIVE, Some(self.active.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `TerminalInfo` (zero dynamic key interning).
pub mod terminal_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_NUMBER: Key = Key::new("number");
    pub const KEY_HIDDEN: Key = Key::new("hidden");
}

impl EncodeVal for spec::TerminalInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (terminal_info::KEY_ID, Some(self.id.encode_val(ctx))),
            (terminal_info::KEY_TITLE, Some(self.title.encode_val(ctx))),
            (terminal_info::KEY_NUMBER, Some(self.number.encode_val(ctx))),
            (terminal_info::KEY_HIDDEN, Some(self.hidden.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `TerminalOpened` (zero dynamic key interning).
pub mod terminal_opened {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_PLACEMENT: Key = Key::new("placement");
}

impl EncodeData for spec::TerminalOpened {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (terminal_opened::KEY_ID.as_str(), match self.id { Some(v) => Some(v.encode_data()), None => None }),
            (terminal_opened::KEY_PLACEMENT.as_str(), Some(self.placement.encode_data())),
        ])
    }
}

/// Static property keys for `ThemeInfo` (zero dynamic key interning).
pub mod theme_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_SCHEME: Key = Key::new("scheme");
}

impl EncodeVal for spec::ThemeInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (theme_info::KEY_ID, Some(self.id.encode_val(ctx))),
            (theme_info::KEY_NAME, Some(self.name.encode_val(ctx))),
            (theme_info::KEY_SCHEME, Some(self.scheme.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `ToastAction` (zero dynamic key interning).
pub mod toast_action {
    use rune_psychoscript::bridge::Key;
    pub const KEY_LABEL: Key = Key::new("label");
    pub const KEY_REVEAL_PATH: Key = Key::new("revealPath");
    pub const KEY_OPEN_URL: Key = Key::new("openUrl");
    pub const KEY_RUN: Key = Key::new("run");
    pub const KEY_VARIANT: Key = Key::new("variant");
}

/// Static property keys for `ToastSpec` (zero dynamic key interning).
pub mod toast_spec {
    use rune_psychoscript::bridge::Key;
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_DESCRIPTION: Key = Key::new("description");
    pub const KEY_VARIANT: Key = Key::new("variant");
    pub const KEY_ICON: Key = Key::new("icon");
    pub const KEY_DURATION: Key = Key::new("duration");
    pub const KEY_PERSISTENT: Key = Key::new("persistent");
    pub const KEY_ACTIONS: Key = Key::new("actions");
}

/// Static property keys for `TurnSummary` (zero dynamic key interning).
pub mod turn_summary {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_MESSAGE_ID: Key = Key::new("messageId");
    pub const KEY_ROLE: Key = Key::new("role");
    pub const KEY_TEXT: Key = Key::new("text");
    pub const KEY_TIMESTAMP: Key = Key::new("timestamp");
    pub const KEY_STEPS: Key = Key::new("steps");
    pub const KEY_COMPLETED: Key = Key::new("completed");
}

impl EncodeVal for spec::TurnSummary {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (turn_summary::KEY_ID, Some(self.id.encode_val(ctx))),
            (turn_summary::KEY_MESSAGE_ID, Some(self.message_id.encode_val(ctx))),
            (turn_summary::KEY_ROLE, Some(self.role.encode_val(ctx))),
            (turn_summary::KEY_TEXT, Some(self.text.encode_val(ctx))),
            (turn_summary::KEY_TIMESTAMP, Some(self.timestamp.encode_val(ctx))),
            (turn_summary::KEY_STEPS, Some(self.steps.encode_val(ctx))),
            (turn_summary::KEY_COMPLETED, Some(self.completed.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `UpdaterState` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod updater_state {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PHASE: Key = Key::new("phase");
    pub const KEY_VERSION: Key = Key::new("version");
    pub const KEY_PROGRESS: Key = Key::new("progress");
    pub const KEY_NOTES: Key = Key::new("notes");
    pub const KEY_ERROR: Key = Key::new("error");
    pub const KEY_STAGE: Key = Key::new("stage");
    pub const KEY_BYTES_DOWNLOADED: Key = Key::new("bytesDownloaded");
    pub const KEY_TOTAL_BYTES: Key = Key::new("totalBytes");
    pub const KEY_STAGING_VERSION: Key = Key::new("stagingVersion");
    pub const KEY_SUPPORTS_INSTALL_ON_QUIT: Key = Key::new("supportsInstallOnQuit");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeVal for spec::UpdaterState {
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (updater_state::KEY_PHASE, Some(self.phase.encode_val(ctx))),
            (updater_state::KEY_VERSION, match self.version { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (updater_state::KEY_PROGRESS, match self.progress { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (updater_state::KEY_NOTES, match self.notes { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (updater_state::KEY_ERROR, match self.error { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (updater_state::KEY_STAGE, match self.stage { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (updater_state::KEY_BYTES_DOWNLOADED, match self.bytes_downloaded { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (updater_state::KEY_TOTAL_BYTES, match self.total_bytes { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (updater_state::KEY_STAGING_VERSION, match self.staging_version { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (updater_state::KEY_SUPPORTS_INSTALL_ON_QUIT, Some(self.supports_install_on_quit.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::UpdaterState {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (updater_state::KEY_PHASE.as_str(), Some(self.phase.encode_data())),
            (updater_state::KEY_VERSION.as_str(), match self.version { Some(v) => Some(v.encode_data()), None => None }),
            (updater_state::KEY_PROGRESS.as_str(), match self.progress { Some(v) => Some(v.encode_data()), None => None }),
            (updater_state::KEY_NOTES.as_str(), match self.notes { Some(v) => Some(v.encode_data()), None => None }),
            (updater_state::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
            (updater_state::KEY_STAGE.as_str(), match self.stage { Some(v) => Some(v.encode_data()), None => None }),
            (updater_state::KEY_BYTES_DOWNLOADED.as_str(), match self.bytes_downloaded { Some(v) => Some(v.encode_data()), None => None }),
            (updater_state::KEY_TOTAL_BYTES.as_str(), match self.total_bytes { Some(v) => Some(v.encode_data()), None => None }),
            (updater_state::KEY_STAGING_VERSION.as_str(), match self.staging_version { Some(v) => Some(v.encode_data()), None => None }),
            (updater_state::KEY_SUPPORTS_INSTALL_ON_QUIT.as_str(), Some(self.supports_install_on_quit.encode_data())),
        ])
    }
}

/// Static property keys for `VideoOpenOptions` (zero dynamic key interning).
pub mod video_open_options {
    use opencode_plugin_spec as spec;
    use rune_psychoscript::bridge::{HostCtx, Key, Val};
    use rune_psychoscript::{JsError, JsResult};
    pub const KEY_PLAYING: Key = Key::new("playing");
    pub const KEY_MUTED: Key = Key::new("muted");
    pub const KEY_LOOP: Key = Key::new("loop");
    pub const KEY_VOLUME: Key = Key::new("volume");

    /// Reads `VideoOpenOptions` directly from a JS object using static keys.
    #[allow(clippy::field_reassign_with_default)]
    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::VideoOpenOptions> {
        if !ctx.is_object(obj) {
            return Err(JsError::runtime("VideoOpenOptions: expected object"));
        }
        let mut out = spec::VideoOpenOptions::default();
        out.playing = ctx.obj_get(obj, KEY_PLAYING).and_then(Val::as_bool);
        out.muted = ctx.obj_get(obj, KEY_MUTED).and_then(Val::as_bool);
        out.r#loop = ctx.obj_get(obj, KEY_LOOP).and_then(Val::as_bool);
        out.volume = ctx.obj_get_f64(obj, KEY_VOLUME);
        Ok(out)
    }
}

/// Static property keys for `VideoState` (zero dynamic key interning).
pub mod video_state {
    use rune_psychoscript::bridge::Key;
    pub const KEY_STATUS: Key = Key::new("status");
    pub const KEY_PLAYING: Key = Key::new("playing");
    pub const KEY_MUTED: Key = Key::new("muted");
    pub const KEY_LOOP: Key = Key::new("loop");
    pub const KEY_VOLUME: Key = Key::new("volume");
    pub const KEY_TIME: Key = Key::new("time");
    pub const KEY_DURATION: Key = Key::new("duration");
    pub const KEY_WIDTH: Key = Key::new("width");
    pub const KEY_HEIGHT: Key = Key::new("height");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeVal for spec::VideoState {
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (video_state::KEY_STATUS, Some(self.status.encode_val(ctx))),
            (video_state::KEY_PLAYING, Some(self.playing.encode_val(ctx))),
            (video_state::KEY_MUTED, Some(self.muted.encode_val(ctx))),
            (video_state::KEY_LOOP, Some(self.r#loop.encode_val(ctx))),
            (video_state::KEY_VOLUME, Some(self.volume.encode_val(ctx))),
            (video_state::KEY_TIME, Some(self.time.encode_val(ctx))),
            (video_state::KEY_DURATION, Some(self.duration.encode_val(ctx))),
            (video_state::KEY_WIDTH, Some(self.width.encode_val(ctx))),
            (video_state::KEY_HEIGHT, Some(self.height.encode_val(ctx))),
            (video_state::KEY_ERROR, match self.error { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
    }
}
