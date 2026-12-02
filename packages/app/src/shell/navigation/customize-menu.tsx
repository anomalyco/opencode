import { For, Show, type JSX } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { MenuScroll } from "@opencode/ui/menu-scroll"
import { useLanguage } from "@/runtime/i18n/language"
import { useSettings } from "@/settings/model"
import {
  DEFAULT_NAVIGATION,
  EMPTY_FILTERS,
  GROUP_BYS,
  STATUSES,
  navigationKey,
  type NavigationFilters,
  type NavProject,
  type NavServer,
} from "./model"

// Custom is made in the layout editor in Settings; here it shows as Detailed.
const ROW_DETAIL_CHOICES = ["compact", "detailed"] as const

/**
 * The Sessions list's Customize menu: Group by, Row details and Filter, then More settings… and Reset view. Group by
 * and Row details are saved settings; filters belong to the list and are never saved.
 */
export function NavigationCustomizeMenu(props: {
  filters: NavigationFilters
  onFilters: (next: NavigationFilters) => void
  onMoreSettings: () => void
  projects: NavProject[]
  servers: NavServer[]
}): JSX.Element {
  const language = useLanguage()

  const settings = useSettings()

  const navigation = () => settings.navigation.get()

  const rowDetails = () => (navigation().rowDetails === "compact" ? "compact" : "detailed")

  const projectOptions = () => [
    ...props.projects.map((project) => ({ value: navigationKey(project.server, project.id), label: project.name })),
    { value: "none", label: language.t("navigation.section.noProject") },
  ]

  const active = () => props.filters.status.length + props.filters.project.length + props.filters.server.length

  const isDefault = () =>
    navigation().groupBy === DEFAULT_NAVIGATION.groupBy &&
    navigation().rowDetails === DEFAULT_NAVIGATION.rowDetails &&
    props.filters.query === "" &&
    active() === 0

  const setFilter = <K extends "status" | "project" | "server">(
    kind: K,
    value: NavigationFilters[K][number],
    on: boolean,
  ) => {
    const rest = props.filters[kind].filter((item) => item !== value)

    props.onFilters({ ...props.filters, [kind]: on ? [...rest, value] : rest })
  }

  const reset = () => {
    settings.navigation.set({ groupBy: DEFAULT_NAVIGATION.groupBy, rowDetails: DEFAULT_NAVIGATION.rowDetails })
    props.onFilters(EMPTY_FILTERS)
  }

  return (
    <div class="relative inline-flex shrink-0">
      <Menu gutter={4} modal={false} placement="bottom-end">
        <Menu.Trigger
          as={IconButton}
          variant="ghost-muted"
          size="small"
          data-action="navigation-customize"
          class="focus-visible:-outline-offset-2"
          aria-label={language.t("navigation.customize.title")}
          icon={<Icon name="sliders" />}
        />
        <Menu.Portal>
          <Menu.Content class="min-w-[200px]">
            <Menu.Sub gutter={4} overflowPadding={16} overlap>
              <SubTrigger label={language.t("navigation.setting.groupBy.title")}>
                {language.t(`navigation.setting.groupBy.${navigation().groupBy}`)}
              </SubTrigger>
              <Menu.Portal>
                <Menu.SubContent class="w-max min-w-[172px] max-w-[260px]">
                  <Menu.RadioGroup
                    value={navigation().groupBy}
                    onChange={(value) => {
                      const next = GROUP_BYS.find((item) => item === value)

                      if (next) settings.navigation.set({ groupBy: next })
                    }}
                  >
                    <For each={GROUP_BYS}>
                      {(value) => (
                        <Menu.RadioItem value={value}>
                          {language.t(`navigation.setting.groupBy.${value}`)}
                        </Menu.RadioItem>
                      )}
                    </For>
                  </Menu.RadioGroup>
                </Menu.SubContent>
              </Menu.Portal>
            </Menu.Sub>
            <Menu.Sub gutter={4} overflowPadding={16} overlap>
              <SubTrigger label={language.t("navigation.setting.rowDetails.title")}>
                {language.t(`navigation.setting.rowDetails.${rowDetails()}`)}
              </SubTrigger>
              <Menu.Portal>
                <Menu.SubContent class="w-max min-w-[172px] max-w-[260px]">
                  <Menu.RadioGroup
                    value={rowDetails()}
                    onChange={(value) => {
                      const next = ROW_DETAIL_CHOICES.find((item) => item === value)

                      if (next) settings.navigation.set({ rowDetails: next })
                    }}
                  >
                    <For each={ROW_DETAIL_CHOICES}>
                      {(value) => (
                        <Menu.RadioItem value={value}>
                          {language.t(`navigation.setting.rowDetails.${value}`)}
                        </Menu.RadioItem>
                      )}
                    </For>
                  </Menu.RadioGroup>
                </Menu.SubContent>
              </Menu.Portal>
            </Menu.Sub>
            <Menu.Sub gutter={4} overflowPadding={16} overlap>
              <SubTrigger label={language.t("navigation.customize.filter")}>
                <Show when={active() > 0}>{active()}</Show>
              </SubTrigger>
              <Menu.Portal>
                <Menu.SubContent class="w-max min-w-[180px] max-w-[280px] !p-0">
                  <MenuScroll class="max-h-[min(28rem,60dvh)]" viewportClass="p-0.5">
                    <Menu.Group>
                      <Menu.GroupLabel>{language.t("navigation.setting.groupBy.status")}</Menu.GroupLabel>
                      <For each={STATUSES}>
                        {(value) => (
                          <Menu.CheckboxItem
                            closeOnSelect={false}
                            checked={props.filters.status.includes(value)}
                            onChange={(on) => setFilter("status", value, on)}
                          >
                            {language.t(`navigation.status.${value}`)}
                          </Menu.CheckboxItem>
                        )}
                      </For>
                    </Menu.Group>
                    <Menu.Separator />
                    <Menu.Group>
                      <Menu.GroupLabel>{language.t("navigation.setting.groupBy.project")}</Menu.GroupLabel>
                      <For each={projectOptions()}>
                        {(option) => (
                          <Menu.CheckboxItem
                            closeOnSelect={false}
                            checked={props.filters.project.includes(option.value)}
                            onChange={(on) => setFilter("project", option.value, on)}
                          >
                            <span class="min-w-0 truncate">{option.label}</span>
                          </Menu.CheckboxItem>
                        )}
                      </For>
                    </Menu.Group>
                    <Show when={props.servers.length > 1}>
                      <Menu.Separator />
                      <Menu.Group>
                        <Menu.GroupLabel>{language.t("navigation.setting.groupBy.server")}</Menu.GroupLabel>
                        <For each={props.servers}>
                          {(server) => (
                            <Menu.CheckboxItem
                              closeOnSelect={false}
                              checked={props.filters.server.includes(server.key)}
                              onChange={(on) => setFilter("server", server.key, on)}
                            >
                              <span class="min-w-0 truncate">{server.name}</span>
                            </Menu.CheckboxItem>
                          )}
                        </For>
                      </Menu.Group>
                    </Show>
                    <Menu.Separator />
                    <Menu.Item
                      disabled={active() === 0}
                      onSelect={() => props.onFilters({ ...props.filters, status: [], project: [], server: [] })}
                    >
                      {language.t("navigation.customize.clearFilters")}
                    </Menu.Item>
                  </MenuScroll>
                </Menu.SubContent>
              </Menu.Portal>
            </Menu.Sub>
            <Menu.Separator />
            <Menu.Item data-action="navigation-more-settings" onSelect={props.onMoreSettings}>
              {language.t("navigation.customize.moreSettings")}
            </Menu.Item>
            <Menu.Item data-action="navigation-reset-view" disabled={isDefault()} onSelect={reset}>
              {language.t("navigation.customize.resetView")}
            </Menu.Item>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
      <Show when={active() > 0}>
        <span
          aria-hidden="true"
          data-slot="navigation-customize-badge"
          class="pointer-events-none absolute -end-0.5 -top-0.5 flex h-3.5 min-w-3.5 items-center justify-center rounded-full bg-v2-background-bg-accent px-1 text-[10px] leading-3.5 font-medium text-v2-text-text-contrast"
        >
          {active()}
        </span>
      </Show>
    </div>
  )
}

function SubTrigger(props: { label: string; children?: JSX.Element }) {
  return (
    <Menu.SubTrigger class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted">
      <span class="min-w-0 truncate">{props.label}</span>
      <span class="ms-auto shrink-0 ps-4 text-v2-text-text-faint">{props.children}</span>
    </Menu.SubTrigger>
  )
}
