import { Component, Show, createEffect, createMemo } from "solid-js"
import { createMediaQuery } from "@solid-primitives/media"
import { Select } from "@opencode/ui/select"
import { Switch } from "@opencode/ui/switch"
import { Icon } from "@opencode/ui/icon"
import { TimelineDetailControl } from "@/settings/timeline-detail"
import type { DesktopCloseChoice } from "@/desktop-close"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { usePlatform } from "@/runtime/platform/platform"
import { ExternalLink } from "@/runtime/platform/external-link"
import { PluginSettingsSections } from "@/runtime/plugin/settings-page-view"
import {
  type BackgroundActivity,
  type FollowUpBehavior,
  type QuestionSubmitKey,
  type TimelineWidth,
  type WorkspaceDefaultDestination,
  useSettings,
} from "@/settings/model"
import { formatKeybind } from "@/shell/commands/command"
import { SettingsList } from "@/settings/list"
import { SettingsRow } from "@/settings/row"
import { createShellOptions } from "./behavior"
import { createOptimisticSetting, type ShellSettingsController } from "./controllers"
import { NavigationSettingsSection } from "@/shell/navigation/settings-page"
import { InterfaceModeSetting } from "./interface-mode"
import "@/settings/settings.css"

const AutoApprovePermissionsSetting: Component = () => {
  const language = useLanguage()
  const settings = useSettings()

  return (
    <SettingsRow
      title={language.t("command.permissions.autoaccept.enable")}
      description={language.t("settings.permissions.autoAccept.default.description")}
    >
      <div data-action="settings-auto-accept-permissions">
        <Switch
          checked={settings.permissions.autoApproveDefault()}
          onChange={(checked) => settings.permissions.setAutoApproveDefault(checked)}
        />
      </div>
    </SettingsRow>
  )
}

const WorkspaceDestinationSetting: Component = () => {
  const language = useLanguage()
  const settings = useSettings()

  const options = createMemo((): { value: WorkspaceDefaultDestination; label: string }[] => [
    { value: "last-used", label: language.t("settings.workspaces.default.lastUsed") },
    { value: "local", label: language.t("settings.workspaces.default.local") },
    { value: "new", label: language.t("settings.workspaces.default.new") },
  ])

  return (
    <SettingsRow
      title={language.t("settings.workspaces.default.title")}
      description={language.t("settings.workspaces.default.description")}
    >
      <Select
        data-action="settings-workspace-destination"
        options={options()}
        current={options().find((option) => option.value === settings.workspaces.defaultDestination())}
        value={(option) => option.value}
        label={(option) => option.label}
        placement="bottom-end"
        gutter={6}
        onSelect={(option) => option && settings.workspaces.setDefaultDestination(option.value)}
      />
    </SettingsRow>
  )
}

const CloseActionSetting: Component = () => {
  const language = useLanguage()
  const platform = usePlatform()

  const options = createMemo((): { value: DesktopCloseChoice; label: string }[] => [
    { value: "ask", label: language.t("settings.general.row.closeAction.ask") },
    { value: "hide", label: language.t("settings.general.row.closeAction.hide") },
    { value: "quit", label: language.t("settings.general.row.closeAction.quit") },
  ])

  const defaultChoice: DesktopCloseChoice = "quit"

  const closeAction = createOptimisticSetting({
    source: () => ("getCloseAction" in platform ? platform : undefined),
    initial: defaultChoice,
    initialMeta: undefined,
    load: async (source) => ({ value: (await source.getCloseAction?.()) ?? defaultChoice, meta: undefined }),
    write: (choice, source) => source.setCloseAction?.(choice),
  })

  return (
    <SettingsRow
      title={language.t("settings.general.row.closeAction.title")}
      description={language.t("settings.general.row.closeAction.description")}
    >
      <Select
        data-action="settings-close-action"
        options={options()}
        current={options().find((option) => option.value === closeAction.value())}
        value={(option) => option.value}
        label={(option) => option.label}
        placement="bottom-end"
        gutter={6}
        onSelect={(option) => option && closeAction.select(option.value)}
      />
    </SettingsRow>
  )
}

export const ShellSetting: Component<{ controller: ShellSettingsController }> = (props) => {
  const language = useLanguage()

  const options = createMemo(() =>
    createShellOptions({
      shells: props.controller.shells(),
      current: props.controller.current(),
    }),
  )

  return (
    <SettingsRow
      title={language.t("settings.general.row.shell.title")}
      description={language.t("settings.general.row.shell.description")}
    >
      <Select
        data-action="settings-shell"
        options={options()}
        current={options().find((option) => option.value === props.controller.current()) ?? options()[0]}
        placement="bottom-end"
        gutter={6}
        value={(option) => option.id}
        label={(option) => {
          if (option.id === "auto") return language.t("settings.general.row.shell.autoDefault")

          if (!option.terminalOnly) return option.name

          return `${option.name} (${language.t("settings.general.row.shell.terminalOnly")})`
        }}
        onSelect={(option) => option && props.controller.select(option.value)}
      />
    </SettingsRow>
  )
}

const FollowUpBehaviorSetting: Component = () => {
  const language = useLanguage()
  const settings = useSettings()

  const options = createMemo((): { value: FollowUpBehavior; label: string }[] => [
    { value: "queue", label: language.t("settings.general.row.followUpBehavior.queue") },
    { value: "steer", label: language.t("settings.general.row.followUpBehavior.steer") },
  ])

  return (
    <SettingsRow
      title={language.t("settings.general.row.followUpBehavior.title")}
      description={language.t("settings.general.row.followUpBehavior.description", {
        keybind: formatKeybind("mod+enter", language.t),
      })}
    >
      <Select
        data-action="settings-follow-up-behavior"
        options={options()}
        current={options().find((option) => option.value === settings.general.followUpBehavior())}
        value={(option) => option.value}
        label={(option) => option.label}
        placement="bottom-end"
        gutter={6}
        onSelect={(option) => option && settings.general.setFollowUpBehavior(option.value)}
      />
    </SettingsRow>
  )
}

const QuestionSubmitKeySetting: Component = () => {
  const language = useLanguage()
  const settings = useSettings()

  const options = createMemo((): { value: QuestionSubmitKey; label: string }[] => [
    { value: "enter", label: formatKeybind("enter", language.t) },
    { value: "mod+enter", label: formatKeybind("mod+enter", language.t) },
  ])

  return (
    <SettingsRow
      title={language.t("settings.general.row.questionSubmitKey.title")}
      description={language.t("settings.general.row.questionSubmitKey.description", {
        keybind: formatKeybind(settings.general.questionSubmitKey() === "enter" ? "shift+enter" : "enter", language.t),
      })}
    >
      <Select
        data-action="settings-question-submit-key"
        options={options()}
        current={options().find((option) => option.value === settings.general.questionSubmitKey())}
        value={(option) => option.value}
        label={(option) => option.label}
        placement="bottom-end"
        gutter={6}
        onSelect={(option) => option && settings.general.setQuestionSubmitKey(option.value)}
      />
    </SettingsRow>
  )
}

const BackgroundActivitySetting = () => {
  const language = useLanguage()
  const settings = useSettings()

  const options = createMemo((): { value: BackgroundActivity; label: string }[] => [
    { value: "off", label: language.t("settings.timeline.row.backgroundActivity.off") },
    { value: "left", label: language.t("settings.timeline.row.backgroundActivity.left") },
    { value: "center", label: language.t("settings.timeline.row.backgroundActivity.center") },
    { value: "right", label: language.t("settings.timeline.row.backgroundActivity.right") },
  ])

  return (
    <SettingsRow
      title={language.t("settings.timeline.row.backgroundActivity.title")}
      description={language.t("settings.timeline.row.backgroundActivity.description")}
    >
      <Select
        data-action="settings-background-activity"
        aria-label={language.t("settings.timeline.row.backgroundActivity.title")}
        options={options()}
        current={options().find((option) => option.value === settings.general.backgroundActivity())}
        value={(option) => option.value}
        label={(option) => option.label}
        placement="bottom-end"
        gutter={6}
        onSelect={(option) => option && settings.general.setBackgroundActivity(option.value)}
      />
    </SettingsRow>
  )
}

const TimelineWidthSetting = () => {
  const language = useLanguage()
  const settings = useSettings()

  const options = createMemo((): { value: TimelineWidth; label: string }[] => [
    { value: "focused", label: language.t("settings.timeline.row.width.focused") },
    { value: "comfortable", label: language.t("settings.timeline.row.width.comfortable") },
    { value: "wide", label: language.t("settings.timeline.row.width.wide") },
  ])

  return (
    <SettingsRow
      title={language.t("settings.timeline.row.width.title")}
      description={language.t("settings.timeline.row.width.description")}
    >
      <Select
        data-action="settings-timeline-width"
        aria-label={language.t("settings.timeline.row.width.title")}
        options={options()}
        current={options().find((option) => option.value === settings.general.timelineWidth())}
        value={(option) => option.value}
        label={(option) => option.label}
        placement="bottom-end"
        gutter={6}
        onSelect={(option) => option && settings.general.setTimelineWidth(option.value)}
      />
    </SettingsRow>
  )
}

const LanguageSetting = () => {
  const language = useLanguage()

  const options = createMemo(() =>
    language.locales.map((locale) => ({
      value: locale,
      label: language.label(locale),
    })),
  )

  return (
    <SettingsRow
      title={language.t("settings.general.row.language.title")}
      description={language.t("settings.general.row.language.description")}
    >
      <Select
        data-action="settings-language"
        options={options()}
        placement="bottom-end"
        gutter={6}
        current={options().find((option) => option.value === language.locale())}
        value={(option) => option.value}
        label={(option) => option.label}
        onSelect={(option) => option && language.setLocale(option.value)}
      />
    </SettingsRow>
  )
}

export const SettingsGeneral: Component = () => {
  const language = useLanguage()
  const platform = usePlatform()
  const settings = useSettings()
  const servers = useServers()
  const global = useGlobal()
  const mobile = createMediaQuery("(max-width: 767px)")
  const desktop = createMemo(() => platform.platform === "desktop")
  const linux = createMemo(() => platform.platform === "desktop" && platform.os === "linux")

  const closeTrayContext = createMemo(() => {
    const conn = servers.visible.find((item) => servers.current(item)) ?? servers.visible[0]

    return conn ? global.serverCtx(ServerConnection.key(conn)) : undefined
  })

  // Settings can be the first route, so nothing else has synced the Location whose flags gate this row.
  createEffect(() => {
    const context = closeTrayContext()

    if (context) void context.data.location.sync()
  })

  const closeTrayEnabled = () => closeTrayContext()?.data.location.flag("desktop_close_tray") === true

  const pinchZoom = createOptimisticSetting({
    source: () => (desktop() && "getPinchZoomEnabled" in platform) || undefined,
    initial: false,
    initialMeta: undefined,
    load: async () => ({ value: (await platform.getPinchZoomEnabled?.()) ?? false, meta: undefined }),
    write: (checked) => platform.setPinchZoomEnabled?.(checked),
  })

  const spellcheck = createOptimisticSetting({
    source: () => (desktop() && "getSpellcheckEnabled" in platform) || undefined,
    initial: true,
    initialMeta: undefined,
    load: async () => ({ value: (await platform.getSpellcheckEnabled?.()) ?? true, meta: undefined }),
    write: (checked) => platform.setSpellcheckEnabled?.(checked),
  })

  const smoothScrolling = createOptimisticSetting({
    source: () => (linux() && "getSmoothScrollingEnabled" in platform) || undefined,
    initial: true,
    initialMeta: undefined,
    load: async () => ({ value: (await platform.getSmoothScrollingEnabled?.()) ?? true, meta: undefined }),
    write: (checked) => platform.setSmoothScrollingEnabled?.(checked),
  })

  const keepServiceRunning = createOptimisticSetting({
    source: () => (desktop() && "getKeepServiceRunning" in platform) || undefined,
    initial: true,
    initialMeta: undefined,
    load: async () => ({ value: (await platform.getKeepServiceRunning?.()) ?? true, meta: undefined }),
    write: (checked) => platform.setKeepServiceRunning?.(checked),
  })

  const GeneralSection = () => (
    <div class="settings-section">
      <h3 class="settings-section-title">{language.t("settings.general.section.general")}</h3>
      <SettingsList>
        <Show when={!settings.general.newNavigation()}>
          <InterfaceModeSetting />
        </Show>
        <LanguageSetting />

        <WorkspaceDestinationSetting />
        <AutoApprovePermissionsSetting />

        <SettingsRow
          title={language.t("settings.general.row.showCustomAgents.title")}
          description={language.t("settings.general.row.showCustomAgents.description")}
        >
          <div data-action="settings-show-custom-agents">
            <Switch
              checked={settings.general.showCustomAgents()}
              onChange={(checked) => settings.general.setShowCustomAgents(checked)}
            />
          </div>
        </SettingsRow>

        <FollowUpBehaviorSetting />

        <SettingsRow
          title={language.t("settings.general.row.sharedSidePanel.title")}
          description={language.t("settings.general.row.sharedSidePanel.description")}
        >
          <div data-action="settings-shared-side-panel">
            <Switch
              checked={settings.general.sharedSidePanel()}
              onChange={(checked) => settings.general.setSharedSidePanel(checked)}
            />
          </div>
        </SettingsRow>

        <Show when={!settings.general.questionComposer()}>
          <QuestionSubmitKeySetting />
        </Show>

        <Show when={desktop() && platform.os !== "macos" && closeTrayEnabled()}>
          <CloseActionSetting />
        </Show>

        <Show when={desktop()}>
          <SettingsRow
            title={language.t("settings.general.row.pinchZoom.title")}
            description={language.t("settings.general.row.pinchZoom.description")}
          >
            <div data-action="settings-pinch-zoom">
              <Switch checked={pinchZoom.value()} onChange={pinchZoom.select} />
            </div>
          </SettingsRow>
          <SettingsRow
            title={language.t("settings.general.row.spellcheck.title")}
            description={language.t("settings.general.row.spellcheck.description")}
          >
            <div data-action="settings-spellcheck">
              <Switch checked={spellcheck.value()} onChange={spellcheck.select} />
            </div>
          </SettingsRow>
          <SettingsRow
            title={language.t("settings.general.row.keepServiceRunning.title")}
            description={language.t("settings.general.row.keepServiceRunning.description")}
          >
            <div data-action="settings-keep-service-running">
              <Switch checked={keepServiceRunning.value()} onChange={keepServiceRunning.select} />
            </div>
          </SettingsRow>
        </Show>

        <Show when={linux()}>
          <SettingsRow
            title={language.t("settings.general.row.smoothScrolling.title")}
            description={language.t("settings.general.row.smoothScrolling.description")}
          >
            <div data-action="settings-smooth-scrolling">
              <Switch checked={smoothScrolling.value()} onChange={smoothScrolling.select} />
            </div>
          </SettingsRow>
        </Show>

        <PluginSettingsSections page="general" section="general" />

        <Show when={mobile()}>
          <SettingsRow
            title={language.t("settings.general.row.mobileTitlebarBottom.title")}
            description={language.t("settings.general.row.mobileTitlebarBottom.description")}
          >
            <div data-action="settings-mobile-titlebar-bottom">
              <Switch
                checked={settings.general.mobileTitlebarPosition() === "bottom"}
                onChange={(checked) => settings.general.setMobileTitlebarPosition(checked ? "bottom" : "top")}
              />
            </div>
          </SettingsRow>
        </Show>
      </SettingsList>
    </div>
  )

  return (
    <>
      <div class="settings-tab-header">
        <div class="settings-tab-header-row">
          <div class="flex flex-col gap-1">
            <h2 class="settings-tab-title">{language.t("settings.tab.preferences")}</h2>
            <span class="text-11-regular text-v2-text-text-muted">
              {language.t("settings.preferences.description")}
            </span>
          </div>
          <div class="settings-tab-header-actions">
            <ExternalLink
              data-action="settings-help-feedback"
              href="https://opencode.ai/desktop-feedback"
              class="inline-flex items-center gap-1.5 text-13-regular text-v2-text-text-muted no-underline hover:text-v2-text-text-base hover:underline"
            >
              {language.t("settings.helpFeedback")}
              <Icon name="arrow-up-right" size="small" />
            </ExternalLink>
          </div>
        </div>
      </div>
      <div class="settings-tab-body settings-tab-body--sectioned">
        <GeneralSection />

        <Show when={settings.general.newNavigation()}>
          <NavigationSettingsSection />
        </Show>

        <section class="settings-section" aria-label={language.t("settings.timeline.title")}>
          <h3 class="settings-section-title">{language.t("settings.timeline.title")}</h3>
          <SettingsList>
            <div class="border-b-[0.5px] border-v2-border-border-base py-5">
              <TimelineDetailControl
                value={settings.general.timelineDetail()}
                onChange={settings.general.setTimelineDetail}
              />
            </div>
            <TimelineWidthSetting />
            <BackgroundActivitySetting />
            <SettingsRow
              title={language.t("settings.timeline.row.foldUserMessages.title")}
              description={language.t("settings.timeline.row.foldUserMessages.description")}
            >
              <div data-action="settings-fold-user-messages">
                <Switch
                  checked={settings.general.foldUserMessages()}
                  onChange={(checked) => settings.general.setFoldUserMessages(checked)}
                  hideLabel
                >
                  {language.t("settings.timeline.row.foldUserMessages.title")}
                </Switch>
              </div>
            </SettingsRow>
            <SettingsRow
              title={language.t("settings.timeline.row.turnDiffs.title")}
              description={language.t("settings.timeline.row.turnDiffs.description")}
            >
              <div data-action="settings-show-turn-diffs">
                <Switch
                  checked={settings.general.showTurnDiffs()}
                  onChange={(checked) => settings.general.setShowTurnDiffs(checked)}
                />
              </div>
            </SettingsRow>
            <SettingsRow
              title={language.t("settings.timeline.row.wrapCodeBlocks.title")}
              description={language.t("settings.timeline.row.wrapCodeBlocks.description")}
            >
              <div data-action="settings-wrap-code-blocks">
                <Switch
                  checked={settings.general.wrapCodeBlocks()}
                  onChange={(checked) => settings.general.setWrapCodeBlocks(checked)}
                />
              </div>
            </SettingsRow>
          </SettingsList>
        </section>

        <PluginSettingsSections page="general" />
      </div>
    </>
  )
}
