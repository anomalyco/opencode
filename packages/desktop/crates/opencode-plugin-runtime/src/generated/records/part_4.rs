//! Static property keys, field decoders, and directional encoders for bound contract records (part 4).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::collections::BTreeMap;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal};
use crate::js::record;

/// Static property keys for `TerminalOpened` (zero dynamic key interning).
pub mod terminal_opened {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_PLACEMENT: Key = Key::new("placement");
}

impl EncodeData for spec::TerminalOpened {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        if let Some(v) = self.id { out.insert(terminal_opened::KEY_ID.as_str().to_owned(), v.encode_data()); }
        out.insert(terminal_opened::KEY_PLACEMENT.as_str().to_owned(), self.placement.encode_data());
        Data::Map(out)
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
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_phase = self.phase.encode_val(ctx);
        let v_version = self.version.map(|v| v.encode_val(ctx));
        let v_progress = self.progress.map(|v| v.encode_val(ctx));
        let v_notes = self.notes.map(|v| v.encode_val(ctx));
        let v_error = self.error.map(|v| v.encode_val(ctx));
        let v_stage = self.stage.map(|v| v.encode_val(ctx));
        let v_bytes_downloaded = self.bytes_downloaded.map(|v| v.encode_val(ctx));
        let v_total_bytes = self.total_bytes.map(|v| v.encode_val(ctx));
        let v_staging_version = self.staging_version.map(|v| v.encode_val(ctx));
        let v_supports_install_on_quit = self.supports_install_on_quit.encode_val(ctx);
        record(ctx, 10, |out| {
            out.key_val(updater_state::KEY_PHASE, v_phase);
            if let Some(v) = v_version { out.key_val(updater_state::KEY_VERSION, v); }
            if let Some(v) = v_progress { out.key_val(updater_state::KEY_PROGRESS, v); }
            if let Some(v) = v_notes { out.key_val(updater_state::KEY_NOTES, v); }
            if let Some(v) = v_error { out.key_val(updater_state::KEY_ERROR, v); }
            if let Some(v) = v_stage { out.key_val(updater_state::KEY_STAGE, v); }
            if let Some(v) = v_bytes_downloaded { out.key_val(updater_state::KEY_BYTES_DOWNLOADED, v); }
            if let Some(v) = v_total_bytes { out.key_val(updater_state::KEY_TOTAL_BYTES, v); }
            if let Some(v) = v_staging_version { out.key_val(updater_state::KEY_STAGING_VERSION, v); }
            out.key_val(updater_state::KEY_SUPPORTS_INSTALL_ON_QUIT, v_supports_install_on_quit);
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::UpdaterState {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(updater_state::KEY_PHASE.as_str().to_owned(), self.phase.encode_data());
        if let Some(v) = self.version { out.insert(updater_state::KEY_VERSION.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.progress { out.insert(updater_state::KEY_PROGRESS.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.notes { out.insert(updater_state::KEY_NOTES.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.error { out.insert(updater_state::KEY_ERROR.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.stage { out.insert(updater_state::KEY_STAGE.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.bytes_downloaded { out.insert(updater_state::KEY_BYTES_DOWNLOADED.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.total_bytes { out.insert(updater_state::KEY_TOTAL_BYTES.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.staging_version { out.insert(updater_state::KEY_STAGING_VERSION.as_str().to_owned(), v.encode_data()); }
        out.insert(updater_state::KEY_SUPPORTS_INSTALL_ON_QUIT.as_str().to_owned(), self.supports_install_on_quit.encode_data());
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
    pub const KEY_RATE: Key = Key::new("rate");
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
        let v_rate = self.rate.encode_val(ctx);
        let v_time = self.time.encode_val(ctx);
        let v_duration = self.duration.encode_val(ctx);
        let v_width = self.width.encode_val(ctx);
        let v_height = self.height.encode_val(ctx);
        let v_error = self.error.map(|v| v.encode_val(ctx));
        record(ctx, 11, |out| {
            out.key_val(video_state::KEY_STATUS, v_status);
            out.key_val(video_state::KEY_PLAYING, v_playing);
            out.key_val(video_state::KEY_MUTED, v_muted);
            out.key_val(video_state::KEY_LOOP, v_loop);
            out.key_val(video_state::KEY_VOLUME, v_volume);
            out.key_val(video_state::KEY_RATE, v_rate);
            out.key_val(video_state::KEY_TIME, v_time);
            out.key_val(video_state::KEY_DURATION, v_duration);
            out.key_val(video_state::KEY_WIDTH, v_width);
            out.key_val(video_state::KEY_HEIGHT, v_height);
            if let Some(v) = v_error { out.key_val(video_state::KEY_ERROR, v); }
        })
    }
}

/// Static property keys for `WindowBounds` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod window_bounds {
    use rune_psychoscript::bridge::Key;
    pub const KEY_X: Key = Key::new("x");
    pub const KEY_Y: Key = Key::new("y");
    pub const KEY_WIDTH: Key = Key::new("width");
    pub const KEY_HEIGHT: Key = Key::new("height");
    pub const KEY_SCALE: Key = Key::new("scale");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeVal for spec::WindowBounds {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_x = self.x.encode_val(ctx);
        let v_y = self.y.encode_val(ctx);
        let v_width = self.width.encode_val(ctx);
        let v_height = self.height.encode_val(ctx);
        let v_scale = self.scale.encode_val(ctx);
        record(ctx, 5, |out| {
            out.key_val(window_bounds::KEY_X, v_x);
            out.key_val(window_bounds::KEY_Y, v_y);
            out.key_val(window_bounds::KEY_WIDTH, v_width);
            out.key_val(window_bounds::KEY_HEIGHT, v_height);
            out.key_val(window_bounds::KEY_SCALE, v_scale);
        })
    }
}

/// Static property keys for `WindowInfo` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod window_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_OPEN: Key = Key::new("open");
    pub const KEY_FOCUSED: Key = Key::new("focused");
}

#[cfg(not(target_arch = "wasm32"))]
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
