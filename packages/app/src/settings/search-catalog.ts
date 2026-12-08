import type { useLanguage } from "@/runtime/i18n/language"
import type { SettingsProjectTab, SettingsRootTab, SettingsServerTab } from "./surface"

type Label = Parameters<ReturnType<typeof useLanguage>["t"]>[0]

// Metadata only: search must not mount settings pages or fetch their catalogs.
type Entry<Tab> = {
  tab: Tab
  label: Label
  target?: string
  keywords?: string
  description?: Label
  section?: Label
  subtab?: "mcps" | "plugins" | "skills" | "lsps"
  available?: "desktop" | "linux" | "browser" | "mobile" | "classic-questions"
}

export const clientSettings: Entry<SettingsRootTab>[] = [
  { tab: "general", label: "settings.tab.preferences" },
  {
    tab: "general",
    label: "settings.helpFeedback",
    target: "settings-help-feedback",
    keywords: "support report issue",
  },
  { tab: "appearance", label: "settings.general.section.appearance" },
  { tab: "notifications", label: "settings.tab.notifications" },
  { tab: "shortcuts", label: "settings.shortcuts.title", keywords: "keybind keyboard hotkey" },
  { tab: "about", label: "settings.tab.about", keywords: "version license credits" },
  { tab: "experimental", label: "settings.tab.experimental", keywords: "experiments preview beta" },
  { tab: "general", label: "settings.general.row.language.title", target: "settings-language" },
  {
    tab: "general",
    label: "settings.general.row.interfaceMode.title",
    target: "settings-tab-layout",
    keywords: "top side tabs inbox sidebar mode layout vertical horizontal focus pro",
  },
  {
    tab: "general",
    label: "settings.general.row.sharedSidePanel.title",
    description: "settings.general.row.sharedSidePanel.description",
    target: "settings-shared-side-panel",
    section: "settings.general.section.general",
    keywords: "right side panel review sidebar persist keep open sessions switch",
  },
  {
    tab: "general",
    label: "settings.workspaces.default.title",
    target: "settings-workspace-destination",
    description: "settings.workspaces.default.description",
    keywords: "worktree workspace default destination",
  },
  {
    tab: "general",
    label: "command.permissions.autoaccept.enable",
    target: "settings-auto-accept-permissions",
    description: "settings.permissions.autoAccept.default.description",
    keywords: "permissions approve allow auto accept default",
  },
  {
    tab: "general",
    label: "settings.general.row.followUpBehavior.title",
    target: "settings-follow-up-behavior",
    keywords: "queue steer follow up",
  },
  {
    tab: "general",
    label: "settings.general.row.questionSubmitKey.title",
    target: "settings-question-submit-key",
    keywords: "question answer enter shift submit send keyboard newline multiline custom",
    available: "classic-questions",
  },
  {
    tab: "general",
    label: "settings.general.row.pinchZoom.title",
    target: "settings-pinch-zoom",
    available: "desktop",
  },
  {
    tab: "general",
    label: "settings.general.row.spellcheck.title",
    target: "settings-spellcheck",
    keywords: "spelling spell check dictionary",
    available: "desktop",
  },
  {
    tab: "general",
    label: "settings.general.row.smoothScrolling.title",
    target: "settings-smooth-scrolling",
    keywords: "scroll wheel mouse animation smooth",
    available: "linux",
  },
  {
    tab: "general",
    label: "settings.general.row.keepServiceRunning.title",
    target: "settings-keep-service-running",
    keywords: "background service server quit exit close tray stop",
    available: "desktop",
  },
  {
    tab: "general",
    label: "settings.general.row.mobileTitlebarBottom.title",
    target: "settings-mobile-titlebar-bottom",
    available: "mobile",
  },
  {
    tab: "general",
    label: "settings.timeline.detail",
    target: "settings-timeline-detail",
    section: "settings.timeline.title",
    keywords: "thinking reasoning tools timeline summary detailed",
  },
  {
    tab: "general",
    label: "settings.timeline.row.backgroundActivity.title",
    description: "settings.timeline.row.backgroundActivity.description",
    target: "settings-background-activity",
    section: "settings.timeline.title",
    keywords: "capsule panel subagent shell background activity position alignment hidden left center right",
  },
  {
    tab: "general",
    label: "settings.timeline.row.width.title",
    description: "settings.timeline.row.width.description",
    target: "settings-timeline-width",
    section: "settings.timeline.title",
    keywords: "column line length measure narrow focused comfortable wide readability",
  },
  {
    tab: "general",
    label: "settings.timeline.row.foldUserMessages.title",
    description: "settings.timeline.row.foldUserMessages.description",
    target: "settings-fold-user-messages",
    section: "settings.timeline.title",
    keywords: "fold collapse long messages prompts read more",
  },
  {
    tab: "general",
    label: "settings.timeline.row.turnDiffs.title",
    description: "settings.timeline.row.turnDiffs.description",
    target: "settings-show-turn-diffs",
    section: "settings.timeline.title",
  },
  {
    tab: "general",
    label: "settings.general.row.showCustomAgents.title",
    target: "settings-show-custom-agents",
    section: "settings.general.section.general",
  },
  {
    tab: "experimental",
    label: "settings.experimental.row.newTimeline.title",
    target: "settings-new-timeline",
    description: "settings.experimental.row.newTimeline.description",
    keywords: "new timeline redesign activity explored edited ran grouping status",
  },
  {
    tab: "experimental",
    label: "settings.experimental.row.newCodeModeTimeline.title",
    target: "settings-new-code-mode-timeline",
    description: "settings.experimental.row.newCodeModeTimeline.description",
    keywords: "new code mode timeline flatten execute scripts tools",
  },
  // Matches newNavigationAvailable in settings/model.tsx (local and dev builds, and any dev server); that module is
  // too heavy to import here.
  ...(import.meta.env?.VITE_OPENCODE_CHANNEL === "local" ||
  import.meta.env?.VITE_OPENCODE_CHANNEL === "dev" ||
  import.meta.env?.DEV
    ? [
        {
          tab: "experimental",
          label: "navigation.experiment.title",
          target: "settings-new-navigation",
          description: "navigation.experiment.description",
          keywords: "new navigation sidebar sessions list tabs inbox group status",
        } satisfies Entry<SettingsRootTab>,
        // New navigation's Sidebar section in General, rendered while the experiment is on.
        {
          tab: "general",
          label: "navigation.page.title",
          target: "settings-navigation-mode",
          description: "navigation.page.description",
          keywords: "new navigation sidebar sessions tabs",
        } satisfies Entry<SettingsRootTab>,
        {
          tab: "general",
          label: "navigation.setting.mode.title",
          target: "settings-navigation-mode",
          description: "navigation.setting.mode.description",
          section: "navigation.page.title",
          keywords: "tabs sessions list sidebar layout",
        } satisfies Entry<SettingsRootTab>,
        {
          tab: "general",
          label: "navigation.setting.tabPosition.title",
          target: "settings-navigation-tab-position",
          description: "navigation.setting.tabPosition.description",
          section: "navigation.page.title",
          keywords: "top side tabs vertical horizontal",
        } satisfies Entry<SettingsRootTab>,
        {
          tab: "general",
          label: "navigation.setting.groupBy.title",
          target: "settings-navigation-group-by",
          description: "navigation.setting.groupBy.description",
          section: "navigation.page.title",
          keywords: "group status project server manual sessions",
        } satisfies Entry<SettingsRootTab>,
        {
          tab: "general",
          label: "navigation.setting.rowDetails.title",
          target: "settings-navigation-row-details",
          description: "navigation.setting.rowDetails.description",
          section: "navigation.page.title",
          keywords: "compact detailed rows branch server project",
        } satisfies Entry<SettingsRootTab>,
      ]
    : []),
  {
    tab: "experimental",
    label: "settings.experimental.row.questionComposer.title",
    target: "settings-question-composer",
    description: "settings.experimental.row.questionComposer.description",
    keywords: "question answers keyboard dock composer custom answer",
  },
  {
    tab: "experimental",
    label: "settings.experimental.row.mcpApps.title",
    target: "settings-mcp-apps",
    description: "settings.experimental.row.mcpApps.description",
    keywords: "mcp apps interactive views ui tools widgets",
    available: "desktop",
  },
  {
    tab: "experimental",
    label: "settings.experimental.row.tabGroups.title",
    target: "settings-tab-groups",
    description: "settings.experimental.row.tabGroups.description",
    keywords: "tab groups server project colors drag organize search sessions",
  },
  {
    tab: "experimental",
    label: "settings.experimental.row.sidebarOrganize.title",
    target: "settings-sidebar-organize",
    description: "settings.experimental.row.sidebarOrganize.description",
    keywords: "vertical side tabs projects recents organize sidebar",
  },
  {
    tab: "appearance",
    label: "settings.general.row.colorScheme.title",
    target: "settings-color-scheme",
    keywords: "dark mode light mode system",
  },
  { tab: "appearance", label: "settings.general.row.theme.title", target: "settings-theme" },
  {
    tab: "appearance",
    label: "settings.general.row.uiFont.title",
    target: "settings-ui-font",
    keywords: "interface typeface",
  },
  {
    tab: "appearance",
    label: "settings.general.row.font.title",
    target: "settings-code-font",
    keywords: "code typeface",
  },
  {
    tab: "appearance",
    label: "settings.general.row.terminalFont.title",
    target: "settings-terminal-font",
    keywords: "terminal typeface",
  },
  {
    tab: "appearance",
    label: "settings.appearance.row.zoom.title",
    target: "settings-zoom",
    keywords: "scale size text font larger bigger accessibility",
    available: "desktop",
  },
  {
    tab: "appearance",
    label: "settings.appearance.row.reduceMotion.title",
    target: "settings-reduce-motion",
    keywords: "animation accessibility",
  },
  {
    tab: "notifications",
    label: "settings.general.notifications.agent.title",
    target: "settings-notifications-agent",
    section: "settings.general.section.notifications",
    description: "settings.general.notifications.agent.description",
    keywords: "desktop notifications agent",
  },
  {
    tab: "notifications",
    label: "settings.general.notifications.permissions.title",
    target: "settings-notifications-permissions",
    section: "settings.general.section.notifications",
    description: "settings.general.notifications.permissions.description",
    keywords: "desktop notifications permissions",
  },
  {
    tab: "notifications",
    label: "settings.general.notifications.questions.title",
    target: "settings-notifications-questions",
    section: "settings.general.section.notifications",
    description: "settings.general.notifications.questions.description",
    keywords: "desktop notifications questions mcp elicitation input",
  },
  {
    tab: "notifications",
    label: "settings.general.notifications.errors.title",
    target: "settings-notifications-errors",
    section: "settings.general.section.notifications",
    description: "settings.general.notifications.errors.description",
    keywords: "desktop notifications errors",
  },
  {
    tab: "notifications",
    label: "settings.general.sounds.agent.title",
    target: "settings-sounds-agent",
    section: "settings.general.section.sounds",
    description: "settings.general.sounds.agent.description",
    keywords: "sound audio agent",
  },
  {
    tab: "notifications",
    label: "settings.general.sounds.permissions.title",
    target: "settings-sounds-permissions",
    section: "settings.general.section.sounds",
    description: "settings.general.sounds.permissions.description",
    keywords: "sound audio permissions",
  },
  {
    tab: "notifications",
    label: "settings.general.sounds.questions.title",
    target: "settings-sounds-questions",
    section: "settings.general.section.sounds",
    description: "settings.general.sounds.questions.description",
    keywords: "sound audio questions mcp elicitation input",
  },
  {
    tab: "notifications",
    label: "settings.general.sounds.errors.title",
    target: "settings-sounds-errors",
    section: "settings.general.section.sounds",
    description: "settings.general.sounds.errors.description",
    keywords: "sound audio errors",
  },
  {
    tab: "notifications",
    label: "settings.general.sounds.interface.title",
    target: "settings-sounds-interface",
    section: "settings.general.section.sounds",
    description: "settings.general.sounds.interface.description",
    keywords: "sound audio interface effects wordmark logo",
  },
]

// Pages showing the selected server, and rows of its card on the Servers page.
export const serverSettings: Entry<SettingsServerTab | "servers">[] = [
  { tab: "projects", label: "settings.tab.projects" },
  { tab: "workspaces", label: "settings.tab.workspaces", keywords: "workspaces disk usage cleanup delete" },
  { tab: "providers", label: "settings.providers.title", keywords: "connect api key credentials" },
  { tab: "models", label: "settings.models.title", keywords: "model picker visibility" },
  {
    tab: "models",
    label: "settings.models.titleModel.title",
    target: "settings-title-model",
    description: "settings.models.titleModel.description",
    keywords: "title name thread regenerate ai model automatic small",
  },
  { tab: "extensions", label: "settings.tab.extensions" },
  {
    tab: "extensions",
    subtab: "mcps",
    label: "settings.extensions.tab.mcps",
    keywords: "model context protocol tools",
  },
  {
    tab: "extensions",
    subtab: "plugins",
    label: "settings.extensions.tab.plugins",
    keywords: "extension gui built-in",
  },
  { tab: "extensions", subtab: "skills", label: "settings.extensions.tab.skills" },
  {
    tab: "servers",
    label: "settings.general.row.shell.title",
    target: "settings-shell",
    description: "settings.general.row.shell.description",
    keywords: "bash zsh powershell",
  },
  {
    tab: "servers",
    label: "settings.server.row.compaction.title",
    target: "settings-compaction",
    description: "settings.server.row.compaction.description",
    keywords: "compact context window summary buffer tokens",
  },
]

export const projectSettings: Entry<SettingsProjectTab>[] = [
  { tab: "general", label: "project.settings.name.title", target: "settings-project-name", keywords: "rename" },
  { tab: "general", label: "dialog.project.edit.icon", target: "settings-project-icon" },
  { tab: "general", label: "dialog.project.edit.color", target: "settings-project-color" },
  {
    tab: "general",
    label: "command.permissions.autoaccept.enable",
    target: "settings-project-auto-accept-permissions",
    keywords: "permissions approve allow auto accept",
  },
  { tab: "workspaces", label: "settings.tab.workspaces", keywords: "workspaces disk usage cleanup delete" },
  { tab: "extensions", label: "settings.tab.extensions" },
  {
    tab: "extensions",
    subtab: "mcps",
    label: "settings.extensions.tab.mcps",
    keywords: "model context protocol tools",
  },
  { tab: "extensions", subtab: "plugins", label: "settings.extensions.tab.plugins" },
  { tab: "extensions", subtab: "skills", label: "settings.extensions.tab.skills" },
  { tab: "extensions", subtab: "lsps", label: "project.settings.extensions.tab.lsps", keywords: "language servers" },
]
