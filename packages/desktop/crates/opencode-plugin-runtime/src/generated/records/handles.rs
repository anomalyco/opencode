//! Directional encoders for opaque numeric handles and static key tables for bound host objects.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use opencode_plugin_spec as spec;
use rune_psychoscript::Data;
use rune_psychoscript::bridge::{HostCtx, Key, Val};

use crate::bindings::{EncodeData, EncodeVal};

impl EncodeVal for spec::ImageId {
    #[inline]
    fn encode_val(self, _ctx: &mut HostCtx<'_>) -> Val {
        Val::from(self.0)
    }
}

impl EncodeData for spec::ImageId {
    #[inline]
    fn encode_data(self) -> Data {
        Data::Integer(i64::from(self.0))
    }
}

impl EncodeVal for spec::VideoId {
    #[inline]
    fn encode_val(self, _ctx: &mut HostCtx<'_>) -> Val {
        Val::from(self.0)
    }
}

/// Static member keys for host object `AskpassListener` (zero dynamic key interning).
pub mod askpass_listener {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ENV: Key = Key::new("Env");
    pub const KEY_PROMPTED: Key = Key::new("Prompted");
    pub const KEY_CLEARED: Key = Key::new("Cleared");
    pub const KEY_CLOSE: Key = Key::new("Close");
}

/// Static member keys for host object `SessionStoreValue` (zero dynamic key interning).
pub mod session_store_value {
    use rune_psychoscript::bridge::Key;
    pub const KEY_GET: Key = Key::new("Get");
    pub const KEY_SET: Key = Key::new("Set");
    pub const KEY_VERSION: Key = Key::new("Version");
    pub const KEY_CHANGED: Key = Key::new("Changed");
}

/// Static member keys for host object `StoreValue` (zero dynamic key interning).
pub mod store_value {
    use rune_psychoscript::bridge::Key;
    pub const KEY_GET: Key = Key::new("Get");
    pub const KEY_SET: Key = Key::new("Set");
    pub const KEY_VERSION: Key = Key::new("Version");
    pub const KEY_CHANGED: Key = Key::new("Changed");
}

/// Static member keys for host object `ToastHandle` (zero dynamic key interning).
pub mod toast_handle {
    use rune_psychoscript::bridge::Key;
    pub const KEY_DISMISS: Key = Key::new("Dismiss");
    pub const KEY_UPDATE: Key = Key::new("Update");
}

/// Static member keys for host object `WebSocketHandle` (zero dynamic key interning).
pub mod web_socket_handle {
    use rune_psychoscript::bridge::Key;
    pub const KEY_SEND: Key = Key::new("Send");
    pub const KEY_CLOSE: Key = Key::new("Close");
    pub const KEY_STATE: Key = Key::new("State");
    pub const KEY_OPENED: Key = Key::new("Opened");
    pub const KEY_MESSAGE: Key = Key::new("Message");
    pub const KEY_CLOSED: Key = Key::new("Closed");
    pub const KEY_ERROR: Key = Key::new("Error");
}
