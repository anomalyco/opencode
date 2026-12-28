//! Contribution specs and the records nested in them.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![allow(unused_imports)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::*;
use crate::{ColorSpec, impl_record};

/// A command's slash form in the composer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CommandSlash {
    /// The name after the slash, such as `open` for `/open`.
    pub name: String,
    /// Other names that run the same slash command, such as `/side` for `/btw`.
    #[serde(default, deserialize_with = "crate::lenient::opt_seq")]
    pub aliases: Option<Vec<String>>,
    /// The text after the name goes to `run`.
    pub arguments: Option<bool>,
    /// Lists the entry right after the slash entry with this name.
    pub after: Option<String>,
}
impl_record!(CommandSlash, ["name", "aliases", "arguments", "after"], [], []);

/// A command in the palette, with an optional keybind and slash command. Published as `<plugin>.<id>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CommandSpec {
    /// Its id within the plugin.
    pub id: String,
    /// The palette label.
    pub title: String,
    /// The palette's second line.
    pub description: Option<String>,
    /// More words the palette matches, separated by spaces.
    pub keywords: Option<String>,
    /// The palette category.
    pub group: Option<String>,
    /// Palette order, ascending. Commands without an order are listed after ordered commands.
    pub order: Option<i64>,
    /// The Settings › Shortcuts section. Defaults to `general`.
    pub section: Option<CommandSection>,
    /// The default keybind, such as `"mod+shift+t"`.
    pub bind: Option<String>,
    /// The id of the command whose keybind this one shares, such as `"tab.close"`: Settings > Shortcuts lists that one and leaves this one out, unless the user has bound this one itself (Desktop's `follows`).
    pub follows: Option<String>,
    /// Also offers it as a slash command.
    pub slash: Option<CommandSlash>,
    /// Keeps it out of the palette. The keybind still works. A function makes it reactive: the host calls it as it lists commands, and again only once something it read changes. Keep it cheap and synchronous.
    pub hidden: Option<bool>,
    /// Also lists it under Suggested.
    pub suggested: Option<bool>,
    /// Lists it when the palette opens without a query.
    pub featured: Option<bool>,
    /// False takes it out of the palette and the slash list and turns its keybind off, and `Commands.Run` declines it. Defaults to true. A function makes it reactive, as Desktop's command accessor is: the host calls it as it lists commands or matches a key, and again only once something it read changes (`Layout.Narrow`, the routed session, a store value). Keep it cheap and synchronous.
    pub enabled: Option<bool>,
    /// The keybind also fires while a text field has focus.
    pub editable: Option<bool>,
    /// Offered only while a session is open.
    pub requires_session: Option<bool>,
}
impl_record!(CommandSpec, ["id", "title", "description", "keywords", "group", "order", "section", "bind", "follows", "slash", "hidden", "suggested", "featured", "enabled", "editable", "requiresSession"], ["hidden", "enabled", "run"], []);

/// What Recently closed lists for a panel's closed tab.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ClosedTab {
    /// Its title, instead of the tab's.
    pub title: Option<String>,
    /// Its icon.
    pub icon: Option<String>,
    /// Muted text after its title, such as a page's host.
    pub detail: Option<String>,
    /// What `restore` gets back, such as a page's address.
    pub data: Option<String>,
}
impl_record!(ClosedTab, ["title", "icon", "detail", "data"], [], []);

/// A panel's view in a narrow window (below 768 points), where the side region folds into a Session / More switcher. Its render gets `placement` `"mobile"`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PanelMobileView {
    /// Its label in the switcher or the More drawer.
    pub title: String,
    /// Views list in ascending order.
    pub order: f64,
    /// Where it is offered: a switcher tab, a More row that replaces the conversation, or a More row that opens in the drawer.
    pub kind: PanelMobileKind,
    /// Its icon in the More drawer.
    pub icon: Option<String>,
    /// Once shown, it stays mounted while another view shows. Defaults to false: it mounts each time it is shown.
    pub cached: Option<bool>,
}
impl_record!(PanelMobileView, ["title", "order", "kind", "icon", "cached"], [], []);

/// A panel: tabs in a session's side region.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PanelSpec {
    /// Its id within the plugin.
    pub id: String,
    /// Its tab and launcher title.
    pub title: String,
    /// The launcher card's second line.
    pub description: Option<String>,
    /// Its icon.
    pub icon: Option<String>,
    /// Launcher order, ascending.
    pub order: Option<i64>,
    /// Asks for the wider session minimum while open.
    pub wide: Option<bool>,
    /// A width of its own for the side region, in points.
    pub width: Option<f64>,
    /// Its tabs are not restored.
    pub transient: Option<bool>,
    /// Offered in the + menu and the New tab view. Defaults to true.
    pub launcher: Option<bool>,
    /// Its tab sits at the front of the strip.
    pub first: Option<bool>,
    /// Its tab is selected when the selected tab closes.
    pub fallback: Option<bool>,
    /// Its view in a narrow window: a switcher tab or a More drawer row. Without one, a narrow window doesn't offer it.
    pub mobile: Option<PanelMobileView>,
    /// False withdraws the panel: no tab, launcher or narrow view. Defaults to true. A function offers it per session, as Desktop's panel accessor does (`session.project` for Session details): the host calls it with the routed session as it lists panels, and again only once something it read changes. Keep it cheap and synchronous.
    pub enabled: Option<bool>,
    /// The pane a new tab opens in beside none of the plugin's others. Defaults to `side`.
    pub pane: Option<PanelPane>,
    /// What Recently closed lists for its closed tab.
    pub closed: Option<ClosedTab>,
}
impl_record!(PanelSpec, ["id", "title", "description", "icon", "order", "wide", "width", "transient", "launcher", "first", "fallback", "mobile", "enabled", "pane", "closed"], ["enabled", "isWide", "tabTitle", "list", "render", "label", "onClose", "onFocus", "closedTab", "restore"], []);

/// A row in Settings › Plugins, under this plugin.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SettingSpec {
    /// Its search id.
    pub id: String,
    /// The row's title.
    pub title: String,
    /// A line under the title.
    pub description: Option<String>,
    /// More words settings search matches.
    pub keywords: Option<String>,
}
impl_record!(SettingSpec, ["id", "title", "description", "keywords"], ["render"], []);

/// A settings search entry, indexed without drawing the page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SettingEntry {
    /// The `ui.settingsRow` id search reveals.
    pub id: String,
    /// The title in search results.
    pub title: String,
    /// Its second line.
    pub description: Option<String>,
    /// More words search matches.
    pub keywords: Option<String>,
}
impl_record!(SettingEntry, ["id", "title", "description", "keywords"], [], []);

/// A settings page, or a section on a host page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SettingsPageSpec {
    /// The page's id, also for `Layout.OpenSettings`.
    pub id: String,
    /// Its navigation label.
    pub title: String,
    /// The line under the page's title. A section on a host page has none.
    pub description: Option<String>,
    /// Its navigation icon.
    pub icon: Option<String>,
    /// Adds a section to this host page instead of a page of its own.
    pub page: Option<HostSettingsPage>,
    /// Lists the page in the About group, such as release notes.
    pub about: Option<bool>,
    /// Search entries.
    #[serde(default, deserialize_with = "crate::lenient::opt_seq")]
    pub entries: Option<Vec<SettingEntry>>,
}
impl_record!(SettingsPageSpec, ["id", "title", "description", "icon", "page", "about", "entries"], ["render", "renderActions"], []);

/// An item of a host menu.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MenuItemSpec {
    /// The menu.
    pub menu: MenuName,
    /// Its id within the plugin.
    pub id: String,
    /// Its label.
    pub title: String,
    /// Ascending order.
    pub order: Option<i64>,
    /// `session.panel`: its icon.
    pub icon: Option<String>,
    /// `session.panel`: a published command id whose shortcut it shows.
    pub keybind: Option<String>,
    /// `session.panel`: muted detail in launcher lists.
    pub description: Option<String>,
    /// `session.panel`: + runs this item directly.
    pub primary: Option<bool>,
}
impl_record!(MenuItemSpec, ["menu", "id", "title", "order", "icon", "keybind", "description", "primary"], ["when", "opened", "detail", "enabled", "hover", "run"], []);

/// An item of the app menu bar.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MenubarItemSpec {
    /// The submenu.
    pub menu: MenubarMenu,
    /// Its id within the plugin.
    pub id: String,
    /// Its label.
    pub label: String,
    /// Ascending order.
    pub order: Option<i64>,
    /// Optional sibling item id placement hint within the submenu.
    pub after: Option<String>,
    /// Its accelerator, such as `"mod+,"`.
    pub bind: Option<String>,
    /// False shows it disabled. A function makes it dynamic: the host calls it when refreshing or opening the menu.
    pub enabled: Option<bool>,
}
impl_record!(MenubarItemSpec, ["menu", "id", "label", "order", "after", "bind", "enabled"], ["enabled", "run"], []);

/// Opens local links it matches. The matching handler with the highest priority wins.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct LinkHandlerSpec {
    /// Its id within the plugin.
    pub id: String,
    /// Higher wins. Defaults to 0.
    pub priority: Option<i64>,
}
impl_record!(LinkHandlerSpec, ["id", "priority"], ["match", "open", "exists"], []);

/// Custom `@` mention provider registered with `ctx.AddMentionProvider`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MentionProviderSpec {
    /// Provider id within the plugin.
    pub id: String,
    /// Human-readable provider label.
    pub label: String,
    /// Optional icon name.
    pub icon: Option<String>,
    /// Optional trigger prefix (e.g. `"pr:"`).
    pub prefix: Option<String>,
}
impl_record!(MentionProviderSpec, ["id", "label", "icon", "prefix"], ["query"], []);

/// A pill at the titlebar's end.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TitlebarItemSpec {
    /// Its id within the plugin.
    pub id: String,
    /// When true, keep this item in the top titlebar even in Side-Tabs layout instead of moving it to the sidebar footer.
    pub always_in_titlebar: Option<bool>,
}
impl_record!(TitlebarItemSpec, ["id", "alwaysInTitlebar"], ["show", "run"], []);

/// A pill in the row above a session's composer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ComposerPillSpec {
    /// Its id within the plugin.
    pub id: String,
    /// Ascending order among plugin pills.
    pub order: Option<i64>,
}
impl_record!(ComposerPillSpec, ["id", "order"], ["show", "renderMenu", "run"], []);

/// Renders the fenced code blocks of some languages as your own UI.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CodeBlockSpec {
    /// Its id within the plugin.
    pub id: String,
    /// The languages it renders. The host resolves no aliases.
    #[serde(deserialize_with = "crate::lenient::seq")]
    pub languages: Vec<String>,
}
impl_record!(CodeBlockSpec, ["id", "languages"], ["render"], []);

/// A button beside a code block's Copy button.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CodeBlockActionSpec {
    /// Its id within the plugin.
    pub id: String,
    /// The languages whose blocks show it.
    #[serde(deserialize_with = "crate::lenient::seq")]
    pub languages: Vec<String>,
    /// Its icon.
    pub icon: String,
    /// Its accessible name and tooltip.
    pub title: String,
    /// Ascending order, before Copy.
    pub order: Option<i64>,
}
impl_record!(CodeBlockActionSpec, ["id", "languages", "icon", "title", "order"], ["run"], []);

/// Content for one of the shell's slots.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SlotSpec {
    /// Its id within the plugin.
    pub id: String,
    /// The slot.
    pub at: SlotName,
    /// Ascending order.
    pub order: Option<i64>,
}
impl_record!(SlotSpec, ["id", "at", "order"], ["render"], []);

/// The seed colors a theme variant generates its scales from, as `#RRGGBB` strings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ThemeSeeds {
    /// The gray scale's base.
    pub neutral: String,
    /// The brand and accent color.
    pub primary: String,
    /// Success states.
    pub success: String,
    /// Warning states.
    pub warning: String,
    /// Error states.
    pub error: String,
    /// Informational states.
    pub info: String,
    /// Links and interactive elements.
    pub interactive: String,
    /// Added lines.
    pub diff_add: String,
    /// Deleted lines.
    pub diff_delete: String,
}
impl_record!(ThemeSeeds, ["neutral", "primary", "success", "warning", "error", "info", "interactive", "diffAdd", "diffDelete"], [], []);

/// Direct v2 palette colors for a theme variant, as `#RRGGBB` or `#RRGGBBAA` strings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ThemePalette {
    /// Base neutral surface color.
    pub neutral: String,
    /// Primary foreground text and icon ink.
    pub ink: String,
    /// Primary brand and accent color.
    pub primary: String,
    /// Success status color.
    pub success: String,
    /// Warning status color.
    pub warning: String,
    /// Error and danger status color.
    pub error: String,
    /// Informational status color.
    pub info: String,
    /// Optional accent override.
    pub accent: Option<String>,
    /// Optional interactive/link ink override.
    pub interactive: Option<String>,
    /// Optional diff addition color.
    pub diff_add: Option<String>,
    /// Optional diff deletion color.
    pub diff_delete: Option<String>,
}
impl_record!(ThemePalette, ["neutral", "ink", "primary", "success", "warning", "error", "info", "accent", "interactive", "diffAdd", "diffDelete"], [], []);

/// One color scheme of a theme.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ThemeVariant {
    /// The seed colors.
    pub seeds: Option<ThemeSeeds>,
    /// Direct palette colors (alternative or complement to `seeds`).
    pub palette: Option<ThemePalette>,
    /// Exact values for single tokens of the app's theme file format.
    pub overrides: Option<BTreeMap<String, String>>,
    /// Exact values for v2 theme tokens.
    pub v2_overrides: Option<BTreeMap<String, String>>,
}
impl_record!(ThemeVariant, ["seeds", "palette", "overrides", "v2Overrides"], [], []);

/// A color theme, listed in Settings › Appearance as `<plugin>:<id>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ThemeSpec {
    /// Its id within the plugin.
    pub id: String,
    /// The name the theme list shows.
    pub name: String,
    /// The light scheme.
    pub light: ThemeVariant,
    /// The dark scheme.
    pub dark: ThemeVariant,
}
impl_record!(ThemeSpec, ["id", "name", "light", "dark"], [], []);

/// Shows files with some extensions in the file panel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FileViewerSpec {
    /// Its id within the plugin.
    pub id: String,
    /// Its name, such as `"Word document"`.
    pub title: String,
    /// The extensions it shows, without the dot.
    #[serde(deserialize_with = "crate::lenient::seq")]
    pub extensions: Vec<String>,
}
impl_record!(FileViewerSpec, ["id", "title", "extensions"], ["render"], []);

/// A source of servers, such as SSH hosts or WSL distributions. Add it in the app half to list entries, and in each window half to draw them: the host runs a window half's `row`, `cover`, `connect`, `reconnect` and `remove`, else the app half's.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ServerSourceSpec {
    /// Its id within the plugin.
    pub id: String,
    /// Its name in Settings › Servers.
    pub title: String,
    /// Ascending order among sources.
    pub order: Option<i64>,
}
impl_record!(ServerSourceSpec, ["id", "title", "order"], ["row", "cover", "connect", "reconnect", "remove"], []);

/// A modal dialog, opened with `Dialog.Open`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DialogSpec {
    /// Its id within the plugin.
    pub id: String,
    /// Its heading and accessible name.
    pub title: Option<String>,
    /// Its size preset.
    pub size: Option<DialogSize>,
    /// Which modal overlay layer the dialog draws in (`"standard"` beneath elevated recovery/server dialogs, or `"elevated"` above them). Defaults to `"elevated"`.
    pub layer: Option<DialogLayer>,
    /// Corner radius in points. Defaults to 6 for `normal` dialogs and 12 for `tall`, `large` and `x-large`.
    pub radius: Option<f64>,
    /// Hides the scroll bar when a `normal` dialog's content overflows, as Desktop's `dialog-content` does. Defaults to false.
    pub hide_scrollbar: Option<bool>,
}
impl_record!(DialogSpec, ["id", "title", "size", "layer", "radius", "hideScrollbar"], ["render", "onDismiss"], []);

/// Popover content, opened with `Popover.Open` or `ui.flyoutRow`. The host owns placement, focus and dismissal.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PopoverSpec {
    /// Its id within the plugin.
    pub id: String,
    /// Its heading and accessible name.
    pub title: Option<String>,
    /// Its width in points.
    pub width: Option<f64>,
}
impl_record!(PopoverSpec, ["id", "title", "width"], ["render"], []);

/// A tool on the app's client MCP server, named `<plugin>_<name>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct McpToolSpec {
    /// Its name within the plugin.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
    /// Its arguments' JSON Schema.
    pub input_schema: BTreeMap<String, Value>,
}
impl_record!(McpToolSpec, ["name", "description", "inputSchema"], ["call"], []);

/// A floating or auxiliary Rune window contributed with `ctx.AddWindow`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WindowSpec {
    /// Window id within the plugin.
    pub id: String,
    /// Initial window title and accessible name.
    pub title: String,
    /// Initial logical content width in points.
    pub width: f64,
    /// Initial logical content height in points.
    pub height: f64,
    /// Minimum logical content width in points.
    pub min_width: Option<f64>,
    /// Minimum logical content height in points.
    pub min_height: Option<f64>,
    /// Whether the user can resize the window. Defaults to `true`.
    pub resizable: Option<bool>,
    /// Keep the window above normal windows. Defaults to `false`.
    pub always_on_top: Option<bool>,
    /// Borderless window without OS titlebar chrome. Defaults to `false`.
    pub frameless: Option<bool>,
    /// Transparent window background for HUDs and floating islands. Defaults to `false`.
    pub transparent: Option<bool>,
    /// Passes pointer events through the window to windows underneath (passive HUD overlays). Defaults to `false`.
    pub click_through: Option<bool>,
}
impl_record!(WindowSpec, ["id", "title", "width", "height", "minWidth", "minHeight", "resizable", "alwaysOnTop", "frameless", "transparent", "clickThrough"], ["render", "onClose"], []);
