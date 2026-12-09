//! New navigation experiment contract, persisted settings, and first-enable seeding
//! (`packages/app/src/shell/navigation/{contract,seed}.ts`, `settings/model.tsx`, `opencode#67793`).

use opencode_i18n::t;
use serde_json::{Value, json};

use crate::prefs::{Navigation, Organize, TabGrouping};
use crate::row_layout::RowLayout;
use crate::types::TabLayout;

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
}

impl GroupBy {
    pub const ALL: [Self; 4] = [Self::None, Self::Status, Self::Project, Self::Server];

    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Status => "status",
            Self::Project => "project",
            Self::Server => "server",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => t!("navigation.setting.groupBy.none"),
            Self::Status => t!("navigation.setting.groupBy.status"),
            Self::Project => t!("navigation.setting.groupBy.project"),
            Self::Server => t!("navigation.setting.groupBy.server"),
        }
    }

    /// Group by choices to offer: Server only once there are two servers (`groupBysFor`, `opencode#69103`).
    pub fn for_servers(servers: usize) -> Vec<Self> {
        if servers > 1 {
            Self::ALL.to_vec()
        } else {
            vec![Self::None, Self::Status, Self::Project]
        }
    }

    /// Grouping the list uses: Server with one server reads as None, while the saved choice returns
    /// once a second server appears (`effectiveGroupBy`, `opencode#69103`).
    pub fn effective(self, servers: usize) -> Self {
        if self == Self::Server && servers < 2 { Self::None } else { self }
    }

    /// Parses persisted `groupBy`; legacy `"manual"` maps to `None` (`settings/model.tsx:416`).
    pub fn parse(v: Option<&str>) -> Self {
        match v {
            Some("status") => Self::Status,
            Some("project") => Self::Project,
            Some("server") => Self::Server,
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
    pub const ALL: [Self; 3] = [Self::Compact, Self::Detailed, Self::Custom];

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

/// The days a Custom window can reach back, and its default (`SHOW_DAYS`, `opencode#69404`).
pub const SHOW_DAYS_MIN: u16 = 1;
pub const SHOW_DAYS_MAX: u16 = 365;
pub const SHOW_DAYS_DEFAULT: u16 = 14;

pub fn clamp_show_days(days: i64) -> u16 {
    days.clamp(i64::from(SHOW_DAYS_MIN), i64::from(SHOW_DAYS_MAX)) as u16
}

fn parse_show_days(v: &Value) -> u16 {
    if let Some(n) = v.as_i64() {
        return clamp_show_days(n);
    }
    if let Some(f) = v.as_f64().filter(|x| x.is_finite()) {
        return clamp_show_days(f.round() as i64);
    }
    SHOW_DAYS_DEFAULT
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShowWindow {
    Day,
    #[default]
    Week,
    Month,
    All,
    Custom,
}

impl ShowWindow {
    pub const ALL: [Self; 5] = [Self::Day, Self::Week, Self::Month, Self::All, Self::Custom];

    pub fn name(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::All => "all",
            Self::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Day => t!("navigation.setting.show.day"),
            Self::Week => t!("navigation.setting.show.week"),
            Self::Month => t!("navigation.setting.show.month"),
            Self::All => t!("navigation.setting.show.all"),
            Self::Custom => t!("navigation.setting.show.custom"),
        }
    }

    /// Label shown in the List options menu: names Custom as `Last N days` (`view-menu.tsx`).
    pub fn menu_label(self, show_days: u16) -> String {
        if self == Self::Custom {
            t!("navigation.setting.show.days", count = show_days)
        } else {
            self.label().to_owned()
        }
    }

    /// Parses persisted `show`; legacy count values (`"5"`, `"10"`, `"30"`) read as `Week`.
    pub fn parse(v: Option<&str>) -> Self {
        match v {
            Some("day") => Self::Day,
            Some("week") => Self::Week,
            Some("month") => Self::Month,
            Some("all") => Self::All,
            Some("custom") => Self::Custom,
            _ => Self::Week,
        }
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

    pub fn label(self) -> &'static str {
        match self {
            Self::Archive => t!("navigation.rowAction.archive"),
            Self::Pin => t!("navigation.rowAction.pin"),
            Self::MarkRead => t!("navigation.rowAction.markRead"),
            Self::HideUntilReply => t!("navigation.rowAction.hideUntilReply"),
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoArchive {
    #[default]
    Never,
    Days7,
    Days30,
}

impl AutoArchive {
    pub const ALL: [Self; 3] = [Self::Never, Self::Days7, Self::Days30];

    pub fn name(self) -> &'static str {
        match self { Self::Never => "never", Self::Days7 => "7", Self::Days30 => "30" }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Never => t!("navigation.setting.autoArchive.never"),
            Self::Days7 => t!("navigation.setting.autoArchive.7"),
            Self::Days30 => t!("navigation.setting.autoArchive.30"),
        }
    }

    pub fn parse(v: Option<&str>) -> Self {
        match v { Some("7") => Self::Days7, Some("30") => Self::Days30, _ => Self::Never }
    }
}

/// Persisted under `settings.v3` -> `navigation` (`NavigationSettings`, `model.ts:81-109`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavigationSettings {
    pub enabled: bool,
    pub seeded: bool,
    pub mode: NavMode,
    pub tab_position: TabPosition,
    pub group_by: GroupBy,
    pub row_details: RowDetails,
    pub row_layout: Option<RowLayout>,
    pub show: ShowWindow,
    pub show_days: u16,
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
            row_layout: None,
            show: ShowWindow::Week,
            show_days: SHOW_DAYS_DEFAULT,
            row_actions: vec![RowAction::Archive],
            subagents: false,
            archived: false,
            running_at_bottom: false,
            auto_archive: AutoArchive::Never,
        }
    }
}

impl NavigationSettings {
    pub fn shown_layout(&self) -> Option<RowLayout> {
        match self.row_details {
            RowDetails::Compact => None,
            RowDetails::Detailed => Some(RowLayout::default()),
            RowDetails::Custom => Some(self.row_layout.clone().unwrap_or_else(RowLayout::default_custom)),
        }
    }

    pub fn to_json(&self) -> Value {
        let actions: Vec<&str> = normalize_row_actions(&self.row_actions).into_iter().map(RowAction::name).collect();
        let mut obj = json!({
            "enabled": self.enabled,
            "seeded": self.seeded,
            "mode": self.mode.name(),
            "tabPosition": self.tab_position.name(),
            "groupBy": self.group_by.name(),
            "rowDetails": self.row_details.name(),
            "show": self.show.name(),
            "showDays": self.show_days,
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
            row_layout: RowLayout::from_json(&v["rowLayout"]),
            show: ShowWindow::parse(v["show"].as_str()),
            show_days: parse_show_days(&v["showDays"]),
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
            next.show = ShowWindow::Week;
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
                next.show = ShowWindow::Week;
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
