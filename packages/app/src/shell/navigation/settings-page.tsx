import { For, Show, createUniqueId } from "solid-js"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Menu } from "@opencode/ui/menu"
import { Select } from "@opencode/ui/select"
import { Switch } from "@opencode/ui/switch"
import { TextInput } from "@opencode/ui/text-input"
import { useLanguage } from "@/runtime/i18n/language"
import { ModeCheck, ModeSketch } from "@/settings/general/interface-mode"
import { SettingsList } from "@/settings/list"
import { useSettings } from "@/settings/model"
import { SettingsRow } from "@/settings/row"
import "@/settings/settings.css"
import "@/settings/general/interface-mode.css"
import {
  AUTO_ARCHIVES,
  DEFAULT_CUSTOM_LAYOUT,
  effectiveGroupBy,
  groupBysFor,
  NAVIGATION_MODES,
  ROW_ACTIONS,
  ROW_DETAILS,
  SHOW_DAYS,
  SHOW_WINDOWS,
  TAB_POSITIONS,
} from "./model"
import { NavigationLayoutDialog } from "./layout-editor"
import { useNavigationServerCount } from "./source"
import { toggleRowAction } from "./row-actions"

/**
 * Settings → Preferences → Navigation while New navigation is on: Layout, then Tab position (Tabs) or every list
 * setting (Sessions). Tabs have no Group by: tab groups are made from a tab's menu.
 */
export function NavigationSettingsSection() {
  const language = useLanguage()

  const settings = useSettings()

  const navigation = () => settings.navigation.get()

  const servers = useNavigationServerCount()

  const dialog = useDialog()

  // Custom takes effect when the dialog's Done saves a layout, so cancelling keeps the previous Row details.
  const editLayout = () =>
    dialog.show(() => (
      <NavigationLayoutDialog
        layout={navigation().rowLayout ?? DEFAULT_CUSTOM_LAYOUT}
        onSave={(rowLayout) => settings.navigation.set({ rowDetails: "custom", rowLayout })}
      />
    ))

  return (
    <>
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
                options={groupBysFor(servers())}
                current={effectiveGroupBy(navigation().groupBy, servers())}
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
              <div class="flex items-center gap-1">
                <Show when={navigation().rowDetails === "custom"}>
                  <Button
                    type="button"
                    size="small"
                    variant="ghost"
                    data-action="settings-navigation-edit-layout"
                    onClick={editLayout}
                  >
                    {language.t("navigation.setting.rowDetails.edit")}
                  </Button>
                </Show>
                <Select
                  data-action="settings-navigation-row-details"
                  options={[...ROW_DETAILS]}
                  current={navigation().rowDetails}
                  label={(value) => language.t(`navigation.setting.rowDetails.${value}`)}
                  onSelect={(value) => {
                    if (value === "custom") return editLayout()

                    if (value) settings.navigation.set({ rowDetails: value })
                  }}
                  placement="bottom-end"
                  gutter={6}
                />
              </div>
            </SettingsRow>
          </Show>
          <Show when={navigation().mode === "sessions"}>
            <SessionListRows />
          </Show>
        </SettingsList>
      </section>
    </>
  )
}

/** The Navigation cards (Settings → General), with Sessions in place of List. */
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

const TOGGLES = ["subagents", "archived", "runningAtBottom"] as const

/** Sessions to show, Row actions, the list toggles and Auto-archive (Sessions only). */
function SessionListRows() {
  const language = useLanguage()

  const settings = useSettings()

  const navigation = () => settings.navigation.get()

  return (
    <>
      <SettingsRow
        title={language.t("navigation.setting.show.title")}
        description={language.t("navigation.setting.show.description")}
      >
        <div class="flex items-center gap-2">
          <Show when={navigation().show === "custom"}>
            <TextInput
              data-action="settings-navigation-show-days"
              inputMode="numeric"
              numeric
              maxLength={3}
              appearance="small"
              class="!w-24 shrink-0"
              trailing={<span class="text-v2-text-text-faint">{language.t("navigation.setting.show.days.unit")}</span>}
              aria-label={language.t("navigation.setting.show.days.title")}
              value={navigation().showDays}
              onChange={(event) => {
                const days = Number.parseInt(event.currentTarget.value, 10)

                // Anything that isn't a whole number goes back to the saved value; others clamp to the range.
                if (Number.isFinite(days))
                  settings.navigation.set({ showDays: Math.min(SHOW_DAYS.max, Math.max(SHOW_DAYS.min, days)) })
                event.currentTarget.value = String(navigation().showDays)
              }}
            />
          </Show>
          <Select
            data-action="settings-navigation-show"
            options={[...SHOW_WINDOWS]}
            current={navigation().show}
            label={(value) => language.t(`navigation.setting.show.${value}`)}
            onSelect={(value) => value && settings.navigation.set({ show: value })}
            placement="bottom-end"
            gutter={6}
          />
        </div>
      </SettingsRow>
      <SettingsRow
        title={language.t("navigation.setting.rowActions.title")}
        description={language.t("navigation.setting.rowActions.description")}
      >
        <RowActionsPicker />
      </SettingsRow>
      <For each={TOGGLES}>
        {(key) => (
          <SettingsRow
            title={language.t(`navigation.setting.${key}.title`)}
            description={language.t(`navigation.setting.${key}.description`)}
          >
            <div data-action={`settings-navigation-${key}`}>
              <Switch
                checked={navigation()[key]}
                onChange={(value) => settings.navigation.set({ [key]: value })}
                hideLabel
              >
                {language.t(`navigation.setting.${key}.title`)}
              </Switch>
            </div>
          </SettingsRow>
        )}
      </For>
      <SettingsRow
        title={language.t("navigation.setting.autoArchive.title")}
        description={language.t("navigation.setting.autoArchive.description")}
      >
        <Select
          data-action="settings-navigation-auto-archive"
          options={[...AUTO_ARCHIVES]}
          current={navigation().autoArchive}
          label={(value) => language.t(`navigation.setting.autoArchive.${value}`)}
          onSelect={(value) => value && settings.navigation.set({ autoArchive: value })}
          placement="bottom-end"
          gutter={6}
        />
      </SettingsRow>
    </>
  )
}

/** Row actions as a multi-select: the settings select's trigger over checkboxes, in fixed order. */
function RowActionsPicker() {
  const language = useLanguage()

  const settings = useSettings()

  const list = () => settings.navigation.get().rowActions

  const value = () =>
    list().length === 0
      ? language.t("navigation.setting.rowActions.none")
      : list()
          .map((action) => language.t(`navigation.rowAction.${action}`))
          .join(", ")

  return (
    <Menu gutter={6} modal={false} placement="bottom-end">
      <Menu.Trigger
        as="button"
        type="button"
        data-action="settings-navigation-row-actions"
        data-component="select-v2"
        data-appearance="inline"
        aria-label={language.t("navigation.setting.rowActions.title")}
      >
        <div data-slot="select-v2-value">
          <span data-slot="select-v2-value-text">{value()}</span>
        </div>
        <span data-slot="select-v2-chevron" aria-hidden="true">
          <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
            <path d="M11 9.5L8 6.5L5 9.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
        </span>
      </Menu.Trigger>
      <Menu.Portal>
        <Menu.Content data-slot="navigation-row-actions-menu" class="min-w-[180px]">
          <For each={ROW_ACTIONS}>
            {(action) => (
              <Menu.CheckboxItem
                data-action={`settings-navigation-row-action-${action}`}
                closeOnSelect={false}
                checked={list().includes(action)}
                onChange={(on) => settings.navigation.set({ rowActions: toggleRowAction(list(), action, on) })}
              >
                {language.t(`navigation.rowAction.${action}`)}
              </Menu.CheckboxItem>
            )}
          </For>
        </Menu.Content>
      </Menu.Portal>
    </Menu>
  )
}
