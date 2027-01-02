//! The choices Desktop's settings model keeps (`settings/model.tsx`) beyond a switch: each a
//! closed set saved by its name, read back as Desktop's default when missing or unknown.

/// A closed choice saved by name.
pub trait Choice: Copy + PartialEq + Default + 'static {
    const ALL: &'static [Self];
    fn name(self) -> &'static str;
    /// What Settings' select shows, in the current language.
    fn label(self) -> &'static str;

    fn parse(name: Option<&str>) -> Self {
        Self::ALL.iter().copied().find(|c| Some(c.name()) == name).unwrap_or_default()
    }
}

/// Defines a closed settings choice enum implementing [`Choice`] and [`Default`].
#[macro_export]
macro_rules! choice {
    ($(#[$doc:meta])* $ty:ident { $($(#[$vdoc:meta])* $v:ident => $name:literal, $label:literal),+ $(,)? } default $d:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $ty {
            $($(#[$vdoc])* $v,)+
        }

        impl Default for $ty {
            fn default() -> Self { $ty::$d }
        }

        impl $crate::prefs::Choice for $ty {
            const ALL: &'static [Self] = &[$($ty::$v),+];
            fn name(self) -> &'static str { match self { $($ty::$v => $name),+ } }
            fn label(self) -> &'static str { match self { $($ty::$v => opencode_i18n::t!($label)),+ } }
        }
    };
}
pub use crate::choice;

/// Defines a closed settings enum with inherent `ALL`, `name`, `label`, and `parse`.
macro_rules! named_enum {
    (@count) => { 0usize };
    (@count $head:ident $($tail:ident)*) => { 1usize + $crate::prefs::named_enum!(@count $($tail)*) };
    (@base $(#[$doc:meta])* $ty:ident { $($(#[$vdoc:meta])* $v:ident => $name:literal, $label:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $ty {
            $($(#[$vdoc])* $v,)+
        }

        impl $ty {
            pub const ALL: [Self; $crate::prefs::named_enum!(@count $($v)+)] = [$(Self::$v),+];
            pub fn name(self) -> &'static str { match self { $(Self::$v => $name),+ } }
            pub fn label(self) -> &'static str { match self { $(Self::$v => opencode_i18n::t!($label)),+ } }
        }
    };
    ($(#[$doc:meta])* $ty:ident { $($body:tt)+ } default $d:ident) => {
        $crate::prefs::named_enum!(@base $(#[$doc])* $ty { $($body)+ });
        impl Default for $ty {
            fn default() -> Self { Self::$d }
        }
        impl $ty {
            pub fn parse(v: Option<&str>) -> Self {
                Self::ALL.into_iter().find(|c| Some(c.name()) == v).unwrap_or_default()
            }
        }
    };
    ($(#[$doc:meta])* $ty:ident { $($body:tt)+ } default_str $d:ident) => {
        $crate::prefs::named_enum!(@base $(#[$doc])* $ty { $($body)+ });
        impl Default for $ty {
            fn default() -> Self { Self::$d }
        }
        impl $ty {
            /// Parses a saved name, falling back to the default variant when unknown.
            pub fn parse(name: &str) -> Self {
                Self::ALL.into_iter().find(|c| c.name() == name).unwrap_or_default()
            }
        }
    };
    ($(#[$doc:meta])* $ty:ident { $($body:tt)+ } optional) => {
        $crate::prefs::named_enum!(@base $(#[$doc])* $ty { $($body)+ });
        impl $ty {
            pub fn parse(v: &str) -> Option<Self> {
                Self::ALL.into_iter().find(|c| c.name() == v)
            }
        }
    };
    ($(#[$doc:meta])* $ty:ident { $($body:tt)+ } no_parse) => {
        $crate::prefs::named_enum!(@base $(#[$doc])* $ty { $($body)+ });
    };
}
pub(crate) use named_enum;

choice! {
    /// Where Ctrl+N and New session start a draft (`workspaces.startIn`): the project on screen
    /// (or the last one looked at), or the server's default directory (`GET /api/location`).
    StartIn { Project => "project", "rune.settings.newSession.startIn.project", Directory => "directory", "rune.settings.newSession.startIn.directory" } default Project
}

choice! {
    /// Which checkout of the current project a new draft uses (`workspaces.worktree`).
    Worktree { Default => "default", "rune.settings.newSession.worktree.default", New => "new", "rune.settings.newSession.worktree.new", LastUsed => "last-used", "rune.settings.newSession.worktree.lastUsed" } default Default
}

impl Worktree {
    /// The setting this replaced (`workspaces.defaultDestination`): only an explicit New
    /// worktree carries over, since Last used was written for everyone as the old default.
    pub fn migrate(old: Option<&str>) -> Worktree {
        match old {
            Some("new") => Worktree::New,
            _ => Worktree::Default,
        }
    }
}

choice! {
    /// What Enter does while the agent works (`general.followUpBehavior`); the alternate chord does
    /// the other.
    FollowUp { Queue => "queue", "settings.general.row.followUpBehavior.queue", Steer => "steer", "settings.general.row.followUpBehavior.steer" } default Steer
}

choice! {
    /// The timeline's column (`general.timelineWidth`).
    TimelineWidth { Focused => "focused", "settings.timeline.row.width.focused", Comfortable => "comfortable", "settings.timeline.row.width.comfortable", Wide => "wide", "settings.timeline.row.width.wide" } default Comfortable
}

impl TimelineWidth {
    pub fn width(self) -> opencode_ui::style::Width {
        match self {
            TimelineWidth::Focused => opencode_ui::style::Width::Focused,
            TimelineWidth::Comfortable => opencode_ui::style::Width::Comfortable,
            TimelineWidth::Wide => opencode_ui::style::Width::Wide,
        }
    }
}

/// What a click on a file link in a reply does (Rune's own `fileLinks`; official always opens
/// the viewer): open it in the side panel, or reveal it in the system file manager, worded as
/// the location card's reveal (`fileManagerApp(os).actionLabel`). Never its default app
/// (`features/files/src/links.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FileLinks {
    #[default]
    SidePanel,
    FileManager,
}

impl Choice for FileLinks {
    const ALL: &'static [Self] = &[FileLinks::SidePanel, FileLinks::FileManager];

    fn name(self) -> &'static str {
        match self {
            FileLinks::SidePanel => "side-panel",
            FileLinks::FileManager => "file-manager",
        }
    }

    fn label(self) -> &'static str {
        match self {
            FileLinks::SidePanel => opencode_i18n::t!("rune.settings.timeline.row.fileLinks.sidePanel"),
            FileLinks::FileManager if cfg!(target_os = "macos") => opencode_i18n::t!("session.header.reveal.finder"),
            FileLinks::FileManager if cfg!(windows) => opencode_i18n::t!("session.header.reveal.fileExplorer"),
            FileLinks::FileManager => opencode_i18n::t!("session.header.reveal.containingFolder"),
        }
    }
}

choice! {
    /// Where running subagents and shells show over the composer (`general.backgroundActivity`).
    BackgroundActivity { Off => "off", "settings.timeline.row.backgroundActivity.off", Left => "left", "settings.timeline.row.backgroundActivity.left", Center => "center", "settings.timeline.row.backgroundActivity.center", Right => "right", "settings.timeline.row.backgroundActivity.right" } default Left
}

choice! {
    /// Experimental › Dictation feedback (`dictationFeedback`): live voice-level feedback on the
    /// composer microphone button while dictating with Hex.
    DictationFeedback {
        Off => "off", "rune.settings.experimental.row.dictationFeedback.off",
        FullComposer => "full-composer", "rune.settings.experimental.row.dictationFeedback.fullComposer",
        DotScope => "dot-scope", "rune.settings.experimental.row.dictationFeedback.dotScope",
        Wave => "wave", "rune.settings.experimental.row.dictationFeedback.wave",
        Compact => "compact", "rune.settings.experimental.row.dictationFeedback.compact",
    } default Off
}

impl crate::Settings {
    /// Appearance › Smooth timeline (`smoothTimelineV2`): on by default unless turned off.
    pub fn smooth_timeline(&self) -> bool {
        self.smooth_timeline.unwrap_or(true)
    }

    /// Effective smooth timeline state for a window on `settled_software`: honors any explicit
    /// `smoothTimelineV2` user preference (`Some(true)` / `Some(false)`), adapts unset defaults to
    /// `false` on settled software renderers, and keeps `true` on hardware GPUs and pending
    /// handover frames. Never mutates or persists `self.smooth_timeline`.
    pub fn effective_smooth_timeline(&self, settled_software: bool) -> bool {
        self.smooth_timeline.unwrap_or(!settled_software)
    }

    /// Experimental › High-readability timeline: calibrated contrast, prose measure, and tuned typography.
    pub fn readability(&self) -> bool {
        self.readability.unwrap_or(false)
    }

    /// Experimental › Styled menus (`styledMenus`, macOS): draw themed `menu-v2` popups in-window
    /// instead of native AppKit `NSMenu`s (on by default on macOS; `false` opts out).
    pub fn styled_menus(&self) -> bool {
        self.styled_menus.unwrap_or(true)
    }

    /// Experimental › Snooze tabs: a tab's menu offers Snooze (off by default).
    pub fn snooze_tabs(&self) -> bool {
        self.snooze_tabs.unwrap_or(false)
    }

    /// Experimental › New Code Mode timeline (`general.newCodeModeTimeline`, `opencode#67515`):
    /// flatten Code Mode scripts into native timeline rows instead of flat `Execute` blocks (on by
    /// default unless turned off).
    pub fn new_code_mode_timeline(&self) -> bool {
        self.new_code_mode_timeline.unwrap_or(true)
    }

    /// Experimental › Media in the timeline (`general.transcriptMedia`, `opencode#68464`):
    /// show images, video, and audio a reply names in inline code (off by default).
    pub fn transcript_media(&self) -> bool {
        self.transcript_media.unwrap_or(false)
    }

    /// Experimental › Model roles (`general.modelRoles`, `opencode#69420`): dedicated Settings ›
    /// Roles page for subagent and background task models (off by default).
    pub fn model_roles(&self) -> bool {
        self.model_roles.unwrap_or(false)
    }

    /// Experimental › Timeline icon tiles (`timelineTiles`): unified 22 pt whisper-outline tiles
    /// and corner status pips for standalone subagent, script, shell, and notice rows (off by default).
    pub fn timeline_tiles(&self) -> bool {
        self.timeline_tiles.unwrap_or(false)
    }

    /// Experimental › Sources (`sources`): show the pages a reply searched or read (off by default).
    pub fn sources(&self) -> bool {
        self.sources.unwrap_or(false)
    }

    /// Experimental › Find previews (`findPreviews`): hover the match count in Find to preview
    /// results before jumping (off by default).
    pub fn find_previews(&self) -> bool {
        self.find_previews.unwrap_or(false)
    }

    /// Experimental › Unified search (`unifiedSearch`): one Search dialog with type tabs. On by
    /// default in dev builds, off in stable and beta until it graduates.
    pub fn unified_search(&self) -> bool {
        self.unified_search.unwrap_or(!matches!(option_env!("OPENCODE_RUNE_BUILD_CHANNEL"), Some("stable" | "beta")))
    }

    /// Experimental › Project and model mentions affects discovery only. Saved pills always resolve.
    pub fn catalog_mentions(&self) -> bool {
        self.catalog_mentions.unwrap_or(!matches!(option_env!("OPENCODE_RUNE_BUILD_CHANNEL"), Some("stable" | "beta")))
    }

    /// Experimental › Home folder (`homeFolder`): Home pinned in the project picker and the default
    /// for new sessions. On by default in dev builds, off in stable and beta until it graduates.
    pub fn home_folder(&self) -> bool {
        self.home_folder.unwrap_or(!matches!(option_env!("OPENCODE_RUNE_BUILD_CHANNEL"), Some("stable" | "beta")))
    }

    /// Experimental › Full panel (`fullPanel`): the side panel fills the session row with a
    /// floating composer. On by default in dev builds, off in stable and beta until it graduates.
    pub fn full_panel(&self) -> bool {
        self.full_panel.unwrap_or(!matches!(option_env!("OPENCODE_RUNE_BUILD_CHANNEL"), Some("stable" | "beta")))
    }

    /// Experimental › Dictation feedback (`dictationFeedback`): defaults to `FullComposer` in
    /// dev/local builds and `Off` in stable and beta until it graduates.
    pub fn dictation_feedback(&self) -> DictationFeedback {
        self.dictation_feedback.unwrap_or(
            if matches!(option_env!("OPENCODE_RUNE_BUILD_CHANNEL"), Some("stable" | "beta")) {
                DictationFeedback::Off
            } else {
                DictationFeedback::FullComposer
            },
        )
    }
}

/// Desktop's sound effects (`shell/notifications/sound.ts`), by id and label key.
pub const SOUNDS: &[(&str, opencode_i18n::Key)] = &[
    ("alert-01", opencode_i18n::key!("sound.option.alert01")), ("alert-02", opencode_i18n::key!("sound.option.alert02")), ("alert-03", opencode_i18n::key!("sound.option.alert03")), ("alert-04", opencode_i18n::key!("sound.option.alert04")), ("alert-05", opencode_i18n::key!("sound.option.alert05")),
    ("alert-06", opencode_i18n::key!("sound.option.alert06")), ("alert-07", opencode_i18n::key!("sound.option.alert07")), ("alert-08", opencode_i18n::key!("sound.option.alert08")), ("alert-09", opencode_i18n::key!("sound.option.alert09")), ("alert-10", opencode_i18n::key!("sound.option.alert10")),
    ("bip-bop-01", opencode_i18n::key!("sound.option.bipbop01")), ("bip-bop-02", opencode_i18n::key!("sound.option.bipbop02")), ("bip-bop-03", opencode_i18n::key!("sound.option.bipbop03")), ("bip-bop-04", opencode_i18n::key!("sound.option.bipbop04")), ("bip-bop-05", opencode_i18n::key!("sound.option.bipbop05")),
    ("bip-bop-06", opencode_i18n::key!("sound.option.bipbop06")), ("bip-bop-07", opencode_i18n::key!("sound.option.bipbop07")), ("bip-bop-08", opencode_i18n::key!("sound.option.bipbop08")), ("bip-bop-09", opencode_i18n::key!("sound.option.bipbop09")), ("bip-bop-10", opencode_i18n::key!("sound.option.bipbop10")),
    ("staplebops-01", opencode_i18n::key!("sound.option.staplebops01")), ("staplebops-02", opencode_i18n::key!("sound.option.staplebops02")), ("staplebops-03", opencode_i18n::key!("sound.option.staplebops03")), ("staplebops-04", opencode_i18n::key!("sound.option.staplebops04")),
    ("staplebops-05", opencode_i18n::key!("sound.option.staplebops05")), ("staplebops-06", opencode_i18n::key!("sound.option.staplebops06")), ("staplebops-07", opencode_i18n::key!("sound.option.staplebops07")),
    ("nope-01", opencode_i18n::key!("sound.option.nope01")), ("nope-02", opencode_i18n::key!("sound.option.nope02")), ("nope-03", opencode_i18n::key!("sound.option.nope03")), ("nope-04", opencode_i18n::key!("sound.option.nope04")), ("nope-05", opencode_i18n::key!("sound.option.nope05")), ("nope-06", opencode_i18n::key!("sound.option.nope06")),
    ("nope-07", opencode_i18n::key!("sound.option.nope07")), ("nope-08", opencode_i18n::key!("sound.option.nope08")), ("nope-09", opencode_i18n::key!("sound.option.nope09")), ("nope-10", opencode_i18n::key!("sound.option.nope10")), ("nope-11", opencode_i18n::key!("sound.option.nope11")), ("nope-12", opencode_i18n::key!("sound.option.nope12")),
    ("yup-01", opencode_i18n::key!("sound.option.yup01")), ("yup-02", opencode_i18n::key!("sound.option.yup02")), ("yup-03", opencode_i18n::key!("sound.option.yup03")), ("yup-04", opencode_i18n::key!("sound.option.yup04")), ("yup-05", opencode_i18n::key!("sound.option.yup05")), ("yup-06", opencode_i18n::key!("sound.option.yup06")),
];

/// What each event plays (`sounds`): a sound id, or `None` for none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sounds {
    pub agent: Option<String>,
    pub permissions: Option<String>,
    pub questions: Option<String>,
    pub errors: Option<String>,
    /// Interface sounds: the wordmark's.
    pub interface: bool,
}

impl Default for Sounds {
    fn default() -> Self {
        let on = |id: &str| Some(id.to_owned());
        Sounds {
            agent: on("staplebops-01"),
            permissions: on("staplebops-02"),
            questions: on("staplebops-05"),
            errors: on("nope-03"),
            interface: true,
        }
    }
}

impl Sounds {
    pub fn to_json(&self) -> serde_json::Value {
        let pair = |s: &Option<String>, d: &str| (s.is_some(), s.clone().unwrap_or_else(|| d.to_owned()));
        let d = Sounds::default();
        let (ae, a) = pair(&self.agent, d.agent.as_deref().unwrap_or_default());
        let (pe, p) = pair(&self.permissions, d.permissions.as_deref().unwrap_or_default());
        let (qe, q) = pair(&self.questions, d.questions.as_deref().unwrap_or_default());
        let (ee, e) = pair(&self.errors, d.errors.as_deref().unwrap_or_default());
        serde_json::json!({
            "agentEnabled": ae, "agent": a, "permissionsEnabled": pe, "permissions": p,
            "questionsEnabled": qe, "questions": q, "errorsEnabled": ee, "errors": e, "interfaceEnabled": self.interface,
        })
    }

    /// Desktop's shape: each event's `<kind>Enabled` and its sound id.
    pub fn from_json(v: &serde_json::Value) -> Sounds {
        let d = Sounds::default();
        let read = |kind: &str, d: &Option<String>| {
            let on = v[format!("{kind}Enabled")].as_bool().unwrap_or(true);
            on.then(|| v[kind].as_str().filter(|id| SOUNDS.iter().any(|(s, _)| s == id)).map(str::to_owned).or_else(|| d.clone())).flatten()
        };
        Sounds {
            agent: read("agent", &d.agent),
            permissions: read("permissions", &d.permissions),
            questions: read("questions", &d.questions),
            errors: read("errors", &d.errors),
            interface: v["interfaceEnabled"].as_bool().unwrap_or(true),
        }
    }
}

choice! {
    /// Where a narrow window keeps its titlebar and view switcher (`general.mobileTitlebarPosition`).
    TitlebarPosition { Top => "top", "settings.general.row.mobileTitlebarBottom.title", Bottom => "bottom", "settings.general.row.mobileTitlebarBottom.title" } default Top
}
