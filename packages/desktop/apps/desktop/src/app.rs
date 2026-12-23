//! Window state (`App`), launch-mode helpers, fixture/live bootstrapping, keyboard shortcuts, and
//! idle memory eviction (`App::rest`).

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender};

use opencode_kernel::Slot;
use opencode_kit::client::{DEFAULT_SERVER, Request, Server, Write};
use opencode_kit::model::{Inbox, Message, Pending, Project, SessionInfo, Transcript};
use opencode_kit::servers::ServerKey;
use rune::{KeyEvent, TextEdit, Tracked, Tx, Waker};

use crate::pickers::PickerHost as _;
use crate::shell::app_state::{
    AppearanceState, ComposerExt, DiagState, FixtureRun, PlatformServices, QueueState,
    ShellGestures, TimelineFx, WorkspacePanes,
};
use crate::tabs::Tab;
use crate::{
    Route, appearance, context_window, demo, dirs, events,
    history, inbox_model, jobs, knobs, launch, layout_state, model_prefs, plugin_host, popup,
    projects, recent_page, restore, send_failed, servers, session_catalog, session_pages,
    session_status, settings, shortcuts, start_location, status_toast, stop, switcher, tabs,
    telemetry, turn_diffs, view, wall_ms, windows,
};

// A static, not a const: a const's bytes are copied into every codegen unit that names it.
#[cfg(all(not(bundle_assets), any(not(target_arch = "wasm32"), feature = "web-preview")))]
pub(crate) static FIXTURE: &str = include_str!("../assets/fixture.json");
#[cfg(any(bundle_assets, all(target_arch = "wasm32", not(feature = "web-preview"))))]
pub(crate) static FIXTURE: &str = "";

pub use opencode_runtime::TabStatus;

#[derive(Default)]
pub enum Source {
    Live { server: Server, requests: Option<opencode_kit::async_task::AsyncQueue<Request>>, writes: Option<opencode_kit::async_task::AsyncQueue<Write>>, allow_send: bool },
    #[default]
    Fixture,
}

/// Kernel state slot for background tool-output save error notifications.
#[derive(Default)]
pub(crate) struct OutputErrors(pub(crate) Option<(Sender<String>, Receiver<String>)>);
/// Kernel state slot counting how many times the root view has run (read by `SwitcherHost::view_runs`).
#[derive(Default)]
pub(crate) struct ViewRuns(pub(crate) std::cell::Cell<u64>);
/// Last reported display refresh rate in Hz (`FrameEncoded::refresh_hz`), read by
/// `TimelineHost::display_hz` to pace streaming text bursts with the display cadence.
#[derive(Default)]
pub(crate) struct DisplayHz(pub(crate) std::cell::Cell<Option<f64>>);
/// Active renderer (`Cx::renderer_kind`) and settled rendering tier (`Cx::render_tier`)
/// backing this window, updated on each root view pass.
#[derive(Default)]
pub(crate) struct ActiveRenderer {
    pub(crate) kind: std::cell::Cell<rune::RendererKind>,
    pub(crate) tier: std::cell::Cell<Option<rune::RenderTier>>,
}

pub(crate) static OUTPUT_ERRORS: Slot<OutputErrors> = Slot::new();
pub(crate) static VIEW_RUNS: Slot<ViewRuns> = Slot::new();
pub(crate) static DISPLAY_HZ: Slot<DisplayHz> = Slot::new();
pub(crate) static ACTIVE_RENDERER: Slot<ActiveRenderer> = Slot::new();
/// Per-code-block soft-wrap overrides keyed by `"{row_key}:{block_index}"` (the timeline's Wrap button).
pub(crate) static CODE_WRAP: Slot<crate::view::CodeWrapState> = Slot::new();
/// This window's display math: its wake when an equation finishes, and its say in when cached
/// bitmaps go (`rune_kit::math::Client`).
pub(crate) static MATH: Slot<rune_kit::math::Client> = Slot::new();
/// Whether AppKit is saving the main window frame yet (`rune_mac::remember_frame`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) static FRAMED: Slot<bool> = Slot::new();
/// Monotonic fixture send counter for synthetic reply/prompt IDs.
pub(crate) static FIXTURE_SENDS: Slot<u32> = Slot::new();
/// The subagent call whose row is under the pointer, scoped by session (`subagent_card`).
pub(crate) static AGENT_HOVER: Slot<Option<(String, String)>> = Slot::new();
/// Hover preview card state for inline session chips (`session_chips::preview`).
pub(crate) static CHIP_PREVIEW: Slot<session_view::session_chips::preview::ChipPreview> = Slot::new();

#[derive(Default)]
pub struct App {
    /// Decoupled shell kernel registries (lifecycle scheduler, tracked feature slots, overlays,
    /// and commands).
    pub kernel: opencode_kernel::Kernel<App>,
    pub source: rune::Tracked<Source>,
    pub(crate) inbox: rune::Tracked<Option<servers::runtime::InboxRx>>,
    pub(crate) pages: rune::Tracked<session_pages::State>,
    pub(crate) opening: rune::Tracked<Option<session_pages::Opening>>,
    /// The server's projects and sessions. This and the other server data (transcripts, running,
    /// stops, requests, pending, inboxes) are the server's copy, which every window of the server
    /// holds in turn (`windows::peer`).
    pub projects: rune::Tracked<Vec<Project>>,
    pub sessions: rune::Tracked<Vec<SessionInfo>>,
    pub recent_page: rune::Tracked<recent_page::Page>,
    pub recent_reload: recent_page::Reload,
    pub(crate) session_search: switcher::search_index::SessionSearch,
    pub route: rune::Tracked<Route>,
    /// Where ⌘[ and ⌘] go (`history.rs`).
    pub nav: rune::Tracked<history::History>,
    pub transcripts: rune::Tracked<HashMap<String, Transcript>>,
    pub(crate) transcript_edits: events::TranscriptEdits,
    /// Pinned session tabs, in sidebar order (see `tabs.rs` for where they come from).
    pub tabs: rune::Tracked<Vec<Tab>>,
    /// The tab layout's switch and the collapsed sidebar's peek (`layout_state.rs`).
    pub layout: rune::Tracked<layout_state::Shell>,
    /// The Inbox layout's request times, branches and height (`inbox_model.rs`).
    pub sidebar_inbox: inbox_model::SidebarInbox,
    /// UI zoom, 1.0 = 100% (see `view::app`).
    pub zoom: rune::Tracked<f32>,
    /// Changed files' diffs (`turn_diffs.rs`).
    pub turn_diffs: rune::Tracked<turn_diffs::TurnDiffs>,
    /// Which of each session's messages Desktop would hold, for the Context tab (`context_window`).
    pub context_windows: rune::Tracked<context_window::Windows>,
    /// Sessions running right now (any depth; a tab is busy when anything in its family runs).
    pub running: rune::Tracked<HashSet<String>>,
    /// Runs stopped on a press, until the server confirms (`stop.rs`).
    pub stops: rune::Tracked<stop::Stops>,
    /// Pending permission and form requests: (session, request id).
    pub requests: rune::Tracked<HashSet<(String, String)>>,
    /// Which sessions' requests this connection has read (`session_status.rs`).
    pub request_reads: rune::Tracked<session_status::RequestReads>,
    /// The open permission requests and forms we know the details of.
    pub pending: rune::Tracked<Vec<Pending>>,
    /// Prompts sent while a session was busy that the server hasn't delivered yet, by session.
    pub inboxes: rune::Tracked<HashMap<String, Inbox>>,
    /// This window's place in its server's peer (`windows::peer`).
    pub store: rune::Tracked<Box<windows::peer::Link>>,
    /// Where a new draft starts, and where paths resolve off a session: the folder last picked.
    /// The open draft's own folder is `App::draft_dir`.
    pub default_dir: rune::Tracked<String>,
    /// The home folder paths show as `~`: the user's, or the fixture's in a fixture run.
    pub home: rune::Tracked<String>,
    pub sidebar_open: rune::Tracked<bool>,
    pub sidebar_w: rune::Tracked<f32>,
    pub composer: rune::Tracked<TextEdit>,
    pub search: rune::Tracked<TextEdit>,
    pub project_state: Box<projects::ProjectsState>,
    pub settings: rune::Tracked<settings::Settings>,
    /// Server requests on their way back (`jobs`); untracked imperative I/O queues and `picker_reads`.
    pub(crate) jobs: jobs::Jobs,
    /// Prompts sent and not yet seen back, for rolling a failed one back (`send_failed.rs`).
    pub unsent: rune::Tracked<send_failed::Log>,
    /// Raw clocks never subscribe view regions. Visible ages/countdowns use the minute/second
    /// slots; animation polls invalidate their own state. Boxes preserve the shared deref API.
    /// Fixture runs keep their deterministic wall clock.
    pub now_ms: Box<i64>,
    pub(crate) clock: Box<f64>,
    pub(crate) waker: rune::Tracked<Option<Waker>>,
    pub(crate) launch: rune::Tracked<launch::Launch>,
    /// The plugins: their panels, commands, menus, settings and MCP tools (`plugin_host`).
    pub plugins: rune::Tracked<Box<plugin_host::PluginHost>>,
    /// The server the window works against now and its halves of the others (`servers::runtime`).
    pub checkout: servers::runtime::Checkout,
    /// The session header's location card: each folder's branch once read.
    pub location: rune::Tracked<view::location::Location>,
    /// Which window this is, and what it keeps of itself (`windows`).
    pub window: rune::Tracked<windows::Window>,
    /// Fixture playback, demo script, and storybook playground state.
    pub fixture_run: FixtureRun,
    /// Diagnostics, debug bar, live knobs, frame recorder, and motion log state.
    pub diag: DiagState,
    /// The drawn menu or picker open now (off macOS).
    pub popup: rune::Tracked<Box<popup::Popup>>,
    /// Window status toast stack.
    pub toast: rune::Tracked<status_toast::StatusToast>,
    /// Side/bottom workspace surfaces, panes, external openers, and client MCP hub.
    pub workspace_panes: WorkspacePanes,
    /// Shell gestures: tab drag/preview/reopen, pinch zoom, sidebar resize, and Home return tab.
    pub gestures: ShellGestures,
    /// Timeline presentation, animations, disclosures, hover state, plan drawer, find, and nav.
    pub timeline_fx: TimelineFx,
    /// Theme, motion, text rendering, background, locale, project icons, and window frame state.
    pub appearance_state: AppearanceState,
    /// Composer auxiliary inputs: history, attachments, quotes, comments, pickers, mentions, slash,
    /// suggestions, dictation, and toast undo stacks.
    pub composer_ext: ComposerExt,
    /// Prompt queue mutations, drag/rewrite runs, held sends, and optimistic session starts.
    pub queue: QueueState,
    /// Platform and connectivity services: notifications, deep links, updater, reconnect links,
    /// and session availability states.
    pub services: PlatformServices,
}

pub(crate) fn arg(name: &str) -> Option<String> {
    let a = rune::extra_args();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1).cloned())
}

pub(crate) fn flag(name: &str) -> bool { rune::extra_args().iter().any(|x| x == name) }

/// A run that renders without a person at it (snapshots, trees, scripts, videos). It can read a
/// live server but never sends to it or writes the saved tabs, zoom, session and drafts, so a
/// test can't post or type as Kit.
pub(crate) use rune::is_headless as headless;

/// `--harness-writes`, honoured only when `RUNE_DIRS_ROOT` moves every folder this app writes:
/// a headless run (the parity harness's `--realtime` probes) sends, stops and saves as a window
/// does, into its own root and to the server it was given.
pub(crate) fn harness_writes() -> bool { flag("--harness-writes") && dirs::rooted() }

/// `--realtime`: a headless run on the wall clock, the harness's stand-in for a window. Rune takes
/// the flag for itself, so it is not among `rune::extra_args` and [`flag`] never sees it.
pub(crate) fn realtime() -> bool { std::env::args().any(|a| a == "--realtime") }

/// A person, or the harness standing in for one, is at this run: it may write.
pub(crate) fn attended() -> bool { !headless() || harness_writes() }

/// On a touch screen (`touch_controls()`), only a direct tap inside a text field or a hardware key
/// (`tx.by_keys()`) puts focus in the composer; opening a session or tab, leaving Settings or a
/// dialog, or tapping a toolbar button must not pop up the OS keyboard.
pub(crate) fn auto_focus_composer(tx: &Tx) -> bool {
    !session_view::style::touch_controls() || tx.by_keys()
}

fn clamp_zoom(z: f32) -> f32 { z.clamp(shortcuts::ZOOM_MIN, shortcuts::ZOOM_MAX) }

fn inbox_active(i: &Inbox) -> bool { stop::resuming(i) }

/// As in Desktop: the server's image for a project or its letter, never a file found in its
/// folder (a repo may hold another app's icon, `~/code` every app's).
fn desktop_icons() -> project_icon::Icons {
    let mut icons = project_icon::Icons::default();
    icons.set_repo_icons(false);
    icons
}

impl App {
    pub fn toggle_expanded(&mut self, key: &str) -> bool { session_view::disclosure::toggle_expanded(self, key) }
    pub fn shutting(&self, key: &str) -> bool { session_view::disclosure::is_shutting(self, key) }
    pub fn mark_copied(&mut self, key: impl Into<String>, tx: &mut Tx) { session_view::copied::mark_copied(self, key, tx); }
    pub fn copied(&self, key: &str) -> bool { self.timeline_fx.copied.contains(key) }
    pub(crate) fn view_runs(&self) -> u64 { self.kernel.slots.try_untracked(&VIEW_RUNS).map_or(0, |r| r.0.get()) }
    pub(crate) fn bump_view_runs(&self) { if let Some(r) = self.kernel.slots.try_untracked(&VIEW_RUNS) { r.0.set(r.0.get().wrapping_add(1)); } }
    pub(crate) fn active_renderer(&self) -> rune::RendererKind { self.kernel.slots.try_untracked(&ACTIVE_RENDERER).map_or(rune::RendererKind::Gpu, |r| r.kind.get()) }
    pub(crate) fn set_active_renderer(&self, kind: rune::RendererKind) { if let Some(r) = self.kernel.slots.try_untracked(&ACTIVE_RENDERER) { r.kind.set(kind); } }
    pub(crate) fn render_tier(&self) -> Option<rune::RenderTier> { self.kernel.slots.try_untracked(&ACTIVE_RENDERER).and_then(|r| r.tier.get()) }
    pub(crate) fn set_render_tier(&self, tier: Option<rune::RenderTier>) { if let Some(r) = self.kernel.slots.try_untracked(&ACTIVE_RENDERER) { r.tier.set(tier); } }

    pub(crate) fn empty() -> App {
        crate::init_features();
        let home = dirs::home();
        App {
            kernel: crate::kernel::build(),
            default_dir: arg("--directory").unwrap_or_else(|| home.clone()).into(),
            home: home.into(),
            sidebar_open: (!flag("--sidebar-closed")).into(),
            sidebar_w: view::SIDEBAR_W.into(),
            zoom: arg("--zoom").and_then(|z| z.parse::<f32>().ok()).map_or(1.0, clamp_zoom).into(),
            composer: TextEdit::new("").into(),
            search: TextEdit::new("").into(),
            appearance_state: AppearanceState {
                reduced_motion: flag("--reduced-motion").into(),
                motion: appearance::Motion::new(flag("--reduced-motion")).into(),
                icons: desktop_icons().into(),
                ..Default::default()
            },
            diag: DiagState {
                debug: flag("--debug").into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// Drop the opening session and let the shell resolve the next tab.
    pub(crate) fn go_home(&mut self, tx: &mut Tx) {
        start_location::cancel_pending_new_session(self);
        self.clear_header_launch();
        let arrived = self.route != Route::Home;
        if arrived {
            *self.gestures.home_return_tab = self.current_tab();
        }
        self.close_settings();
        *self.opening = None;
        *self.route = Route::Home;
        tx.settle();
    }

    fn load(window: windows::Window) -> App {
        let mut app = Self::empty();
        *app.window = window;
        let fixture_path = arg("--fixture");
        let deferred = fixture_path.is_none() && launch::deferred();
        let want_live = fixture_path.is_none() && !demo::requested() && (deferred || flag("--live") || (!headless()));
        if want_live && app.load_live(launch::initial_server(), false) { return app; }
        #[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
        match &fixture_path {
            Some(p) => app.load_fixture_parsed(opencode_kit::model::parse_fixture_reader(std::fs::File::open(p).unwrap_or_else(|e| panic!("{p}: {e}"))).unwrap_or_else(|e| panic!("fixture JSON: {e}"))),
            None => app.load_fixture(FIXTURE),
        }
        // The demo plays on Kit's own zoom; a fixture run never saves it.
        if demo::requested() && arg("--zoom").is_none() && !headless() && let Some(z) = tabs::load_zoom() {
            *app.zoom = clamp_zoom(z);
        }
        app
    }

    fn finish_bootstrap(&mut self, allow_knob_args: bool) {
        appearance::apply_args(self);
        if let Some(layout) = arg("--tab-layout") {
            // `horizontal` shows Tabs, `vertical` the Sidebar sorted by Manual (side tabs).
            use crate::settings::new_navigation::{NavMode, SidebarSort};
            let side = layout_state::TabLayout::parse(Some(&layout)) == layout_state::TabLayout::Vertical;
            self.settings.new_navigation.mode = if side { NavMode::Sessions } else { NavMode::Tabs };
            if side {
                self.settings.new_navigation.sidebar_sort = SidebarSort::Manual;
            }
            *self.layout = layout_state::Shell::at_rest(self.settings.effective_tab_layout());
        }
        self.apply_appearance();
        knobs::pull_settings(self);
        if let Some(name) = arg("--preset") {
            knobs::apply_preset(self, &name);
        }
        if allow_knob_args {
            // `--knob <name>=<value>` (repeatable): a run starts with that knob set, by its key or its
            // panel name and a choice's label or a number, as a capture needs an experiment on.
            let all = rune::extra_args();
            for pair in all.iter().zip(all.iter().skip(1)).filter(|(k, _)| *k == "--knob").map(|(_, v)| v) {
                knobs::apply_arg(self, pair);
            }
            appearance::fonts::ensure_for_knobs(rune::Tracked::untracked(&self.diag.knobs).as_ref(), None);
        }
        knobs::mark_synced(self);
        session_view::scroller::set_device_scale(windows::view_scale(self));
        rune::marks::mark("state.restored");
    }

    pub(crate) fn new() -> App {
        Self::new_window(windows::initial_window())
    }

    /// Initializes an unsaved built-in fixture world on the live `streaming` scene for the
    /// opt-in zero-backend browser playground (`opencode-web --features playground`).
    #[cfg(all(target_arch = "wasm32", feature = "web-preview"))]
    pub(crate) fn new_preview() -> App {
        rune::marks::mark("state.load");
        let mut app = Self::empty();
        *app.window = windows::Window::unsaved();
        app.load_fixture(FIXTURE);
        crate::stories::scenes::streaming_scene(&mut app);
        app.finish_bootstrap(false);
        app
    }

    /// `new`, for window `window`: its own tabs and page.
    pub(crate) fn new_window(window: windows::Window) -> App {
        rune::marks::mark("state.load");
        let mut app = telemetry::startup("launch.load", || Self::load(window));
        if app.persists() {
            knobs::restore(&mut app);
        }
        app.finish_bootstrap(true);
        app
    }

    #[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
    pub(crate) fn load_fixture(&mut self, src: &str) {
        #[cfg(bundle_assets)]
        let src = if src.is_empty() { static MAPPED: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new(); *MAPPED.get_or_init(|| crate::bundle::map("fixture.json").and_then(|b| std::str::from_utf8(b).ok()).unwrap_or_else(|| { eprintln!("fixture.json: missing or invalid UTF-8 in bundle"); "{}" })) } else { src };
        self.load_fixture_parsed(opencode_kit::model::parse_fixture_json(src).unwrap_or_else(|e| panic!("fixture JSON: {e}")));
    }
    #[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
    fn load_fixture_parsed(&mut self, (v, transcripts): (serde_json::Value, Vec<(String, Vec<opencode_kit::model::Message>)>)) {
        self.composer_ext.pickers.load(&v);
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).load(&v);
        self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.load_fixture(crate::slash::commands(&v["commands"]));
        *self.fixture_run.base_ms = v["now"].as_i64().unwrap_or(0);
        *self.now_ms = *self.fixture_run.base_ms;
        *self.projects = opencode_kit::model::parse_projects(&v["projects"]);
        *self.sessions = opencode_kit::model::parse_sessions(&v["sessions"]);
        for (id, messages) in transcripts {
            self.transcripts.insert(id.clone(), Transcript::new(id, messages));
        }
        fn str_list(arr: &serde_json::Value) -> impl Iterator<Item = String> + '_ {
            arr.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned))
        }
        *self.tabs = str_list(&v["tabs"]).map(|id| Tab::session(id, "", "")).collect();
        *self.running = str_list(&v["running"]).collect();
        for r in v["requests"].as_array().into_iter().flatten() {
            if let (Some(s), Some(id)) = (r["sessionID"].as_str(), r["id"].as_str()) {
                self.requests.insert((s.to_owned(), id.to_owned()));
            }
        }
        *self.diag.status = "Fixture".into();
        *self.layout = layout_state::Shell::at_rest(self.settings.effective_tab_layout());
        #[cfg(not(target_arch = "wasm32"))]
        {
            *self.kernel.slots.get_mut(&crate::open_in::OPEN_IN) = crate::open_in::OpenIn::with(std::sync::Arc::new(crate::open_in::Fixed(vec!["vscode", "cursor", "zed", "terminal", "ghostty", "xcode", "powershell"])));
            self.kernel.slots.get_mut(&crate::open_in::OPEN_IN).detect();
        }
        if let Some(home) = v["home"].as_str() {
            *self.home = home.to_owned();
        }
        *self.fixture_run.fixture = v;
        *self.source = Source::Fixture;
        self.clear_inbox_list_reads();
        self.init_used_projects(projects::ProjectSeed::Fixture);
        self.sort_projects();
        if arg("--directory").is_none() && let Some(p) = self.projects.first() {
            *self.default_dir = p.directory.clone();
        }
    }

    #[cfg(all(target_arch = "wasm32", not(feature = "web-preview")))]
    pub(crate) fn load_fixture(&mut self, _src: &str) {}
    pub(crate) fn load_live(&mut self, server: Server, fallback_fixture: bool) -> bool {
        *self.settings = appearance::load_cached_settings();
        crate::background_notice::sync_keep_running(self.settings.keep_service_running);
        // Seed the pty daemon's window policy from the persisted rows before any sidecar
        // spawn reads it, so the Settings rows say what the daemon will do after a restart,
        // not just after a dialog commit. No service is up yet here, so this never restarts.
        #[cfg(windows)]
        crate::servers::sidecar::sync_shell_window_settings(
            self.settings.windows_hide_shell_windows,
            &self.settings.windows_shell_window_hide_list,
        );
        let setting_changed = servers::sync_local_server_disabled(self.settings.disable_local_server, attended());
        appearance::reconcile_settings_renderer(&mut self.settings, attended());
        let local_disabled = servers::local_server_disabled();
        #[cfg(not(target_arch = "wasm32"))]
        if setting_changed {
            if local_disabled {
                servers::sidecar::disable();
            } else {
                servers::sidecar::start();
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = setting_changed;
        // A headless snapshot reads the server now; a window reads it and probes after its first frame.
        let deferred = launch::deferred();
        let first = if local_disabled || deferred {
            None
        } else {
            match launch::First::fetch_sync(&server) {
                Ok(f) => Some(f),
                Err(_) if fallback_fixture => return false,
                // No answer before the first frame: the launch tries again from `poll`.
                Err(_) => {
                    self.launch.set_phase(ServerKey::SIDECAR, launch::Phase::Offline { retries: 0, retry_at: 0.0, health_version: 0 });
                    None
                }
            }
        };
        // The window starts on the app's own server (unless local server is disabled); its tabs'
        // other servers join as they're listed.
        let server = if local_disabled {
            servers::runtime::bind_remote_only();
            self.launch.set_phase(ServerKey::SIDECAR, launch::Phase::Unlisted);
            server
        } else {
            servers::runtime::bind(self, server)
        };
        let is_settings = self.window.is_settings();
        let mut doc = if is_settings { Default::default() } else { telemetry::startup("launch.window_doc", || restore::read_window(self)) };
        let explicit_session = arg("--session");
        let saved_session_server = launch::boot::evict::prepare_explicit_session_doc(&mut doc, explicit_session.as_deref());
        if !is_settings {
            let saved_tabs = doc.tabs.as_ref().map(|list| list.iter().map(|t| Tab::from_doc(t, doc.info(&t.key()))).collect());
            self.kernel.slots.get_mut(&restore::RESTORE).unread_tabs = doc.unread_tabs.clone();
            // Desktop's tabs come into a fresh profile's first window only when no Desktop
            // profile seed is deferred for retry; deferred launches gate application in
            // `launch::first_reads` until `storage::is_ready()` reports the seed disposition.
            let beta = !local_disabled
                && self.window.fresh
                && !crate::storage::seed_deferred()
                && server.base == DEFAULT_SERVER;
            match saved_tabs
                .or_else(|| (beta && !deferred && crate::storage::is_ready()).then(tabs::from_beta).flatten())
            {
                Some(tabs) => *self.tabs = tabs,
                None if !local_disabled && deferred => self.launch.set_phase(ServerKey::SIDECAR, launch::Phase::Waiting { beta_tabs: beta, fallback_fixture }),
                None => {}
            }
        }
        if !local_disabled && deferred && self.launch.phase(ServerKey::SIDECAR).is_none() {
            self.launch.set_phase(ServerKey::SIDECAR, launch::Phase::Waiting { beta_tabs: false, fallback_fixture });
        }
        let had_first = first.is_some();
        if let Some(first) = first { self.apply_first(first); }
        if let Some(z) = tabs::load_zoom() {
            *self.zoom = clamp_zoom(z);
        }
        *self.layout = layout_state::Shell::at_rest(self.settings.effective_tab_layout());
        crate::pickers::saved::restore(self);
        let boot_previews_deferred = !is_settings && deferred && !local_disabled;
        if !is_settings {
            telemetry::startup("launch.restore_ui", || self.restore_ui(&doc, &server.base));
            launch::boot::evict::apply_explicit_session_route(self, explicit_session.as_deref(), saved_session_server);
            if local_disabled {
                let on_sidecar = match &*self.route {
                    Route::Session { server, .. } => server.is_sidecar(),
                    Route::Draft(id) => self.tabs.iter().any(|t| t.is_draft() && t.id == *id && t.server.is_sidecar()),
                    Route::Home | Route::Automations => false,
                };
                if on_sidecar {
                    *self.route = Route::Home;
                }
            }
            launch::saved::page_tab::note(self);
        }
        *self.fixture_run.base_ms = wall_ms();
        *self.now_ms = *self.fixture_run.base_ms;
        let allow_send = !flag("--read-only") && attended();
        let init_base = had_first.then(|| server.base.clone());
        *self.source = Source::Live { server, requests: None, writes: None, allow_send };
        if !is_settings && explicit_session.is_none() && doc.tabs.as_ref().is_some_and(Vec::is_empty) && doc.unread_tabs.is_empty() {
            self.keep_restored_empty_home();
        }
        if let Some(base) = init_base {
            let saved = tabs::load_projects_for_key(servers::runtime::active(self), &base);
            self.init_used_projects(projects::ProjectSeed::Live(saved));
        }
        self.clear_inbox_list_reads();
        self.open_outbox();
        // A window whose server answers after its first frame lists what that server last listed.
        if deferred && !local_disabled {
            let _ = launch::saved_list::restore(self);
            launch::saved_catalog::restore(self);
            launch::saved_gutters::restore(self);
        }
        // And what its other servers last listed.
        if deferred {
            servers::runtime::list_saved(self);
        }
        model_prefs::hydrate_or_defer_launch(self, deferred, is_settings, boot_previews_deferred);
        if let Route::Session { server: ref srv, ref id } = *self.route
            && !srv.is_sidecar()
            && Tracked::untracked(&self.launch).cold_transcripts.contains_key(id)
            && let Some(t) = Tracked::untracked(&self.transcripts).get(id).cloned()
        {
            let id = id.clone();
            self.transcript_edits.remove(&mut self.transcripts, &id);
            windows::peer::in_turn(self, |s| {
                if s.transcripts.contains_key(&id) {
                    s.launch.cold_transcripts.remove(&id);
                } else {
                    s.transcript_edits.edit_or_insert(&mut s.transcripts, &id, |dst, _| { *dst = t; (Some(0), ()) });
                }
            });
        }
        *self.diag.status = self.live_status();
        self.resume_settings_page();
        true
    }

    pub(crate) fn sort_projects(&mut self) {
        // Projects by their latest session, then by activity.
        let latest: HashMap<&str, i64> = self.sessions.iter().fold(HashMap::new(), |mut m, s| {
            let e = m.entry(s.project.as_str()).or_insert(0);
            *e = (*e).max(self.recent_page.active_ms(s));
            m
        });
        let key = |p: &Project| latest.get(p.id.as_str()).copied().unwrap_or(0).max(p.active);
        self.projects.sort_by(|a, b| crate::projects::cmp_projects_at(a, key(a), b, key(b)));
    }

    /// Effective UI scale combining window zoom and OS text scale (`packages/app/src/settings/model.tsx`
    /// stores `appearance.fontSize` passively without applying it to UI zoom).
    /// Equals `*self.zoom` bit-for-bit when `system_text_scale == 1.0`.
    pub fn effective_zoom(&self) -> f32 {
        crate::view::active_zoom(*self.zoom)
    }

    /// Effective UI scale using an explicit `cx.system_text_scale()` reading.
    pub(crate) fn effective_zoom_for(&self, system_text_scale: f32) -> f32 {
        crate::view::effective_zoom(*self.zoom, system_text_scale)
    }

    /// Untracked variant of [`App::effective_zoom`] for layout/pose caches that read without tracking.
    pub(crate) fn effective_zoom_untracked(&self) -> f32 {
        let z = *rune::Tracked::untracked(&self.zoom);
        crate::view::active_zoom(z)
    }

    pub fn set_zoom(&mut self, dir: i32) {
        *self.zoom = shortcuts::step_zoom(*self.zoom, dir);
        self.gestures.zoom_pinch.leveled();
        if self.persists() {
            tabs::save_zoom(*self.zoom);
        }
        if !self.window.id.is_empty() {
            crate::windows::sync_zoom(&self.window.id, *self.zoom);
        }
    }

    /// OpenCode Desktop's key defaults; true when `ev` was one.
    ///
    /// Called from focused text inputs (`on_input_key`), which run ahead of `keys::on_key` and
    /// therefore include `dictation::key`. `keys::on_key` already invokes `dictation::key` earlier
    /// (between `key_band::MID` and `knobs::key`) and calls [`Self::shortcut_without_dictation`] so
    /// one key press never evaluates `dictation::key` twice.
    pub fn shortcut(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        shortcuts::dispatch_shortcut(self, ev, tx, true, true)
    }
    pub(crate) fn shortcut_without_dictation(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        shortcuts::dispatch_shortcut(self, ev, tx, false, false)
    }

    pub fn live(&self) -> bool { matches!(*self.source, Source::Live { .. }) }
    /// Saves tabs, zoom, the open session and drafts: live, with a person at it.
    pub fn persists(&self) -> bool { self.live() && attended() }

    /// Hydrates any launch stores and background boot previews deferred past Frame 0.
    pub(crate) fn hydrate_deferred_launch(&mut self) {
        model_prefs::hydrate_all(self);
    }

    /// Asks the server for one session's info (live only).
    pub fn fetch_info(&self, id: &str) {
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            r.send(Request::Info(id.to_owned())).ok();
        }
    }

    /// `App::on_rest`: the window rests (10 s without a frame, or out of sight). What it holds
    /// for sessions no tab, route or run shows goes: their transcripts, their pages in the
    /// reader's cache, and the images only those held. A session opened again is read again,
    /// as one opened for the first time is. Nothing on screen changes.
    pub(crate) fn rest(s: &mut App, tx: &mut rune::Tx) -> bool {
        s.flush_pending_placement(tx);
        s.hibernate_orphaned_browser_tabs();
        crate::surfaces::mcp_apps::on_rest(s);
        crate::shell::memory_reclaim::rest_all(s, tx)
    }

    /// `App::on_active_trim`: bounded periodic sweep on Rune's 30 s sustained active drawing
    /// schedule (`RestEffect::TrimUnused`, zero idle wakeups). Returns `false` (no redraw).
    pub(crate) fn active_trim(s: &mut App, tx: &mut rune::Tx) -> bool { crate::shell::memory_reclaim::active_trim(s, tx) }

    /// `id` and its loaded (or `session_states`-remembered) parents, up to 32 steps.
    pub(crate) fn ancestors<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> {
        crate::session_state::ancestors_here(self, id)
    }

    /// The first session in `id`'s parent chain (itself included) that isn't loaded or known missing,
    /// so a running subagent or restored child can be traced to its tab.
    pub(crate) fn missing_ancestor(&self, id: &str) -> Option<String> {
        self.ancestors(id).take(32).find(|cur| self.session_untracked(cur).is_none() && !crate::session_state::is_missing(self, cur)).map(str::to_owned)
    }

    pub fn session(&self, id: &str) -> Option<&SessionInfo> { let _ = &*self.sessions; self.session_untracked(id) }

    pub fn session_untracked(&self, id: &str) -> Option<&SessionInfo> {
        let sessions = Tracked::untracked(&self.sessions);
        if sessions.len() >= session_catalog::THRESHOLD {
            return self.kernel.slots.untracked(&session_catalog::CATALOG).lookup_index_untracked(&self.sessions, id, crate::session_cost::sessions_catalog_epochs(self)).map(|i| &sessions[i]);
        }
        sessions.iter().find(|s| s.id == id)
    }

    pub fn project(&self, id: &str) -> Option<&Project> { self.projects.iter().find(|p| p.id == id) }

    /// Whether `id`'s inbox has steered prompts or a pending compaction waiting to run.
    /// Parked `Delivery::Queue` items sit in the queue tray without keeping the session or
    /// timeline busy (`packages/app/src/session/composer/adapter.ts:38`,
    /// `packages/app/src/session/timeline/controller.tsx:217`).
    pub(crate) fn inbox_busy(&self, id: &str) -> bool { self.inboxes.get(id).is_some_and(inbox_active) }

    fn active_unsynced(&self) -> bool { !self.live() || !self.stops.active_sync.synced() }

    pub(crate) fn last_settled_for(&self, id: &str) -> Option<&Message> {
        Tracked::untracked(&self.transcripts).get(id).and_then(|t| self.last_settled_message(t))
    }

    /// Whether `id`'s own server execution is active (`packages/client/src/solid/data.ts`,
    /// `data.session.status(id) === "running"`), excluding undelivered local inbox prompts and
    /// child sub-agents so completed historical turns never re-enter live step mode when a new
    /// prompt or steer is queued.
    pub fn session_executing(&self, id: &str) -> bool {
        if self.stops.has(id) { return false; }
        self.running.contains(id)
            || (self.active_unsynced()
                && matches!(
                    self.last_settled_for(id),
                    Some(Message::Assistant(a)) if (a.completed.is_none() && !a.has_error()) || a.retry().is_some()
                ))
    }

    fn last_settled_message<'a>(&self, t: &'a Transcript) -> Option<&'a Message> {
        t.messages.iter().rev().find(|m| {
            !matches!(m, Message::Notice(n) if !matches!(n.kind, opencode_kit::model::NoticeKind::Idle(_)))
                && !matches!(
                    self.unsent.state(m.id()),
                    Some(send_failed::State::Waiting | send_failed::State::Unconfirmed | send_failed::State::Failed),
                )
        })
    }

    /// Whether `t` ends in an unanswered user prompt or an assistant step that has neither
    /// completed nor errored.
    pub(crate) fn transcript_unsettled(&self, t: &Transcript) -> bool {
        match self.last_settled_message(t) {
            Some(Message::User { .. }) => true,
            Some(Message::Assistant(a)) => a.completed.is_none() && !a.has_error(),
            _ => false,
        }
    }

    /// Whether session `id` itself is busy: running on the server, waiting on steered
    /// prompts or pending compaction in its inbox, starting a fresh session, or — before
    /// `/api/session/active` has synced on a cold open/reconnect (or in fixture mode) — holding
    /// an unsettled turn in its transcript.
    pub fn session_busy(&self, id: &str) -> bool {
        if self.stops.pending(id) { return false; }
        if self.running.contains(id) || self.inbox_busy(id) || self.queue.starts.has(id) { return true; }
        if self.stops.confirmed(id) { return false; }
        if self.active_unsynced() {
            return Tracked::untracked(&self.transcripts).get(id).is_some_and(|t| self.transcript_unsettled(t));
        }
        self.prompt_in_flight(id)
    }

    /// Keep optimistic busy for a freshly submitted prompt before `session.execution.started`
    /// arrives, while never treating an idle server session's uncompleted assistant turn as busy.
    fn prompt_in_flight(&self, id: &str) -> bool {
        matches!(self.last_settled_for(id), Some(Message::User { id, .. })
            if matches!(self.unsent.state(id), Some(send_failed::State::Sending | send_failed::State::Accepted)))
    }

    /// Whether `id` is about to run though the server hasn't said so yet: a new session still
    /// being created, or a prompt sent that hasn't started. Lists count it as running from Send
    /// instead of showing it idle until `session.execution.started` lands.
    pub(crate) fn run_expected(&self, id: &str) -> bool {
        if self.stops.pending(id) { return false; }
        self.queue.starts.has_rollback(id) || (!self.stops.confirmed(id) && self.prompt_in_flight(id))
    }

    /// Whether `id` or any descendant sub-agent is busy (running, waiting on inbox/compaction
    /// work, or waiting on a permission request). Used by the timeline so a parent with a running
    /// or approval-waiting sub-agent never drops to idle/Copy (`session-request-tree.ts`,
    /// `project-avatar-state.ts:98-114`).
    pub fn subtree_busy(&self, id: &str) -> bool {
        if self.session_busy(id) { return true; }
        if self.stops.pending(id) { return false; }
        if self.running.iter().any(|x| x != id && self.descends(x, id))
            || self.inboxes.iter().any(|(x, inbox)| x != id && inbox_active(inbox) && self.descends(x, id))
        {
            return true;
        }
        let is_perm = |p: &Pending| matches!(p, Pending::Permission { .. });
        self.pending.iter().any(is_perm) && { let root = self.root_of(id); self.pending.iter().any(|p| is_perm(p) && self.root_of(p.session()) == root) }
    }

    /// What a session's own timeline counts as running: its own run, or a permission its family
    /// waits on. Subagents still running under an idle session show in their capsule instead.
    pub fn timeline_live(&self, id: &str) -> bool {
        self.session_busy(id) || (!self.stops.pending(id) && self.pending.iter().any(|p| matches!(p, Pending::Permission { .. }) && self.root_of(p.session()) == self.root_of(id)))
    }

    /// The composer's own session, as Desktop's session status (`sessionBusy` for `id`, plus
    /// unsettled-turn fallback while `/api/session/active` has not yet synced). Detached
    /// background helpers keep the activity chip busy, not this session's Send button.
    pub fn busy(&self, id: &str) -> bool { self.session_busy(id) }
    pub(crate) fn route_busy(&self) -> bool { matches!(&*self.route, Route::Session { id, .. } if self.busy(id)) }

    /// Records the window's latest reported display refresh rate (`FrameEncoded::refresh_hz`)
    /// without invalidating tracked view regions.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_display_hz(&self, hz: f64) {
        if hz.is_finite() && hz > 0.0 {
            self.kernel.slots.untracked(&DISPLAY_HZ).0.set(Some(hz));
        }
    }

    /// `+`, ⌘T and New session: a new "New session" draft tab, as Desktop's `openDraft`, where
    /// Settings › New sessions start in says (`start_location`): the server's default directory,
    /// or the open session's or draft's project. On Home and in Settings that's Home's project,
    /// else a fresh scratch folder when enabled, or the last used or first listed project.
    pub fn new_session(&mut self, tx: &mut Tx) {
        let home = self.settings_open() || self.route == Route::Home;
        if home && crate::projects::home::is_verifying(self) {
            return;
        }
        let scratch = start_location::scratch_default(self);
        let here = if home && let Some(dir) = crate::projects::home::selected_directory(self) {
            Some(start_location::Here::Selected(dir))
        } else if home && scratch {
            self.home_selected().map(|p| start_location::Here::Page(p.directory.clone()))
        } else if home {
            self.home_selected().or_else(|| self.last_used_project()).or_else(|| self.projects.first()).map(|p| start_location::Here::Page(p.directory.clone()))
        } else {
            match &*self.route {
                Route::Session { id, .. } => self.session(id).map(|s| start_location::Here::Page(self.session_draft_dir(s))),
                Route::Draft(_) => Some(start_location::Here::Page(self.draft_dir().to_owned())),
                Route::Home | Route::Automations => None,
            }
        };
        let here = here.filter(|h| !opencode_kit::path::is_scratch(h.as_str()));
        if here.is_none() && scratch {
            return self.start_scratch(start_location::Scratch::New, tx);
        }
        let dir = start_location::resolve_for_new_session(self, here, home);
        if home && dir.is_none() { return; }
        self.close_settings();
        self.close_picker(false);
        self.close_project_switcher(false);
        self.project_state.home_menu_open = false;
        if let Some(dir) = dir.filter(|d| !d.is_empty()) {
            let server = crate::servers::runtime::active(self).clone();
            self.sidebar_inbox.branches.enqueue(&server, [dir.clone()]);
            *self.default_dir = dir;
        }
        self.new_draft_tab(tx);
        if self.fixture_run.stage.is_none() && auto_focus_composer(tx) { self.composer.focused = true; }
        tx.settle();
    }
}
