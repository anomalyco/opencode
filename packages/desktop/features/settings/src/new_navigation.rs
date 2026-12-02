//! New navigation experiment contract, persisted settings, and first-enable seeding
//! (`packages/app/src/shell/navigation/{contract,seed}.ts`, `settings/model.tsx`, `opencode#67793`).

use opencode_i18n::t;
use serde_json::{Value, json};

use crate::prefs::{Navigation, Organize, TabGrouping};
use crate::types::TabLayout;

/// Maximum number of inline row action buttons (`MAX_ROW_ACTIONS = 2`).
pub const MAX_ROW_ACTIONS: usize = 2;

/// Whether this build offers the New navigation experiment (local, dev, and PR verification builds,
/// matching `question_composer_available` in `prefs.rs` and `newNavigationAvailable` in `settings/model.tsx`).
pub fn available() -> bool {
    let channel = crate::build_channel();
    matches!(channel, "local" | "dev") || channel.starts_with("pr-")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NavMode {
    #[default]
    Tabs,
    Sessions,
}

impl NavMode {
    pub const ALL: [Self; 2] = [Self::Tabs, Self::Sessions];

    pub fn name(self) -> &'static str {
        match self { Self::Tabs => "tabs", Self::Sessions => "sessions" }
    }

    pub fn label(self) -> &'static str {
        match self { Self::Tabs => t!("navigation.setting.mode.tabs"), Self::Sessions => t!("navigation.setting.mode.sessions") }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v { Some("sessions") => Self::Sessions, _ => Self::Tabs }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabPosition {
    Top,
    #[default]
    Side,
}

impl TabPosition {
    pub const ALL: [Self; 2] = [Self::Top, Self::Side];

    pub fn name(self) -> &'static str {
        match self { Self::Top => "top", Self::Side => "side" }
    }

    pub fn label(self) -> &'static str {
        match self { Self::Top => t!("navigation.setting.tabPosition.top"), Self::Side => t!("navigation.setting.tabPosition.side") }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v { Some("top") => Self::Top, _ => Self::Side }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroupBy {
    #[default]
    None,
    Status,
    Project,
    Server,
    Manual,
}

impl GroupBy {
    pub const ALL: [Self; 5] = [Self::None, Self::Status, Self::Project, Self::Server, Self::Manual];

    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Status => "status",
            Self::Project => "project",
            Self::Server => "server",
            Self::Manual => "manual",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => t!("navigation.setting.groupBy.none"),
            Self::Status => t!("navigation.setting.groupBy.status"),
            Self::Project => t!("navigation.setting.groupBy.project"),
            Self::Server => t!("navigation.setting.groupBy.server"),
            Self::Manual => t!("navigation.setting.groupBy.manual"),
        }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v {
            Some("status") => Self::Status,
            Some("project") => Self::Project,
            Some("server") => Self::Server,
            Some("manual") => Self::Manual,
            _ => Self::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowDetails {
    #[default]
    Compact,
    Detailed,
    Custom,
}

impl RowDetails {
    pub const CHOICES: [Self; 2] = [Self::Compact, Self::Detailed];

    pub fn name(self) -> &'static str {
        match self { Self::Compact => "compact", Self::Detailed => "detailed", Self::Custom => "custom" }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => t!("navigation.setting.rowDetails.compact"),
            Self::Detailed => t!("navigation.setting.rowDetails.detailed"),
            Self::Custom => t!("navigation.setting.rowDetails.custom"),
        }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v { Some("detailed") => Self::Detailed, Some("custom") => Self::Custom, _ => Self::Compact }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShowCount {
    N10,
    #[default]
    N30,
    Week,
    All,
}

impl ShowCount {
    pub fn name(self) -> &'static str {
        match self { Self::N10 => "10", Self::N30 => "30", Self::Week => "week", Self::All => "all" }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v { Some("10") => Self::N10, Some("week") => Self::Week, Some("all") => Self::All, _ => Self::N30 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowsPerGroup {
    N3,
    #[default]
    N5,
    N10,
    All,
}

impl RowsPerGroup {
    pub fn name(self) -> &'static str {
        match self { Self::N3 => "3", Self::N5 => "5", Self::N10 => "10", Self::All => "all" }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v { Some("3") => Self::N3, Some("10") => Self::N10, Some("all") => Self::All, _ => Self::N5 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowAction {
    Archive,
    Pin,
    MarkRead,
    HideUntilReply,
}

impl RowAction {
    pub const ALL: [Self; 4] = [Self::Archive, Self::Pin, Self::MarkRead, Self::HideUntilReply];

    pub fn name(self) -> &'static str {
        match self {
            Self::Archive => "archive",
            Self::Pin => "pin",
            Self::MarkRead => "markRead",
            Self::HideUntilReply => "hideUntilReply",
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v {
            "archive" => Some(Self::Archive),
            "pin" => Some(Self::Pin),
            "markRead" => Some(Self::MarkRead),
            "hideUntilReply" => Some(Self::HideUntilReply),
            _ => None,
        }
    }
}

/// Normalizes row actions to canonical `ROW_ACTIONS` order, deduplicated and capped at `MAX_ROW_ACTIONS`.
pub fn normalize_row_actions(actions: &[RowAction]) -> Vec<RowAction> {
    RowAction::ALL
        .into_iter()
        .filter(|a| actions.contains(a))
        .take(MAX_ROW_ACTIONS)
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoArchive {
    #[default]
    Never,
    Days7,
    Days30,
}

impl AutoArchive {
    pub fn name(self) -> &'static str {
        match self { Self::Never => "never", Self::Days7 => "7", Self::Days30 => "30" }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v { Some("7") => Self::Days7, Some("30") => Self::Days30, _ => Self::Never }
    }
}

/// Persisted under `settings.v3` -> `navigation` (`NavigationSettings`, `contract.ts:87-109`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavigationSettings {
    pub enabled: bool,
    pub seeded: bool,
    pub mode: NavMode,
    pub tab_position: TabPosition,
    pub group_by: GroupBy,
    pub row_details: RowDetails,
    pub show: ShowCount,
    pub rows_per_group: RowsPerGroup,
    pub row_actions: Vec<RowAction>,
    pub subagents: bool,
    pub archived: bool,
    pub running_at_bottom: bool,
    pub auto_archive: AutoArchive,
}

impl Default for NavigationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            seeded: false,
            mode: NavMode::Tabs,
            tab_position: TabPosition::Side,
            group_by: GroupBy::None,
            row_details: RowDetails::Compact,
            show: ShowCount::N30,
            rows_per_group: RowsPerGroup::N5,
            row_actions: vec![RowAction::Archive],
            subagents: false,
            archived: false,
            running_at_bottom: false,
            auto_archive: AutoArchive::Never,
        }
    }
}

impl NavigationSettings {
    pub fn to_json(&self) -> Value {
        let actions: Vec<&str> = normalize_row_actions(&self.row_actions).into_iter().map(RowAction::name).collect();
        json!({
            "enabled": self.enabled,
            "seeded": self.seeded,
            "mode": self.mode.name(),
            "tabPosition": self.tab_position.name(),
            "groupBy": self.group_by.name(),
            "rowDetails": self.row_details.name(),
            "show": self.show.name(),
            "rowsPerGroup": self.rows_per_group.name(),
            "rowActions": actions,
            "subagents": self.subagents,
            "archived": self.archived,
            "runningAtBottom": self.running_at_bottom,
            "autoArchive": self.auto_archive.name(),
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        if !v.is_object() {
            return d;
        }
        let actions = v["rowActions"]
            .as_array()
            .map(|a| normalize_row_actions(&a.iter().filter_map(|x| RowAction::parse(x.as_str()?)).collect::<Vec<_>>()))
            .unwrap_or(d.row_actions);
        Self {
            enabled: v["enabled"].as_bool().unwrap_or(d.enabled),
            seeded: v["seeded"].as_bool().unwrap_or(d.seeded),
            mode: NavMode::parse(v["mode"].as_str()),
            tab_position: TabPosition::parse(v["tabPosition"].as_str()),
            group_by: GroupBy::parse(v["groupBy"].as_str()),
            row_details: RowDetails::parse(v["rowDetails"].as_str()),
            show: ShowCount::parse(v["show"].as_str()),
            rows_per_group: RowsPerGroup::parse(v["rowsPerGroup"].as_str()),
            row_actions: actions,
            subagents: v["subagents"].as_bool().unwrap_or(d.subagents),
            archived: v["archived"].as_bool().unwrap_or(d.archived),
            running_at_bottom: v["runningAtBottom"].as_bool().unwrap_or(d.running_at_bottom),
            auto_archive: AutoArchive::parse(v["autoArchive"].as_str()),
        }
    }
}

/// First-enable seeding from legacy sidebar settings (`seedNavigation`, `seed.ts:1-42`).
pub fn seed(
    tab_layout: TabLayout,
    sidebar_organize: Organize,
    prototype_navigation: Navigation,
    prototype_grouping: TabGrouping,
    current: &NavigationSettings,
) -> NavigationSettings {
    let mut next = current.clone();
    next.enabled = true;
    next.seeded = true;
    if sidebar_organize.effective() == Organize::Consolidated {
        if prototype_navigation == Navigation::Tabs {
            next.mode = NavMode::Tabs;
            next.tab_position = if tab_layout == TabLayout::Horizontal { TabPosition::Top } else { TabPosition::Side };
        } else {
            next.mode = NavMode::Sessions;
            next.group_by = match prototype_grouping {
                TabGrouping::None => GroupBy::None,
                TabGrouping::Project => GroupBy::Project,
                TabGrouping::Server => GroupBy::Server,
            };
            next.show = ShowCount::Week;
        }
        return next;
    }
    match tab_layout {
        TabLayout::Horizontal => {
            next.mode = NavMode::Tabs;
            next.tab_position = TabPosition::Top;
        }
        TabLayout::Inbox => {
            next.mode = NavMode::Sessions;
            next.group_by = GroupBy::Status;
            next.row_details = RowDetails::Detailed;
            next.archived = true;
            next.running_at_bottom = true;
            next.row_actions = vec![RowAction::Archive];
        }
        TabLayout::Vertical => match sidebar_organize.effective() {
            Organize::Recent => {
                next.mode = NavMode::Sessions;
                next.group_by = GroupBy::None;
                next.show = ShowCount::Week;
                next.row_actions = Vec::new();
            }
            Organize::Customize => {
                next.mode = NavMode::Sessions;
                next.group_by = GroupBy::Project;
            }
            Organize::List | Organize::Projects | Organize::Consolidated => {
                next.mode = NavMode::Tabs;
                next.tab_position = TabPosition::Side;
            }
        },
    }
    next
}
