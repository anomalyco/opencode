import { For, Show, createUniqueId } from "solid-js"
import { Select } from "@opencode/ui/select"
import { useLanguage } from "@/runtime/i18n/language"
import { ModeCheck, ModeSketch } from "@/settings/general/interface-mode"
import { SettingsList } from "@/settings/list"
import { useSettings } from "@/settings/model"
import { SettingsRow } from "@/settings/row"
import "@/settings/settings.css"
import "@/settings/general/interface-mode.css"
import { GROUP_BYS, NAVIGATION_MODES, TAB_POSITIONS } from "./contract"

// Custom comes with the row layout editor (PR 2); a stored Custom shows as Detailed until then.
const ROW_DETAIL_CHOICES = ["compact", "detailed"] as const

/**
 * Settings → General → Sidebar while New navigation is on: Navigation, then Tab position (Tabs) or Group by and Row
 * details (Sessions). Tabs have no Group by: tab groups are made from a tab's menu.
 */
export function NavigationSettingsSection() {
  const language = useLanguage()

  const settings = useSettings()

  const navigation = () => settings.navigation.get()

  return (
    <section class="settings-section" aria-label={language.t("navigation.page.title")}>
      <h3 class="settings-section-title">{language.t("navigation.page.title")}</h3>
      <SettingsList>
        <NavigationModeRow />
        <Show when={navigation().mode === "tabs"}>
          <SettingsRow
            title={language.t("navigation.setting.tabPosition.title")}
            description={language.t("navigation.setting.tabPosition.description")}
          >
            <Select
              data-action="settings-navigation-tab-position"
              options={[...TAB_POSITIONS]}
              current={navigation().tabPosition}
              label={(value) => language.t(`navigation.setting.tabPosition.${value}`)}
              onSelect={(value) => value && settings.navigation.set({ tabPosition: value })}
              placement="bottom-end"
              gutter={6}
            />
          </SettingsRow>
        </Show>
        <Show when={navigation().mode === "sessions"}>
          <SettingsRow
            title={language.t("navigation.setting.groupBy.title")}
            description={language.t("navigation.setting.groupBy.description")}
          >
            <Select
              data-action="settings-navigation-group-by"
              options={[...GROUP_BYS]}
              current={navigation().groupBy}
              label={(value) => language.t(`navigation.setting.groupBy.${value}`)}
              onSelect={(value) => value && settings.navigation.set({ groupBy: value })}
              placement="bottom-end"
              gutter={6}
            />
          </SettingsRow>
          <SettingsRow
            title={language.t("navigation.setting.rowDetails.title")}
            description={language.t("navigation.setting.rowDetails.description")}
          >
            <Select
              data-action="settings-navigation-row-details"
              options={[...ROW_DETAIL_CHOICES]}
              current={navigation().rowDetails === "compact" ? "compact" : "detailed"}
              label={(value) => language.t(`navigation.setting.rowDetails.${value}`)}
              onSelect={(value) => {
                const next = ROW_DETAIL_CHOICES.find((item) => item === value)

                if (next) settings.navigation.set({ rowDetails: next })
              }}
              placement="bottom-end"
              gutter={6}
            />
          </SettingsRow>
        </Show>
      </SettingsList>
    </section>
  )
}

/** The production Navigation cards (Settings → General), with Sessions in place of List. */
function NavigationModeRow() {
  const language = useLanguage()

  const settings = useSettings()

  const id = createUniqueId()

  const mode = () => settings.navigation.get().mode

  return (
    <SettingsRow
      title={language.t("navigation.setting.mode.title")}
      description={<span class="[text-wrap:balance]">{language.t("navigation.setting.mode.description")}</span>}
      align="start"
    >
      <fieldset data-component="navigation-mode" data-action="settings-navigation-mode">
        <legend class="sr-only">{language.t("navigation.setting.mode.title")}</legend>
        <For each={NAVIGATION_MODES}>
          {(option) => (
            <label data-slot="navigation-mode-option" data-checked={mode() === option ? "" : undefined}>
              <input
                type="radio"
                name={id}
                value={option}
                checked={mode() === option}
                onChange={() => settings.navigation.set({ mode: option })}
              />
              <ModeSketch
                slot="navigation-mode-sketch"
                mode={option === "sessions" ? "list" : settings.navigation.get().tabPosition}
              />
              <span data-slot="navigation-mode-name">{language.t(`navigation.setting.mode.${option}`)}</span>
              <Show when={mode() === option}>
                <ModeCheck />
              </Show>
            </label>
          )}
        </For>
      </fieldset>
    </SettingsRow>
  )
}
