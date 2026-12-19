//! The window's embedded Chromium 156 browser (`browser_pane::BrowserHost`): its pages, the
//! session each belongs to, the engine's background download, the DevTools calls in flight, and
//! the `experimental.browser` RPC driver.
//!
//! On `wasm32`, no CEF sidecar engine exists (`EngineStatus::Unsupported`), so `browser-pane` is
//! omitted and only the cross-target host boundary, link routing, and empty persistence module
//! are compiled.

#![forbid(unsafe_code)]

pub mod host;
pub mod links;
pub mod persist;
#[cfg(not(target_arch = "wasm32"))]
pub mod activity;
#[cfg(not(target_arch = "wasm32"))]
pub mod app_icons;
#[cfg(not(target_arch = "wasm32"))]
pub mod audio;
#[cfg(not(target_arch = "wasm32"))]
pub mod comment;
#[cfg(not(target_arch = "wasm32"))]
mod comment_describe;
#[cfg(not(target_arch = "wasm32"))]
pub mod context_menu;
#[cfg(not(target_arch = "wasm32"))]
pub mod cookie_import;
#[cfg(not(target_arch = "wasm32"))]
mod cookie_migration;
#[cfg(not(target_arch = "wasm32"))]
pub mod extensions;
#[cfg(not(target_arch = "wasm32"))]
pub mod keys;
#[cfg(not(target_arch = "wasm32"))]
pub mod openers;
#[cfg(not(target_arch = "wasm32"))]
pub mod poll;
#[cfg(not(target_arch = "wasm32"))]
pub mod poll_fast;
#[cfg(not(target_arch = "wasm32"))]
pub mod preview;
#[cfg(not(target_arch = "wasm32"))]
mod preview_pool;
#[cfg(not(target_arch = "wasm32"))]
pub mod prompts;
#[cfg(not(target_arch = "wasm32"))]
pub mod residency;
#[cfg(not(target_arch = "wasm32"))]
pub mod rpc;
#[cfg(not(target_arch = "wasm32"))]
pub mod view;

/// The browser plugin's id: its tabs key as `browser:<page id>`.
pub const PLUGIN: &str = "browser";

#[cfg(not(target_arch = "wasm32"))]
mod state {
    use std::collections::HashMap;

    use browser_pane::BrowserHost;
    use opencode_kit::servers::ServerKey;
    use rune::time::Instant;
    use rustc_hash::{FxHashMap, FxHashSet};

    /// Maximum buffered mutations while `history.sqlite` opens or loads off the UI thread.
    const MAX_PENDING_HISTORY_OPS: usize = 4_096;

    /// One history write buffered while `HistoryStore` is opening or loading its index off-UI.
    pub enum PendingHistoryOp {
        Visit { url: String, title: String, typed: bool },
        Retitle { url: String, title: String },
        Adopt(Vec<(String, String)>),
        Remove(String),
        Clear,
        Add(Vec<browser_pane::history::PageVisit>),
    }

    /// What work the in-flight background history worker is executing (and whether to prepare next).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum HistoryLoadMode {
        /// Opening `history.sqlite` only; keeps `PageIndex` unloaded until a search or prepare.
        OpenOnly,
        /// Opening `history.sqlite`; a prepare or search arrived mid-flight, so load `PageIndex` next.
        OpenThenPrepare,
        /// Opening (or reusing) the store and running `prepare()` off the UI thread.
        Preparing,
    }

    /// Transient queue owned by [`HistorySlot::Loading`] while the background worker runs.
    pub struct PendingHistory {
        pub id: u64,
        pub mode: HistoryLoadMode,
        pub ops: Vec<PendingHistoryOp>,
        pub notify_search: bool,
    }

    impl PendingHistory {
        /// Appends `op` in arrival order. `Clear` drops superseded non-`Adopt` writes so a user's
        /// clear request is never lost even when the queue is full (keeping `Adopt` so the one-time
        /// migration marker still commits before `DELETE FROM pages`); `Add` (explicit browser
        /// import) is preserved up to 8 queued batches.
        pub fn push(&mut self, op: PendingHistoryOp) -> bool {
            match op {
                PendingHistoryOp::Clear => {
                    self.ops.retain(|item| matches!(item, PendingHistoryOp::Adopt(_)));
                    self.ops.push(PendingHistoryOp::Clear);
                    true
                }
                PendingHistoryOp::Add(pages) => {
                    let queued_adds = self
                        .ops
                        .iter()
                        .filter(|item| matches!(item, PendingHistoryOp::Add(_)))
                        .count();
                    if queued_adds < 8 {
                        self.ops.push(PendingHistoryOp::Add(pages));
                        true
                    } else {
                        false
                    }
                }
                other if self.ops.len() < MAX_PENDING_HISTORY_OPS => {
                    self.ops.push(other);
                    true
                }
                _ => false,
            }
        }
    }

    /// Lifecycle state of the window's SQLite browsing history store (`None` = unopened).
    ///
    /// Stored inside `RefCell<Option<HistorySlot>>` on [`BrowserPane`] so existing close, memory
    /// reclaim, and perf breakdown callers (`*h = None`, `h.as_mut()`, `h.as_ref()`) keep working
    /// without edits. Both payloads are boxed so `Option<HistorySlot>` stays 16 bytes inline.
    pub enum HistorySlot {
        Loading(Box<PendingHistory>),
        Ready(Box<browser_pane::history::HistoryStore>),
        Failed,
    }

    impl HistorySlot {
        /// Drops the in-memory omnibox `PageIndex` when ready (no-op otherwise).
        pub fn evict_index(&mut self) {
            if let Self::Ready(store) = self {
                store.evict_index();
            }
        }

        /// Schedules an off-UI WAL checkpoint when ready (no-op otherwise).
        pub fn checkpoint_idle(&mut self) {
            if let Self::Ready(store) = self {
                store.checkpoint_idle();
            }
        }

        /// Approximate heap bytes held by the loaded `PageIndex` (`0` unless ready).
        pub fn index_bytes(&self) -> usize {
            match self {
                Self::Ready(store) => store.index_bytes(),
                Self::Loading(_) | Self::Failed => 0,
            }
        }
    }

    /// One DevTools call in flight for a plugin or MCP tool.
    pub struct PendingDevtools {
        pub done: rune_psychoscript::Completer,
        pub deadline: Instant,
        pub tab_id: u64,
        pub is_dialog: bool,
    }

    #[derive(Default)]
    pub struct BrowserPane {
        pub host: BrowserHost,
        /// Each `(server, session)` pair's pages, oldest first.
        pub session_tabs: HashMap<(ServerKey, String), Vec<u64>>,
        /// DevTools calls a plugin waits on, by the engine's request id.
        pub devtools: FxHashMap<u64, PendingDevtools>,
        /// Settings > Browser's cookie import, Clear browsing data and cookie count (`cookie_import`).
        pub cookies: super::cookie_import::CookieJobs,
        /// Each other browser's icon and the browsers' list for Settings > Browser, read off the UI thread (`app_icons`).
        pub app_icons: super::app_icons::AppIcons,
        /// Last observed plugin store version for `plugin.browser/rune.sitePermissions`.
        pub site_permissions_version: u64,
        /// The store generation `plugin.browser/preferences`' mute rules were last read at.
        pub audio_prefs_gen: Option<u64>,
        /// Async preview proxy errors `(tab_id, binding_generation, code)` (e.g. artifact 404).
        pub preview_errors: Option<(
            std::sync::mpsc::Sender<(u64, u64, String)>,
            std::sync::mpsc::Receiver<(u64, u64, String)>,
        )>,
        /// Per-tab server & grant-liveness bindings for `PreviewFetch` (strictly bound by `tab_id`
        /// to the owning session's live server — never consulting the window's active server).
        pub preview_bindings: FxHashMap<u64, super::preview::PreviewTabBinding>,
        /// Monotonic generation assigned to each `PreviewTabBinding` to guard `preview_errors`.
        pub next_preview_gen: u64,
        /// Active host-owned app-scheme link reviews keyed by `tab_id` (rendered natively above
        /// the browser panel with a 128-bit CSPRNG token and 500 ms visible+stationary guard).
        pub active_app_reviews: std::cell::RefCell<FxHashMap<u64, super::links::AppLinkReview>>,
        /// Persistent SQLite browsing history store (`history.sqlite`), opened off the UI thread.
        pub history: std::cell::RefCell<Option<HistorySlot>>,
        /// Serializes human download OS Save dialogs (`EngineMsg::DownloadSaveRequest`) one at a time.
        pub save_dialog_open: bool,
        /// Tabs an agent opened or drove while hidden (`machine.ts` `unseen`, blue `tab.activity` dot).
        pub unseen_tabs: FxHashSet<u64>,
        /// Tabs whose strip close is in flight (`UP-148` `strip.closing`) so reconciliation never re-adds them.
        pub closing_tabs: FxHashSet<u64>,
        /// Tabs a page opened (`PopupOpen`): one whose first navigation only became a download
        /// closes itself once the download has its place (official `closesUnshown`).
        pub page_opened_tabs: FxHashSet<u64>,
        /// Chrome-style opener chains and initial `"New tab"` title holds (`UP-118`).
        pub openers: super::openers::TabOpeners,
        /// Floating element-comment spotlight/editor and whole-page note editor (`panel.tsx:1525-1665`).
        pub overlay: super::comment::BrowserOverlay,
        /// True while Site information popover is on View 2 ("Site settings") so Escape steps back.
        pub site_detailed: bool,
        /// Live Shift key state tracked in `home_modifiers` for synchronous Shift+Click checks.
        pub shift_held: bool,
        /// Window visibility and close-slide grace state for multi-pane browser throttling.
        pub visibility: super::poll::BrowserVisibilityState,
        /// Browser tab IDs rendered via `ui.browserSurface` inside each visible `(panel_sid, panel_key)`
        /// (ensures third-party plugins rendering browser surfaces stay awake while visible).
        pub panel_surfaces: std::cell::RefCell<HashMap<(String, String), Vec<u64>>>,
        /// One-shot auto-wake retry guard for hibernated `RemoteServer` tabs refused with
        /// `browser.proxy.required`, keyed by `tab_id -> "host:port"` so persistent engine refusals
        /// never loop while a fresh tunnel port still auto-recovers once.
        pub proxy_wake_tried: FxHashMap<u64, String>,
        /// Saved tab ID -> rekeyed runtime tab ID while Stage B lazy favicons hydrate.
        pub restored_id_map: FxHashMap<u64, u64>,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use state::{BrowserPane, HistoryLoadMode, HistorySlot, PendingDevtools, PendingHistory, PendingHistoryOp};
