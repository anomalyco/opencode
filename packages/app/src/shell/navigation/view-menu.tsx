import { For, Show, type JSX } from "solid-js"
import { useDialog } from "@opencode/ui/context/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { MenuScroll } from "@opencode/ui/menu-scroll"
import { useLanguage } from "@/runtime/i18n/language"
import { useSettings } from "@/settings/model"
import {
  DEFAULT_CUSTOM_LAYOUT,
  effectiveGroupBy,
  GROUP_BYS,
  groupBysFor,
  ROW_DETAILS,
  SHOW_WINDOWS,
  type GroupBy,
  type RowDetails,
  type ShowWindow,
} from "./model"
import { NavigationLayoutDialog } from "./layout-editor"
import { useNavigationServerCount } from "./source"

const TOGGLES = ["subagents", "archived", "runningAtBottom"] as const

/**
 * The Sessions list's view menu: the list settings from Settings → Navigation, so they change without leaving the
 * list, each a submenu: Group by, Row details (Custom opens the row layout dialog) and Sessions name their current
 * choice; Show holds what else the list shows.
 */
export function NavigationViewMenu(): JSX.Element {
  const language = useLanguage()

  const settings = useSettings()

  const dialog = useDialog()

  const servers = useNavigationServerCount()

  const navigation = () => settings.navigation.get()

  const groupBy = () => effectiveGroupBy(navigation().groupBy, servers())

  const groupByLabel = (value: GroupBy) => language.t(`navigation.setting.groupBy.${value}`)

  const rowDetailsLabel = (value: RowDetails) => language.t(`navigation.setting.rowDetails.${value}`)

  const showLabel = (value: ShowWindow) =>
    value === "custom"
      ? language.t("navigation.setting.show.days", { count: navigation().showDays })
      : language.t(`navigation.setting.show.${value}`)

  // Custom takes effect when the dialog's Done saves a layout, so cancelling keeps the previous Row details.
  const editLayout = () =>
    dialog.show(() => (
      <NavigationLayoutDialog
        layout={navigation().rowLayout ?? DEFAULT_CUSTOM_LAYOUT}
        onSave={(rowLayout) => settings.navigation.set({ rowDetails: "custom", rowLayout })}
      />
    ))

  return (
    <Menu gutter={4} modal={false} placement="bottom-end">
      <Menu.Trigger
        as={IconButton}
        variant="ghost-muted"
        size="small"
        data-action="navigation-view"
        class="focus-visible:-outline-offset-2"
        aria-label={language.t("navigation.view.title")}
        icon={<Icon name="sliders" />}
      />
      <Menu.Portal>
        <Menu.Content class="w-max min-w-[220px] max-w-[280px] !p-0">
          <MenuScroll class="max-h-[min(32rem,70dvh)]" viewportClass="p-0.5">
            <Menu.Sub gutter={4} overflowPadding={16} overlap>
              <Menu.SubTrigger
                data-action="navigation-view-groupBy"
                shortcut={groupByLabel(groupBy())}
                class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted"
              >
                <span>{language.t("navigation.setting.groupBy.title")}</span>
              </Menu.SubTrigger>
              <Menu.Portal>
                <Menu.SubContent class="min-w-[160px]">
                  <Menu.RadioGroup
                    value={groupBy()}
                    onChange={(value) => {
                      const groupBy = GROUP_BYS.find((item) => item === value)

                      if (groupBy) settings.navigation.set({ groupBy })
                    }}
                  >
                    <For each={groupBysFor(servers())}>
                      {(value) => (
                        <Menu.RadioItem closeOnSelect={false} value={value}>
                          {groupByLabel(value)}
                        </Menu.RadioItem>
                      )}
                    </For>
                  </Menu.RadioGroup>
                </Menu.SubContent>
              </Menu.Portal>
            </Menu.Sub>
            <Menu.Sub gutter={4} overflowPadding={16} overlap>
              <Menu.SubTrigger
                data-action="navigation-view-rowDetails"
                shortcut={rowDetailsLabel(navigation().rowDetails)}
                class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted"
              >
                <span>{language.t("navigation.setting.rowDetails.title")}</span>
              </Menu.SubTrigger>
              <Menu.Portal>
                <Menu.SubContent class="min-w-[160px]">
                  <Menu.RadioGroup
                    value={navigation().rowDetails}
                    onChange={(value) => {
                      if (value === "custom") return editLayout()

                      const rowDetails = ROW_DETAILS.find((item) => item === value)

                      if (rowDetails) settings.navigation.set({ rowDetails })
                    }}
                  >
                    <For each={ROW_DETAILS}>
                      {(value) => (
                        <Menu.RadioItem closeOnSelect={value === "custom"} value={value}>
                          {rowDetailsLabel(value)}
                        </Menu.RadioItem>
                      )}
                    </For>
                  </Menu.RadioGroup>
                  <Show when={navigation().rowDetails === "custom"}>
                    <Menu.Separator />
                    <Menu.Item data-action="navigation-view-edit-layout" onSelect={editLayout}>
                      {language.t("navigation.setting.rowDetails.edit")}
                    </Menu.Item>
                  </Show>
                </Menu.SubContent>
              </Menu.Portal>
            </Menu.Sub>
            <Menu.Sub gutter={4} overflowPadding={16} overlap>
              <Menu.SubTrigger
                data-action="navigation-view-sessions"
                shortcut={showLabel(navigation().show)}
                class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted"
              >
                <span>{language.t("navigation.view.sessions")}</span>
              </Menu.SubTrigger>
              <Menu.Portal>
                <Menu.SubContent class="min-w-[160px]">
                  <Menu.RadioGroup
                    value={navigation().show}
                    onChange={(value) => {
                      const show = SHOW_WINDOWS.find((item) => item === value)

                      if (show) settings.navigation.set({ show })
                    }}
                  >
                    <For each={SHOW_WINDOWS}>
                      {(value) => (
                        <Menu.RadioItem closeOnSelect={false} value={value}>
                          {showLabel(value)}
                        </Menu.RadioItem>
                      )}
                    </For>
                  </Menu.RadioGroup>
                </Menu.SubContent>
              </Menu.Portal>
            </Menu.Sub>
            <Menu.Sub gutter={4} overflowPadding={16} overlap>
              <Menu.SubTrigger
                data-action="navigation-view-show"
                class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted"
              >
                <span>{language.t("navigation.view.show")}</span>
              </Menu.SubTrigger>
              <Menu.Portal>
                <Menu.SubContent class="min-w-[180px]">
                  <For each={TOGGLES}>
                    {(key) => (
                      <Menu.CheckboxItem
                        closeOnSelect={false}
                        checked={navigation()[key]}
                        onChange={(on) => settings.navigation.set({ [key]: on })}
                      >
                        {language.t(`navigation.setting.${key}.title`)}
                      </Menu.CheckboxItem>
                    )}
                  </For>
                </Menu.SubContent>
              </Menu.Portal>
            </Menu.Sub>
          </MenuScroll>
        </Menu.Content>
      </Menu.Portal>
    </Menu>
  )
}
