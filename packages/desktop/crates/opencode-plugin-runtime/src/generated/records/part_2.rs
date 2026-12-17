//! Static property keys, field decoders, and directional encoders for bound contract records (part 2).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal, data_from_pairs, val_from_pairs};

/// Static property keys for `ImageState` (zero dynamic key interning).
pub mod image_state {
    use rune_psychoscript::bridge::Key;
    pub const KEY_STATUS: Key = Key::new("status");
    pub const KEY_WIDTH: Key = Key::new("width");
    pub const KEY_HEIGHT: Key = Key::new("height");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeVal for spec::ImageState {
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (image_state::KEY_STATUS, Some(self.status.encode_val(ctx))),
            (image_state::KEY_WIDTH, match self.width { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (image_state::KEY_HEIGHT, match self.height { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (image_state::KEY_ERROR, match self.error { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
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
        let pairs = [
            (locale_info::KEY_ID, Some(self.id.encode_val(ctx))),
            (locale_info::KEY_TAG, Some(self.tag.encode_val(ctx))),
            (locale_info::KEY_NAME, Some(self.name.encode_val(ctx))),
            (locale_info::KEY_DIRECTION, Some(self.direction.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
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
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (model_entry::KEY_PROVIDER_ID, Some(self.provider_id.encode_val(ctx))),
            (model_entry::KEY_MODEL_ID, Some(self.model_id.encode_val(ctx))),
            (model_entry::KEY_NAME, Some(self.name.encode_val(ctx))),
            (model_entry::KEY_PROVIDER_NAME, match self.provider_name { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (model_entry::KEY_INTEGRATION, match self.integration { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (model_entry::KEY_FREE, Some(self.free.encode_val(ctx))),
            (model_entry::KEY_PAID, Some(self.paid.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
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
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (model_info::KEY_PROVIDER_NAME, match self.provider_name { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (model_info::KEY_MODEL_NAME, match self.model_name { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (model_info::KEY_CONTEXT_LIMIT, match self.context_limit { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (model_info::KEY_OUTPUT_LIMIT, match self.output_limit { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (model_info::KEY_PAID, match self.paid { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `NotificationSpec` (zero dynamic key interning).
pub mod notification_spec {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_TITLE: Key = Key::new("title");
    pub const KEY_BODY: Key = Key::new("body");
    pub const KEY_SESSION_ID: Key = Key::new("sessionId");
    pub const KEY_SERVER: Key = Key::new("server");
    pub const KEY_VARIANT: Key = Key::new("variant");
    pub const KEY_SOUND: Key = Key::new("sound");
    pub const KEY_ON_CLICK: Key = Key::new("onClick");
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
        if !ctx.is_object(obj) {
            return Err(JsError::runtime("NumberFormat: expected object"));
        }
        let mut out = spec::NumberFormat::default();
        if let Some(raw) = ctx.obj_get(obj, KEY_STYLE).and_then(|v| ctx.as_str(v)) {
            out.style = Some(spec::NumberStyle::parse(&raw).ok_or_else(|| JsError::runtime(format!("NumberFormat: unknown style {raw:?}")))?);
        }
        if let Some(raw) = ctx.obj_get(obj, KEY_NOTATION).and_then(|v| ctx.as_str(v)) {
            out.notation = Some(spec::NumberNotation::parse(&raw).ok_or_else(|| JsError::runtime(format!("NumberFormat: unknown notation {raw:?}")))?);
        }
        out.currency = ctx.obj_get(obj, KEY_CURRENCY).and_then(|v| ctx.as_str(v));
        out.max_fraction = ctx.obj_get_f64(obj, KEY_MAX_FRACTION).filter(|n| n.is_finite()).map(|n| n as i64);
        out.locale_pattern = ctx.obj_get(obj, KEY_LOCALE_PATTERN).and_then(Val::as_bool);
        Ok(out)
    }
}

/// Static property keys for `OfficeDocument` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod office_document {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("id");
    pub const KEY_KIND: Key = Key::new("kind");
    pub const KEY_PAGES: Key = Key::new("pages");
    pub const KEY_SHEETS: Key = Key::new("sheets");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::OfficeDocument {
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (office_document::KEY_ID.as_str(), Some(self.id.encode_data())),
            (office_document::KEY_KIND.as_str(), Some(self.kind.encode_data())),
            (office_document::KEY_PAGES.as_str(), Some(self.pages.encode_data())),
            (office_document::KEY_SHEETS.as_str(), Some(self.sheets.encode_data())),
        ])
    }
}

/// Static property keys for `OfficeFile` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod office_file {
    use rune_psychoscript::bridge::Key;
    pub const KEY_SIZE: Key = Key::new("size");
    pub const KEY_SIGNATURE: Key = Key::new("signature");
    pub const KEY_DOCUMENT: Key = Key::new("document");
    pub const KEY_ERROR: Key = Key::new("error");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::OfficeFile {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (office_file::KEY_SIZE.as_str(), Some(self.size.encode_data())),
            (office_file::KEY_SIGNATURE.as_str(), Some(self.signature.encode_data())),
            (office_file::KEY_DOCUMENT.as_str(), match self.document { Some(v) => Some(v.encode_data()), None => None }),
            (office_file::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
        ])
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
        let pairs = [
            (open_in_app::KEY_ID, Some(self.id.encode_val(ctx))),
            (open_in_app::KEY_NAME, Some(self.name.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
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
        data_from_pairs(&mut [
            (pairing_code::KEY_CODE.as_str(), Some(self.code.encode_data())),
            (pairing_code::KEY_EXPIRES_IN.as_str(), Some(self.expires_in.encode_data())),
        ])
    }
}

/// Static property keys for `PanelSidebarInfo` (zero dynamic key interning).
pub mod panel_sidebar_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OPENED: Key = Key::new("opened");
    pub const KEY_WIDTH: Key = Key::new("width");
    pub const KEY_SIDE: Key = Key::new("side");
}

impl EncodeVal for spec::PanelSidebarInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (panel_sidebar_info::KEY_OPENED, Some(self.opened.encode_val(ctx))),
            (panel_sidebar_info::KEY_WIDTH, Some(self.width.encode_val(ctx))),
            (panel_sidebar_info::KEY_SIDE, Some(self.side.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `PluginMetrics` (zero dynamic key interning).
pub mod plugin_metrics {
    use rune_psychoscript::bridge::Key;
    pub const KEY_MEMORY_KB: Key = Key::new("memoryKb");
    pub const KEY_RENDER_US: Key = Key::new("renderUs");
    pub const KEY_MEMO_HIT_RATE: Key = Key::new("memoHitRate");
}

impl EncodeVal for spec::PluginMetrics {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (plugin_metrics::KEY_MEMORY_KB, Some(self.memory_kb.encode_val(ctx))),
            (plugin_metrics::KEY_RENDER_US, Some(self.render_us.encode_val(ctx))),
            (plugin_metrics::KEY_MEMO_HIT_RATE, Some(self.memo_hit_rate.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `ProcessOutput` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod process_output {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OK: Key = Key::new("ok");
    pub const KEY_CODE: Key = Key::new("code");
    pub const KEY_STDOUT: Key = Key::new("stdout");
    pub const KEY_STDERR: Key = Key::new("stderr");
    pub const KEY_ERROR: Key = Key::new("error");
    pub const KEY_TIMED_OUT: Key = Key::new("timedOut");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::ProcessOutput {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (process_output::KEY_OK.as_str(), Some(self.ok.encode_data())),
            (process_output::KEY_CODE.as_str(), match self.code { Some(v) => Some(v.encode_data()), None => None }),
            (process_output::KEY_STDOUT.as_str(), Some(self.stdout.encode_data())),
            (process_output::KEY_STDERR.as_str(), Some(self.stderr.encode_data())),
            (process_output::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
            (process_output::KEY_TIMED_OUT.as_str(), Some(self.timed_out.encode_data())),
        ])
    }
}

/// Static property keys for `QrCode` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod qr_code {
    use rune_psychoscript::bridge::Key;
    pub const KEY_SIZE: Key = Key::new("size");
    pub const KEY_MODULES: Key = Key::new("modules");
    pub const KEY_ICON: Key = Key::new("icon");
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeVal for spec::QrCode {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (qr_code::KEY_SIZE, Some(self.size.encode_val(ctx))),
            (qr_code::KEY_MODULES, Some(self.modules.encode_val(ctx))),
            (qr_code::KEY_ICON, Some(self.icon.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `ReadResult` (zero dynamic key interning).
pub mod read_result {
    use rune_psychoscript::bridge::Key;
    pub const KEY_TEXT: Key = Key::new("text");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeData for spec::ReadResult {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (read_result::KEY_TEXT.as_str(), match self.text { Some(v) => Some(v.encode_data()), None => None }),
            (read_result::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
        ])
    }
}

/// Static property keys for `RenameFileOptions` (zero dynamic key interning).
pub mod rename_file_options {
    use opencode_plugin_spec as spec;
    use rune_psychoscript::bridge::{HostCtx, Key, Val};
    use rune_psychoscript::{JsError, JsResult};
    pub const KEY_OVERWRITE: Key = Key::new("overwrite");

    /// Reads `RenameFileOptions` directly from a JS object using static keys.
    #[allow(clippy::field_reassign_with_default)]
    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::RenameFileOptions> {
        if !ctx.is_object(obj) {
            return Err(JsError::runtime("RenameFileOptions: expected object"));
        }
        let mut out = spec::RenameFileOptions::default();
        out.overwrite = ctx.obj_get(obj, KEY_OVERWRITE).and_then(Val::as_bool);
        Ok(out)
    }
}

/// Static property keys for `SaveResult` (zero dynamic key interning).
pub mod save_result {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PATH: Key = Key::new("path");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeData for spec::SaveResult {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (save_result::KEY_PATH.as_str(), match self.path { Some(v) => Some(v.encode_data()), None => None }),
            (save_result::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
        ])
    }
}

/// Static property keys for `ServerEndpointInfo` (zero dynamic key interning).
pub mod server_endpoint_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_KEY: Key = Key::new("key");
    pub const KEY_URL: Key = Key::new("url");
    pub const KEY_SAME_MACHINE: Key = Key::new("sameMachine");
}

impl EncodeVal for spec::ServerEndpointInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (server_endpoint_info::KEY_KEY, Some(self.key.encode_val(ctx))),
            (server_endpoint_info::KEY_URL, Some(self.url.encode_val(ctx))),
            (server_endpoint_info::KEY_SAME_MACHINE, Some(self.same_machine.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `ServerHealth` (zero dynamic key interning).
pub mod server_health {
    use rune_psychoscript::bridge::Key;
    pub const KEY_HEALTHY: Key = Key::new("healthy");
    pub const KEY_VERSION: Key = Key::new("version");
    pub const KEY_INCOMPATIBLE: Key = Key::new("incompatible");
    pub const KEY_CHECKING: Key = Key::new("checking");
}

impl EncodeVal for spec::ServerHealth {
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (server_health::KEY_HEALTHY, Some(self.healthy.encode_val(ctx))),
            (server_health::KEY_VERSION, match self.version { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (server_health::KEY_INCOMPATIBLE, match self.incompatible { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (server_health::KEY_CHECKING, match self.checking { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `ServerInfo` (zero dynamic key interning).
pub mod server_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_KEY: Key = Key::new("key");
    pub const KEY_NAME: Key = Key::new("name");
    pub const KEY_LABEL: Key = Key::new("label");
    pub const KEY_STATE: Key = Key::new("state");
    pub const KEY_IS_LOCAL: Key = Key::new("isLocal");
    pub const KEY_CURRENT: Key = Key::new("current");
    pub const KEY_VERSION: Key = Key::new("version");
}

impl EncodeVal for spec::ServerInfo {
    #[allow(clippy::manual_map)]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let pairs = [
            (server_info::KEY_KEY, Some(self.key.encode_val(ctx))),
            (server_info::KEY_NAME, Some(self.name.encode_val(ctx))),
            (server_info::KEY_LABEL, match self.label { Some(v) => Some(v.encode_val(ctx)), None => None }),
            (server_info::KEY_STATE, Some(self.state.encode_val(ctx))),
            (server_info::KEY_IS_LOCAL, Some(self.is_local.encode_val(ctx))),
            (server_info::KEY_CURRENT, Some(self.current.encode_val(ctx))),
            (server_info::KEY_VERSION, match self.version { Some(v) => Some(v.encode_val(ctx)), None => None }),
        ];
        val_from_pairs(ctx, &pairs)
    }
}
