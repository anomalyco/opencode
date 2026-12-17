//! Navigation settings (Tabs or the Sidebar list) and the one-time seeding from the legacy sidebar
//! (`packages/app/src/shell/navigation/{contract,seed}.ts`, `settings/model.tsx`, `opencode#67793`).

use serde_json::{Value, json};

use crate::prefs::{Navigation, Organize, TabGrouping, named_enum};
use crate::row_layout::RowLayout;
use crate::types::TabLayout;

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
    } default Side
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
    /// Group by choices to offer: Server only once there are two servers (`groupBysFor`, `opencode#69103`).
    /// The Group by choices the sidebar offers: one list, or grouped by status.
    pub fn for_servers(_servers: usize) -> Vec<Self> {
        vec![Self::None, Self::Status]
    }

    /// Grouping the list uses: only Status groups; any other saved choice reads as None.
    pub fn effective(self, _servers: usize) -> Self {
        if self == Self::Status { Self::Status } else { Self::None }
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
    pub seeded: bool,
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
    pub subagents: bool,
    pub archived: bool,
    pub running_at_bottom: bool,
    pub auto_archive: AutoArchive,
}

/// Rune departs from official's defaults (`model.ts` Tabs, Archive) on purpose:
/// New navigation starts as the mobile apps' drawer (`opencode-mobile/ios/README.md` Sessions),
/// one list of every session newest first under the sessions you pinned, so pins and their order
/// read the same on desktop and phone.
impl Default for NavigationSettings {
    fn default() -> Self {
        Self {
            seeded: false,
            mode: NavMode::Sessions,
            tab_position: TabPosition::Side,
            group_by: GroupBy::None,
            row_details: RowDetails::Compact,
            row_layout: None,
            show_project: true,
            show_server: true,
            row_actions: vec![RowAction::Pin],
            subagents: false,
            archived: false,
            running_at_bottom: false,
            auto_archive: AutoArchive::Never,
        }
    }
}

impl NavigationSettings {
    /// The mobile drawer's list (see `Default`), keeping the row layout someone already edited.
    fn mobile(&self) -> Self {
        Self { seeded: self.seeded, row_layout: self.row_layout.clone(), ..Self::default() }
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
            "seeded": self.seeded,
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
        if !v.is_object() {
            return d;
        }
        let actions = v["rowActions"]
            .as_array()
            .map(|a| normalize_row_actions(&a.iter().filter_map(|x| RowAction::parse(x.as_str()?)).collect::<Vec<_>>()))
            .unwrap_or(d.row_actions);
        Self {
            seeded: v["seeded"].as_bool().unwrap_or(d.seeded),
            mode: NavMode::parse(v["mode"].as_str()),
            tab_position: TabPosition::parse(v["tabPosition"].as_str()),
            group_by: GroupBy::parse(v["groupBy"].as_str()),
            row_details: RowDetails::parse(v["rowDetails"].as_str()),
            show_project: v["showProject"].as_bool().unwrap_or(d.show_project),
            show_server: v["showServer"].as_bool().unwrap_or(d.show_server),
            row_layout: RowLayout::from_json(&v["rowLayout"]),
            row_actions: actions,
            subagents: v["subagents"].as_bool().unwrap_or(d.subagents),
            archived: v["archived"].as_bool().unwrap_or(d.archived),
            running_at_bottom: v["runningAtBottom"].as_bool().unwrap_or(d.running_at_bottom),
            auto_archive: AutoArchive::parse(v["autoArchive"].as_str()),
        }
    }
}

/// One-time seeding from legacy sidebar settings on the first launch without them
/// (`seedNavigation`, `seed.ts:1-42`).
///
/// Differs from official on purpose: everyone starts on the Sidebar list
/// (`NavigationSettings::mobile`), Desktop's default top tabs included, instead of official's
/// per-sidebar mix. Only someone who picked Consolidated's tabs, an experiment of its own, keeps
/// them; Settings › Layout › Tabs brings tabs back in one click.
pub fn seed(
    tab_layout: TabLayout,
    sidebar_organize: Organize,
    prototype_navigation: Navigation,
    _prototype_grouping: TabGrouping,
    current: &NavigationSettings,
) -> NavigationSettings {
    let mut next = current.clone();
    next.seeded = true;
    if sidebar_organize.effective() == Organize::Consolidated && prototype_navigation == Navigation::Tabs {
        next.mode = NavMode::Tabs;
        next.tab_position = if tab_layout == TabLayout::Horizontal { TabPosition::Top } else { TabPosition::Side };
        return next;
    }
    next.mobile()
}
