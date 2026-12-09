//! Static property keys, field decoders, and directional encoders for bound contract records and enums.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::collections::BTreeMap;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal};
use crate::js::record;

impl EncodeVal for spec::CommentSide {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::PluralCategory {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::TextDirection {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::TurnRole {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::UpdaterPhase {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeData for spec::UpdaterPhase {
    #[inline]
    fn encode_data(self) -> Data {
        Data::String(self.as_str().to_owned())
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

/// Static property keys for `QrCode` (zero dynamic key interning).
pub mod qr_code {
    use rune_psychoscript::bridge::Key;
    pub const KEY_SIZE: Key = Key::new("size");
    pub const KEY_MODULES: Key = Key::new("modules");
    pub const KEY_ICON: Key = Key::new("icon");
}

impl EncodeVal for spec::QrCode {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_size = self.size.encode_val(ctx);
        let v_modules = self.modules.encode_val(ctx);
        let v_icon = self.icon.encode_val(ctx);
        record(ctx, 3, |out| {
            out.key_val(qr_code::KEY_SIZE, v_size);
            out.key_val(qr_code::KEY_MODULES, v_modules);
            out.key_val(qr_code::KEY_ICON, v_icon);
        })
    }
}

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
        let mut out = BTreeMap::new();
        out.insert(server_plugin_features::KEY_SERVER.as_str().to_owned(), self.server.encode_data());
        out.insert(server_plugin_features::KEY_TUI.as_str().to_owned(), self.tui.encode_data());
        out.insert(server_plugin_features::KEY_RPC.as_str().to_owned(), self.rpc.encode_data());
        out.insert(server_plugin_features::KEY_GUI.as_str().to_owned(), self.gui.encode_data());
        Data::Map(out)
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
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(server_plugin_info::KEY_ID.as_str().to_owned(), self.id.encode_data());
        out.insert(server_plugin_info::KEY_LABEL.as_str().to_owned(), self.label.encode_data());
        out.insert(server_plugin_info::KEY_SOURCE.as_str().to_owned(), self.source.encode_data());
        if let Some(v) = self.target { out.insert(server_plugin_info::KEY_TARGET.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.version { out.insert(server_plugin_info::KEY_VERSION.as_str().to_owned(), v.encode_data()); }
        out.insert(server_plugin_info::KEY_OUTDATED.as_str().to_owned(), self.outdated.encode_data());
        if let Some(v) = self.updating { out.insert(server_plugin_info::KEY_UPDATING.as_str().to_owned(), v.encode_data()); }
        out.insert(server_plugin_info::KEY_STATE.as_str().to_owned(), self.state.encode_data());
        if let Some(v) = self.error { out.insert(server_plugin_info::KEY_ERROR.as_str().to_owned(), v.encode_data()); }
        out.insert(server_plugin_info::KEY_FEATURES.as_str().to_owned(), self.features.encode_data());
        Data::Map(out)
    }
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
