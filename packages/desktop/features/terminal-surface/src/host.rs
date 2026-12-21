use std::path::PathBuf;
use std::sync::Arc;

use opencode_kit::client::Server;
use opencode_ui::palette::Pal;
use rune::{Drag, KeyEvent, PointerPress, Tx};
use rune_knobs::Knobs;
use serde_json::Value;
use terminal::TerminalTheme;

use crate::{
    ContextMenuPick, ContextMenuSpec, PaneTarget, STORY_WORKSPACE_KEY, TerminalJob, TerminalPane,
    grid, persist, theme_from_pal,
};

/// Result of host-level terminal key interception (leader key and multi-stroke chords).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalKeyIntercept {
    /// Proceed with normal terminal key handling.
    Pass,
    /// Consumed by the host (leader arm/cancel/dispatch or multi-stroke chord).
    Consumed,
    /// Double-tap `<leader>` `<leader>`: bypass leader/app/chrome interception and send
    /// this keystroke straight to the terminal PTY.
    SendToTerminal,
    /// Skip terminal handling and let the key bubble up to the host shell (used while
    /// dispatching a leader command or `<leader> F6` focus leave).
    SkipTerminal,
}

/// Object-safe host boundary for the terminal surface, workspace tabs, persistence,
/// inline tab rename, hyperlinks, context menus, paste guard, and narrow mobile view.
pub trait TerminalSurfaceHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback + opencode_kernel::AppOverlays {
    /// Terminal pane state (tracked read).
    fn terminal(&self) -> &TerminalPane;
    /// Terminal pane state without subscribing the enclosing `rune::region` or bumping `Tracked`.
    fn terminal_untracked(&self) -> &TerminalPane {
        self.terminal()
    }
    /// Terminal pane state (tracked write — callers only invoke when mutating).
    fn terminal_mut(&mut self) -> &mut TerminalPane;
    /// Resolves the active window [`Pal`] inside isolated `RetainedRegion` splices.
    fn terminal_palette(
        &self,
        _system_dark: bool,
        _system_contrast: Option<rune::SystemContrast>,
        _increased_contrast: bool,
    ) -> Arc<Pal> {
        opencode_ui::palette::pal(
            self.terminal_untracked()
                .painted_dark
                .get()
                .unwrap_or_else(|| self.terminal_dark_default()),
        )
    }

    /// Working directory of session `sid`, if loaded.
    fn session_directory(&self, sid: &str) -> Option<&str>;
    /// Working directory of the active draft when no session directory is available.
    fn draft_directory(&self) -> &str {
        ""
    }
    /// Whether the window is currently rendering a Storybook stage rather than a live session.
    fn is_story_stage(&self) -> bool {
        false
    }
    /// Workspace key used while [`Self::is_story_stage`] is `true`.
    fn story_workspace_key(&self) -> &str {
        STORY_WORKSPACE_KEY
    }
    /// Rebuilds the story stage if its variant changed; returns `true` when rebuilt.
    fn poll_story_variant(&mut self) -> bool {
        false
    }

    /// Live OpenCode server handle when connected, or `None` in fixture mode.
    fn live_server(&self) -> Option<&Server>;
    /// Whether the currently checked-out server matches the window's active route (`false` during
    /// temporary background server checkouts such as `with_server`).
    fn is_checked_out_server_routed(&self) -> bool {
        true
    }
    /// Whether this window may create, control, or close PTYs (`false` in `--read-only` / observer mode).
    fn allows_terminal_input(&self) -> bool {
        true
    }

    /// Whether the host window has lost OS focus (for `?1004` focus-out reports).
    fn is_window_blurred(&self) -> bool {
        false
    }
    /// Background browser tabs suspend automatic terminal retries while hidden.
    fn terminal_window_visible(&self) -> bool {
        true
    }
    /// Whether the session composer currently owns keyboard focus.
    fn is_composer_focused(&self) -> bool {
        false
    }
    /// Current narrow-window width fallback when the narrow body has not laid out yet.
    fn narrow_width(&self) -> f32 {
        390.0
    }
    /// Whether the narrow mobile view is currently showing the Terminal panel (`terminal:*`)
    /// with no narrow drawer or Settings overlay covering it.
    fn narrow_terminal_active(&self) -> bool {
        false
    }

    /// Live look-and-feel knobs (`TERM_FONT`, `TERM_SIZE`).
    fn knobs(&self) -> &Knobs;
    /// Configured `(font_choice_index, custom_font_name)` from appearance settings.
    fn terminal_font(&self) -> (usize, &str) {
        (3, "")
    }
    /// Default dark/light appearance before the first frame paints.
    fn terminal_dark_default(&self) -> bool {
        false
    }
    /// Resolves the [`TerminalTheme`] for `dark` appearance.
    fn terminal_theme(&self, dark: bool) -> TerminalTheme {
        theme_from_pal(&opencode_ui::palette::pal(dark))
    }
    /// macOS: treat Option as Meta (`Esc` + key) inside the terminal.
    fn terminal_option_meta(&self) -> bool {
        false
    }
    /// Configured terminal leader chord (`terminal.leaderKey`), if any.
    fn terminal_leader_key(&self) -> Option<rune::Chord> {
        None
    }
    /// Host-level terminal key interception for leader key and multi-stroke chords.
    fn intercept_terminal_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> TerminalKeyIntercept {
        let _ = (ev, tx);
        TerminalKeyIntercept::Pass
    }
    /// Shell IDs (`integration::Shell::id`) enabled for OSC 133 prompt marks.
    fn terminal_marks(&self) -> &[String] {
        &[]
    }
    /// Directory where shell-integration helper scripts (such as `bash.sh`) may be written on local hosts.
    fn shell_integration_dir(&self) -> Option<PathBuf> {
        None
    }
    /// Reads an environment variable for local shell integration (`WSLENV`, `SHELL`).
    fn env_var(&self, name: &str) -> Option<String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            #[allow(clippy::disallowed_methods)]
            std::env::var(name).ok()
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = name;
            None
        }
    }
    /// On `wasm32`, loads bundled terminal font faces on demand when a terminal first attaches.
    fn fetch_terminal_fonts_if_wasm(&self) {}

    /// Reads a JSON value from host persistence.
    fn read_json(&self, ns: &str, key: &str) -> Option<Value> {
        let _ = (ns, key);
        None
    }
    /// Writes a JSON value to host persistence.
    fn write_json(&self, ns: &str, key: &str, value: &Value) {
        let _ = (ns, key, value);
    }
    /// Triggers async loading of storage namespace `ns` (`plugin.terminal`).
    fn load_storage_namespace(&self, ns: &str) {
        let _ = ns;
    }
    /// Returns every `(key, json_text)` row of namespace `ns` once loaded; `None` while pending.
    fn storage_items(&self, ns: &str) -> Option<Vec<(String, Arc<str>)>> {
        let _ = ns;
        None
    }
    /// Whether namespace `ns` currently has evicted cold rows or an in-flight load.
    fn storage_namespace_pending(&self, ns: &str) -> bool {
        let _ = ns;
        false
    }
    /// Background-thread batch writer used by debounced terminal persistence (`persist::flush`).
    fn terminal_storage_writer(&self) -> Option<persist::StorageBatchWriter> {
        None
    }
    /// Background-thread row reader used on demand to preserve persisted VT buffers on fallback paths.
    fn terminal_storage_reader(&self) -> Option<persist::StorageRowReader> {
        None
    }

    /// Opens a file or `file://` link clicked in terminal output for session `sid`.
    fn open_link(&mut self, sid: &str, href: &str, tx: &mut Tx) {
        let _ = (sid, href, tx);
    }
    /// Opens a web or app-scheme URL clicked in terminal output for session `sid` (routing
    /// through browser URL policy & Settings > Browser `links` preference; `shift` forces
    /// the OS default browser for valid `http(s)` URLs).
    fn open_web_link(&mut self, sid: &str, href: &str, shift: bool, tx: &mut Tx) {
        let _ = (sid, href, shift, tx);
    }
    /// Opens a right-click context menu at `press` and invokes `on_pick` when it closes.
    fn open_context_menu(
        &mut self,
        _spec: ContextMenuSpec,
        _press: PointerPress,
        _tx: &mut Tx,
        _on_pick: ContextMenuPick,
    ) {}
    /// Reads the system clipboard and pastes into terminal `(ws_key, tab_id)`.
    /// Typically delegates to [`crate::input::read_clipboard_into_terminal`].
    fn read_clipboard_for_paste(&mut self, ws_key: String, tab_id: String, tx: &mut Tx) {
        let _ = (ws_key, tab_id, tx);
    }
    /// Whether `selected` text may currently be quoted into the composer.
    fn can_quote_terminal_selection(&self, selected: &str) -> bool {
        let _ = selected;
        false
    }
    /// Adds `selected` terminal text to the composer as a quote; with `comment`, its comment
    /// editor opens, beside the rows the quote came from.
    fn quote_terminal_selection(&mut self, selected: &str, comment: Option<grid::QuotePlace>, tx: &mut Tx) {
        let _ = (selected, comment, tx);
    }
    /// Notifies assistive speech tracking that a key/IME went to terminal `(ws_key, tab_id)`.
    fn speech_terminal_key(&mut self, ws_key: &str, tab_id: &str) {
        let _ = (ws_key, tab_id);
    }

    /// Whether a registered plugin command claims `ev` before the terminal processes it.
    fn plugin_takes_chord(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        let _ = (ev, tx);
        false
    }
    /// Whether the side/bottom panel region currently holds focus.
    fn is_side_focused(&self) -> bool {
        false
    }
    /// The panel tab key currently shown in the focused side/bottom pane while that pane is open.
    fn focused_pane_shown_tab(&self) -> Option<String> {
        None
    }
    /// Whether side panel tab `key` (`"terminal:{id}"`) is currently visible on screen.
    fn side_tab_visible(&self, key: &str) -> bool {
        let _ = key;
        false
    }
    /// Whether session `sid`'s side tab strip holds any persisted `"terminal:*"` tab keys.
    fn session_has_terminal_tabs(&self, sid: &str) -> bool {
        let _ = sid;
        false
    }
    /// Estimated `(pane_width, pane_height)` in logical points before first layout for
    /// `session_id`, falling back to the foreground session when `None`.
    fn terminal_pane_estimate(&self, session_id: Option<&str>) -> (f32, f32) {
        let _ = session_id;
        (480.0, 744.0 / self.zoom().max(0.5))
    }
    /// Moves shell focus into the side pane (blurring composer) and updates active pane focus
    /// for `(sid, panel_key)` when provided.
    fn focus_side_pane(&mut self, tab: Option<(&str, &str)>) {
        let _ = tab;
    }
    /// Runs `f` while preserving the host's current keyboard focus (background tab opens).
    /// Hosts without separate focus isolation can implement this as `f(self)`.
    fn keeping_keyboard(&mut self, f: &mut dyn FnMut(&mut dyn TerminalSurfaceHost));
    /// Adds/selects side tab `key` in session `sid` (in `target` pane when specified).
    fn show_side_tab(&mut self, sid: &str, key: &str, target: Option<PaneTarget>) {
        let _ = (sid, key, target);
    }
    /// Opens side tab `key` in session `sid`, landing instantly when its pane is already visible.
    fn show_pane_tab(&mut self, sid: &str, key: &str, target: Option<PaneTarget>, tx: &mut Tx) {
        let _ = tx;
        self.show_side_tab(sid, key, target);
    }
    /// Hides the pane currently showing side tab `key`.
    fn hide_side_tab(&mut self, key: &str, tx: &mut Tx) {
        let _ = (key, tx);
    }
    /// Closes side tab `key` in the active session's panel strip.
    fn close_side_tab(&mut self, key: &str, tx: &mut Tx) {
        let _ = (key, tx);
    }
    /// Closes side tab `key` in response to a keyboard close shortcut (`⌘W` / `Ctrl+W`),
    /// arming the host's close-tab guard when closing it empties its panel region.
    fn close_side_tab_from_key(&mut self, key: &str, tx: &mut Tx) {
        self.close_side_tab(key, tx);
    }
    /// The Freeze or Unfreeze row for side tab `key`'s menu, when the strip offers one.
    fn side_tab_freeze_label(&self, key: &str) -> Option<&'static str> {
        let _ = key;
        None
    }
    /// Freezes or unfreezes side tab `key` in the active session's panel strip.
    fn toggle_side_tab_freeze(&mut self, key: &str, tx: &mut Tx) {
        let _ = (key, tx);
    }
    /// Forwards a tab-title drag gesture to the host's side-panel tab strip.
    fn side_tab_gesture(&mut self, key: &str, title: &str, draggable: bool, shown: bool, drag: &Drag, tx: &mut Tx) {
        let _ = (key, title, draggable, shown, drag, tx);
    }

    /// Schedules an off-thread [`TerminalJob`] against the live server; execute with
    /// [`crate::execute_job`] and deliver the result on the UI thread with [`crate::apply_reply`].
    fn spawn_job(&mut self, job: TerminalJob) {
        let _ = job;
    }
}
