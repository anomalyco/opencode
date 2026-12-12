import { Show, type Component } from "solid-js"
import { Switch } from "@opencode/ui/switch"
import { Select } from "@opencode/ui/select"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { SettingsList } from "@/settings/list"
import { useSettings } from "@/settings/model"
import { SettingsRow } from "@/settings/row"
import { Schema } from "effect"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { EMPTY_NAVIGATION_GROUPS, type SeedInput } from "@/shell/navigation/model"
import { NavigationGroupsSchema } from "@/shell/navigation/groups"
import { migratePins, migrateTabGroups } from "@/shell/navigation/migrate"
import { seedNavigation } from "@/shell/navigation/seed"
import { firstEnable } from "./first-enable"
import { createMcpAppsController } from "./mcp-apps"
import { EMPTY_PINS, PinsStateSchema } from "@/shell/tabs/pins"
import { useTabs } from "@/shell/tabs/tabs"
import { DEFAULT_TAB_GROUPS_STATE, TabGroupsStateSchema } from "@/shell/titlebar/tab-groups"
import { createCustomizedSubagents } from "@/shell/titlebar/sidebar-customized"
import "@/settings/settings.css"

export const experimentalSettingsAvailable = true

const RecentPinsSchema = Persistence.struct({ pins: Persistence.array(Schema.String) })

/**
 * The first enable's store moves: this window's manual tab groups, the pin folders and Recent's pins into
 * `navigation.groups` and `navigation.pins`. The folders stay; the Consolidated prototype still reads them.
 */
function createNavigationMigration() {
  const tabs = useTabs()

  const [tabGroups, , , tabGroupsReady] = persisted(
    Persist.window("tabs.groups"),
    TabGroupsStateSchema,
    DEFAULT_TAB_GROUPS_STATE,
  )

  const [recent, , , recentReady] = persisted(Persist.global("sidebar.recent"), RecentPinsSchema, { pins: [] })

  const [pins, setPins, , pinsReady] = persisted(
    { ...Persist.global("navigation.pins"), sync: true },
    PinsStateSchema,
    EMPTY_PINS,
  )

  const [groups, setGroups, , groupsReady] = persisted(
    { ...Persist.global("navigation.groups"), sync: true },
    NavigationGroupsSchema,
    EMPTY_NAVIGATION_GROUPS,
  )

  return {
    /** Writing before a store has loaded would replace what it holds, so `run` only after all of these are ready. */
    stores: [tabs.ready, tabGroupsReady, recentReady, pinsReady, groupsReady],
    run: () => {
      const currentPins = { items: pins.items, collapsed: pins.collapsed }

      const currentGroups = { groups: groups.groups, membership: groups.membership, order: groups.order }

      const moved = migratePins(recent.pins, currentPins, migrateTabGroups(tabGroups, tabs.store, currentGroups))

      if (moved.pins !== currentPins) setPins(moved.pins)

      if (moved.groups !== currentGroups) setGroups(moved.groups)
    },
  }
}

export const SettingsExperimental: Component = () => {
  const language = useLanguage()
  const settings = useSettings()
  const platform = usePlatform()
  const mcpApps = createMcpAppsController()

  const customizedSubagents = createCustomizedSubagents()

  const migration = createNavigationMigration()

  // The first enable migrates, then seeds from the current layout, read before the switch hides it. Once seeded it
  // never runs again.
  const setNewNavigation = (enabled: boolean) => {
    if (!enabled || settings.navigation.get().seeded) return settings.navigation.set({ enabled })

    const layout = {
      tabLayout: settings.appearance.tabLayout(),
      sidebarOrganize: settings.general.sidebarOrganize(),
      tabGroups: settings.general.tabGroups(),
      prototypeNavigation: settings.appearance.navigation(),
      prototypeGrouping: settings.appearance.tabGrouping(),
      customizeSubagents: customizedSubagents(),
    } satisfies Omit<SeedInput, "current">

    void firstEnable({
      stores: migration.stores,
      enable: () => settings.navigation.set({ enabled: true }),
      pending: () => settings.navigation.get().enabled && !settings.navigation.get().seeded,
      migrate: migration.run,
      seed: () => settings.navigation.set(seedNavigation({ ...layout, current: settings.navigation.get() })),
    })
  }

  return (
    <>
      <div class="settings-tab-header">
        <div class="settings-tab-header-row">
          <div class="flex flex-col gap-1">
            <h2 class="settings-tab-title">{language.t("settings.tab.experimental")}</h2>
            <span class="text-11-regular text-v2-text-text-muted">
              {language.t("settings.experimental.description")}
            </span>
          </div>
        </div>
      </div>

      <div class="settings-tab-body">
        <div class="settings-section">
          <SettingsList>
            <Show when={settings.general.newNavigationAvailable}>
              <SettingsRow
                title={language.t("navigation.experiment.title")}
                description={language.t("navigation.experiment.description")}
              >
                <div data-action="settings-new-navigation">
                  <Switch checked={settings.general.newNavigation()} onChange={setNewNavigation} hideLabel>
                    {language.t("navigation.experiment.title")}
                  </Switch>
                </div>
              </SettingsRow>
            </Show>
            <Show when={!settings.general.newNavigation()}>
              <SettingsRow
                title={language.t("settings.experimental.row.tabGroups.title")}
                description={language.t("settings.experimental.row.tabGroups.description")}
              >
                <div data-action="settings-tab-groups">
                  <Switch
                    checked={settings.general.tabGroups()}
                    onChange={(checked) => settings.general.setTabGroups(checked)}
                    hideLabel
                  >
                    {language.t("settings.experimental.row.tabGroups.title")}
                  </Switch>
                </div>
              </SettingsRow>
              <SettingsRow
                title={language.t("settings.experimental.row.sidebarOrganize.title")}
                description={language.t("settings.experimental.row.sidebarOrganize.description")}
              >
                <Select
                  data-action="settings-sidebar-organize"
                  options={settings.general.sidebarOrganizeOptions}
                  current={settings.general.sidebarOrganize()}
                  label={(mode) => language.t(`settings.experimental.sidebarOrganize.${mode}`)}
                  onSelect={(mode) => mode && settings.general.setSidebarOrganize(mode)}
                  placement="bottom-end"
                  gutter={6}
                />
              </SettingsRow>
            </Show>
            <SettingsRow
              title={language.t("settings.experimental.row.modelPresets.title")}
              description={language.t("settings.experimental.row.modelPresets.description")}
            >
              <div data-action="settings-model-presets">
                <Switch
                  checked={settings.general.modelPresets() !== "off"}
                  onChange={(checked) => settings.general.setModelPresets(checked ? "group" : "off")}
                  hideLabel
                >
                  {language.t("settings.experimental.row.modelPresets.title")}
                </Switch>
              </div>
            </SettingsRow>
            <SettingsRow
              title={language.t("settings.experimental.row.newTimeline.title")}
              description={language.t("settings.experimental.row.newTimeline.description")}
              nested="parent"
            >
              <div data-action="settings-new-timeline">
                <Switch
                  checked={settings.general.newTimeline()}
                  onChange={(checked) => settings.general.setNewTimeline(checked)}
                  hideLabel
                >
                  {language.t("settings.experimental.row.newTimeline.title")}
                </Switch>
              </div>
            </SettingsRow>
            <SettingsRow
              title={language.t("settings.experimental.row.newCodeModeTimeline.title")}
              description={language.t("settings.experimental.row.newCodeModeTimeline.description")}
              nested="child"
              disabled={!settings.general.newTimeline()}
            >
              <div data-action="settings-new-code-mode-timeline">
                <Switch
                  checked={settings.general.newTimeline() && settings.general.newCodeModeTimeline()}
                  disabled={!settings.general.newTimeline()}
                  onChange={(checked) => settings.general.setNewCodeModeTimeline(checked)}
                  hideLabel
                >
                  {language.t("settings.experimental.row.newCodeModeTimeline.title")}
                </Switch>
              </div>
            </SettingsRow>
            <SettingsRow
              title={language.t("settings.experimental.row.sessionHistory.title")}
              description={language.t("settings.experimental.row.sessionHistory.description")}
            >
              <div data-action="settings-session-history">
                <Switch
                  checked={settings.general.sessionHistory()}
                  onChange={(checked) => settings.general.setSessionHistory(checked)}
                  hideLabel
                >
                  {language.t("settings.experimental.row.sessionHistory.title")}
                </Switch>
              </div>
            </SettingsRow>
            <SettingsRow
              title={language.t("settings.experimental.row.transcriptMedia.title")}
              description={language.t("settings.experimental.row.transcriptMedia.description")}
            >
              <div data-action="settings-transcript-media">
                <Switch
                  checked={settings.general.transcriptMedia()}
                  onChange={(checked) => settings.general.setTranscriptMedia(checked)}
                  hideLabel
                >
                  {language.t("settings.experimental.row.transcriptMedia.title")}
                </Switch>
              </div>
            </SettingsRow>
            <SettingsRow
              title={language.t("settings.experimental.row.questionComposer.title")}
              description={language.t("settings.experimental.row.questionComposer.description")}
            >
              <div data-action="settings-question-composer">
                <Switch
                  checked={settings.general.questionComposer()}
                  onChange={(checked) => settings.general.setQuestionComposer(checked)}
                  hideLabel
                >
                  {language.t("settings.experimental.row.questionComposer.title")}
                </Switch>
              </div>
            </SettingsRow>
            <Show when={platform.platform === "desktop" && mcpApps.available()}>
              <SettingsRow
                title={language.t("settings.experimental.row.mcpApps.title")}
                description={language.t("settings.experimental.row.mcpApps.description")}
              >
                <div data-action="settings-mcp-apps">
                  <Switch checked={mcpApps.enabled()} onChange={mcpApps.set} hideLabel>
                    {language.t("settings.experimental.row.mcpApps.title")}
                  </Switch>
                </div>
              </SettingsRow>
            </Show>
            <SettingsRow
              title={language.t("settings.experimental.row.modelRoles.title")}
              description={language.t("settings.experimental.row.modelRoles.description")}
            >
              <div data-action="settings-model-roles">
                <Switch
                  checked={settings.general.modelRoles()}
                  onChange={(checked) => settings.general.setModelRoles(checked)}
                  hideLabel
                >
                  {language.t("settings.experimental.row.modelRoles.title")}
                </Switch>
              </div>
            </SettingsRow>
          </SettingsList>
        </div>
      </div>
    </>
  )
}
