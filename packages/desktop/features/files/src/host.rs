//! Object-safe host boundary and job/menu types for the Files panel feature.

use opencode_code_view::KeyMatch;
use opencode_kit::client::Server;
use opencode_kit::wire_error::WireError;
use opencode_ui::keymap::{Bind, is_bare_escape};
use opencode_ui::popup::Menu;
use rune::{DragItem, El, KeyEvent, PopupAnchor, Tx};
use rune_kit::diff::FileStatus;
use serde_json::Value;
use opencode_ui::palette::Pal;

use crate::FilesPane;

/// Keybind matcher for in-file Find and Copy selection shortcuts via `opencode_ui::keymap::Bind`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FilesKeyMatch;

impl KeyMatch for FilesKeyMatch {
    fn is_find(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        !is_bare_escape(ev, tx) && Bind::Find.matches_tx(ev, tx)
    }

    fn is_copy_selection(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        !is_bare_escape(ev, tx) && Bind::CopySelection.matches_tx(ev, tx)
    }
}

/// Callback invoked when a popup/context menu closes with the picked item ID (or `None` when dismissed).
pub type MenuPick = Box<dyn FnOnce(&mut dyn FilesHost, Option<&str>, &mut Tx)>;

/// Selection update emitted by a rendered Markdown file view.
pub enum MarkdownSelection<'a> {
    Cleared,
    Dragging,
    Selected {
        text: std::borrow::Cow<'a, str>,
        truncated: bool,
        backward: bool,
        ident: Vec<(String, std::ops::Range<usize>)>,
        marks: Vec<rune::TextMark>,
    },
}

/// One external application entry offered by the host's "Open in" menus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenInMenuOption {
    /// Action identifier (`"app:<id>"`) passed back to [`FilesHost::open_in_pick`].
    pub item_id: String,
    pub label: &'static str,
    /// App icon identifier for `rune_theme_opencode::app_icons::named`.
    pub icon: &'static str,
    pub checked: bool,
}

/// Summary of the host's currently remembered external application for toolbar split buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenInCurrent {
    pub label: &'static str,
    /// App icon identifier for `rune_theme_opencode::app_icons::named`.
    pub icon: &'static str,
    pub busy: bool,
}

/// Off-thread server work scheduled through [`FilesHost::spawn_job`].
#[derive(Clone, Debug)]
pub enum FilesJob {
    /// Checks whether workspace path `target` exists inside `directory` by listing its parent folder.
    CheckCodePath {
        session_id: String,
        server_base: String,
        doc_path: String,
        code: String,
        directory: String,
        target: String,
    },
    /// Resolves a clicked relative inline-code path against `directory` (exact folder listing first,
    /// plus `/api/fs/find` fallback when the entry is missing and the directory is not a home/root
    /// directory).
    ResolveCodeLink {
        session_id: String,
        server_base: String,
        directory: String,
        home: String,
        path: String,
        code: String,
        lines: Option<(u32, u32)>,
        origin: crate::ops::OpenOrigin,
    },
}

/// Resolved target of [`FilesJob::ResolveCodeLink`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedCodeLink {
    File(String),
    Directory(String),
    Picker(String),
}

/// Result of a [`FilesJob`], applied back on the UI thread via [`crate::apply_reply`].
#[derive(Clone, Debug)]
pub enum FilesReply {
    CodePathChecked {
        session_id: String,
        server_base: String,
        directory: String,
        doc_path: String,
        code: String,
        exists: bool,
    },
    CodeLinkResolved {
        session_id: String,
        server_base: String,
        directory: String,
        code: String,
        lines: Option<(u32, u32)>,
        origin: crate::ops::OpenOrigin,
        target: Option<ResolvedCodeLink>,
    },
}

/// Object-safe host boundary for the Files panel engine, workspace tree, link resolution,
/// live watching, previews, and media stages.
///
/// Every state transition, watcher, loader, link resolver, key handler, and poll entrypoint in
/// `opencode-feature-files` operates on `&dyn FilesHost` / `&mut dyn FilesHost`. Generic
/// `H: FilesHost + 'static` bounds appear only at `rune::El` view/callback boundaries.
pub trait FilesHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    /// Files pane state (tracked read).
    fn files(&self) -> &FilesPane;
    /// Files pane state without subscribing the caller's tracked region (used by view-time
    /// background checks such as [`crate::reply_code_links`] and [`crate::link_tip::prepare`]).
    fn files_untracked(&self) -> &FilesPane {
        self.files()
    }
    /// Files pane state (tracked write — callers only invoke when mutating).
    fn files_mut(&mut self) -> &mut FilesPane;
    /// Marks files pane state dirty when interior-mutable state (reply link answers) changed.
    fn touch_files(&self) {}

    /// Working directory of session `sid`, if loaded.
    fn session_directory(&self, sid: &str) -> Option<&str>;
    /// Active session ID only when the routed session belongs to the currently checked-out server
    /// (outside live mode, equivalent to [`opencode_kernel::AppEnv::active_session_id`]).
    fn checked_out_active_session_id(&self) -> Option<&str> {
        self.active_session_id()
    }
    /// Live `(server_base, directory)` for session `sid`, checking the checked-out server first
    /// and then unambiguous parked server halves (`None` when absent, empty, or ambiguous).
    fn session_live_dir_key(&self, sid: &str) -> Option<(String, String)> {
        let base = self.live_server()?.base.clone();
        let dir = self.session_directory(sid).filter(|d| !d.is_empty())?;
        Some((base, dir.to_owned()))
    }
    /// Pinned physical local working directory of session `sid` (resolved once on first encounter
    /// for local servers so symlinked/junction-aliased workspaces work without re-resolving
    /// aliases later). On remote servers, returns the remote directory unchanged.
    fn session_physical_directory(&self, sid: &str) -> Option<String> {
        self.session_directory(sid).map(str::to_owned)
    }
    /// Project root directory for session `sid` (defaults to [`Self::session_directory`]).
    fn session_project_root(&self, sid: &str) -> Option<&str> {
        self.session_directory(sid)
    }
    /// Display title for project `project_id` (basename of its directory), if known.
    fn project_title(&self, project_id: &str) -> Option<String> {
        let _ = project_id;
        None
    }
    /// Working directory of the active draft when no session directory is available.
    fn draft_directory(&self) -> &str {
        ""
    }
    /// Pinned physical local directory of the active draft (resolved once via the process-wide
    /// pin table on local servers, or `None` if refused).
    fn draft_physical_directory(&self) -> Option<String> {
        let dir = self.draft_directory();
        (!dir.is_empty()).then(|| dir.to_owned())
    }
    /// The home folder of the server the window is on, used to expand `~` and format
    /// out-of-workspace paths; empty while it is not known (`sync.data.path.home`).
    fn home_directory(&self) -> std::borrow::Cow<'_, str> {
        "".into()
    }

    /// The store a reply's Markdown images get their pictures from, lent to rendered Markdown
    /// files so their images show as a reply's do; `None` shows each image's alt text. Reading
    /// it subscribes the caller to the store, so a view that draws images builds again as
    /// pictures land and decode.
    fn markdown_pictures(&self) -> Option<crate::markdown::Pictures> {
        None
    }

    /// Opens a rendered Markdown file's image in the app's image lightbox (`MEDIA_LIGHTBOX`).
    fn open_markdown_image(
        &mut self,
        id: &str,
        name: &str,
        directory: Option<&str>,
        src: &str,
        image: rune::Image,
        tx: &mut Tx,
    ) {
        let _ = (id, name, directory, src, image, tx);
    }

    /// This window's math client, held while a rendered Markdown preview contains math so
    /// background rasterizations are not discarded while every other window rests.
    fn math_client(&self) -> Option<&rune_kit::math::Client> {
        None
    }

    /// The open file diagram's scoped id. Reply diagrams have no file id.
    fn open_diagram_id(&self) -> Option<u64> {
        None
    }

    /// Opens a Mermaid diagram full size from its keyed file card.
    fn open_diagram(
        &mut self,
        id: u64,
        source: std::rc::Rc<str>,
        style: std::rc::Rc<rune_kit::MarkdownStyle>,
        tx: &mut Tx,
    ) {
        let _ = (id, source, style, tx);
    }

    /// Live OpenCode server handle when connected, or `None` in fixture mode.
    fn live_server(&self) -> Option<&Server>;
    /// Fixture JSON root used when [`Self::live_server`] is `None`.
    fn fixture_root(&self) -> Option<&Value> {
        None
    }

    /// Human-readable label of the active server for error descriptions.
    fn server_label(&self) -> String {
        String::new()
    }
    /// Formats a failed file read into a user-facing description.
    #[cold]
    #[inline(never)]
    fn format_wire_error(&self, what: &str, error: &WireError) -> String {
        let server = self.server_label();
        if server.is_empty() {
            format!("{what}: {}", error.kind)
        } else {
            format!("{what} ({server}): {}", error.kind)
        }
    }

    /// Reads a JSON preference from host persistence.
    fn read_json(&self, ns: &str, key: &str) -> Option<Value> {
        let _ = (ns, key);
        None
    }
    /// Writes a JSON preference to host persistence.
    fn write_json(&self, ns: &str, key: &str, value: &Value) {
        let _ = (ns, key, value);
    }

    /// Opens an external web or app URL (`https:`, `mailto:`, etc.).
    fn open_external(&mut self, url: &str, tx: &mut Tx) {
        harness_log::open_url(tx, url);
    }
    /// Routes a web or app-scheme link clicked in chat or a rendered file through browser URL
    /// policy.
    fn route_web_link(&mut self, sid: Option<&str>, url: &str, from_file: bool, tx: &mut Tx) {
        let _ = (sid, from_file);
        self.open_external(url, tx);
    }

    /// Opens the link menu for web link `url` right-clicked in a rendered file; false, with no
    /// menu, when the host has none for it.
    fn web_link_menu(&mut self, url: &str, press: rune::PointerPress, tx: &mut Tx) -> bool {
        let _ = (url, press, tx);
        false
    }

    /// Whether opening files in external local apps is available on this host.
    fn can_open_in(&self) -> bool {
        false
    }
    /// Whether revealing local files outside the workspace in the OS file manager is available
    /// on this host (Windows, macOS, and Linux when connected to a local server).
    fn can_reveal_outside(&self) -> bool {
        self.can_open_in()
    }
    /// Current remembered external application summary for the toolbar split button.
    fn open_in_current(&self) -> Option<OpenInCurrent> {
        None
    }
    /// Localized display label of the platform file manager (e.g. "Finder", "File Explorer").
    fn open_in_finder_label(&self) -> &'static str {
        ""
    }
    /// Resolves workspace-relative `rel` to a full filesystem path for copying/opening.
    fn open_in_path(&self, rel: &str) -> Option<String> {
        let _ = rel;
        None
    }
    /// Builds a native file drag payload for workspace-relative `rel` when available locally.
    fn open_in_drag_item(&self, rel: &str) -> Option<DragItem> {
        let _ = rel;
        None
    }
    /// External application entries for "Open in" menus.
    fn open_in_menu_options(&self, with_current: bool) -> Vec<OpenInMenuOption> {
        let _ = with_current;
        Vec::new()
    }
    /// Handles picking an item (`"copy"` or `"app:<id>"`) from an "Open in" menu.
    fn open_in_pick(&mut self, rel: &str, id: &str, reveal: bool, tx: &mut Tx) {
        let _ = (rel, id, reveal, tx);
    }
    /// Launches the remembered external app on `rel`.
    fn open_in_launch_current(&mut self, rel: &str, remember: bool, reveal: bool) {
        let _ = (rel, remember, reveal);
    }
    /// Reveals `rel` in the host's file manager without changing the remembered app.
    fn open_in_reveal(&mut self, rel: &str) {
        let _ = rel;
    }
    /// Reveals an absolute local fixed-drive path outside the workspace in the file manager
    /// (never executes or opens with the default OS application, and never touches UNC paths).
    fn open_in_reveal_abs(&mut self, abs_path: &str) {
        let _ = abs_path;
    }

    /// Structural visibility stamp covering active/visible file tabs, side/bottom/narrow
    /// state, and session/server routing so quiet `poll_files` frames do zero allocations.
    fn visibility_stamp(&self) -> Option<u64> {
        None
    }
    /// Whether background route side effects are currently deferred for the active route so
    /// `poll_files` skips off-screen session housekeeping while a tab switch settles.
    fn is_route_side_effects_armed(&self) -> bool {
        false
    }
    /// Whether the side panel region is currently open.
    fn side_open(&self) -> bool {
        false
    }
    /// Whether the session composer currently holds keyboard focus.
    fn is_composer_focused(&self) -> bool {
        false
    }
    /// Whether the side panel region currently holds keyboard focus.
    fn is_side_focused(&self) -> bool {
        false
    }
    /// Returns `(session_id, Some(file_path) | None /* file:open */)` when a `file:*` tab is active & visible.
    fn active_file_tab(&self) -> Option<(String, Option<String>)> {
        None
    }
    /// Returns `(session_id, file_path)` for every concrete `file:` tab currently visible on
    /// screen across all open panes (`Side`, `Split`, `Bottom`, and narrow Files view).
    fn visible_file_tabs(&self) -> Vec<(String, String)> {
        self.active_file_tab()
            .and_then(|(sid, path)| Some((sid, path?)))
            .into_iter()
            .collect()
    }
    /// Returns the session whose workspace file tree is currently visible on screen
    /// (wide Files tab with its sidebar open or `file:open` launcher, or narrow Files tree view).
    fn files_tree_shown_session(&self) -> Option<String> {
        None
    }
    /// Returns whether `sid`'s workspace file tree is currently visible on screen (built-in Files
    /// panel or any visible third-party plugin `ui.fileTree`).
    fn files_tree_shown_for(&self, sid: &str) -> bool {
        self.files_tree_shown_session().as_deref() == Some(sid)
    }
    /// Appends every distinct session ID whose workspace file tree is currently visible on screen
    /// (built-in Files panel and any visible third-party plugin `ui.fileTree`).
    fn files_tree_shown_sessions(&self, out: &mut Vec<String>) {
        if let Some(sid) = self.files_tree_shown_session() {
            out.push(sid);
        }
    }
    /// Returns `(opened_tab_ids, active_tab_id)` of concrete `file:` tabs (excluding `file:open`)
    /// in session `sid`'s side panel strip, for the narrow Files view.
    fn session_open_file_tabs(&self, sid: &str) -> (Vec<String>, Option<String>) {
        let _ = sid;
        (Vec::new(), None)
    }
    /// Returns `(session_id, file_path)` for every open concrete `file:` tab across all sessions.
    fn all_open_file_tabs(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// A file tab is about to open in `sid` from `origin`, before the Open file launcher (if
    /// it shows) gives way to it. Picking from the sidebar or launcher keeps its tree shown,
    /// opening directly from the timeline shuts it, and opening elsewhere leaves it alone.
    fn file_tab_opening(&mut self, sid: &str, origin: crate::ops::OpenOrigin) {
        let _ = (sid, origin);
    }
    /// Opens `tab_key` in session `sid`'s side pane. When `remove_open_tab` is true, drops the
    /// transient `file:open` placeholder tab first; when `steal_focus` is false, preserves
    /// composer and side-panel focus.
    fn open_side_tab(
        &mut self,
        sid: &str,
        tab_key: &str,
        preview: bool,
        steal_focus: bool,
        remove_open_tab: bool,
        tx: &mut Tx,
    ) {
        let _ = (sid, tab_key, preview, steal_focus, remove_open_tab, tx);
    }
    /// Closes side tab `tab_key` in the active session's panel strip.
    fn close_side_tab(&mut self, tab_key: &str, tx: &mut Tx) {
        let _ = (tab_key, tx);
    }
    /// Syncs the host's rendered file-picker filter editor (in the built-in `file` plugin) to
    /// `query` and optionally focuses it (`open_file_picker`).
    fn set_file_filter(&mut self, query: &str, focus: bool) {
        let _ = (query, focus);
    }
    /// Clears the side panel's quiet hover/focus state when the user interacts with the file filter.
    fn side_quiet_clear(&mut self) {}
    /// Forwards tab-switching key chords from the file filter field to the host's panels engine.
    fn handle_panels_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let _ = (ev, tx);
        false
    }

    /// Opens a popup/context menu at `anchor` and invokes `on_pick` when it closes.
    fn open_context_menu(
        &mut self,
        menu: Menu,
        anchor: PopupAnchor,
        tx: &mut Tx,
        on_pick: MenuPick,
    ) {
        drop((menu, anchor, tx, on_pick));
    }

    /// Gives host plugins first chance to handle a clicked link; returns `true` if handled.
    fn plugin_open_link(&mut self, href: &str, tx: &mut Tx) -> bool {
        let _ = (href, tx);
        false
    }
    /// Returns a plugin-contributed custom file viewer element for `(sid, directory, path)`, if any.
    fn plugin_file_viewer(&self, p: &Pal, sid: &str, directory: &str, path: &str) -> Option<El> {
        let _ = (p, sid, directory, path);
        None
    }
    /// Returns a host-provided live browser preview for HTML file `(sid, path)`, when the host
    /// lends the Files viewer a real embedded browser. `None` falls back to the inert static HTML
    /// preview.
    fn browser_file_viewer(&self, p: &Pal, sid: &str, path: &str) -> Option<El> {
        let _ = (p, sid, path);
        None
    }
    /// Returns whether `(sid, path)` is the window's single designated `PoseOnly` Files HTML scroll
    /// owner right now.
    fn html_owns_pose(&self, _sid: &str, _path: &str) -> bool {
        false
    }
    /// Returns the host's inline PDF viewer element for `(sid, path)`, if supported.
    fn pdf_file_viewer(
        &self,
        p: &Pal,
        sid: &str,
        path: &str,
        bytes: Option<&std::sync::Arc<[u8]>>,
        size: usize,
    ) -> Option<El> {
        let _ = (p, sid, path, bytes, size);
        None
    }
    /// Registers or refreshes bounded PDF bytes for inline preview of `(sid, path)`.
    fn sync_pdf_preview(&mut self, sid: &str, path: &str, bytes: std::sync::Arc<[u8]>) {
        let _ = (sid, path, bytes);
    }
    /// Tears down any active inline PDF preview for `(sid, path)` and revokes its grant.
    fn close_pdf_preview(&mut self, sid: &str, path: &str) {
        let _ = (sid, path);
    }
    /// Tears down all active inline PDF previews owned by session `sid`.
    fn forget_pdf_session(&mut self, sid: &str) {
        let _ = sid;
    }

    /// Whether workspace-relative `path` can open as a live page in the embedded browser pane
    /// through the viewer's explicit Open in browser action.
    fn opens_as_page(&self, path: &str) -> bool {
        let _ = path;
        false
    }
    /// Whether video full screen may also transition the host window into OS/browser full screen
    /// (`false` inside embedded story stages).
    fn can_toggle_window_full_screen(&self) -> bool {
        true
    }
    /// Whether a competing full-page screen, command switcher, or modal dialog is open so video
    /// full screen should dismiss instead of occluding it.
    fn fullscreen_blocked_by_overlay(&self) -> bool {
        false
    }
    /// Whether session `sid` can open workspace files (such as open-codec WebM/Ogg videos) in an
    /// isolated `oc-preview://` browser tab.
    fn can_preview_in_browser(&self, sid: &str) -> bool {
        let _ = sid;
        false
    }
    /// Opens workspace-relative `rel_path` as an isolated `oc-preview://` tab for session `sid`.
    /// Lands at once in an open side region; a closed one flies open (`show_pane_tab`).
    fn open_workspace_preview(&mut self, sid: &str, rel_path: &str, tx: &mut Tx) {
        let _ = (sid, rel_path, tx);
    }
    /// A clicked absolute HTML link. Fall back to Files if no isolated pane is available.
    fn try_open_outside_html(&mut self, _sid: &str, _path: &str, _tx: &mut Tx) -> bool {
        false
    }

    /// Ensures session `sid`'s review diff metadata is loaded (called when opening a file link).
    fn ensure_session_review(&mut self, sid: &str) {
        let _ = sid;
    }
    /// Returns the review change status for `path` in session `sid` when no explicit `kinds` map is provided.
    fn review_file_status(&self, sid: &str, path: &str) -> Option<FileStatus> {
        let _ = (sid, path);
        None
    }

    /// Schedules an off-thread [`FilesJob`] against the live server; execute with [`crate::execute_job`]
    /// and deliver the result on the UI thread with [`crate::apply_reply`].
    fn spawn_job(&mut self, job: FilesJob) {
        let _ = job;
    }

    /// Selection update from rendered Markdown file `(sid, path)` in viewport `scroll_key`.
    fn on_markdown_selection_change(&mut self, _sid: &str, _path: &str, _scroll_key: &str, _selection: MarkdownSelection<'_>, _tx: &mut Tx) {}
    /// Whether `selected` prose from rendered Markdown file `(sid, path)` may be quoted now.
    fn can_quote_markdown_selection(&self, _sid: &str, _path: &str, _selected: &str) -> bool { false }
    /// Quotes `selected` prose from rendered Markdown file `(sid, path)` into the composer.
    fn quote_markdown_selection(&mut self, _sid: &str, _path: &str, _selected: &str, _tx: &mut Tx) {}
}
