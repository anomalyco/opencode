//! Settings (⌘, or the palette's Open settings): Desktop's routed two-pane screen
//! (`settings/shell.tsx`, `navigation.tsx`, `settings.css`): a 328 pt rail of grouped pages
//! beside a 720 pt column with the open page, the whole screen scrolling under each page's
//! sticky header. Preferences persist through host-configured storage in Desktop's `settings.v3`
//! shape where they share a name.
//!
//! All state transitions, search indexing, key handlers, job execution, and poll loops operate on
//! non-generic `&dyn SettingsHost` / `&mut dyn SettingsHost`. Generic bounds appear strictly on
//! thin `rune::El` view callbacks delegating in one line to non-generic functions.

#![forbid(unsafe_code)]

pub mod host;
mod mode_card;
pub mod new_navigation;
pub mod row_layout;
pub mod jobs;
pub mod pages;
mod rows;
pub use rows::*;
pub mod preferences;
pub mod prefs;
pub mod search;
pub mod shell;
pub mod stored;
pub mod types;

use std::collections::BTreeMap;

use rune::{Color, Key, KeyEvent, Tx};
use serde_json::{Map, Value, json};

pub use host::{
    AboutInfo, CommandItem, GuiPluginRow, HttpServer, PluginPageMeta, PluginSearchItem, PluginServerInfo, ProviderRow, ServerEntry, ServerKind, SettingsConfig, SettingsHost, build_channel,
    build_version, configure,
};
pub use jobs::{SettingsJob, SettingsReply, SettingsRequest, apply_reply, execute_request};
pub use preferences::{PreferenceKey, PreferenceRow};
pub use prefs::{BackgroundActivity, Choice, FileLinks, FollowUp, SOUNDS, Sounds, StartIn, TimelineWidth, TitlebarPosition, Worktree};
pub use types::{
    CODE_FONTS, DockPlacement, FONT_SIZE_DEFAULT, FONT_SIZE_MAX, FONT_SIZE_MIN, Font, HardwareGpu, NotifyKind, NotifyKinds, ReduceMotion, Renderer, RendererOverride, Scheme, ScreenReaderMode, TERMINAL_FONTS, TabLayout,
    TerminalMarkShell, TextRenderer, UI_FONTS, ZOOM_LEVELS, ZOOM_MAX, ZOOM_MIN, clamp_font_size, css_family, custom_name, font_index, matches_font_name, step_zoom,
};
use types::{PLATFORM_FONT_FAMILY, sanitize_font_name};

pub const OVERLAY_ID: &str = "dialog.settings";
pub const PROVIDER_REMOVAL_OVERLAY_ID: &str = "dialog.settings.provider_removal";
pub const WORKTREE_DELETE_OVERLAY_ID: &str = "dialog.settings.worktree_delete";
pub const ABOUT_NOTICES_OVERLAY_ID: &str = "dialog.settings.about_notices";
pub use pages::go_usage::OVERLAY_ID as GO_USAGE_OVERLAY_ID;
pub use pages::theme_picker::OVERLAY_ID as THEME_PICKER_OVERLAY_ID;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsScreen { #[default] Closed, Open }
impl SettingsScreen {
    pub fn is_open(self) -> bool { matches!(self, Self::Open) }
    pub fn set_open(&mut self, open: bool) { *self = if open { Self::Open } else { Self::Closed }; }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The composer's agent picker (`general.showCustomAgents`); the agent still applies when it's hidden.
    pub show_agent: bool,
    pub scheme: Scheme,
    /// Fold prompts past 12 lines behind Read more (`fold.rs`); on by default unless turned off.
    pub fold_user: bool,
    /// The pane a new terminal opens in: `"side"` (default) or `"bottom"`.
    pub terminal_placement: DockPlacement,
    /// Which events post a system notification, with Desktop's defaults.
    pub notify: NotifyKinds,
    /// Answer every permission request "once" as it arrives (Desktop's `permissions.autoApprove`).
    pub auto_accept: bool,
    /// Projects whose own Auto-accept permissions overrides that default, by project id.
    pub project_auto_accept: BTreeMap<String, bool>,
    /// Desktop's colour theme id (`opencode_ui::themes`); `oc-2` is OpenCode's own.
    pub theme: String,
    pub reduce_motion: ReduceMotion,
    pub screen_reader: ScreenReaderMode,
    /// Appearance › Text rendering: how Rune rasterises text ([`TextRenderer`]).
    pub text_renderer: TextRenderer,
    /// Appearance › Renderer: whether Rune draws on the GPU, CPU, or picks automatically ([`Renderer`]).
    pub renderer: Renderer,
    /// The terminal's font, an index into [`TERMINAL_FONTS`].
    pub terminal_font: usize,
    /// Indexes into [`UI_FONTS`] and [`CODE_FONTS`], saved by name.
    pub ui_font: usize,
    pub code_font: usize,
    /// An installed family typed into a font field that none of its choices is (Desktop's font
    /// rows take any name), which then stands before the default; empty for a choice.
    pub ui_font_name: String,
    pub code_font_name: String,
    pub terminal_font_name: String,
    /// Desktop's base UI font size in px (`appearance.fontSize`, default 14, clamped 10..=24).
    pub font_size: u16,
    /// Rune records the last minute of frames for ⌘⇧⌥R (`glitch`); off by default.
    pub record_glitches: bool,
    /// One side panel open state for every session tab instead of one per tab (`general.sharedSidePanel`, #64950).
    pub shared_side_panel: bool,
    /// Appearance › Smooth timeline motion (`smoothTimelineV2`, default true). Read [`Settings::smooth_timeline`].
    pub smooth_timeline: Option<bool>,
    /// High-readability timeline (`readability`, default false): calibrated contrast, prose measure, and tuned typography.
    pub readability: Option<bool>,
    /// Experimental › Styled menus (`styledMenus`, macOS, default true): draw in-window `menu-v2`
    /// popups instead of native `NSMenu`s.
    pub styled_menus: Option<bool>,
    /// Experimental › Snooze tabs (`snoozeTabs`, Rune's own, off by default): a tab's menu puts it
    /// away for a while and it comes back on its own (`apps/desktop/src/shell/tabs/snooze`).
    pub snooze_tabs: Option<bool>,
    /// Flatten Code Mode scripts into native rows (`newCodeModeTimeline`, default true, `opencode#67515`).
    pub new_code_mode_timeline: Option<bool>,
    /// Experimental › Media in the timeline (`general.transcriptMedia`, `opencode#68464`).
    pub transcript_media: Option<bool>,
    /// Experimental › Model roles (`general.modelRoles`, `opencode#69420`): dedicated Settings ›
    /// Roles page for assigning models to subagents and background tasks.
    pub model_roles: Option<bool>,
    /// Experimental › Timeline icon tiles (`timelineTiles`, default false): unified 22 pt outline
    /// tiles and corner status pips for standalone subagent, script, shell, and notice rows.
    pub timeline_tiles: Option<bool>,
    /// Experimental › Sources (`sources`, default false): show the "N sources" chip under replies.
    pub sources: Option<bool>,
    /// Experimental › Find previews (`findPreviews`, default false): hover match count to preview.
    pub find_previews: Option<bool>,
    /// Experimental › Unified search (`unifiedSearch`, on by default in dev builds): one Search
    /// dialog with type tabs, a typed project filter and project drill-in.
    pub unified_search: Option<bool>,
    /// Experimental › Home folder (`homeFolder`, on by default in dev builds): the home folder
    /// pinned in the project picker, and new sessions start there when no project is selected.
    pub home_folder: Option<bool>,
    pub catalog_mentions: Option<bool>,
    /// Experimental › Full panel (`fullPanel`, on by default in dev builds): the side panel fills
    /// the session row with a floating composer and reply status (`apps/desktop/src/shell/focus_mode`).
    pub full_panel: Option<bool>,
    /// macOS: Option in the terminal is Meta (Esc and the key, for a shell's word motions) instead
    /// of typing the layout's character. Off by default.
    pub terminal_option_meta: bool,
    /// The shells the terminal starts with prompt marks ([`TerminalMarkShell::id`]),
    /// each turned on by the user; none by default.
    pub terminal_marks: Vec<String>,
    /// Optional terminal leader key chord (e.g. `"ctrl+space"`, `"ctrl+x"`). When set, shortcuts
    /// pass straight to the terminal and pressing the leader key first dispatches OpenCode
    /// shortcuts; pressing it twice sends the leader keystroke to the terminal.
    pub terminal_leader_key: Option<String>,
    /// Windows: master switch for keeping the background shell daemon's child windows off the
    /// desktop. On (the default): console children never paint, and every program named in
    /// [`Settings::windows_shell_window_hide_list`] is hidden too, GUI programs included. Off:
    /// children start with their windows shown normally, the list ignored. Backs
    /// `OPENCODE_PTY_SHOW_WINDOWS` in the daemon's environment ("all" when off, rules/auto on).
    pub windows_hide_shell_windows: bool,
    /// Windows: comma-separated program names (`cmd`, `powershell`, `terminal`; extensions and
    /// case don't matter) to force-hide beyond the automatic console rule, or `all` to hide every
    /// child window the daemon starts. Only read while [`Settings::windows_hide_shell_windows`]
    /// is on. `+name` entries force a program shown instead.
    pub windows_shell_window_hide_list: String,
    /// The display language Settings picked (Desktop's `language` store), an `opencode_i18n`
    /// locale id; `None` follows the system's languages.
    pub language: Option<String>,
    /// Where a new session starts (`workspaces.startIn`).
    pub start_in: StartIn,
    /// Which checkout of the current project a new session uses (`workspaces.worktree`).
    pub worktree: Worktree,
    /// Where each project's last session started: "default" for main or a worktree directory.
    /// Older versions recorded only "workspace" for a worktree.
    pub last_used: BTreeMap<String, String>,
    /// What Enter does while the agent works (`general.followUpBehavior`).
    pub follow_up: FollowUp,
    /// Ctrl-scroll and trackpad pinches zoom the window (Desktop's `pinchZoom`); off by default.
    pub pinch_zoom: bool,
    /// Underline misspelt words while typing (Desktop's `spellcheck`); on by default.
    pub spellcheck: bool,
    /// Keep background service running after quit (`keep-running.ts`, opencode#66499); default true.
    pub keep_service_running: bool,
    /// On Windows, hide the last window in the system tray on close.
    pub close_to_tray: bool,
    /// First-quit background-service notice answered/skipped (`background-notice-machine.ts`).
    pub background_notice_shown: bool,
    /// Disable the local "This computer" OpenCode server (`rune.settings`: `disableLocalServer`).
    pub disable_local_server: bool,
    /// The dictionaries a text field's Spellcheck Languages menu chose (Desktop's
    /// `spellcheckLanguages`); none follows the system languages.
    pub spellcheck_languages: Vec<String>,
    /// A narrow window's diffs wrap long lines rather than scroll (the review plugin's `mobileDiff.wrap`).
    pub mobile_diff_wrap: bool,
    /// Where a narrow window keeps its titlebar (`general.mobileTitlebarPosition`).
    pub mobile_titlebar: TitlebarPosition,
    /// The ChatGPT plan welcome has shown (Desktop's `chatgpt-plan-welcome.v1`).
    pub chatgpt_welcome_seen: bool,
    /// Notifications › Sound effects (`sounds`).
    pub sounds: Sounds,
    /// Shortcuts the user changed (`keybinds`): command id to keybind, "none" for unbound.
    pub keybinds: BTreeMap<String, String>,
    /// Keep screen active as the app kept it before the Pairing plugin: read once to move it into
    /// the plugin's store.
    pub keep_screen_active: bool,
    /// Preferences › Timeline: what of a turn's work shows (`general.timelineDetail`), the
    /// column (`timelineWidth`), where background work shows (`backgroundActivity`) and
    /// whether a finished turn lists its changed files (`showTurnDiffs`).
    pub timeline_detail: opencode_runtime::detail::Detail,
    pub timeline_width: TimelineWidth,
    pub background_activity: BackgroundActivity,
    pub turn_diffs: bool,
    pub wrap_code_blocks: bool,
    /// Preferences › Timeline › Scroll to bottom on submit (Rune's own `scrollToBottomOnSubmit`).
    pub scroll_to_bottom_on_submit: bool,
    /// Preferences › Timeline › Open file links in (Rune's own `fileLinks`).
    pub file_links: FileLinks,
    /// Experimental › New navigation (`settings.v3` -> `navigation`, `opencode#67793`).
    pub new_navigation: new_navigation::NavigationSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            // Desktop shows the composer's agent picker by default (`settings/model.tsx:308`,
            // `showCustomAgents: true`).
            show_agent: true,
            scheme: Scheme::default(),
            fold_user: true,
            terminal_placement: DockPlacement::Side,
            notify: NotifyKinds::default(),
            auto_accept: false,
            project_auto_accept: BTreeMap::new(),
            theme: opencode_ui::themes::DEFAULT.into(),
            reduce_motion: ReduceMotion::default(),
            screen_reader: ScreenReaderMode::default(),
            text_renderer: TextRenderer::default(),
            renderer: Renderer::default(),
            terminal_font: 3,
            ui_font: 0,
            code_font: 0,
            ui_font_name: String::new(),
            code_font_name: String::new(),
            terminal_font_name: String::new(),
            font_size: FONT_SIZE_DEFAULT,
            record_glitches: false,
            shared_side_panel: false,
            smooth_timeline: None,
            readability: None,
            styled_menus: None,
            snooze_tabs: None,
            new_code_mode_timeline: None,
            transcript_media: None,
            model_roles: None,
            timeline_tiles: None,
            sources: None,
            find_previews: None,
            unified_search: None,
            home_folder: None,
            catalog_mentions: None,
            full_panel: None,
            terminal_option_meta: false,
            terminal_marks: Vec::new(),
            terminal_leader_key: None,
            windows_hide_shell_windows: true,
            windows_shell_window_hide_list: String::new(),
            language: None,
            start_in: StartIn::default(),
            worktree: Worktree::default(),
            last_used: BTreeMap::new(),
            follow_up: FollowUp::default(),
            pinch_zoom: false,
            spellcheck: true,
            keep_service_running: true,
            close_to_tray: false,
            background_notice_shown: false,
            disable_local_server: false,
            spellcheck_languages: Vec::new(),
            // The Review plugin's store starts wrapping (`gui-plugins/src/review/index.ts:46-48`).
            mobile_diff_wrap: true,
            mobile_titlebar: TitlebarPosition::default(),
            chatgpt_welcome_seen: false,
            sounds: Sounds::default(),
            keybinds: BTreeMap::new(),
            keep_screen_active: false,
            timeline_detail: opencode_runtime::detail::Detail::default(),
            timeline_width: TimelineWidth::default(),
            background_activity: BackgroundActivity::default(),
            turn_diffs: false,
            wrap_code_blocks: false,
            scroll_to_bottom_on_submit: true,
            file_links: FileLinks::default(),
            new_navigation: new_navigation::NavigationSettings::default(),
        }
    }
}

impl Settings {
    pub fn to_json(&self) -> Value {
        let mut v = self.to_json_base();
        if let Some(m) = v.as_object_mut() {
            m.insert("closeToTray".into(), json!(self.close_to_tray));
            m.insert("keepServiceRunning".into(), json!(self.keep_service_running));
            m.insert("backgroundNoticeShown".into(), json!(self.background_notice_shown));
            m.insert("disableLocalServer".into(), json!(self.disable_local_server));
            if let Some(on) = self.smooth_timeline { m.insert("smoothTimelineV2".into(), json!(on)); }
            if let Some(on) = self.readability { m.insert("readability".into(), json!(on)); }
            if let Some(on) = self.styled_menus { m.insert("styledMenus".into(), json!(on)); }
            if let Some(on) = self.snooze_tabs { m.insert("snoozeTabs".into(), json!(on)); }
            if let Some(on) = self.new_code_mode_timeline { m.insert("newCodeModeTimeline".into(), json!(on)); }
            if let Some(on) = self.transcript_media { m.insert("transcriptMedia".into(), json!(on)); }
            if let Some(on) = self.model_roles { m.insert("modelRoles".into(), json!(on)); }
            if let Some(on) = self.timeline_tiles { m.insert("timelineTiles".into(), json!(on)); }
            if let Some(on) = self.sources { m.insert("sources".into(), json!(on)); }
            if let Some(on) = self.find_previews { m.insert("findPreviews".into(), json!(on)); }
            if let Some(on) = self.unified_search { m.insert("unifiedSearch".into(), json!(on)); }
            if let Some(on) = self.home_folder { m.insert("homeFolder".into(), json!(on)); }
            if let Some(on) = self.catalog_mentions { m.insert("catalogMentions".into(), json!(on)); }
            if let Some(on) = self.full_panel { m.insert("fullPanel".into(), json!(on)); }
        }
        v
    }

    /// Effective screen-reader mode after applying any cached `OPENCODE_ACCESSIBILITY` override.
    #[inline]
    pub fn effective_screen_reader_mode(&self) -> ScreenReaderMode {
        ScreenReaderMode::env_override().unwrap_or(self.screen_reader)
    }

    /// Configured terminal leader chord, if set and valid (`terminal.leaderKey`).
    pub fn terminal_leader_key(&self) -> Option<rune::Chord> {
        self.terminal_leader_key.as_deref().and_then(|s| s.parse::<rune::Chord>().ok())
    }

    fn to_json_base(&self) -> Value {
        let mut m = Map::with_capacity(44);
        m.insert("showAgentPicker".into(), json!(self.show_agent));
        m.insert("appearance".into(), json!(self.scheme.name()));
        m.insert("foldUserMessages".into(), json!(self.fold_user));
        m.insert("terminalPlacement".into(), json!(self.terminal_placement.name()));
        m.insert("notifications".into(), self.notify.to_json());
        m.insert("permissions".into(), json!({ "autoApprove": self.auto_accept, "projects": self.project_auto_accept }));
        m.insert("theme".into(), json!(self.theme));
        m.insert("reduceMotion".into(), json!(self.reduce_motion.name()));
        m.insert("screenReader".into(), json!(self.screen_reader.name()));
        m.insert("textRenderer".into(), json!(self.text_renderer.name()));
        m.insert("renderer".into(), json!(self.renderer.name()));
        m.insert("terminalFont".into(), json!(self.terminal_font));
        m.insert("uiFont".into(), json!(if self.ui_font_name.is_empty() { UI_FONTS[self.ui_font.min(UI_FONTS.len() - 1)].name } else { self.ui_font_name.as_str() }));
        m.insert("codeFont".into(), json!(if self.code_font_name.is_empty() { CODE_FONTS[self.code_font.min(CODE_FONTS.len() - 1)].name } else { self.code_font_name.as_str() }));
        m.insert("terminalFontName".into(), json!(self.terminal_font_name));
        m.insert("fontSize".into(), json!(self.font_size.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX)));
        m.insert("developer".into(), json!({ "rewind": self.record_glitches }));
        m.insert("sharedSidePanel".into(), json!(self.shared_side_panel));
        m.insert("terminal".into(), json!({ "optionAsMeta": self.terminal_option_meta, "marks": self.terminal_marks, "leaderKey": self.terminal_leader_key }));
        m.insert(
            "windowsShellWindows".into(),
            json!({ "hide": self.windows_hide_shell_windows, "list": self.windows_shell_window_hide_list }),
        );
        m.insert("language".into(), json!(self.language));
        m.insert("workspaces".into(), json!({ "startIn": self.start_in.name(), "worktree": self.worktree.name(), "lastUsed": self.last_used }));
        m.insert("followUpBehavior".into(), json!(self.follow_up.name()));
        m.insert("pinchZoom".into(), json!(self.pinch_zoom));
        m.insert("spellcheck".into(), json!(self.spellcheck));
        m.insert("spellcheckLanguages".into(), json!(self.spellcheck_languages));
        m.insert("mobileDiffWrap".into(), json!(self.mobile_diff_wrap));
        m.insert("mobileTitlebarPosition".into(), json!(self.mobile_titlebar.name()));
        m.insert("chatgptPlanWelcomeSeen".into(), json!(self.chatgpt_welcome_seen));
        m.insert("sounds".into(), self.sounds.to_json());
        m.insert("keybinds".into(), json!(self.keybinds));
        m.insert("keepScreenActive".into(), json!(self.keep_screen_active));
        m.insert("timelineDetail".into(), self.timeline_detail.to_json());
        m.insert("timelineWidth".into(), json!(self.timeline_width.name()));
        m.insert("backgroundActivity".into(), json!(self.background_activity.name()));
        m.insert("showTurnDiffs".into(), json!(self.turn_diffs));
        m.insert("wrapCodeBlocks".into(), json!(self.wrap_code_blocks));
        m.insert("scrollToBottomOnSubmit".into(), json!(self.scroll_to_bottom_on_submit));
        m.insert("fileLinks".into(), json!(self.file_links.name()));
        m.insert("newNavigation".into(), self.new_navigation.to_json());
        Value::Object(m)
    }

    pub fn from_json(v: &Value) -> Settings {
        let d = Settings::default();
        let ui_font = v["uiFont"].as_str();
        // Previous versions wrote the old default names into `settings.json` even when
        // untouched; migrate them to the new default OpenMono (`opencode#64797`).
        let code_font = v["codeFont"].as_str().filter(|&s| s != "IBM Plex Mono");
        let strings = |val: &Value| -> Vec<String> { val.as_array().map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_owned)).collect()).unwrap_or_default() };
        Settings {
            show_agent: v["showAgentPicker"].as_bool().unwrap_or(true),
            scheme: Scheme::ALL.into_iter().find(|s| Some(s.name()) == v["appearance"].as_str()).unwrap_or_default(),
            fold_user: v["foldUserMessages"].as_bool().unwrap_or(d.fold_user),
            terminal_placement: DockPlacement::parse(v["terminalPlacement"].as_str()),
            notify: NotifyKinds::from_json(&v["notifications"]),
            auto_accept: v["permissions"]["autoApprove"].as_bool().unwrap_or(false),
            project_auto_accept: v["permissions"]["projects"].as_object().map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_bool()?))).collect()).unwrap_or_default(),
            theme: theme_id(v["theme"].as_str().unwrap_or_default()),
            reduce_motion: ReduceMotion::parse(v["reduceMotion"].as_str()),
            screen_reader: ScreenReaderMode::parse(v["screenReader"].as_str()),
            text_renderer: TextRenderer::parse(v["textRenderer"].as_str()),
            renderer: Renderer::parse(v["renderer"].as_str()),
            terminal_font: v["terminalFont"].as_u64().map_or(3, |i| (i as usize).min(TERMINAL_FONTS.len() - 1)),
            ui_font: font_index(&UI_FONTS, ui_font),
            code_font: font_index(&CODE_FONTS, code_font),
            ui_font_name: custom_name(&UI_FONTS, ui_font),
            code_font_name: custom_name(&CODE_FONTS, code_font),
            terminal_font_name: v["terminalFontName"].as_str().map(str::trim).filter(|&s| s != "JetBrainsMono Nerd Font Mono").unwrap_or("").to_owned(),
            font_size: v["fontSize"]
                .as_f64()
                .or_else(|| v["appearance"]["fontSize"].as_f64())
                .filter(|n| n.is_finite())
                .map_or(FONT_SIZE_DEFAULT, clamp_font_size),
            record_glitches: v["developer"]["rewind"].as_bool().unwrap_or(d.record_glitches),
            shared_side_panel: v["sharedSidePanel"].as_bool().unwrap_or(false),
            smooth_timeline: v["smoothTimelineV2"].as_bool(),
            readability: v["readability"].as_bool(),
            styled_menus: v["styledMenus"].as_bool(),
            snooze_tabs: v["snoozeTabs"].as_bool(),
            new_code_mode_timeline: v["newCodeModeTimeline"].as_bool(),
            transcript_media: v["transcriptMedia"].as_bool(),
            model_roles: v["modelRoles"].as_bool(),
            timeline_tiles: v["timelineTiles"].as_bool(),
            sources: v["sources"].as_bool(),
            find_previews: v["findPreviews"].as_bool(),
            unified_search: v["unifiedSearch"].as_bool(),
            home_folder: v["homeFolder"].as_bool(),
            catalog_mentions: v["catalogMentions"].as_bool(),
            full_panel: v["fullPanel"].as_bool(),
            terminal_option_meta: v["terminal"]["optionAsMeta"].as_bool().unwrap_or(false),
            terminal_marks: strings(&v["terminal"]["marks"]),
            terminal_leader_key: parse_leader_key(v["terminal"]["leaderKey"].as_str()),
            windows_hide_shell_windows: v["windowsShellWindows"]["hide"]
                .as_bool()
                .unwrap_or(d.windows_hide_shell_windows),
            windows_shell_window_hide_list: v["windowsShellWindows"]["list"]
                .as_str()
                .map(|s| s.trim().to_owned())
                .unwrap_or(d.windows_shell_window_hide_list),
            language: v["language"].as_str().filter(|l| opencode_i18n::locales().iter().any(|locale| locale.id() == *l)).map(str::to_owned),
            start_in: StartIn::parse(v["workspaces"]["startIn"].as_str()),
            worktree: match v["workspaces"]["worktree"].as_str() {
                Some(name) => Worktree::parse(Some(name)),
                None => Worktree::migrate(v["workspaces"]["defaultDestination"].as_str()),
            },
            // Older files wrote the main checkout as `"local"`.
            last_used: v["workspaces"]["lastUsed"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| match v.as_str()? {
                            "default" | "local" => Some((k.clone(), "default".to_owned())),
                            "workspace" => Some((k.clone(), "workspace".to_owned())),
                            dir if opencode_kit::path::is_absolute(dir) => Some((k.clone(), dir.to_owned())),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            follow_up: FollowUp::parse(v["followUpBehavior"].as_str()),
            pinch_zoom: v["pinchZoom"].as_bool().unwrap_or(d.pinch_zoom),
            spellcheck: v["spellcheck"].as_bool().unwrap_or(d.spellcheck),
            close_to_tray: v["closeToTray"].as_bool().unwrap_or(d.close_to_tray),
            keep_service_running: v["keepServiceRunning"].as_bool().unwrap_or(d.keep_service_running),
            background_notice_shown: v["backgroundNoticeShown"].as_bool().unwrap_or(d.background_notice_shown),
            disable_local_server: v["disableLocalServer"].as_bool().unwrap_or(d.disable_local_server),
            mobile_diff_wrap: v["mobileDiffWrap"].as_bool().unwrap_or(d.mobile_diff_wrap),
            mobile_titlebar: TitlebarPosition::parse(v["mobileTitlebarPosition"].as_str()),
            spellcheck_languages: strings(&v["spellcheckLanguages"]),
            chatgpt_welcome_seen: v["chatgptPlanWelcomeSeen"].as_bool().unwrap_or(false),
            sounds: if v["sounds"].is_object() { Sounds::from_json(&v["sounds"]) } else { Sounds::default() },
            keybinds: parse_keybinds(&v["keybinds"]),
            keep_screen_active: v["keepScreenActive"].as_bool().unwrap_or(false),
            timeline_detail: opencode_runtime::detail::Detail::from_json(&v["timelineDetail"]),
            timeline_width: TimelineWidth::parse(v["timelineWidth"].as_str()),
            background_activity: BackgroundActivity::parse(v["backgroundActivity"].as_str()),
            turn_diffs: v["showTurnDiffs"].as_bool().unwrap_or(false),
            wrap_code_blocks: v["wrapCodeBlocks"].as_bool().unwrap_or(false),
            scroll_to_bottom_on_submit: v["scrollToBottomOnSubmit"].as_bool().unwrap_or(d.scroll_to_bottom_on_submit),
            file_links: FileLinks::parse(v["fileLinks"].as_str()),
            new_navigation: new_navigation::NavigationSettings::from_json(&v["newNavigation"]),
        }
    }

    /// Search lives on Home and the sidebar has no Search button: the Sidebar's list
    /// (`settings/model.tsx:659`, `opencode#67795`).
    pub fn home_search(&self) -> bool {
        self.new_navigation.recent_list()
    }

    /// The shell layout: top tabs for Tabs, the side column for the Sidebar.
    pub fn effective_tab_layout(&self) -> TabLayout {
        match self.new_navigation.mode {
            new_navigation::NavMode::Tabs => TabLayout::Horizontal,
            new_navigation::NavMode::Sessions => TabLayout::Vertical,
        }
    }

    /// UI scale multiplier derived from `appearance.fontSize` relative to the 14 px default.
    pub fn font_scale(&self) -> f32 {
        let px = self.font_size.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX);
        if px == FONT_SIZE_DEFAULT { 1.0 } else { f32::from(px) / f32::from(FONT_SIZE_DEFAULT) }
    }

    /// The zoom as a whole percentage, as Appearance › Zoom names it.
    pub fn zoom_percent(&self, zoom: f32) -> String { format!("{}", (zoom * 100.0).round() as i32) }

    /// Formats Desktop's `ScopedKey.from(scope, projectID)` (`scope\0projectID`,
    /// `packages/app/src/runtime/server/scope.ts:11-24`). Returns `None` when either component is
    /// empty or contains an embedded `\0` so a remote-supplied project ID can never select or
    /// overwrite another scope's stored entry.
    pub fn scoped_project_key(scope: &str, project_id: &str) -> Option<String> {
        (!scope.is_empty() && !project_id.is_empty() && !scope.contains('\0') && !project_id.contains('\0'))
            .then(|| format!("{scope}\0{project_id}"))
    }

    /// Reads a per-project auto-accept override for `(scope, project_id)`
    /// (`packages/app/src/settings/model.tsx:50-53,700-721`).
    /// - Rejects IDs containing `\0` (fail-closed: returns `Some(false)` if malformed).
    /// - On `"local"`, falls back to any legacy bare `project_id` entry.
    /// - On remotes, preserves a legacy bare `false` (explicit denial from pre-scoped Rune)
    ///   while **never** extending a legacy bare `true` grant to a remote server.
    pub fn project_auto_accept_for(&self, scope: &str, project_id: &str) -> Option<bool> {
        let scoped = Self::scoped_project_key(scope, project_id)?;
        if let Some(&on) = self.project_auto_accept.get(&scoped) {
            return Some(on);
        }
        match self.project_auto_accept.get(project_id).copied() {
            Some(v) if scope == "local" => Some(v),
            Some(false) => Some(false),
            _ => None,
        }
    }

    /// Writes or clears a per-project auto-accept override under its scoped key. Rejects empty or
    /// NUL-containing IDs. On `"local"`, removes any legacy bare `project_id` entry; on remotes,
    /// clears a legacy bare `false` only when explicitly overwritten via scoped entry.
    pub fn set_project_auto_accept_for(&mut self, scope: &str, project_id: &str, on: Option<bool>) {
        let Some(scoped) = Self::scoped_project_key(scope, project_id) else { return };
        match on {
            Some(v) => { self.project_auto_accept.insert(scoped, v); }
            None => { self.project_auto_accept.remove(&scoped); }
        }
        // Only remove a legacy bare `true` grant; preserve a legacy bare `false` denial so
        // editing local overrides never silently unlocks auto-approve on a remote server.
        // Scoped `"local\0<id>"` shadows the bare key on local reads.
        if scope == "local" && self.project_auto_accept.get(project_id) == Some(&true) {
            self.project_auto_accept.remove(project_id);
        }
    }

    /// Reads `workspaces.lastUsed` for `(scope, project_id)` (`settings/model.tsx:737-745`),
    /// falling back to a legacy bare key only on `"local"`.
    pub fn last_used_for(&self, scope: &str, project_id: &str) -> Option<&str> {
        let scoped = Self::scoped_project_key(scope, project_id)?;
        self.last_used
            .get(&scoped)
            .or_else(|| (scope == "local").then(|| self.last_used.get(project_id)).flatten())
            .map(String::as_str)
    }

    /// Writes `workspaces.lastUsed` under its scoped key, clearing any legacy bare local key.
    pub fn set_last_used_for(&mut self, scope: &str, project_id: &str, place: String) {
        let Some(scoped) = Self::scoped_project_key(scope, project_id) else { return };
        self.last_used.insert(scoped, place);
        if scope == "local" { self.last_used.remove(project_id); }
    }

    /// Whether the window resolves to dark mode given system contrast window colour and dark flag.
    pub fn is_dark(&self, system_contrast_window: Option<Color>, system_dark: bool) -> bool {
        if let Some(window) = system_contrast_window { return window.luminance() < 0.5; }
        matches!(self.scheme, Scheme::Dark) || (self.scheme == Scheme::System && system_dark)
    }
}

/// The sans and mono font family lists `settings` picks, as `AppSpec::families` and
/// `Tx::set_font_families` take them: a typed family before the default (with Rune's browser
/// platform face ahead of the bundled fallback on `wasm32`, where system-font discovery is empty
/// and installed client fonts resolve through Canvas 2D).
pub fn families(settings: &Settings) -> (String, String) {
    let pick = |fonts: &[Font], index: usize, custom: &str| {
        let clean = sanitize_font_name(custom);
        if clean.is_empty() {
            return fonts[index.min(fonts.len() - 1)].family.to_owned();
        }
        if let Some(preset) = fonts.iter().find(|f| matches_font_name(f.name, &clean)) {
            return preset.family.to_owned();
        }
        let family = css_family(&clean);
        if cfg!(target_arch = "wasm32") {
            format!("{family}, \"{PLATFORM_FONT_FAMILY}\", {}", fonts[0].family)
        } else {
            format!("{family}, {}", fonts[0].family)
        }
    };
    (
        pick(&UI_FONTS, settings.ui_font, &settings.ui_font_name),
        pick(&CODE_FONTS, settings.code_font, &settings.code_font_name),
    )
}

fn parse_leader_key(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") {
        return None;
    }
    s.parse::<rune::Chord>().ok().map(|c| c.to_string())
}

/// Accepts any safe saved theme id — bundled, plugin (`<plugin>:<id>`), or custom theme loaded
/// from disk (including spaces and non-ASCII filenames) — while rejecting empty strings, control
/// characters, oversized values, and `CONTRAST`.
fn is_valid_theme_id(id: &str) -> bool {
    !id.is_empty()
        && id != opencode_ui::themes::CONTRAST
        && id.len() <= 128
        && !id.chars().any(char::is_control)
}

/// A saved theme id: one of Desktop's, a plugin's (`<plugin>:<id>`), or a custom theme loaded
/// from user/project config dirs, kept as written so startup and project switches preserve the
/// selection until custom/plugin themes register (`packages/ui/src/theme/context.tsx:460-462`).
fn theme_id(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed == opencode_ui::themes::DEFAULT
        || trimmed == opencode_ui::themes::CONTRAST
    {
        return opencode_ui::themes::DEFAULT.to_owned();
    }
    // Check syntax before calling `themes::all()` so persisted valid ids do not parse the bundled
    // themes catalog on startup (while still accepting any already-registered id outside that rule).
    if is_valid_theme_id(trimmed) || opencode_ui::themes::all().iter().any(|t| t.id == trimmed) {
        return trimmed.to_owned();
    }
    opencode_ui::themes::DEFAULT.to_owned()
}

/// The preferences, from memory (the boot packet before the first frame): Desktop's
/// `settings.v3` and `language`, and Rune's own `rune.settings` ([`stored`]).
pub fn load() -> Settings { stored::load() }

/// Written behind; an unchanged set writes nothing.
pub fn save(settings: &Settings) { stored::save(settings); }

/// Opens Settings on its first page, Preferences.
pub fn open_settings(host: &mut dyn SettingsHost) { open_settings_at(host, pages::Page::General); }

/// Opens Settings on `page`, as Desktop's `layout.settings(tab)` does.
pub fn open_settings_at(host: &mut dyn SettingsHost, page: pages::Page) { open_settings_inner(host, page, None, None); }

/// Opens Settings on `page`, capturing the current focus in `tx` for `OverlayStack` return focus.
pub fn open_settings_tx(host: &mut dyn SettingsHost, page: pages::Page, tx: &mut Tx) {
    let return_focus = tx.focused().map(str::to_owned);
    open_settings_inner(host, page, None, return_focus);
}

/// Opens Settings on `page` scoped to `server` so per-server pages (like `Page::Project` opened
/// from another server's sidebar heading) never snap back to Settings' previous server key.
pub fn open_settings_on_server_tx(
    host: &mut dyn SettingsHost,
    server: opencode_kit::servers::ServerKey,
    page: pages::Page,
    tx: &mut Tx,
) {
    let return_focus = tx.focused().map(str::to_owned);
    open_settings_inner(host, page, Some(server), return_focus);
}

fn open_settings_inner(
    host: &mut dyn SettingsHost,
    page: pages::Page,
    server: Option<opencode_kit::servers::ServerKey>,
    return_focus: Option<String>,
) {
    host.before_settings_open();
    // Settings' per-server pages start on `server` when explicitly requested, else on the server
    // of the page it opens over (`SettingsSurface.server`'s `sourceServer`).
    let was_open = host.settings_open();
    if let Some(target) = server {
        host.settings_pages_mut().server.key = target;
    } else if !was_open {
        let desired = host.desired_server_key();
        host.settings_pages_mut().server.key = desired;
    }
    host.set_settings_open(true);
    if !was_open {
        host.on_overlay_opened(OVERLAY_ID, return_focus);
    }
    let about = page == pages::Page::About;
    pages::show_page(host, page);
    if about {
        let now = host.clock();
        host.settings_pages_mut().wordmark.activate(true, now);
    }
}

/// Closes Settings, clears search / capture / focus, and notifies `OverlayStack` (no-op in a Settings window).
pub fn close_settings(host: &mut dyn SettingsHost) {
    if host.is_settings_window() { return; }
    let was_open = host.settings_open();
    host.set_settings_open(false);
    search::clear(host);
    let now = host.clock();
    {
        let p = host.settings_pages_mut();
        p.wordmark.activate(false, now);
        p.shortcuts.capture = pages::shortcuts::Capture::Idle;
        p.models_reveal = pages::models::Reveal::Idle;
        p.console_expanded = false;
    }
    pages::go_usage::close(host);
    if was_open && host.settings_pages().page == pages::Page::Appearance {
        pages::appearance::commit_terminal_font_on_leave(host);
    }
    pages::theme_picker::dispose(host);
    host.settings_pages_mut().blur_fields();
    if was_open { host.on_overlay_closed(OVERLAY_ID); }
}

/// The value for the pty daemon's `OPENCODE_PTY_SHOW_WINDOWS` from the two Windows shell-window
/// rows, validated against the grammar the daemon parses (`window_policy_from` in
/// `packages/process-daemon/src/service/pipe/windows.rs`), so the Settings rows never lie about
/// what is in effect. Hide off → `all`: nothing is ever force-hidden (the daemon's debug keyword;
/// the list is inert). Hide on → the list becomes force-hide rules (`cmd` and `-cmd` both hide
/// `cmd`, `+cmd` shows it), `all`/`-all`/`*` collapses to the daemon's `none` (hide every child),
/// and an empty list sends nothing, leaving the daemon's automatic rule (console children hidden,
/// GUI children shown).
pub fn windows_shell_window_daemon_value(hide: bool, list: &str) -> Option<String> {
    if !hide {
        return Some("all".into());
    }
    normalize_shell_window_hide_list(list)
}

/// `cmd, powershell, +explorer` becomes `-cmd,-powershell,+explorer`; `all` anywhere collapses to
/// `none`. Entries the daemon could not read as rules (a lone sign, stray whole-value keywords)
/// are dropped, and nothing left means automatic.
fn normalize_shell_window_hide_list(list: &str) -> Option<String> {
    let mut rules: Vec<String> = Vec::new();
    for entry in list.split(',').map(|entry| entry.trim().to_ascii_lowercase()) {
        if entry.is_empty() {
            continue;
        }
        if entry == "all" || entry == "-all" || entry == "*" {
            return Some("none".into());
        }
        // Whole-value keywords in the list are user error (they would not reach the daemon's
        // rule parser as intended); dropping them keeps the automatic rule honest.
        if matches!(entry.as_str(), "auto" | "1" | "true" | "yes" | "0" | "false" | "no" | "none") {
            continue;
        }
        let (sign, name) = match entry.strip_prefix(['+', '-']) {
            Some(name) => (entry.chars().next().unwrap(), name.trim()),
            None => ('-', entry.as_str()),
        };
        if name.is_empty() {
            continue;
        }
        rules.push(format!("{sign}{name}"));
    }
    (!rules.is_empty()).then(|| rules.join(","))
}

/// Changes preferences, persists only touched keys, and notifies sibling windows.
pub fn change_settings(host: &mut dyn SettingsHost, f: impl FnOnce(&mut Settings)) {    let before = host.settings().to_json();
    f(host.settings_mut());
    persist_settings_diff(host.persists(), &before, host.settings());
    host.on_settings_changed();
}

pub(crate) fn persist_settings_diff(persists: bool, before: &Value, settings: &Settings) {
    if !persists {
        return;
    }
    let after = settings.to_json();
    let mut saved = load().to_json();
    if let (Some(after), Some(saved), Some(before)) = (after.as_object(), saved.as_object_mut(), before.as_object()) {
        for (k, v) in after.iter().filter(|(k, v)| before.get(*k) != Some(*v)) {
            saved.insert(k.clone(), v.clone());
        }
    }
    save(&Settings::from_json(&saved));
}

pub fn set_show_agent(host: &mut dyn SettingsHost, on: bool) { change_settings(host, |s| s.show_agent = on); }

pub fn set_fold_user(host: &mut dyn SettingsHost, on: bool) { change_settings(host, |s| s.fold_user = on); }

pub fn set_scheme(host: &mut dyn SettingsHost, scheme: Scheme, tx: &mut Tx) {
    tx.instant();
    change_settings(host, |s| s.scheme = scheme);
    tx.set_color_scheme(scheme.color_scheme());
}

pub fn set_terminal_placement(host: &mut dyn SettingsHost, placement: DockPlacement, tx: &mut Tx) {
    tx.instant();
    change_settings(host, |s| s.terminal_placement = placement);
}

fn parse_keybinds(v: &Value) -> BTreeMap<String, String> {
    let Some(map) = v.as_object() else {
        return BTreeMap::new();
    };
    map.iter()
        .filter_map(|(k, val)| {
            let key = k.trim();
            let spec = val.as_str()?.trim();
            let valid = !key.is_empty()
                && !spec.is_empty()
                && key.len() <= 128
                && spec.len() <= 256
                && !key.chars().any(char::is_control)
                && !spec.chars().any(char::is_control);
            valid.then(|| (key.to_owned(), spec.to_owned()))
        })
        .collect()
}

/// Settings' keys: the shortcut being recorded takes every key; Escape steps back through
/// search and then leaves; mod+f focuses the search (`settings.search.focus`).
pub fn settings_key(host: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.settings_open() {
        return false;
    }
    if pages::shortcuts::key(host, ev, tx) || pages::filter_page_key(host, ev, tx) || search::key(host, ev, tx) {
        return true;
    }
    if ev.key == Key::Escape {
        tx.instant();
        if matches!(host.settings_pages().page, pages::Page::Project(..)) {
            pages::open_page(host, pages::Page::Projects, tx);
            return true;
        }
        back_to_app(host, tx);
        return true;
    }
    false
}

/// Escape or Back to app leaves Settings (no-op on root pages in a dedicated Settings window).
pub fn back_to_app(host: &mut dyn SettingsHost, tx: &mut Tx) {
    if host.is_settings_window() { return; }
    close_settings(host);
    host.restore_focus_after_settings_close(tx);
}

/// Opens Settings on Preferences or closes it when already open.
pub fn toggle_settings(host: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    if host.settings_open() {
        back_to_app(host, tx);
    } else {
        open_settings_tx(host, pages::Page::General, tx);
        host.on_toggle_settings_opened(tx);
    }
}

/// Runs every Settings per-frame poll in one call (search reveal, server retry, worktree delete,
/// project blur-save, About wordmark scramble, and Projects inline rename blur).
pub fn poll(host: &mut dyn SettingsHost, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    changed |= search::poll(host, tx);
    changed |= pages::models::poll(host, tx);
    pages::servers::unavailable::poll(host, tx);
    changed |= pages::worktrees::poll(host, tx);
    changed |= pages::project::poll(host, tx);
    changed |= pages::about::poll(host, now, tx);
    changed |= pages::projects::poll(host);
    changed
}

/// The two Windows shell-window rows' promise, pinned: off shows everything, an empty list is
/// the daemon's automatic rule, names force-hide, `all` hides everything, and junk degrades to a
/// smaller honest change instead of a wrong daemon value.
#[cfg(test)]
mod shell_window_tests {
    use super::windows_shell_window_daemon_value as value;

    #[test]
    fn off_shows_everything_and_the_list_is_inert() {
        assert_eq!(value(false, "").as_deref(), Some("all"));
        assert_eq!(value(false, "cmd, powershell").as_deref(), Some("all"));
    }

    #[test]
    fn on_with_no_list_is_the_automatic_rule() {
        assert_eq!(value(true, ""), None);
        assert_eq!(value(true, "  ,, "), None);
        // Junk only: the automatic rule stays, no bogus value is sent.
        assert_eq!(value(true, "auto, none, +"), None);
    }

    #[test]
    fn names_become_force_hide_rules_and_signs_are_respected() {
        assert_eq!(
            value(true, " cmd , Powershell.exe, +explorer").as_deref(),
            Some("-cmd,-powershell.exe,+explorer")
        );
        assert_eq!(value(true, "-cmd").as_deref(), Some("-cmd"));
    }

    #[test]
    fn all_hides_everything() {
        assert_eq!(value(true, "All").as_deref(), Some("none"));
        assert_eq!(value(true, "cmd, all").as_deref(), Some("none"));
        assert_eq!(value(true, "*").as_deref(), Some("none"));
    }
}

