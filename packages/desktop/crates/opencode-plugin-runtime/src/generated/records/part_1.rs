//! Static property keys, field decoders, and directional encoders for bound contract records (part 1).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal, data_from_pairs, val_from_pairs};

/// Static property keys for `AudioInputDevice` (zero dynamic key interning).
pub mod audio_input_device {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_IS_DEFAULT: Key = Key::new("isDefault");
}

impl EncodeData for spec::AudioInputDevice {
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (audio_input_device::KEY_ID.as_str(), Some(self.id.encode_data())),
            (audio_input_device::KEY_NAME.as_str(), Some(self.name.encode_data())),
            (audio_input_device::KEY_IS_DEFAULT.as_str(), Some(self.is_default.encode_data())),
        ])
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
        data_from_pairs(&mut [
            (audio_voice::KEY_ID.as_str(), Some(self.id.encode_data())),
            (audio_voice::KEY_NAME.as_str(), Some(self.name.encode_data())),
            (audio_voice::KEY_LOCALE.as_str(), Some(self.locale.encode_data())),
        ])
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
        let pairs = [
            (browser_tab_info::KEY_ID, Some(self.id.encode_val(ctx))),
            (browser_tab_info::KEY_URL, Some(self.url.encode_val(ctx))),
            (browser_tab_info::KEY_TITLE, Some(self.title.encode_val(ctx))),
            (browser_tab_info::KEY_OPEN, Some(self.open.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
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
        let pairs = [
            (cli_command::KEY_PROGRAM, Some(self.program.encode_val(ctx))),
            (cli_command::KEY_ARGS, Some(self.args.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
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
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (composer_model::KEY_PROVIDER_ID, Some(self.provider_id.encode_val(ctx))),
            (composer_model::KEY_MODEL_ID, Some(self.model_id.encode_val(ctx))),
            (composer_model::KEY_NAME, Some(self.name.encode_val(ctx))),
            (composer_model::KEY_VARIANT, match self.variant { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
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
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (console_eval_result::KEY_OK, Some(self.ok.encode_val(ctx))),
            (console_eval_result::KEY_VALUE, match self.value { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (console_eval_result::KEY_ERROR, match self.error { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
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
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (console_line::KEY_PLUGIN, Some(self.plugin.encode_val(ctx))),
            (console_line::KEY_LEVEL, Some(self.level.encode_val(ctx))),
            (console_line::KEY_MESSAGE, Some(self.message.encode_val(ctx))),
            (console_line::KEY_FILE, match self.file { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (console_line::KEY_LINE, match self.line { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (console_line::KEY_HREF, match self.href { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (console_line::KEY_COUNT, Some(self.count.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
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
        let pairs = [
            (diff_file::KEY_PATH, Some(self.path.encode_val(ctx))),
            (diff_file::KEY_STATUS, Some(self.status.encode_val(ctx))),
            (diff_file::KEY_ADDED, Some(self.added.encode_val(ctx))),
            (diff_file::KEY_REMOVED, Some(self.removed.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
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
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (diff_summary::KEY_SESSION_ID, match self.session_id { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (diff_summary::KEY_STATUS, Some(self.status.encode_val(ctx))),
            (diff_summary::KEY_SOURCE, Some(self.source.encode_val(ctx))),
            (diff_summary::KEY_FILES, Some(self.files.encode_val(ctx))),
            (diff_summary::KEY_ADDED, Some(self.added.encode_val(ctx))),
            (diff_summary::KEY_REMOVED, Some(self.removed.encode_val(ctx))),
            (diff_summary::KEY_DIRTY, Some(self.dirty.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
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
        data_from_pairs(&mut [
            (dir_entry::KEY_NAME.as_str(), Some(self.name.encode_data())),
            (dir_entry::KEY_PATH.as_str(), Some(self.path.encode_data())),
            (dir_entry::KEY_IS_DIR.as_str(), Some(self.is_dir.encode_data())),
            (dir_entry::KEY_SIZE.as_str(), Some(self.size.encode_data())),
            (dir_entry::KEY_MODIFIED.as_str(), Some(self.modified.encode_data())),
        ])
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
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (draft_comment::KEY_ID, Some(self.id.encode_val(ctx))),
            (draft_comment::KEY_FILE, Some(self.file.encode_val(ctx))),
            (draft_comment::KEY_START_LINE, Some(self.start_line.encode_val(ctx))),
            (draft_comment::KEY_STOP_LINE, Some(self.stop_line.encode_val(ctx))),
            (draft_comment::KEY_COMMENT, Some(self.comment.encode_val(ctx))),
            (draft_comment::KEY_SIDE, match self.side { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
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
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (embed_state::KEY_STATUS, Some(self.status.encode_val(ctx))),
            (embed_state::KEY_URL, Some(self.url.encode_val(ctx))),
            (embed_state::KEY_TITLE, Some(self.title.encode_val(ctx))),
            (embed_state::KEY_LOADING, Some(self.loading.encode_val(ctx))),
            (embed_state::KEY_CAN_GO_BACK, Some(self.can_go_back.encode_val(ctx))),
            (embed_state::KEY_CAN_GO_FORWARD, Some(self.can_go_forward.encode_val(ctx))),
            (embed_state::KEY_ERROR, match self.error { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `HttpRequest` (zero dynamic key interning).
pub mod http_request {
    use rune_psychoscript::bridge::Key;
    pub const KEY_URL: Key = Key::new("url");
    pub const KEY_METHOD: Key = Key::new("method");
    pub const KEY_HEADERS: Key = Key::new("headers");
    pub const KEY_BODY: Key = Key::new("body");
    pub const KEY_JSON: Key = Key::new("json");
    pub const KEY_BASIC_AUTH: Key = Key::new("basicAuth");
    pub const KEY_TIMEOUT: Key = Key::new("timeout");
    pub const KEY_BYTES: Key = Key::new("bytes");
    pub const KEY_RESPONSE_TYPE: Key = Key::new("responseType");
}

/// Static property keys for `HttpResponse` (zero dynamic key interning).
pub mod http_response {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OK: Key = Key::new("ok");
    pub const KEY_STATUS: Key = Key::new("status");
    pub const KEY_HEADERS: Key = Key::new("headers");
    pub const KEY_TEXT: Key = Key::new("text");
    pub const KEY_JSON: Key = Key::new("json");
    pub const KEY_ERROR: Key = Key::new("error");
    pub const KEY_BYTES: Key = Key::new("bytes");
}

impl EncodeData for spec::HttpResponse {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (http_response::KEY_OK.as_str(), Some(self.ok.encode_data())),
            (http_response::KEY_STATUS.as_str(), Some(self.status.encode_data())),
            (http_response::KEY_HEADERS.as_str(), Some(self.headers.encode_data())),
            (http_response::KEY_TEXT.as_str(), Some(self.text.encode_data())),
            (http_response::KEY_JSON.as_str(), match self.json { Some(v) => Some(v.encode_data()), None => None }),
            (http_response::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
        ])
    }
}

/// Static property keys for `ImageLoadOptions` (zero dynamic key interning).
pub mod image_load_options {
    use opencode_plugin_spec as spec;
    use rune_psychoscript::bridge::{HostCtx, Key, Val};
    use rune_psychoscript::{JsError, JsResult};
    pub const KEY_MAX_SIZE: Key = Key::new("maxSize");

    /// Reads `ImageLoadOptions` directly from a JS object using static keys.
    #[allow(clippy::field_reassign_with_default)]
    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::ImageLoadOptions> {
        if !ctx.is_object(obj) {
            return Err(JsError::runtime("ImageLoadOptions: expected object"));
        }
        let mut out = spec::ImageLoadOptions::default();
        out.max_size = ctx.obj_get_f64(obj, KEY_MAX_SIZE).filter(|n| n.is_finite()).map(|n| n as i64);
        Ok(out)
    }
}
