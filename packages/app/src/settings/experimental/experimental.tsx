import { Component } from "solid-js"
import { Switch } from "@opencode/ui/switch"
import { Select } from "@opencode/ui/select"
import { useLanguage } from "@/runtime/i18n/language"
import { formatServerError } from "@/runtime/server/errors"
import { useGlobal } from "@/runtime/server/runtime"
import { SettingsList } from "@/settings/list"
import { useSettings } from "@/settings/model"
import { SettingsRow } from "@/settings/row"
import { useSettingsServers } from "@/settings/servers/inventory"
import { showToast } from "@/shell/notifications/toast"
import "@/settings/settings.css"

export const experimentalSettingsAvailable = true

export const SettingsExperimental: Component = () => {
  const language = useLanguage()
  const settings = useSettings()
  const global = useGlobal()
  const servers = useSettingsServers()

  const toggleEnvSecrets = (checked: boolean) => {
    const previous = settings.general.envSecrets()
    settings.general.setEnvSecrets(checked)

    const connected = servers().flatMap((entry) => {
      const ctx = global.serverCtx(entry.key)

      return ctx ? [ctx] : []
    })

    if (connected.length === 0) return

    void Promise.all(
      connected.map((ctx) => ctx.sdk.api.experimental.config.update({ experimental: { env_secrets: checked } })),
    ).then(
      () => undefined,
      (cause) => {
        settings.general.setEnvSecrets(previous)
        showToast({
          variant: "error",
          title: language.t("common.requestFailed"),
          description: formatServerError(cause, language.t),
        })
      },
    )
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
            <SettingsRow
              title={language.t("settings.experimental.row.newTimeline.title")}
              description={language.t("settings.experimental.row.newTimeline.description")}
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
              title={language.t("settings.experimental.row.newQuestionUI.title")}
              description={language.t("settings.experimental.row.newQuestionUI.description")}
            >
              <div data-action="settings-new-question-ui">
                <Switch
                  checked={settings.general.newQuestionUI()}
                  onChange={(checked) => settings.general.setNewQuestionUI(checked)}
                  hideLabel
                >
                  {language.t("settings.experimental.row.newQuestionUI.title")}
                </Switch>
              </div>
            </SettingsRow>
            <SettingsRow
              title={language.t("settings.experimental.row.envSecrets.title")}
              description={language.t("settings.experimental.row.envSecrets.description")}
            >
              <div data-action="settings-env-secrets">
                <Switch checked={settings.general.envSecrets()} onChange={toggleEnvSecrets} hideLabel>
                  {language.t("settings.experimental.row.envSecrets.title")}
                </Switch>
              </div>
            </SettingsRow>
          </SettingsList>
        </div>
      </div>
    </>
  )
}
