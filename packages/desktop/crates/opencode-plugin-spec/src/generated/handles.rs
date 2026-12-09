//! Opaque numeric handles and host-object marker types.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

use serde::{Deserialize, Serialize};

/// An image the host holds, for `ui.image` and `ui.surface`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ImageId(pub u32);

/// A video playback handle from the `Video` service, for `ui.video`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VideoId(pub u32);

/// A value the host saves for this plugin with the app's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreValue;

/// A value the host saves for this plugin per session. Each keeps the 50 sessions used last (read or set): a 51st session's value replaces the one used longest ago.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionStoreValue;

/// One toast the plugin showed. It closes when the plugin goes away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToastHandle;

/// A loopback endpoint that turns `SSH_ASKPASS` prompts into signals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AskpassListener;

/// A live client WebSocket connection supervised by the host. Automatically closed when the owning plugin half reloads or stops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebSocketHandle;
