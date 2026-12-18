//! Static property keys, field decoders, and directional encoders for bound contract records (part 1).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::collections::BTreeMap;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal};
use crate::js::record;

/// Static property keys for `AudioInputDevice` (zero dynamic key interning).
pub mod audio_input_device {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_IS_DEFAULT: Key = Key::new("isDefault");
}

impl EncodeData for spec::AudioInputDevice {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(audio_input_device::KEY_ID.as_str().to_owned(), self.id.encode_data());
        out.insert(audio_input_device::KEY_NAME.as_str().to_owned(), self.name.encode_data());
        out.insert(audio_input_device::KEY_IS_DEFAULT.as_str().to_owned(), self.is_default.encode_data());
        Data::Map(out)
    }
}

/// Static property keys for `AudioPlayOptions` (zero dynamic key interning).
pub mod audio_play_options {
    use opencode_plugin_spec as spec;
    use rune_psychoscript::bridge::{HostCtx, Key, Val};
    use rune_psychoscript::{JsError, JsResult};
    pub const KEY_VOLUME: Key = Key::new("volume");

    /// Reads `AudioPlayOptions` directly from a JS object using static keys.
    #[allow(clippy::field_reassign_with_default)]
    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::AudioPlayOptions> {
        if !ctx.is_object(obj) {
            return Err(JsError::runtime("AudioPlayOptions: expected object"));
        }
        let mut out = spec::AudioPlayOptions::default();
        out.volume = ctx.obj_get_f64(obj, KEY_VOLUME);
        Ok(out)
    }
}

/// Static property keys for `AudioSpeakOptions` (zero dynamic key interning).
pub mod audio_speak_options {
    use opencode_plugin_spec as spec;
    use rune_psychoscript::bridge::{HostCtx, Key, Val};
    use rune_psychoscript::{JsError, JsResult};
    pub const KEY_VOICE: Key = Key::new("voice");
    pub const KEY_RATE: Key = Key::new("rate");

    /// Reads `AudioSpeakOptions` directly from a JS object using static keys.
    #[allow(clippy::field_reassign_with_default)]
    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::AudioSpeakOptions> {
        if !ctx.is_object(obj) {
            return Err(JsError::runtime("AudioSpeakOptions: expected object"));
        }
        let mut out = spec::AudioSpeakOptions::default();
        out.voice = ctx.obj_get(obj, KEY_VOICE).and_then(|v| ctx.as_str(v));
        out.rate = ctx.obj_get_f64(obj, KEY_RATE);
        Ok(out)
    }
}

/// Static property keys for `AudioVoice` (zero dynamic key interning).
pub mod audio_voice {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_LOCALE: Key = Key::new("locale");
}

impl EncodeData for spec::AudioVoice {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(audio_voice::KEY_ID.as_str().to_owned(), self.id.encode_data());
        out.insert(audio_voice::KEY_NAME.as_str().to_owned(), self.name.encode_data());
        out.insert(audio_voice::KEY_LOCALE.as_str().to_owned(), self.locale.encode_data());
        Data::Map(out)
    }
}

/// Static property keys for `BasicAuth` (zero dynamic key interning).
pub mod basic_auth {
    use rune_psychoscript::bridge::Key;
    pub const KEY_USER: Key = Key::new("user");
    pub const KEY_PASSWORD: Key = Key::new("password");
}

/// Static property keys for `BrowserTabInfo` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod browser_tab_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_URL: Key = Key::new("url");
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_OPEN: Key = Key::new("open");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeVal for spec::BrowserTabInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_id = self.id.encode_val(ctx);
        let v_url = self.url.encode_val(ctx);
        let v_title = self.title.encode_val(ctx);
        let v_open = self.open.encode_val(ctx);
        record(ctx, 4, |out| {
            out.key_val(browser_tab_info::KEY_ID, v_id);
            out.key_val(browser_tab_info::KEY_URL, v_url);
            out.key_val(browser_tab_info::KEY_TITLE, v_title);
            out.key_val(browser_tab_info::KEY_OPEN, v_open);
        })
    }
}

/// Static property keys for `CliCommand` (zero dynamic key interning).
pub mod cli_command {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PROGRAM: Key = Key::new("program");
    pub const KEY_ARGS: Key = Key::new("args");
}

impl EncodeVal for spec::CliCommand {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_program = self.program.encode_val(ctx);
        let v_args = self.args.encode_val(ctx);
        record(ctx, 2, |out| {
            out.key_val(cli_command::KEY_PROGRAM, v_program);
            out.key_val(cli_command::KEY_ARGS, v_args);
        })
    }
}

/// Static property keys for `ComposerModel` (zero dynamic key interning).
pub mod composer_model {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PROVIDER_ID: Key = Key::new("providerId");
    pub const KEY_MODEL_ID: Key = Key::new("modelId");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_VARIANT: Key = Key::new("variant");
}

impl EncodeVal for spec::ComposerModel {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_provider_id = self.provider_id.encode_val(ctx);
        let v_model_id = self.model_id.encode_val(ctx);
        let v_name = self.name.encode_val(ctx);
        let v_variant = self.variant.map(|v| v.encode_val(ctx));
        record(ctx, 4, |out| {
            out.key_val(composer_model::KEY_PROVIDER_ID, v_provider_id);
            out.key_val(composer_model::KEY_MODEL_ID, v_model_id);
            out.key_val(composer_model::KEY_NAME, v_name);
            if let Some(v) = v_variant { out.key_val(composer_model::KEY_VARIANT, v); }
        })
    }
}

/// Static property keys for `ConsoleEvalResult` (zero dynamic key interning).
pub mod console_eval_result {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OK: Key = Key::new("ok");
    pub const KEY_VALUE: Key = Key::new("value");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeVal for spec::ConsoleEvalResult {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_ok = self.ok.encode_val(ctx);
        let v_value = self.value.map(|v| v.encode_val(ctx));
        let v_error = self.error.map(|v| v.encode_val(ctx));
        record(ctx, 3, |out| {
            out.key_val(console_eval_result::KEY_OK, v_ok);
            if let Some(v) = v_value { out.key_val(console_eval_result::KEY_VALUE, v); }
            if let Some(v) = v_error { out.key_val(console_eval_result::KEY_ERROR, v); }
        })
    }
}

/// Static property keys for `ConsoleLine` (zero dynamic key interning).
pub mod console_line {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PLUGIN: Key = Key::new("plugin");
    pub const KEY_LEVEL: Key = Key::new("level");
    pub const KEY_MESSAGE: Key = Key::new("message");
    pub const KEY_FILE: Key = Key::new("file");
    pub const KEY_LINE: Key = Key::new("line");
    pub const KEY_HREF: Key = Key::new("href");
    pub const KEY_COUNT: Key = Key::new("count");
}

impl EncodeVal for spec::ConsoleLine {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_plugin = self.plugin.encode_val(ctx);
        let v_level = self.level.encode_val(ctx);
        let v_message = self.message.encode_val(ctx);
        let v_file = self.file.map(|v| v.encode_val(ctx));
        let v_line = self.line.map(|v| v.encode_val(ctx));
        let v_href = self.href.map(|v| v.encode_val(ctx));
        let v_count = self.count.encode_val(ctx);
        record(ctx, 7, |out| {
            out.key_val(console_line::KEY_PLUGIN, v_plugin);
            out.key_val(console_line::KEY_LEVEL, v_level);
            out.key_val(console_line::KEY_MESSAGE, v_message);
            if let Some(v) = v_file { out.key_val(console_line::KEY_FILE, v); }
            if let Some(v) = v_line { out.key_val(console_line::KEY_LINE, v); }
            if let Some(v) = v_href { out.key_val(console_line::KEY_HREF, v); }
            out.key_val(console_line::KEY_COUNT, v_count);
        })
    }
}

/// Static property keys for `CreateDirOptions` (zero dynamic key interning).
pub mod create_dir_options {
    use opencode_plugin_spec as spec;
    use rune_psychoscript::bridge::{HostCtx, Key, Val};
    use rune_psychoscript::{JsError, JsResult};
    pub const KEY_RECURSIVE: Key = Key::new("recursive");

    /// Reads `CreateDirOptions` directly from a JS object using static keys.
    #[allow(clippy::field_reassign_with_default)]
    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::CreateDirOptions> {
        if !ctx.is_object(obj) {
            return Err(JsError::runtime("CreateDirOptions: expected object"));
        }
        let mut out = spec::CreateDirOptions::default();
        out.recursive = ctx.obj_get(obj, KEY_RECURSIVE).and_then(Val::as_bool);
        Ok(out)
    }
}

/// Static property keys for `DeleteFileOptions` (zero dynamic key interning).
pub mod delete_file_options {
    use opencode_plugin_spec as spec;
    use rune_psychoscript::bridge::{HostCtx, Key, Val};
    use rune_psychoscript::{JsError, JsResult};
    pub const KEY_RECURSIVE: Key = Key::new("recursive");

    /// Reads `DeleteFileOptions` directly from a JS object using static keys.
    #[allow(clippy::field_reassign_with_default)]
    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::DeleteFileOptions> {
        if !ctx.is_object(obj) {
            return Err(JsError::runtime("DeleteFileOptions: expected object"));
        }
        let mut out = spec::DeleteFileOptions::default();
        out.recursive = ctx.obj_get(obj, KEY_RECURSIVE).and_then(Val::as_bool);
        Ok(out)
    }
}

/// Static property keys for `DiffFile` (zero dynamic key interning).
pub mod diff_file {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PATH: Key = Key::new("path");
    pub const KEY_STATUS: Key = Key::new("status");
    pub const KEY_ADDED: Key = Key::new("added");
    pub const KEY_REMOVED: Key = Key::new("removed");
}

impl EncodeVal for spec::DiffFile {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_path = self.path.encode_val(ctx);
        let v_status = self.status.encode_val(ctx);
        let v_added = self.added.encode_val(ctx);
        let v_removed = self.removed.encode_val(ctx);
        record(ctx, 4, |out| {
            out.key_val(diff_file::KEY_PATH, v_path);
            out.key_val(diff_file::KEY_STATUS, v_status);
            out.key_val(diff_file::KEY_ADDED, v_added);
            out.key_val(diff_file::KEY_REMOVED, v_removed);
        })
    }
}

/// Static property keys for `DiffSummary` (zero dynamic key interning).
pub mod diff_summary {
    use rune_psychoscript::bridge::Key;
    pub const KEY_SESSION_ID: Key = Key::new("sessionId");
    pub const KEY_STATUS: Key = Key::new("status");
    pub const KEY_SOURCE: Key = Key::new("source");
    pub const KEY_FILES: Key = Key::new("files");
    pub const KEY_ADDED: Key = Key::new("added");
    pub const KEY_REMOVED: Key = Key::new("removed");
    pub const KEY_DIRTY: Key = Key::new("dirty");
}

impl EncodeVal for spec::DiffSummary {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_session_id = self.session_id.map(|v| v.encode_val(ctx));
        let v_status = self.status.encode_val(ctx);
        let v_source = self.source.encode_val(ctx);
        let v_files = self.files.encode_val(ctx);
        let v_added = self.added.encode_val(ctx);
        let v_removed = self.removed.encode_val(ctx);
        let v_dirty = self.dirty.encode_val(ctx);
        record(ctx, 7, |out| {
            if let Some(v) = v_session_id { out.key_val(diff_summary::KEY_SESSION_ID, v); }
            out.key_val(diff_summary::KEY_STATUS, v_status);
            out.key_val(diff_summary::KEY_SOURCE, v_source);
            out.key_val(diff_summary::KEY_FILES, v_files);
            out.key_val(diff_summary::KEY_ADDED, v_added);
            out.key_val(diff_summary::KEY_REMOVED, v_removed);
            out.key_val(diff_summary::KEY_DIRTY, v_dirty);
        })
    }
}

/// Static property keys for `DirEntry` (zero dynamic key interning).
pub mod dir_entry {
    use rune_psychoscript::bridge::Key;
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_PATH: Key = Key::new("path");
    pub const KEY_IS_DIR: Key = Key::new("isDir");
    pub const KEY_SIZE: Key = Key::new("size");
    pub const KEY_MODIFIED: Key = Key::new("modified");
}

impl EncodeData for spec::DirEntry {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(dir_entry::KEY_NAME.as_str().to_owned(), self.name.encode_data());
        out.insert(dir_entry::KEY_PATH.as_str().to_owned(), self.path.encode_data());
        out.insert(dir_entry::KEY_IS_DIR.as_str().to_owned(), self.is_dir.encode_data());
        out.insert(dir_entry::KEY_SIZE.as_str().to_owned(), self.size.encode_data());
        out.insert(dir_entry::KEY_MODIFIED.as_str().to_owned(), self.modified.encode_data());
        Data::Map(out)
    }
}

/// Static property keys for `DisplayInfo` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod display_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_X: Key = Key::new("x");
    pub const KEY_Y: Key = Key::new("y");
    pub const KEY_WIDTH: Key = Key::new("width");
    pub const KEY_HEIGHT: Key = Key::new("height");
    pub const KEY_WORK_X: Key = Key::new("workX");
    pub const KEY_WORK_Y: Key = Key::new("workY");
    pub const KEY_WORK_WIDTH: Key = Key::new("workWidth");
    pub const KEY_WORK_HEIGHT: Key = Key::new("workHeight");
    pub const KEY_SCALE: Key = Key::new("scale");
    pub const KEY_PRIMARY: Key = Key::new("primary");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeVal for spec::DisplayInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_name = self.name.map(|v| v.encode_val(ctx));
        let v_x = self.x.encode_val(ctx);
        let v_y = self.y.encode_val(ctx);
        let v_width = self.width.encode_val(ctx);
        let v_height = self.height.encode_val(ctx);
        let v_work_x = self.work_x.encode_val(ctx);
        let v_work_y = self.work_y.encode_val(ctx);
        let v_work_width = self.work_width.encode_val(ctx);
        let v_work_height = self.work_height.encode_val(ctx);
        let v_scale = self.scale.encode_val(ctx);
        let v_primary = self.primary.encode_val(ctx);
        record(ctx, 11, |out| {
            if let Some(v) = v_name { out.key_val(display_info::KEY_NAME, v); }
            out.key_val(display_info::KEY_X, v_x);
            out.key_val(display_info::KEY_Y, v_y);
            out.key_val(display_info::KEY_WIDTH, v_width);
            out.key_val(display_info::KEY_HEIGHT, v_height);
            out.key_val(display_info::KEY_WORK_X, v_work_x);
            out.key_val(display_info::KEY_WORK_Y, v_work_y);
            out.key_val(display_info::KEY_WORK_WIDTH, v_work_width);
            out.key_val(display_info::KEY_WORK_HEIGHT, v_work_height);
            out.key_val(display_info::KEY_SCALE, v_scale);
            out.key_val(display_info::KEY_PRIMARY, v_primary);
        })
    }
}

/// Static property keys for `DraftComment` (zero dynamic key interning).
pub mod draft_comment {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_FILE: Key = Key::new("file");
    pub const KEY_START_LINE: Key = Key::new("startLine");
    pub const KEY_STOP_LINE: Key = Key::new("stopLine");
    pub const KEY_COMMENT: Key = Key::new("comment");
    pub const KEY_SIDE: Key = Key::new("side");
}

impl EncodeVal for spec::DraftComment {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_id = self.id.encode_val(ctx);
        let v_file = self.file.encode_val(ctx);
        let v_start_line = self.start_line.encode_val(ctx);
        let v_stop_line = self.stop_line.encode_val(ctx);
        let v_comment = self.comment.encode_val(ctx);
        let v_side = self.side.map(|v| v.encode_val(ctx));
        record(ctx, 6, |out| {
            out.key_val(draft_comment::KEY_ID, v_id);
            out.key_val(draft_comment::KEY_FILE, v_file);
            out.key_val(draft_comment::KEY_START_LINE, v_start_line);
            out.key_val(draft_comment::KEY_STOP_LINE, v_stop_line);
            out.key_val(draft_comment::KEY_COMMENT, v_comment);
            if let Some(v) = v_side { out.key_val(draft_comment::KEY_SIDE, v); }
        })
    }
}

/// Static property keys for `EmbedState` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod embed_state {
    use rune_psychoscript::bridge::Key;
    pub const KEY_STATUS: Key = Key::new("status");
    pub const KEY_URL: Key = Key::new("url");
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_LOADING: Key = Key::new("loading");
    pub const KEY_CAN_GO_BACK: Key = Key::new("canGoBack");
    pub const KEY_CAN_GO_FORWARD: Key = Key::new("canGoForward");
    pub const KEY_ERROR: Key = Key::new("error");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeVal for spec::EmbedState {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_status = self.status.encode_val(ctx);
        let v_url = self.url.encode_val(ctx);
        let v_title = self.title.encode_val(ctx);
        let v_loading = self.loading.encode_val(ctx);
        let v_can_go_back = self.can_go_back.encode_val(ctx);
        let v_can_go_forward = self.can_go_forward.encode_val(ctx);
        let v_error = self.error.map(|v| v.encode_val(ctx));
        record(ctx, 7, |out| {
            out.key_val(embed_state::KEY_STATUS, v_status);
            out.key_val(embed_state::KEY_URL, v_url);
            out.key_val(embed_state::KEY_TITLE, v_title);
            out.key_val(embed_state::KEY_LOADING, v_loading);
            out.key_val(embed_state::KEY_CAN_GO_BACK, v_can_go_back);
            out.key_val(embed_state::KEY_CAN_GO_FORWARD, v_can_go_forward);
            if let Some(v) = v_error { out.key_val(embed_state::KEY_ERROR, v); }
        })
    }
}
