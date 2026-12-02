import { For, Show, createSignal, createUniqueId } from "solid-js"
import { Schema } from "effect"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Menu } from "@opencode/ui/menu"
import { Select } from "@opencode/ui/select"
import { Switch } from "@opencode/ui/switch"
import { useLanguage } from "@/runtime/i18n/language"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { formatKeybind, useCommand } from "@/shell/commands/command"
import { ModeCheck, ModeSketch } from "@/settings/general/interface-mode"
import { createKeybindSettingsController } from "@/settings/keybinds/keybinds"
import { SettingsList } from "@/settings/list"
import { useSettings } from "@/settings/model"
import { SettingsRow } from "@/settings/row"
import "@/settings/settings.css"
import "@/settings/general/interface-mode.css"
import {
  AUTO_ARCHIVES,
  GROUP_BYS,
  MAX_ROW_ACTIONS,
  NAVIGATION_MODES,
  NEXT_ATTENTION_COMMAND,
  ROW_ACTIONS,
  ROW_DETAILS,
  ROWS_PER_GROUP,
  SHOW_COUNTS,
  TAB_POSITIONS,
} from "./contract"
import { NavigationLayoutEditor } from "./layout-editor"
import { toggleRowAction } from "./row-actions"

/**
 * Settings → General → Sidebar while New navigation is on: Navigation, then Tab position (Tabs) or Group by and Row
 * details (Sessions), then a remembered Advanced disclosure. Tabs have no Group by: tab groups are made from a tab's
 * menu.
 */
export function NavigationSettingsSection() {
  const language = useLanguage()

  const settings = useSettings()

  const navigation = () => settings.navigation.get()

  const [editing, setEditing] = createSignal(false)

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
              <div class="flex items-center gap-1">
                <Button
                  type="button"
                  size="small"
                  variant="ghost"
                  data-action="settings-navigation-customize-layout"
                  aria-expanded={editing()}
                  onClick={() => setEditing(!editing())}
                >
                  {language.t("navigation.setting.rowDetails.customize")}
                </Button>
                <Select
                  data-action="settings-navigation-row-details"
                  options={[...ROW_DETAILS]}
                  current={navigation().rowDetails}
                  label={(value) => language.t(`navigation.setting.rowDetails.${value}`)}
                  onSelect={(value) => value && settings.navigation.set({ rowDetails: value })}
                  placement="bottom-end"
                  gutter={6}
                />
              </div>
            </SettingsRow>
            <Show when={editing()}>
              <div class="py-3">
                <NavigationLayoutEditor
                  settings={navigation()}
                  onChange={(change) => settings.navigation.set(change)}
                  onDone={() => setEditing(false)}
                />
              </div>
            </Show>
          </Show>
        </SettingsList>
      </section>
      <AdvancedSection />
    </>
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

const AdvancedState = Persistence.struct({ open: Schema.Boolean })

const TOGGLES = ["subagents", "archived", "runningAtBottom"] as const

/** The production defaults of the commands Shortcuts edits, for when a command is not registered right now. */
const SHORTCUTS = [
  { id: "session.archive", keybind: "mod+shift+s", title: "command.session.archive" },
  { ...NEXT_ATTENTION_COMMAND, title: "command.session.next.attention" },
  { id: "session.next.unseen", keybind: "shift+alt+arrowdown", title: "command.session.next.unseen" },
] as const

/** Show, Rows per group, Row actions and the list toggles (Sessions), Auto-archive and Shortcuts, behind a disclosure. */
function AdvancedSection() {
  const language = useLanguage()

  const settings = useSettings()

  const id = createUniqueId()

  const [advanced, setAdvanced] = persisted(Persist.global("navigation.settings-advanced"), AdvancedState, {
    open: false,
  })

  const navigation = () => settings.navigation.get()

  return (
    <section class="settings-section" data-slot="navigation-settings-advanced">
      <button
        type="button"
        data-action="settings-navigation-advanced"
        aria-expanded={advanced.open}
        aria-controls={id}
        class="flex h-6 w-fit items-center gap-1.5 rounded-[4px] text-start focus-visible:outline-offset-2"
        onClick={() => setAdvanced("open", !advanced.open)}
      >
        <h3 class="settings-section-title">{language.t("navigation.setting.advanced.title")}</h3>
        <Icon
          name="chevron-down"
          class="text-v2-icon-icon-muted transition-transform motion-reduce:transition-none"
          classList={{ "-rotate-90 rtl:rotate-90": !advanced.open }}
        />
      </button>
      <Show when={advanced.open}>
        <div id={id} class="flex flex-col">
          <SettingsList>
            <Show when={navigation().mode === "sessions"}>
              <SettingsRow
                title={language.t("navigation.setting.show.title")}
                description={language.t("navigation.setting.show.description")}
              >
                <Select
                  data-action="settings-navigation-show"
                  options={[...SHOW_COUNTS]}
                  current={navigation().show}
                  label={(value) => language.t(`navigation.setting.show.${value}`)}
                  onSelect={(value) => value && settings.navigation.set({ show: value })}
                  placement="bottom-end"
                  gutter={6}
                />
              </SettingsRow>
              <Show when={navigation().groupBy !== "none"}>
                <SettingsRow
                  title={language.t("navigation.setting.rowsPerGroup.title")}
                  description={language.t("navigation.setting.rowsPerGroup.description")}
                >
                  <Select
                    data-action="settings-navigation-rows-per-group"
                    options={[...ROWS_PER_GROUP]}
                    current={navigation().rowsPerGroup}
                    label={(value) => language.t(`navigation.setting.rowsPerGroup.${value}`)}
                    onSelect={(value) => value && settings.navigation.set({ rowsPerGroup: value })}
                    placement="bottom-end"
                    gutter={6}
                  />
                </SettingsRow>
              </Show>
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
            </Show>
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
          </SettingsList>
          <ShortcutRows />
        </div>
      </Show>
    </section>
  )
}

/** Row actions as a multi-select: the settings select's trigger over checkboxes, in fixed order, at most two on. */
function RowActionsPicker() {
  const language = useLanguage()

  const settings = useSettings()

  const list = () => settings.navigation.get().rowActions

  const full = () => list().length >= MAX_ROW_ACTIONS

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
                disabled={!list().includes(action) && full()}
                onChange={(on) => settings.navigation.set({ rowActions: toggleRowAction(list(), action, on) })}
              >
                {language.t(`navigation.rowAction.${action}`)}
              </Menu.CheckboxItem>
            )}
          </For>
          <Show when={full()}>
            <Menu.Separator />
            <div class="px-3 py-1.5 text-[11px] leading-4 text-v2-text-text-faint">
              {language.t("navigation.setting.rowActions.limit")}
            </div>
          </Show>
        </Menu.Content>
      </Menu.Portal>
    </Menu>
  )
}

/**
 * The sidebar's shortcuts, recorded and saved the way Settings → Shortcuts does (`settings.keybinds`, with its
 * conflict check). Clicking one records the next key; Escape cancels and Backspace unbinds.
 */
function ShortcutRows() {
  const language = useLanguage()

  const settings = useSettings()

  const controller = createKeybindSettingsController({ command: useCommand(), settings })

  // A command that is not registered right now shows its default until it has a saved one.
  const binding = (shortcut: (typeof SHORTCUTS)[number]) => {
    const shown = controller.catalog.keybind(shortcut.id)

    if (shown || settings.keybinds.get(shortcut.id) !== undefined) return shown

    return formatKeybind(shortcut.keybind, language.t)
  }

  return (
    <div class="flex flex-col gap-2 pt-4">
      <div class="flex flex-col gap-0.5">
        <h3 class="settings-section-title">{language.t("navigation.setting.shortcuts.title")}</h3>
        <span class="text-12-regular text-v2-text-text-muted">
          {language.t("navigation.setting.shortcuts.description")}
        </span>
      </div>
      <SettingsList>
        <For each={SHORTCUTS}>
          {(shortcut) => {
            const recording = () => controller.capture.active() === shortcut.id

            return (
              <SettingsRow title={language.t(shortcut.title)} description="">
                <div class="flex items-center gap-1">
                  <Show when={recording() && binding(shortcut)}>
                    <Button
                      type="button"
                      size="small"
                      variant="ghost-danger"
                      onClick={() => controller.capture.unbind(shortcut.id)}
                    >
                      {language.t("settings.shortcuts.unbind")}
                    </Button>
                  </Show>
                  <Button
                    type="button"
                    size="small"
                    variant={binding(shortcut) ? "ghost" : "ghost-muted"}
                    data-action={`settings-navigation-shortcut-${shortcut.id}`}
                    data-expanded={recording() ? "" : undefined}
                    aria-pressed={recording()}
                    onClick={() => controller.capture.toggle(shortcut.id)}
                  >
                    <Show
                      when={recording()}
                      fallback={binding(shortcut) || language.t("settings.shortcuts.unassigned")}
                    >
                      {language.t("navigation.setting.shortcuts.record")}
                    </Show>
                  </Button>
                </div>
              </SettingsRow>
            )
          }}
        </For>
      </SettingsList>
    </div>
  )
}
