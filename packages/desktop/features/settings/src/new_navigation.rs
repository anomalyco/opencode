//! Navigation settings (Tabs or the Sidebar list)
//! (`packages/app/src/shell/navigation/{contract,seed}.ts`, `settings/model.tsx`, `opencode#67793`).

use serde_json::{Value, json};

use crate::prefs::named_enum;
use crate::row_layout::RowLayout;

/// Status grouping and second-line details are still in preview.
pub fn preview_options() -> bool {
    let channel = crate::build_channel();
    matches!(channel, "local" | "dev") || channel.starts_with("pr-")
}

named_enum! {
    NavMode {
        Tabs => "tabs", "navigation.setting.mode.tabs",
        Sessions => "sessions", "rune.navigation.mode.sidebar",
    } default Tabs
}

named_enum! {
    TabPosition {
        Top => "top", "navigation.setting.tabPosition.top",
        Side => "side", "navigation.setting.tabPosition.side",
    } default Top
}

named_enum! {
    /// Persisted `groupBy`; legacy `"manual"` maps to `None` (`settings/model.tsx:416`).
    GroupBy {
        None => "none", "navigation.setting.groupBy.none",
        Status => "status", "navigation.setting.groupBy.status",
        Project => "project", "navigation.setting.groupBy.project",
        Server => "server", "navigation.setting.groupBy.server",
        Date => "date", "navigation.setting.groupBy.date",
    } default None
}

impl GroupBy {
    pub fn choices() -> &'static [Self] {
        if preview_options() { &[Self::None, Self::Project, Self::Status] } else { &[Self::None, Self::Project] }
    }

    pub fn effective(self) -> Self {
        if Self::choices().contains(&self) { self } else { Self::None }
    }
}

named_enum! {
    RowDetails {
        Compact => "compact", "navigation.setting.rowDetails.compact",
        Detailed => "detailed", "navigation.setting.rowDetails.detailed",
        Custom => "custom", "navigation.setting.rowDetails.custom",
    } default Compact
}

named_enum! {
    RowAction {
        Archive => "archive", "navigation.rowAction.archive",
        Pin => "pin", "navigation.rowAction.pin",
        MarkRead => "markRead", "navigation.rowAction.markRead",
        HideUntilReply => "hideUntilReply", "navigation.rowAction.hideUntilReply",
    } optional
}

/// Menu id of the row-action picker's `None` choice: clears every hover action.
pub const ROW_ACTION_NONE: &str = "none";

/// Applies one pick from the row-action menu: `None` clears every action, a known action toggles
/// it, and an unknown id leaves the list unchanged.
pub fn pick_row_action(list: &[RowAction], picked: &str) -> Option<Vec<RowAction>> {
    if picked == ROW_ACTION_NONE {
        return Some(Vec::new());
    }
    let action = RowAction::parse(picked)?;
    let on = !list.contains(&action);
    Some(toggle_row_action(list, action, on))
}

/// Normalizes row actions to canonical `ROW_ACTIONS` order, deduplicated (`settings/model.tsx:420`).
pub fn normalize_row_actions(actions: &[RowAction]) -> Vec<RowAction> {
    RowAction::ALL.into_iter().filter(|a| actions.contains(a)).collect()
}

/// Toggles `action` in `list`, preserving canonical `ROW_ACTIONS` order (`row-actions.tsx:8-14`).
pub fn toggle_row_action(list: &[RowAction], action: RowAction, on: bool) -> Vec<RowAction> {
    if list.contains(&action) == on {
        return list.to_vec();
    }
    if !on {
        return list.iter().copied().filter(|&a| a != action).collect();
    }
    RowAction::ALL.into_iter().filter(|&a| a == action || list.contains(&a)).collect()
}

named_enum! {
    AutoArchive {
        Never => "never", "navigation.setting.autoArchive.never",
        Days7 => "7", "navigation.setting.autoArchive.7",
        Days30 => "30", "navigation.setting.autoArchive.30",
    } default Never
}

/// Persisted under `settings.v3` -> `navigation` (`NavigationSettings`, `model.ts:81-109`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavigationSettings {
    pub mode: NavMode,
    pub tab_position: TabPosition,
    pub group_by: GroupBy,
    pub row_details: RowDetails,
    pub row_layout: Option<RowLayout>,
    /// Each row's second line names its project.
    pub show_project: bool,
    /// Each row's second line names its server, once more than one is connected.
    pub show_server: bool,
    pub row_actions: Vec<RowAction>,
    /// Subagents, archived sessions and the running shelf are always off: the menu no longer
    /// offers them, so saved values are ignored.
    pub subagents: bool,
    pub archived: bool,
    pub running_at_bottom: bool,
    pub auto_archive: AutoArchive,
}

/// Desktop defaults to Top tabs (`Tabs` + `Top`), matching `TabLayout::Horizontal`, so
/// brand-new users and users switching from Sidebar to Tabs land on top tabs unless they
/// explicitly choose `Side` or `Sessions`.
impl Default for NavigationSettings {
    fn default() -> Self {
        Self {
            mode: NavMode::Tabs,
            tab_position: TabPosition::Top,
            group_by: GroupBy::None,
            row_details: RowDetails::Compact,
            row_layout: None,
            show_project: false,
            show_server: false,
            row_actions: vec![RowAction::Pin],
            subagents: false,
            archived: false,
            running_at_bottom: false,
            auto_archive: AutoArchive::Never,
        }
    }
}

impl NavigationSettings {
    /// Rows are always compact for now; the project and server second line replaces the
    /// Detailed and Custom layouts.
    pub fn shown_layout(&self) -> Option<RowLayout> {
        None
    }

    #[allow(dead_code)]
    fn legacy_layout(&self) -> Option<RowLayout> {
        match self.row_details {
            RowDetails::Compact => None,
            RowDetails::Detailed => Some(RowLayout::default()),
            RowDetails::Custom => Some(self.row_layout.clone().unwrap_or_else(RowLayout::default_custom)),
        }
    }

    pub fn to_json(&self) -> Value {
        let actions: Vec<&str> = normalize_row_actions(&self.row_actions).into_iter().map(RowAction::name).collect();
        let mut obj = json!({
            "mode": self.mode.name(),
            "tabPosition": self.tab_position.name(),
            "groupBy": self.group_by.name(),
            "rowDetails": self.row_details.name(),
            "showProject": self.show_project,
            "showServer": self.show_server,
            "rowActions": actions,
            "subagents": self.subagents,
            "archived": self.archived,
            "runningAtBottom": self.running_at_bottom,
            "autoArchive": self.auto_archive.name(),
        });
        if let Some(layout) = &self.row_layout {
            obj["rowLayout"] = layout.to_json();
        }
        obj
    }

    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        // Pre-#71934 builds persisted `enabled: false` alongside opt-in defaults
        // (`mode: "sessions"`, `tabPosition: "side"`); treat those as unopted-in defaults.
        if !v.is_object() || v["enabled"].as_bool() == Some(false) {
            return d;
        }
        let actions = v["rowActions"]
            .as_array()
            .map(|a| normalize_row_actions(&a.iter().filter_map(|x| RowAction::parse(x.as_str()?)).collect::<Vec<_>>()))
            .unwrap_or(d.row_actions);
        Self {
            mode: NavMode::parse(v["mode"].as_str()),
            tab_position: TabPosition::parse(v["tabPosition"].as_str()),
            group_by: GroupBy::parse(v["groupBy"].as_str()),
            row_details: RowDetails::parse(v["rowDetails"].as_str()),
            show_project: preview_options() && v["showProject"].as_bool().unwrap_or(d.show_project),
            show_server: preview_options() && v["showServer"].as_bool().unwrap_or(d.show_server),
            row_layout: RowLayout::from_json(&v["rowLayout"]),
            row_actions: actions,
            subagents: false,
            archived: false,
            running_at_bottom: false,
            auto_archive: AutoArchive::parse(v["autoArchive"].as_str()),
        }
    }
}
