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

/// An event source. Connections disconnect on their own when the plugin half that made them goes away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signal;

/// A contribution a plugin added. The host withdraws it when the plugin half goes away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contribution;

/// A contract another plugin provides, followed live.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Live;

/// A process the host supervises. The host kills it when the plugin half that started it goes away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessHandle;

/// A value the host saves for this plugin with the app's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreValue;

/// A value the host saves for this plugin per session. Each keeps the 50 sessions used last (read or set): a 51st session's value replaces the one used longest ago.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionStoreValue;

/// One toast the plugin showed. It closes when the plugin goes away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToastHandle;

/// A file open for `ui.codeView`. The host closes it when the plugin half goes away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeDocument;

/// A folder's tree for `ui.fileTree`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileTreeModel;

/// A set of changes for `ui.diffView`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffDocument;

/// A terminal session for `ui.terminalSurface`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PtySession;

/// A terminal stream a plugin feeds and `ui.terminalSurface` shows through its `Session`. No process runs behind it: the plugin owns the bytes, and the stream dies with its plugin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalStream;

/// A page in the app's browser, for `ui.browserSurface`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BrowserTab;

/// Keeps the display awake while held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerLock;

/// A loopback endpoint that turns `SSH_ASKPASS` prompts into signals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AskpassListener;

/// A live client WebSocket connection supervised by the host. Automatically closed when the owning plugin half reloads or stops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebSocketHandle;

/// An active filesystem watcher confined to the active workspace. Automatically closed when the owning plugin half reloads or stops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchHandle;
