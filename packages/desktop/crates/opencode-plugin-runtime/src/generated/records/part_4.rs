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
