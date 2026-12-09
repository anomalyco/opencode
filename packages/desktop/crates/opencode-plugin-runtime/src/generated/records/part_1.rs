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

/// Static property keys for `LocaleInfo` (zero dynamic key interning).
pub mod locale_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_TAG: Key = Key::new("tag");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_DIRECTION: Key = Key::new("direction");
}

impl EncodeVal for spec::LocaleInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_id = self.id.encode_val(ctx);
        let v_tag = self.tag.encode_val(ctx);
        let v_name = self.name.encode_val(ctx);
        let v_direction = self.direction.encode_val(ctx);
        record(ctx, 4, |out| {
            out.key_val(locale_info::KEY_ID, v_id);
            out.key_val(locale_info::KEY_TAG, v_tag);
            out.key_val(locale_info::KEY_NAME, v_name);
            out.key_val(locale_info::KEY_DIRECTION, v_direction);
        })
    }
}

/// Static property keys for `ModelEntry` (zero dynamic key interning).
pub mod model_entry {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PROVIDER_ID: Key = Key::new("providerId");
    pub const KEY_MODEL_ID: Key = Key::new("modelId");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_PROVIDER_NAME: Key = Key::new("providerName");
    pub const KEY_INTEGRATION: Key = Key::new("integration");
    pub const KEY_FREE: Key = Key::new("free");
    pub const KEY_PAID: Key = Key::new("paid");
}

impl EncodeVal for spec::ModelEntry {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_provider_id = self.provider_id.encode_val(ctx);
        let v_model_id = self.model_id.encode_val(ctx);
        let v_name = self.name.encode_val(ctx);
        let v_provider_name = self.provider_name.map(|v| v.encode_val(ctx));
        let v_integration = self.integration.map(|v| v.encode_val(ctx));
        let v_free = self.free.encode_val(ctx);
        let v_paid = self.paid.encode_val(ctx);
        record(ctx, 7, |out| {
            out.key_val(model_entry::KEY_PROVIDER_ID, v_provider_id);
            out.key_val(model_entry::KEY_MODEL_ID, v_model_id);
            out.key_val(model_entry::KEY_NAME, v_name);
            if let Some(v) = v_provider_name { out.key_val(model_entry::KEY_PROVIDER_NAME, v); }
            if let Some(v) = v_integration { out.key_val(model_entry::KEY_INTEGRATION, v); }
            out.key_val(model_entry::KEY_FREE, v_free);
            out.key_val(model_entry::KEY_PAID, v_paid);
        })
    }
}

/// Static property keys for `ModelInfo` (zero dynamic key interning).
pub mod model_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PROVIDER_NAME: Key = Key::new("providerName");
    pub const KEY_MODEL_NAME: Key = Key::new("modelName");
    pub const KEY_CONTEXT_LIMIT: Key = Key::new("contextLimit");
    pub const KEY_OUTPUT_LIMIT: Key = Key::new("outputLimit");
    pub const KEY_PAID: Key = Key::new("paid");
}

impl EncodeVal for spec::ModelInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_provider_name = self.provider_name.map(|v| v.encode_val(ctx));
        let v_model_name = self.model_name.map(|v| v.encode_val(ctx));
        let v_context_limit = self.context_limit.map(|v| v.encode_val(ctx));
        let v_output_limit = self.output_limit.map(|v| v.encode_val(ctx));
        let v_paid = self.paid.map(|v| v.encode_val(ctx));
        record(ctx, 5, |out| {
            if let Some(v) = v_provider_name { out.key_val(model_info::KEY_PROVIDER_NAME, v); }
            if let Some(v) = v_model_name { out.key_val(model_info::KEY_MODEL_NAME, v); }
            if let Some(v) = v_context_limit { out.key_val(model_info::KEY_CONTEXT_LIMIT, v); }
            if let Some(v) = v_output_limit { out.key_val(model_info::KEY_OUTPUT_LIMIT, v); }
            if let Some(v) = v_paid { out.key_val(model_info::KEY_PAID, v); }
        })
    }
}

/// Static property keys for `NumberFormat` (zero dynamic key interning).
pub mod number_format {
    use opencode_plugin_spec as spec;
    use rune_psychoscript::bridge::{HostCtx, Key, Val};
    use rune_psychoscript::{JsError, JsResult};
    pub const KEY_STYLE: Key = Key::new("style");
    pub const KEY_NOTATION: Key = Key::new("notation");
    pub const KEY_CURRENCY: Key = Key::new("currency");
    pub const KEY_MAX_FRACTION: Key = Key::new("maxFraction");
    pub const KEY_LOCALE_PATTERN: Key = Key::new("localePattern");

    /// Reads `NumberFormat` directly from a JS object using static keys.
    #[allow(clippy::field_reassign_with_default)]
    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::NumberFormat> {
        let mut out = spec::NumberFormat::default();
        if let Some(raw) = ctx.obj_get(obj, KEY_STYLE).and_then(|v| ctx.as_str(v)) {
            out.style = Some(spec::NumberStyle::parse(&raw).ok_or_else(|| JsError::runtime(format!("NumberFormat: unknown style {raw:?}")))?);
        }
        if let Some(raw) = ctx.obj_get(obj, KEY_NOTATION).and_then(|v| ctx.as_str(v)) {
            out.notation = Some(spec::NumberNotation::parse(&raw).ok_or_else(|| JsError::runtime(format!("NumberFormat: unknown notation {raw:?}")))?);
        }
        out.currency = ctx.obj_get(obj, KEY_CURRENCY).and_then(|v| ctx.as_str(v));
        out.max_fraction = ctx.obj_get_f64(obj, KEY_MAX_FRACTION).map(|n| n as i64);
        out.locale_pattern = ctx.obj_get(obj, KEY_LOCALE_PATTERN).and_then(Val::as_bool);
        Ok(out)
    }
}

/// Static property keys for `OpenInApp` (zero dynamic key interning).
pub mod open_in_app {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_ICON: Key = Key::new("icon");
}

impl EncodeVal for spec::OpenInApp {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_id = self.id.encode_val(ctx);
        let v_name = self.name.encode_val(ctx);
        record(ctx, 2, |out| {
            out.key_val(open_in_app::KEY_ID, v_id);
            out.key_val(open_in_app::KEY_NAME, v_name);
        })
    }
}

/// Static property keys for `PairingCode` (zero dynamic key interning).
pub mod pairing_code {
    use rune_psychoscript::bridge::Key;
    pub const KEY_CODE: Key = Key::new("code");
    pub const KEY_EXPIRES_IN: Key = Key::new("expiresIn");
}

impl EncodeData for spec::PairingCode {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(pairing_code::KEY_CODE.as_str().to_owned(), self.code.encode_data());
        out.insert(pairing_code::KEY_EXPIRES_IN.as_str().to_owned(), self.expires_in.encode_data());
        Data::Map(out)
    }
}
