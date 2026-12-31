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

#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
pub mod askpass_listener {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ENV: Key = Key::new("Env");
    pub const KEY_PROMPTED: Key = Key::new("Prompted");
    pub const KEY_CLEARED: Key = Key::new("Cleared");
    pub const KEY_CLOSE: Key = Key::new("Close");
}

/// Static member keys for host object `BrowserTab` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod browser_tab {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("Id");
    pub const KEY_IS_OPEN: Key = Key::new("IsOpen");
    pub const KEY_URL: Key = Key::new("Url");
    pub const KEY_TITLE: Key = Key::new("Title");
    pub const KEY_LOADING: Key = Key::new("Loading");
    pub const KEY_CAN_GO_BACK: Key = Key::new("CanGoBack");
    pub const KEY_CAN_GO_FORWARD: Key = Key::new("CanGoForward");
    pub const KEY_ZOOM: Key = Key::new("Zoom");
    pub const KEY_INSPECTING: Key = Key::new("Inspecting");
    pub const KEY_FILES: Key = Key::new("Files");
    pub const KEY_LOAD_ERROR: Key = Key::new("LoadError");
    pub const KEY_REFUSAL: Key = Key::new("Refusal");
    pub const KEY_REJECTED: Key = Key::new("Rejected");
    pub const KEY_NAVIGATE: Key = Key::new("Navigate");
    pub const KEY_BACK: Key = Key::new("Back");
    pub const KEY_FORWARD: Key = Key::new("Forward");
    pub const KEY_RELOAD: Key = Key::new("Reload");
    pub const KEY_STOP: Key = Key::new("Stop");
    pub const KEY_SET_ZOOM: Key = Key::new("SetZoom");
    pub const KEY_INSPECT: Key = Key::new("Inspect");
    pub const KEY_VIEWPORT: Key = Key::new("Viewport");
    pub const KEY_SET_VIEWPORT: Key = Key::new("SetViewport");
    pub const KEY_HIGHLIGHT: Key = Key::new("Highlight");
    pub const KEY_SHOW: Key = Key::new("Show");
    pub const KEY_CLOSE: Key = Key::new("Close");
    pub const KEY_DEVTOOLS_ASYNC: Key = Key::new("DevtoolsAsync");
    pub const KEY_SITE_COOKIES_ASYNC: Key = Key::new("SiteCookiesAsync");
    pub const KEY_CLEAR_SITE_ASYNC: Key = Key::new("ClearSiteAsync");
    pub const KEY_READ_FILE_ASYNC: Key = Key::new("ReadFileAsync");
}

/// Static member keys for host object `CodeDocument` (zero dynamic key interning).
pub mod code_document {
    use rune_psychoscript::bridge::Key;
    pub const KEY_PATH: Key = Key::new("Path");
    pub const KEY_VERSION: Key = Key::new("Version");
    pub const KEY_MISSING: Key = Key::new("Missing");
    pub const KEY_BINARY: Key = Key::new("Binary");
    pub const KEY_RELOAD: Key = Key::new("Reload");
    pub const KEY_CLOSE: Key = Key::new("Close");
    pub const KEY_CHANGED: Key = Key::new("Changed");
}

/// Static member keys for host object `Contribution` (zero dynamic key interning).
pub mod contribution {
    use rune_psychoscript::bridge::Key;
    pub const KEY_WITHDRAW: Key = Key::new("Withdraw");
    pub const KEY_REFRESH: Key = Key::new("Refresh");
}

/// Static member keys for host object `DiffDocument` (zero dynamic key interning).
pub mod diff_document {
    use rune_psychoscript::bridge::Key;
    pub const KEY_TOTALS: Key = Key::new("Totals");
    pub const KEY_FILES: Key = Key::new("Files");
    pub const KEY_SET_SOURCE: Key = Key::new("SetSource");
    pub const KEY_SOURCE: Key = Key::new("Source");
    pub const KEY_SOURCES: Key = Key::new("Sources");
    pub const KEY_STATUS: Key = Key::new("Status");
    pub const KEY_RETRY: Key = Key::new("Retry");
    pub const KEY_ERROR: Key = Key::new("Error");
    pub const KEY_ACTIVE: Key = Key::new("Active");
    pub const KEY_FOCUS: Key = Key::new("Focus");
    pub const KEY_TREE: Key = Key::new("Tree");
    pub const KEY_LOADING: Key = Key::new("Loading");
    pub const KEY_VERSION: Key = Key::new("Version");
    pub const KEY_CLOSE: Key = Key::new("Close");
    pub const KEY_CHANGED: Key = Key::new("Changed");
}

/// Static member keys for host object `FileTreeModel` (zero dynamic key interning).
pub mod file_tree_model {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ROOT: Key = Key::new("Root");
    pub const KEY_EXPAND: Key = Key::new("Expand");
    pub const KEY_COLLAPSE: Key = Key::new("Collapse");
    pub const KEY_SET_FILTER: Key = Key::new("SetFilter");
    pub const KEY_FIND: Key = Key::new("Find");
    pub const KEY_REVEAL: Key = Key::new("Reveal");
    pub const KEY_REFRESH: Key = Key::new("Refresh");
    pub const KEY_VERSION: Key = Key::new("Version");
    pub const KEY_CLOSE: Key = Key::new("Close");
    pub const KEY_CHANGED: Key = Key::new("Changed");
}

/// Static member keys for host object `Live` (zero dynamic key interning).
pub mod live {
    use rune_psychoscript::bridge::Key;
    pub const KEY_STATE: Key = Key::new("State");
    pub const KEY_GET: Key = Key::new("Get");
    pub const KEY_GENERATION: Key = Key::new("Generation");
    pub const KEY_CHANGED: Key = Key::new("Changed");
}

/// Static member keys for host object `PowerLock` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod power_lock {
    use rune_psychoscript::bridge::Key;
    pub const KEY_RELEASE: Key = Key::new("Release");
}

/// Static member keys for host object `ProcessHandle` (zero dynamic key interning).
#[cfg(not(target_arch = "wasm32"))]
pub mod process_handle {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("Id");
    pub const KEY_RUNNING: Key = Key::new("Running");
    pub const KEY_WRITE: Key = Key::new("Write");
    pub const KEY_WRITE_BYTES: Key = Key::new("WriteBytes");
    pub const KEY_KILL: Key = Key::new("Kill");
    pub const KEY_WAIT_ASYNC: Key = Key::new("WaitAsync");
    pub const KEY_OUTPUT: Key = Key::new("Output");
    pub const KEY_OUTPUT_BYTES: Key = Key::new("OutputBytes");
    pub const KEY_EXITED: Key = Key::new("Exited");
}

/// Static member keys for host object `PtySession` (zero dynamic key interning).
pub mod pty_session {
    use rune_psychoscript::bridge::Key;
    pub const KEY_ID: Key = Key::new("Id");
    pub const KEY_TITLE: Key = Key::new("Title");
    pub const KEY_RUNNING: Key = Key::new("Running");
    pub const KEY_WRITE: Key = Key::new("Write");
    pub const KEY_CLOSE: Key = Key::new("Close");
    pub const KEY_EXITED: Key = Key::new("Exited");
    pub const KEY_TITLE_CHANGED: Key = Key::new("TitleChanged");
}

/// Static member keys for host object `SessionStoreValue` (zero dynamic key interning).
pub mod session_store_value {
    use rune_psychoscript::bridge::Key;
    pub const KEY_GET: Key = Key::new("Get");
    pub const KEY_SET: Key = Key::new("Set");
    pub const KEY_VERSION: Key = Key::new("Version");
    pub const KEY_CHANGED: Key = Key::new("Changed");
}

/// Static member keys for host object `Signal` (zero dynamic key interning).
pub mod signal {
    use rune_psychoscript::bridge::Key;
    pub const KEY_CONNECT: Key = Key::new("Connect");
    pub const KEY_ONCE: Key = Key::new("Once");
    pub const KEY_WAIT: Key = Key::new("Wait");
}

/// Static member keys for host object `StoreValue` (zero dynamic key interning).
pub mod store_value {
    use rune_psychoscript::bridge::Key;
    pub const KEY_GET: Key = Key::new("Get");
    pub const KEY_SET: Key = Key::new("Set");
    pub const KEY_VERSION: Key = Key::new("Version");
    pub const KEY_CHANGED: Key = Key::new("Changed");
}

/// Static member keys for host object `TerminalStream` (zero dynamic key interning).
pub mod terminal_stream {
    use rune_psychoscript::bridge::Key;
    pub const KEY_SESSION: Key = Key::new("Session");
    pub const KEY_FEED: Key = Key::new("Feed");
    pub const KEY_SET_TITLE: Key = Key::new("SetTitle");
    pub const KEY_EXIT: Key = Key::new("Exit");
    pub const KEY_INPUT: Key = Key::new("Input");
    pub const KEY_RESIZED: Key = Key::new("Resized");
}

/// Static member keys for host object `ToastHandle` (zero dynamic key interning).
pub mod toast_handle {
    use rune_psychoscript::bridge::Key;
    pub const KEY_DISMISS: Key = Key::new("Dismiss");
    pub const KEY_UPDATE: Key = Key::new("Update");
}

/// Static member keys for host object `WatchHandle` (zero dynamic key interning).
pub mod watch_handle {
    use rune_psychoscript::bridge::Key;
    pub const KEY_CLOSE: Key = Key::new("Close");
    pub const KEY_CHANGED: Key = Key::new("Changed");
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
