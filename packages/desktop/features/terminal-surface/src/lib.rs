//! Native Ghostty-VT terminal surface (`⌃\``): grid rendering, workspace tabs, persistence,
//! shell integration prompt marks, inline tab rename, find bar, hyperlinks, paste guard,
//! context menus, narrow mobile view, and theme/knob sync.

#![forbid(unsafe_code)]

pub mod calls;
pub mod draw;
pub mod find;
mod host;
pub mod grid;
pub mod idle_detach;
pub mod input;
pub mod integration;
pub mod links;
pub mod machines;
pub mod memory;
pub mod menu;
pub mod mount;
pub mod narrow;
pub mod ops;
pub mod osc8;
pub mod paste;
pub mod persist;
pub mod poll;
pub mod rename;
pub mod retained;
pub mod side_ops;
#[cfg(target_arch = "wasm32")]
pub mod split_bridge;
pub mod streams;
pub mod touch_keys;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use opencode_kit::persistent_pty::{PersistentPtyInfo, TerminalCreate};
use rune::machine::{Attempt, Effects};
use rune::{TextEdit, TextStyle, Tx};
use rune_knobs::{Group, Knob};
use opencode_ui::palette::Pal;
use terminal::{StreamHandle, TerminalTheme};

pub use grid::set_custom_font;
pub use host::{TerminalKeyIntercept, TerminalSurfaceHost};
pub use idle_detach::{DetachedSession, IDLE_DETACH_SECS, MAX_MOUNTED_BG_WORKSPACES, TabSession};
pub use machines::{
    BLINK_IDLE_SECS, Bell, BellEffect, BellEvent, BlinkEffect, BlinkEvent, CursorBlink, FocusClaim,
    FocusClaimEffect, FocusClaimEvent, ScreenFocus, ScreenFocusEvent, StoryStage, StoryStageEvent,
};
pub use retained::{OuterShellStamp, outer_shell_stamp};
pub use ops::{
    active_terminal_workspace_key, adopt_terminal, apply_reply, close_terminal_tab,
    ensure_workspace_ready, execute_job, focus_terminal_surface, insert_stream_terminal,
    live_terminals, new_terminal_in, open_terminal_for_session, select_adjacent_terminal_tab,
    select_session_terminal, select_terminal_tab, server_id_str, start_terminal, terminal_dark,
    terminal_tab_mut, terminal_waker, terminal_workspace_key_for_session,
};
pub use paste::{PASTE_OVERLAY_ID, answer_paste, paste_into_terminal};
pub use persist::{ensure_terminal_workspace_hydrated, load_persisted_terminals, queue_terminal_save};
pub use poll::poll_terminal;
pub use rename::stamp as rename_stamp;
pub use side_ops::{
    PLUGIN, apply_pty_event, create_terminal_tab, dispatch_terminal_leader_chrome, ime_terminal,
    key_terminal, on_focus, paste_focused_terminal, poll_panel, surface, tab_label, terminal_focus,
    toggle_terminal,
};
pub use touch_keys::{CTRL_DOUBLE_TAP_WINDOW, CtrlEffect, CtrlEvent, CtrlLatch};

use persist::StoredWorkspace;

pub const MAX_TERMINAL_WORKSPACES: usize = 20;

/// Default workspace key used by Storybook terminal stages.
pub const STORY_WORKSPACE_KEY: &str = "story\0/workspace/lumen";

/// Tab title style matching Desktop's tabular panel strip (`tabs.css:313`).
pub const TAB_UI: TextStyle = opencode_ui::style::UI.features("\"tnum\"");

pub const TERM_FONT: Knob = Knob::choice(
    "Terminal font",
    &["Commit Mono", "IBM Plex Mono", "SF Mono", "OpenMono"],
    3,
)
.about("Monospace font family in the terminal")
.hints(&[
    "Kit's Ghostty Commit Mono face",
    "System IBM Plex Mono face (falls back to OpenMono)",
    "macOS SF Mono system face",
    "Desktop's bundled OpenMono with Nerd Fonts icons",
]);

pub const TERM_SIZE: Knob = Knob::new("Font size", 10.0, 22.0, 14.0)
    .step(0.5)
    .about("Terminal font size in points");

pub const TERM_LINE_HEIGHT: Knob = Knob::new("Line height", 1.0, 2.0, 1.0)
    .step(0.05)
    .about("Terminal cell height multiplier");

pub const TERMINAL_KNOBS: &[Knob] = &[TERM_FONT, TERM_SIZE, TERM_LINE_HEIGHT];

/// Terminal knob group for the Storybook `Terminal/Pane` stage (not registered in `⌥⇧⌘K`).
pub const TERMINAL_GROUP: Group = Group::new("Terminal", "terminal", TERMINAL_KNOBS);

/// Target pane slot inside a session's side/split/bottom regions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaneTarget {
    Side,
    Split,
    Bottom,
}

/// One entry in a terminal right-click context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuEntry {
    Item { id: &'static str, label: &'static str, enabled: bool },
    Separator,
}

/// Context menu specification passed to [`TerminalSurfaceHost::open_context_menu`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuSpec {
    pub label: &'static str,
    pub entries: Vec<ContextMenuEntry>,
}

/// Callback invoked when a context menu closes with the picked item ID (or `None` when dismissed).
pub type ContextMenuPick = Box<dyn FnOnce(&mut dyn TerminalSurfaceHost, Option<&str>, &mut Tx)>;

/// Off-thread PTY REST API work scheduled through [`TerminalSurfaceHost::spawn_job`].
#[derive(Clone, Debug)]
pub enum TerminalJob {
    /// Renames persistent PTY `pty_id` (`PUT /api/experimental/persistent-pty/:id`).
    Rename {
        ws: String,
        pty_id: String,
        title: Option<String>,
        attempt: Attempt,
    },
    /// Terminates and removes persistent PTY `pty_id` (`DELETE /api/experimental/persistent-pty/:id`).
    Remove {
        pty_id: String,
    },
    /// Lists `session`'s terminals (`GET /api/experimental/session/:id/terminal`) for workspace `ws`.
    List { ws: String, session: String, order: Vec<String>, active: Option<String> },
    /// Starts a terminal for `session` (`POST /api/experimental/session/:id/terminal`).
    Create { ws: String, session: String, create: TerminalCreate, launch: calls::Launch, after: calls::After },
}

/// Result of a [`TerminalJob`], delivered back on the UI thread via [`apply_reply`].
#[derive(Clone, Debug)]
pub enum TerminalReply {
    Renamed {
        ws: String,
        pty_id: String,
        attempt: Attempt,
        result: Result<PersistentPtyInfo, String>,
    },
    Removed {
        pty_id: String,
    },
    Listed { ws: String, order: Vec<String>, active: Option<String>, result: Result<Vec<PersistentPtyInfo>, String> },
    Created { ws: String, plain: bool, shell: Option<Option<String>>, after: calls::After, result: Result<PersistentPtyInfo, String> },
}

/// Link hover state on a terminal grid cell, replacing `Option<(u16, u16, bool)>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HoverLink {
    #[default]
    None,
    /// Cell under the pointer without follow modifier.
    Plain { col: u16, row: u16 },
    /// Cell under the pointer with follow modifier (Ctrl / Cmd) held.
    Followable { col: u16, row: u16 },
}

impl HoverLink {
    pub const fn at(col: u16, row: u16, follow: bool) -> Self {
        if follow {
            Self::Followable { col, row }
        } else {
            Self::Plain { col, row }
        }
    }
}

/// The appearance and theme (`Pal::theme`, `themes::generation`) the open terminals were last painted in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaintedTheme {
    pub dark: bool,
    pub theme: usize,
    pub generation: u64,
}

/// What feeds a terminal tab's VT emulator: a live server persistent PTY, a recorded/story byte
/// stream, or a local fixture shell that echoes input back into its stream.
pub enum TabBackend {
    /// Connected to a persistent PTY on the server (`TerminalSession::spawn_persistent_pty`).
    PersistentPty,
    /// Fed by an in-process byte stream (Storybook stages, offline hydrated recordings).
    Stream(StreamHandle),
    /// Fixture-mode echo shell backed by an in-process byte stream.
    FixtureShell(StreamHandle),
}

impl TabBackend {
    pub fn stream(&self) -> Option<&StreamHandle> {
        match self {
            Self::PersistentPty => None,
            Self::Stream(handle) | Self::FixtureShell(handle) => Some(handle),
        }
    }

    pub fn fixture_stream(&self) -> Option<&StreamHandle> {
        match self {
            Self::FixtureShell(handle) => Some(handle),
            Self::PersistentPty | Self::Stream(_) => None,
        }
    }
}


pub struct TerminalTab {
    pub id: String,
    pub title: String,
    pub title_number: usize,
    pub custom_title: bool,
    pub session: TabSession,
    pub backend: TabBackend,
    /// Interior-mutable wheel accumulator so scroll ticks stay inside `RetainedRegion`.
    pub scroll_px_accum: Cell<f32>,
    /// Interior-mutable drag state so selection moves stay inside `RetainedRegion`.
    pub drag: Cell<mount::TextDrag>,
    /// While a drag selecting text is held at the text's top or bottom edge.
    pub edge_scroll: Cell<Option<mount::EdgeScroll>>,
    /// Whether it has an attachment (`surface-machine.ts`).
    pub mount: mount::Mount,
    pub(crate) fit: Cell<mount::Fit>,
    /// What the input method composes at the cursor, while it composes.
    pub preedit: Option<input::Preedit>,
    /// The folder the shell started in (the server's `cwd`), for links before it reports one.
    pub cwd: String,
    /// The find bar's field, while it's open.
    pub find: Option<TextEdit>,
    /// Whether it had the keyboard at the last poll, for focus reports (`?1004`).
    pub(crate) focused: Cell<bool>,
    /// The cell under the pointer and whether the follow modifier (Ctrl, ⌘ on macOS) was held:
    /// the link there (`links::span`) is underlined, and followable with the modifier.
    /// Interior-mutable so link-highlight updates splice via `RetainedRegion` without dirtying `TerminalPane`.
    pub hover: Cell<HoverLink>,
    /// Where the quote last taken with its comment editor came from (`grid::quote`).
    pub(crate) quote_source: Cell<Option<grid::QuoteSource>>,
    /// `RetainedRegion` islands, reactive `Selector`, and IME sync state (`retained.rs`).
    pub(crate) retained: retained::TabRetained,
}

impl TerminalTab {
    pub fn display_title(&self) -> String {
        if !self.title.trim().is_empty() {
            self.title.clone()
        } else {
            opencode_i18n::t!("plugin.terminal.title.numbered", number = self.title_number.max(1))
        }
    }

    /// Asks the session for the pane's grid when it changed (the worker debounces it).
    pub fn ensure_fit(&self, cols: u16, rows: u16, cw_px: u32, ch_px: u32) {
        if !self.session.is_attached() {
            self.fit.set(mount::Fit::Unmeasured);
            return;
        }
        let prev = self.fit.get();
        let next = mount::Fit::Fitted { cols, rows, cell_px: (cw_px, ch_px) };
        if prev != next {
            self.fit.set(next);
            self.session.resize(cols, rows, cw_px, ch_px);
            if let mount::Fit::Fitted { rows: prev_rows, .. } = prev
                && rows < prev_rows
            {
                let snap = self.session.peek();
                if snap.cursor.in_viewport && !snap.scrollbar.at_bottom {
                    self.session.scroll(terminal::ScrollOp::Bottom);
                }
            }
        }
    }
}

/// One session's terminals (Desktop keeps them per session, on the server).
#[derive(Default)]
pub struct TerminalWorkspace {
    /// Where the session's shells start.
    pub directory: String,
    pub active: Option<String>,
    pub tabs: Vec<TerminalTab>,
    /// Why the server's terminals couldn't be listed or started; shown instead of a shell.
    pub failure: Option<String>,
    /// The server call these terminals wait for (`calls`).
    pub call: calls::Call,
    /// Explicit active/hidden residency on `host.clock()` for background idle-detachment.
    pub(crate) activity: idle_detach::WorkspaceActivity,
    /// A plugin's own terminal streams, keyed by the stream's namespaced id instead of a
    /// session: drawn on demand by `ui.terminalSurface`, never listed, never persisted, and
    /// reaped with the plugin half that opened them — LRU eviction never touches them.
    pub plugin_stream: bool,
}

impl TerminalWorkspace {
    pub fn next_title_number(&self) -> usize {
        let tab_num = |t: &TerminalTab| {
            if t.title_number > 0 {
                Some(t.title_number)
            } else {
                persist::number_from_title(&t.title)
            }
        };
        let mut mask = 0u64;
        for t in &self.tabs {
            if let Some(n) = tab_num(t)
                && (1..=64).contains(&n)
            {
                mask |= 1u64 << (n - 1);
            }
        }
        if mask != u64::MAX {
            return (mask.trailing_ones() as usize) + 1;
        }
        let limit = self.tabs.len().saturating_add(1);
        (65..=limit)
            .find(|&n| !self.tabs.iter().any(|t| tab_num(t) == Some(n)))
            .unwrap_or(limit)
    }
}

#[derive(Default)]
pub struct TerminalPane {
    pub workspaces: HashMap<String, TerminalWorkspace>,
    pub stored: HashMap<String, StoredWorkspace>,
    /// Whether the saved workspaces were taken in.
    pub saved: persist::Saved,
    /// Workspace keys, oldest first (bounded by [`MAX_TERMINAL_WORKSPACES`]).
    pub lru_order: Vec<String>,
    /// Interior-mutable blink state so 2 Hz blink edges splice via `RetainedRegion` without
    /// bumping `Tracked<TerminalPane>`.
    pub blink: Cell<CursorBlink>,
    pub bell: Bell,
    /// The appearance and theme (`Pal::theme`, `themes::generation`) the open terminals were last painted in.
    pub last_theme: Option<PaintedTheme>,
    /// The appearance the window last drew in, resolved from the System setting; state
    /// updates have no `Cx` to ask.
    pub painted_dark: Cell<Option<bool>>,
    /// Whether the native AccessKit accessibility adapter is active for this window (synced once
    /// per root view pass via `Cx::a11y_active`, never inside a `RetainedRegion` builder).
    pub a11y_active: Cell<bool>,
    pub dirty_flag: Arc<AtomicBool>,
    pub story: StoryStage,
    /// The tab whose title is a field (`TerminalTabLabel`'s inline rename).
    pub renaming: rename::Renames,
    /// The server's connections so far: each reconnect starts the next (`machine.ts` `connections`).
    pub connections: u32,
    /// Takes an edit that lands after its find/rename bar closed: a field's `on_edit` needs somewhere to write.
    pub spare_field: TextEdit,
    /// The terminal took the keyboard (opened, toggled, clicked): keyboard focus goes to its
    /// viewport on the next poll, so Tab and F6 there are the viewport's and never trapped.
    pub focus_claim: FocusClaim,
    /// A terminal asked for before the server listed its session (`side_ops::Asked`).
    pub asked: Option<side_ops::Asked>,
    /// A paste waiting for the user to say it may run (`paste`).
    pub pending_paste: Option<paste::Pending>,
    /// An OSC 8 hyperlink click waiting for target confirmation (`osc8`).
    pub pending_osc8: Option<osc8::Pending>,
    /// Each server's own shell (by its address), once a terminal with marks needed it;
    /// `None` when it couldn't be told.
    pub server_shells: RefCell<HashMap<String, Option<String>>>,
    /// Explicit idle-trim state for hidden `GRID_ROWS` caches.
    pub(crate) grid_trim: memory::GridTrim,
    /// Explicit idle-detach scheduler for cold background `PersistentPty` workspaces.
    pub(crate) idle_detach: idle_detach::IdleDetach,
    /// Explicit mobile extra-key bar `Ctrl` modifier latch (`touch_keys`).
    pub ctrl_latch: touch_keys::CtrlLatch,
    /// Interior-mutable keyboard focus state for `grid::SCREEN_KEY` (`ScreenFocus`).
    pub(crate) screen_focus: Cell<ScreenFocus>,
    /// The last plugin-stream viewport that held the keyboard, `(ws_key, tab_id)`: a plugin's
    /// surface is not a side-strip key, so `side_ops::paste_focused_terminal` falls back to it
    /// while the screen holds focus. Interior-mutable like `blink`: recording focus must not
    /// dirty the pane.
    pub plugin_focus: RefCell<Option<(String, String)>>,
}

impl TerminalPane {
    pub fn cursor_lit(&self, clock: f64) -> bool {
        self.blink.get().is_lit(clock)
    }

    pub fn blink_state(&self) -> CursorBlink {
        self.blink.get()
    }

    #[inline]
    pub(crate) fn is_screen_focused(&self) -> bool {
        self.screen_focus.get().is_focused()
    }

    /// Clears tracked owned Kitty-protocol held keys across every tab (e.g. on window blur).
    pub fn clear_held_keys(&self) {
        for ws in self.workspaces.values() {
            for tab in &ws.tabs {
                tab.retained.clear_held_keys();
            }
        }
    }

    #[inline]
    pub(crate) fn sync_screen_focus(&self, focused: bool) -> bool {
        let mut st = self.screen_focus.get();
        let changed = st.step(ScreenFocusEvent::Changed { focused });
        self.screen_focus.set(st);
        if changed && !focused {
            for ws in self.workspaces.values() {
                for tab in &ws.tabs {
                    tab.retained.clear_held_keys();
                    if let mount::TextDrag::Reporting { button, x_bits, y_bits } = tab.drag.get() {
                        tab.drag.set(mount::TextDrag::Idle);
                        tab.retained.last_mouse_cell.set(None);
                        tab.session.send_mouse(terminal::MouseInput {
                            kind: terminal::MouseKind::Release,
                            button,
                            x_px: f32::from_bits(x_bits),
                            y_px: f32::from_bits(y_bits),
                            shift: false,
                            ctrl: false,
                            alt: false,
                            cmd: false,
                        });
                    }
                }
            }
        }
        changed
    }

    pub fn reset_blink(&mut self, clock: f64) {
        self.reset_blink_untracked(clock);
    }

    pub(crate) fn reset_blink_untracked(&self, clock: f64) {
        let mut b = self.blink.get();
        drop(b.step(BlinkEvent::Reset { now: clock }));
        self.blink.set(b);
    }

    pub(crate) fn step_blink_untracked(&self, clock: f64) -> Effects<BlinkEffect> {
        let mut b = self.blink.get();
        let eff = b.step(BlinkEvent::Tick { now: clock });
        self.blink.set(b);
        eff
    }

    pub(crate) fn touch_lru(&mut self, key: &str) {
        if self.lru_order.last().is_some_and(|k| k == key) {
            return;
        }
        if let Some(pos) = self.lru_order.iter().position(|k| k == key) {
            let existing = self.lru_order.remove(pos);
            self.lru_order.push(existing);
        } else {
            self.lru_order.push(key.to_owned());
        }
        while self.lru_order.len() > MAX_TERMINAL_WORKSPACES {
            let oldest = self.lru_order.remove(0);
            // Plugin streams live until their plugin half goes; terminal churn never evicts them.
            if self.workspaces.get(&oldest).is_some_and(|ws| ws.plugin_stream) {
                continue;
            }
            if let Some(ws) = self.workspaces.remove(&oldest) {
                for tab in &ws.tabs {
                    grid::evict_tab_rows(&tab.id);
                }
            }
            self.stored.remove(&oldest);
        }
    }

    pub(crate) fn find_field_mut(&mut self, ws_key: &str, tab_id: &str) -> &mut TextEdit {
        let Self { workspaces, spare_field, .. } = self;
        workspaces
            .get_mut(ws_key)
            .and_then(|ws| ws.tabs.iter_mut().find(|t| t.id == tab_id))
            .and_then(|t| t.find.as_mut())
            .unwrap_or(spare_field)
    }

    pub(crate) fn rename_field_on_edit(&mut self) -> &mut TextEdit {
        let Self { renaming, spare_field, .. } = self;
        renaming.on_typed_field_mut().unwrap_or(spare_field)
    }
}

pub fn theme_from_pal(p: &Pal) -> TerminalTheme {
    let base = if p.dark {
        TerminalTheme::opencode_dark()
    } else {
        TerminalTheme::opencode_light()
    };
    let fg = terminal::Rgb::from_rune(p.term_fg);
    let bg = terminal::Rgb::from_rune(p.bg_base);
    TerminalTheme {
        dark: p.dark,
        fg,
        bg,
        cursor: fg,
        selection_alpha: if p.dark { 0.25 } else { 0.20 },
        ansi_base: base.ansi_base,
    }
}

/// A session's terminals, keyed by server and session (`TerminalModel.load(session)`).
pub fn workspace_key(server_base: &str, session_id: &str) -> String {
    [server_base, "\0", session_id].concat()
}

/// Canonical panel tab key for terminal `id` (`"terminal:{id}"`).
pub fn panel_key(id: &str) -> String {
    format!("{PLUGIN}:{id}")
}

/// The last path segment of a Windows or POSIX directory.
pub fn dir_name(directory: &str) -> &str {
    Some(opencode_kit::path::basename(directory)).filter(|d| !d.is_empty()).unwrap_or("workspace")
}
