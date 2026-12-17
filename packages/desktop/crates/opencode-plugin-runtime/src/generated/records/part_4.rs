//! Static property keys, field decoders, and directional encoders for bound contract records (part 4).
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsError, JsResult};

use crate::bindings::{EncodeData, EncodeVal, data_from_pairs, val_from_pairs};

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
        let pairs = [
            (window_info::KEY_ID, Some(self.id.encode_val(ctx))),
            (window_info::KEY_TITLE, Some(self.title.encode_val(ctx))),
            (window_info::KEY_OPEN, Some(self.open.encode_val(ctx))),
            (window_info::KEY_FOCUSED, Some(self.focused.encode_val(ctx))),
        ];
        val_from_pairs(ctx, &pairs)
    }
}

/// Static property keys for `WriteFileResult` (zero dynamic key interning).
pub mod write_file_result {
    use rune_psychoscript::bridge::Key;
    pub const KEY_OK: Key = Key::new("ok");
    pub const KEY_ERROR: Key = Key::new("error");
}

impl EncodeData for spec::WriteFileResult {
    #[allow(clippy::manual_map)]
    fn encode_data(self) -> Data {
        data_from_pairs(&mut [
            (write_file_result::KEY_OK.as_str(), Some(self.ok.encode_data())),
            (write_file_result::KEY_ERROR.as_str(), match self.error { Some(v) => Some(v.encode_data()), None => None }),
        ])
    }
}
