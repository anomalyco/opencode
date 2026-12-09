//! Static property keys, field decoders, and directional encoders for bound contract records (part 3).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::collections::BTreeMap;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal};
use crate::js::record;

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
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_id = self.id.encode_val(ctx);
        let v_server_id = self.server_id.encode_val(ctx);
        let v_directory = self.directory.encode_val(ctx);
        let v_title = self.title.encode_val(ctx);
        let v_parent_id = self.parent_id.map(|v| v.encode_val(ctx));
        let v_project_id = self.project_id.map(|v| v.encode_val(ctx));
        let v_agent = self.agent.map(|v| v.encode_val(ctx));
        let v_variant = self.variant.map(|v| v.encode_val(ctx));
        let v_busy = self.busy.encode_val(ctx);
        let v_version = self.version.encode_val(ctx);
        let v_messages_version = self.messages_version.encode_val(ctx);
        let v_cost = self.cost.encode_val(ctx);
        let v_usage = self.usage.map(|v| v.encode_val(ctx));
        let v_usage_provider_id = self.usage_provider_id.map(|v| v.encode_val(ctx));
        let v_usage_model_id = self.usage_model_id.map(|v| v.encode_val(ctx));
        let v_usage_message_id = self.usage_message_id.map(|v| v.encode_val(ctx));
        let v_window_start = self.window_start.map(|v| v.encode_val(ctx));
        let v_usage_created = self.usage_created.map(|v| v.encode_val(ctx));
        let v_provider_id = self.provider_id.map(|v| v.encode_val(ctx));
        let v_model_id = self.model_id.map(|v| v.encode_val(ctx));
        let v_created = self.created.map(|v| v.encode_val(ctx));
        let v_updated = self.updated.map(|v| v.encode_val(ctx));
        let v_messages = self.messages.map(|v| v.encode_val(ctx));
        let v_last_error_status = self.last_error_status.map(|v| v.encode_val(ctx));
        let v_status = self.status.map(|v| v.encode_val(ctx));
        record(ctx, 25, |out| {
            out.key_val(session::KEY_ID, v_id);
            out.key_val(session::KEY_SERVER_ID, v_server_id);
            out.key_val(session::KEY_DIRECTORY, v_directory);
            out.key_val(session::KEY_TITLE, v_title);
            if let Some(v) = v_parent_id { out.key_val(session::KEY_PARENT_ID, v); }
            if let Some(v) = v_project_id { out.key_val(session::KEY_PROJECT_ID, v); }
            if let Some(v) = v_agent { out.key_val(session::KEY_AGENT, v); }
            if let Some(v) = v_variant { out.key_val(session::KEY_VARIANT, v); }
            out.key_val(session::KEY_BUSY, v_busy);
            out.key_val(session::KEY_VERSION, v_version);
            out.key_val(session::KEY_MESSAGES_VERSION, v_messages_version);
            out.key_val(session::KEY_COST, v_cost);
            if let Some(v) = v_usage { out.key_val(session::KEY_USAGE, v); }
            if let Some(v) = v_usage_provider_id { out.key_val(session::KEY_USAGE_PROVIDER_ID, v); }
            if let Some(v) = v_usage_model_id { out.key_val(session::KEY_USAGE_MODEL_ID, v); }
            if let Some(v) = v_usage_message_id { out.key_val(session::KEY_USAGE_MESSAGE_ID, v); }
            if let Some(v) = v_window_start { out.key_val(session::KEY_WINDOW_START, v); }
            if let Some(v) = v_usage_created { out.key_val(session::KEY_USAGE_CREATED, v); }
            if let Some(v) = v_provider_id { out.key_val(session::KEY_PROVIDER_ID, v); }
            if let Some(v) = v_model_id { out.key_val(session::KEY_MODEL_ID, v); }
            if let Some(v) = v_created { out.key_val(session::KEY_CREATED, v); }
            if let Some(v) = v_updated { out.key_val(session::KEY_UPDATED, v); }
            if let Some(v) = v_messages { out.key_val(session::KEY_MESSAGES, v); }
            if let Some(v) = v_last_error_status { out.key_val(session::KEY_LAST_ERROR_STATUS, v); }
            if let Some(v) = v_status { out.key_val(session::KEY_STATUS, v); }
        })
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
        let v_input = self.input.encode_val(ctx);
        let v_output = self.output.encode_val(ctx);
        let v_reasoning = self.reasoning.encode_val(ctx);
        let v_cache_read = self.cache_read.encode_val(ctx);
        let v_cache_write = self.cache_write.encode_val(ctx);
        record(ctx, 5, |out| {
            out.key_val(session_usage::KEY_INPUT, v_input);
            out.key_val(session_usage::KEY_OUTPUT, v_output);
            out.key_val(session_usage::KEY_REASONING, v_reasoning);
            out.key_val(session_usage::KEY_CACHE_READ, v_cache_read);
            out.key_val(session_usage::KEY_CACHE_WRITE, v_cache_write);
        })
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
        let mut out = BTreeMap::new();
        out.insert(stat_result::KEY_EXISTS.as_str().to_owned(), self.exists.encode_data());
        out.insert(stat_result::KEY_IS_DIR.as_str().to_owned(), self.is_dir.encode_data());
        out.insert(stat_result::KEY_SIZE.as_str().to_owned(), self.size.encode_data());
        out.insert(stat_result::KEY_MODIFIED.as_str().to_owned(), self.modified.encode_data());
        Data::Map(out)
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
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_id = self.id.encode_val(ctx);
        let v_kind = self.kind.encode_val(ctx);
        let v_title = self.title.encode_val(ctx);
        let v_server = self.server.encode_val(ctx);
        let v_directory = self.directory.encode_val(ctx);
        let v_session_id = self.session_id.map(|v| v.encode_val(ctx));
        let v_active = self.active.encode_val(ctx);
        record(ctx, 7, |out| {
            out.key_val(tab_info::KEY_ID, v_id);
            out.key_val(tab_info::KEY_KIND, v_kind);
            out.key_val(tab_info::KEY_TITLE, v_title);
            out.key_val(tab_info::KEY_SERVER, v_server);
            out.key_val(tab_info::KEY_DIRECTORY, v_directory);
            if let Some(v) = v_session_id { out.key_val(tab_info::KEY_SESSION_ID, v); }
            out.key_val(tab_info::KEY_ACTIVE, v_active);
        })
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
        let v_id = self.id.encode_val(ctx);
        let v_name = self.name.encode_val(ctx);
        let v_scheme = self.scheme.encode_val(ctx);
        record(ctx, 3, |out| {
            out.key_val(theme_info::KEY_ID, v_id);
            out.key_val(theme_info::KEY_NAME, v_name);
            out.key_val(theme_info::KEY_SCHEME, v_scheme);
        })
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
        let v_id = self.id.encode_val(ctx);
        let v_message_id = self.message_id.encode_val(ctx);
        let v_role = self.role.encode_val(ctx);
        let v_text = self.text.encode_val(ctx);
        let v_timestamp = self.timestamp.encode_val(ctx);
        let v_steps = self.steps.encode_val(ctx);
        let v_completed = self.completed.encode_val(ctx);
        record(ctx, 7, |out| {
            out.key_val(turn_summary::KEY_ID, v_id);
            out.key_val(turn_summary::KEY_MESSAGE_ID, v_message_id);
            out.key_val(turn_summary::KEY_ROLE, v_role);
            out.key_val(turn_summary::KEY_TEXT, v_text);
            out.key_val(turn_summary::KEY_TIMESTAMP, v_timestamp);
            out.key_val(turn_summary::KEY_STEPS, v_steps);
            out.key_val(turn_summary::KEY_COMPLETED, v_completed);
        })
    }
}

/// Static property keys for `UpdaterState` (zero dynamic key interning).
pub mod updater_state {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PHASE: Key = Key::new("phase");
    pub const KEY_VERSION: Key = Key::new("version");
    pub const KEY_PROGRESS: Key = Key::new("progress");
    pub const KEY_NOTES: Key = Key::new("notes");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeVal for spec::UpdaterState {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_phase = self.phase.encode_val(ctx);
        let v_version = self.version.map(|v| v.encode_val(ctx));
        let v_progress = self.progress.map(|v| v.encode_val(ctx));
        let v_notes = self.notes.map(|v| v.encode_val(ctx));
        let v_error = self.error.map(|v| v.encode_val(ctx));
        record(ctx, 5, |out| {
            out.key_val(updater_state::KEY_PHASE, v_phase);
            if let Some(v) = v_version { out.key_val(updater_state::KEY_VERSION, v); }
            if let Some(v) = v_progress { out.key_val(updater_state::KEY_PROGRESS, v); }
            if let Some(v) = v_notes { out.key_val(updater_state::KEY_NOTES, v); }
            if let Some(v) = v_error { out.key_val(updater_state::KEY_ERROR, v); }
        })
    }
}

impl EncodeData for spec::UpdaterState {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(updater_state::KEY_PHASE.as_str().to_owned(), self.phase.encode_data());
        if let Some(v) = self.version { out.insert(updater_state::KEY_VERSION.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.progress { out.insert(updater_state::KEY_PROGRESS.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.notes { out.insert(updater_state::KEY_NOTES.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.error { out.insert(updater_state::KEY_ERROR.as_str().to_owned(), v.encode_data()); }
        Data::Map(out)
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
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_status = self.status.encode_val(ctx);
        let v_playing = self.playing.encode_val(ctx);
        let v_muted = self.muted.encode_val(ctx);
        let v_loop = self.r#loop.encode_val(ctx);
        let v_volume = self.volume.encode_val(ctx);
        let v_time = self.time.encode_val(ctx);
        let v_duration = self.duration.encode_val(ctx);
        let v_width = self.width.encode_val(ctx);
        let v_height = self.height.encode_val(ctx);
        let v_error = self.error.map(|v| v.encode_val(ctx));
        record(ctx, 10, |out| {
            out.key_val(video_state::KEY_STATUS, v_status);
            out.key_val(video_state::KEY_PLAYING, v_playing);
            out.key_val(video_state::KEY_MUTED, v_muted);
            out.key_val(video_state::KEY_LOOP, v_loop);
            out.key_val(video_state::KEY_VOLUME, v_volume);
            out.key_val(video_state::KEY_TIME, v_time);
            out.key_val(video_state::KEY_DURATION, v_duration);
            out.key_val(video_state::KEY_WIDTH, v_width);
            out.key_val(video_state::KEY_HEIGHT, v_height);
            if let Some(v) = v_error { out.key_val(video_state::KEY_ERROR, v); }
        })
    }
}

/// Static property keys for `WindowInfo` (zero dynamic key interning).
pub mod window_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_OPEN: Key = Key::new("open");
    pub const KEY_FOCUSED: Key = Key::new("focused");
}

impl EncodeVal for spec::WindowInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_id = self.id.encode_val(ctx);
        let v_title = self.title.encode_val(ctx);
        let v_open = self.open.encode_val(ctx);
        let v_focused = self.focused.encode_val(ctx);
        record(ctx, 4, |out| {
            out.key_val(window_info::KEY_ID, v_id);
            out.key_val(window_info::KEY_TITLE, v_title);
            out.key_val(window_info::KEY_OPEN, v_open);
            out.key_val(window_info::KEY_FOCUSED, v_focused);
        })
    }
}

/// Static property keys for `WriteFileResult` (zero dynamic key interning).
pub mod write_file_result {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OK: Key = Key::new("ok");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeData for spec::WriteFileResult {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(write_file_result::KEY_OK.as_str().to_owned(), self.ok.encode_data());
        if let Some(v) = self.error { out.insert(write_file_result::KEY_ERROR.as_str().to_owned(), v.encode_data()); }
        Data::Map(out)
    }
}
