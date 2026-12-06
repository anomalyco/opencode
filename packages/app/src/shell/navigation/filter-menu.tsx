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
  STATUSES,
  navigationKey,
  type NavigationFilters,
  type NavProject,
  type NavServer,
} from "./model"

/**
 * The Sessions list's Filter menu: status, project and server filters, then Reset view. Filters belong to the list and
 * are never saved; Reset view also puts Group by and Row details back to their defaults.
 */
export function NavigationFilterMenu(props: {
  filters: NavigationFilters
  onFilters: (next: NavigationFilters) => void
  projects: NavProject[]
  servers: NavServer[]
}): JSX.Element {
  const language = useLanguage()

  const settings = useSettings()

  const navigation = () => settings.navigation.get()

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
          data-action="navigation-filter"
          class="focus-visible:-outline-offset-2"
          aria-label={language.t("navigation.filter.title")}
          icon={<Icon name="sliders" />}
        />
        <Menu.Portal>
          <Menu.Content class="w-max min-w-[180px] max-w-[280px] !p-0">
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
                {language.t("navigation.filter.clear")}
              </Menu.Item>
              <Menu.Item data-action="navigation-reset-view" disabled={isDefault()} onSelect={reset}>
                {language.t("navigation.filter.resetView")}
              </Menu.Item>
            </MenuScroll>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
      <Show when={active() > 0}>
        <span
          aria-hidden="true"
          data-slot="navigation-filter-badge"
          class="pointer-events-none absolute -end-0.5 -top-0.5 flex h-3.5 min-w-3.5 items-center justify-center rounded-full bg-v2-background-bg-accent px-1 text-[10px] leading-3.5 font-medium text-v2-text-text-contrast"
        >
          {active()}
        </span>
      </Show>
    </div>
  )
}
