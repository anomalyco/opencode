//! Static property keys, field decoders, and directional encoders for bound contract records (part 2).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::collections::BTreeMap;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal};
use crate::js::record;

/// Static property keys for `PanelSidebarInfo` (zero dynamic key interning).
pub mod panel_sidebar_info {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OPENED: Key = Key::new("opened");
    pub const KEY_WIDTH: Key = Key::new("width");
    pub const KEY_SIDE: Key = Key::new("side");
}

impl EncodeVal for spec::PanelSidebarInfo {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_opened = self.opened.encode_val(ctx);
        let v_width = self.width.encode_val(ctx);
        let v_side = self.side.encode_val(ctx);
        record(ctx, 3, |out| {
            out.key_val(panel_sidebar_info::KEY_OPENED, v_opened);
            out.key_val(panel_sidebar_info::KEY_WIDTH, v_width);
            out.key_val(panel_sidebar_info::KEY_SIDE, v_side);
        })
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
        let v_memory_kb = self.memory_kb.encode_val(ctx);
        let v_render_us = self.render_us.encode_val(ctx);
        let v_memo_hit_rate = self.memo_hit_rate.encode_val(ctx);
        record(ctx, 3, |out| {
            out.key_val(plugin_metrics::KEY_MEMORY_KB, v_memory_kb);
            out.key_val(plugin_metrics::KEY_RENDER_US, v_render_us);
            out.key_val(plugin_metrics::KEY_MEMO_HIT_RATE, v_memo_hit_rate);
        })
    }
}

/// Static property keys for `ProcessOutput` (zero dynamic key interning).
pub mod process_output {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OK: Key = Key::new("ok");
    pub const KEY_CODE: Key = Key::new("code");
    pub const KEY_STDOUT: Key = Key::new("stdout");
    pub const KEY_STDERR: Key = Key::new("stderr");
    pub const KEY_ERROR: Key = Key::new("error");
    pub const KEY_TIMED_OUT: Key = Key::new("timedOut");
}

impl EncodeData for spec::ProcessOutput {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        out.insert(process_output::KEY_OK.as_str().to_owned(), self.ok.encode_data());
        if let Some(v) = self.code { out.insert(process_output::KEY_CODE.as_str().to_owned(), v.encode_data()); }
        out.insert(process_output::KEY_STDOUT.as_str().to_owned(), self.stdout.encode_data());
        out.insert(process_output::KEY_STDERR.as_str().to_owned(), self.stderr.encode_data());
        if let Some(v) = self.error { out.insert(process_output::KEY_ERROR.as_str().to_owned(), v.encode_data()); }
        out.insert(process_output::KEY_TIMED_OUT.as_str().to_owned(), self.timed_out.encode_data());
        Data::Map(out)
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

/// Static property keys for `ReadResult` (zero dynamic key interning).
pub mod read_result {
    use rune_psychoscript::bridge::Key;
    pub const KEY_TEXT: Key = Key::new("text");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeData for spec::ReadResult {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        if let Some(v) = self.text { out.insert(read_result::KEY_TEXT.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.error { out.insert(read_result::KEY_ERROR.as_str().to_owned(), v.encode_data()); }
        Data::Map(out)
    }
}

/// Static property keys for `SaveResult` (zero dynamic key interning).
pub mod save_result {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PATH: Key = Key::new("path");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeData for spec::SaveResult {
    fn encode_data(self) -> Data {
        let mut out = BTreeMap::new();
        if let Some(v) = self.path { out.insert(save_result::KEY_PATH.as_str().to_owned(), v.encode_data()); }
        if let Some(v) = self.error { out.insert(save_result::KEY_ERROR.as_str().to_owned(), v.encode_data()); }
        Data::Map(out)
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
        let v_key = self.key.encode_val(ctx);
        let v_url = self.url.encode_val(ctx);
        let v_same_machine = self.same_machine.encode_val(ctx);
        record(ctx, 3, |out| {
            out.key_val(server_endpoint_info::KEY_KEY, v_key);
            out.key_val(server_endpoint_info::KEY_URL, v_url);
            out.key_val(server_endpoint_info::KEY_SAME_MACHINE, v_same_machine);
        })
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
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_healthy = self.healthy.encode_val(ctx);
        let v_version = self.version.map(|v| v.encode_val(ctx));
        let v_incompatible = self.incompatible.map(|v| v.encode_val(ctx));
        let v_checking = self.checking.map(|v| v.encode_val(ctx));
        record(ctx, 4, |out| {
            out.key_val(server_health::KEY_HEALTHY, v_healthy);
            if let Some(v) = v_version { out.key_val(server_health::KEY_VERSION, v); }
            if let Some(v) = v_incompatible { out.key_val(server_health::KEY_INCOMPATIBLE, v); }
            if let Some(v) = v_checking { out.key_val(server_health::KEY_CHECKING, v); }
        })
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
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let v_key = self.key.encode_val(ctx);
        let v_name = self.name.encode_val(ctx);
        let v_label = self.label.map(|v| v.encode_val(ctx));
        let v_state = self.state.encode_val(ctx);
        let v_is_local = self.is_local.encode_val(ctx);
        let v_current = self.current.encode_val(ctx);
        let v_version = self.version.map(|v| v.encode_val(ctx));
        record(ctx, 7, |out| {
            out.key_val(server_info::KEY_KEY, v_key);
            out.key_val(server_info::KEY_NAME, v_name);
            if let Some(v) = v_label { out.key_val(server_info::KEY_LABEL, v); }
            out.key_val(server_info::KEY_STATE, v_state);
            out.key_val(server_info::KEY_IS_LOCAL, v_is_local);
            out.key_val(server_info::KEY_CURRENT, v_current);
            if let Some(v) = v_version { out.key_val(server_info::KEY_VERSION, v); }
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
