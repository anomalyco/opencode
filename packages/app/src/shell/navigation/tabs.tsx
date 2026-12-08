import { createMemo, createSignal, For, mapArray, Show, type JSX } from "solid-js"
import { Schema } from "effect"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { TextInput } from "@opencode/ui/text-input"
import { uuid } from "@opencode/util/uuid"
import { useLanguage } from "@/runtime/i18n/language"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { tabKey, useTabs, type Tab } from "@/shell/tabs/tabs"
import { GroupSquare, PinnedArea, usePins } from "@/shell/titlebar/pinned-area"
import { nextManualGroupColor, nextManualGroupNumber } from "@/shell/titlebar/tab-groups"
import { TitlebarTabStrip, type TabStripLeading, type TabStripSection } from "@/shell/titlebar/tab-strip"
import { GROUP_COLORS, navigationKey, type NavigationGroup } from "./model"
import { createNavigationGroups, type NavigationGroupsStore } from "./groups"
import "@/shell/titlebar/tab-groups.css"
import "./tabs.css"

const TabsViewSchema = Persistence.struct({ collapsed: Persistence.record(Schema.Boolean) })

type Plan = { key: string; group: string | undefined; tabs: Tab[] }

/**
 * New navigation's Tabs mode: the tab strip with pinned sessions first and manual groups from
 * `navigation.groups`, made by hand from a tab's menu like browser tab groups. Side tabs show a group as a headed block
 * with its color square, top tabs as a colored chip before its tabs; either collapses, still showing the current tab.
 * A group's tabs show together where its first tab is. Closing a tab only closes it: it never unpins or ungroups.
 */
export function NavigationTabs(props: {
  position: "top" | "side"
  currentTab: Tab | undefined
  /** Shared with the Sessions list when it is mounted too; one is made here otherwise. */
  groups?: NavigationGroupsStore
}) {
  const tabs = useTabs()
  const pins = usePins()
  const language = useLanguage()

  const groups = props.groups ?? createNavigationGroups()

  const [view, setView] = persisted(Persist.window("navigation.tabs"), TabsViewSchema, { collapsed: {} })

  const [renaming, setRenaming] = createSignal<string>()

  const side = () => props.position === "side"

  const sessionKey = (tab: Tab) => (tab.type === "session" ? navigationKey(tab.server, tab.sessionId) : undefined)

  const groupOfTab = (tab: Tab) => {
    const key = sessionKey(tab)

    return key ? groups.groupOf(key) : undefined
  }

  const groupById = (id: string) => groups.groups().find((group) => group.id === id)

  const collapsed = (id: string) => !!view.collapsed[id]

  const plans = createMemo(() => {
    const out: Plan[] = []

    tabs.visible
      .filter((tab) => !pins.holds(tab))
      .forEach((tab) => {
        const group = groupOfTab(tab)?.id

        const previous = out.at(-1)

        const owner = group ? out.find((plan) => plan.group === group) : previous?.group ? undefined : previous

        if (owner) {
          owner.tabs.push(tab)

          return
        }

        out.push({ key: group ? `group:${group}` : `tabs:${tabKey(tab)}`, group, tabs: [tab] })
      })

    return out
  })

  const shown = (plan: Plan) =>
    plan.group && collapsed(plan.group) ? plan.tabs.filter((tab) => tab === props.currentTab) : plan.tabs

  // One header per group for as long as it exists, so collapsing or recoloring never remounts it mid-interaction.
  const headers = createMemo(
    mapArray(
      () => groups.groups().map((group) => group.id),
      (id) => [id, <GroupHeader id={id} />] as const,
    ),
  )

  const headerOf = createMemo(() => new Map(headers()))

  const sections = createMemo(() =>
    plans().map((plan): TabStripSection => {
      const id = plan.group

      if (!id) return { key: plan.key, tabs: plan.tabs }

      return {
        key: plan.key,
        tabs: shown(plan),
        header: headerOf().get(id),
        groupMeta: {
          get color() {
            return groupById(id)?.color ?? "gray"
          },
          get collapsed() {
            return collapsed(id)
          },
        },
      }
    }),
  )

  const displayed = () => sections().flatMap((section) => section.tabs)

  const hasPins = createMemo(() => pins.visibleItems().length > 0)

  // Made once under this owner: the strip also reads `leading` from shortcut handlers, which run outside any owner.
  const pinnedContent = createMemo(() => (side() && hasPins() ? <PinnedArea orientation="vertical" divider /> : undefined))

  const leading = (): TabStripLeading | undefined =>
    !hasPins()
      ? undefined
      : {
          content: pinnedContent(),
          keys: pins.keys(),
          unread: pins.unread,
          navigate: pins.openKey,
        }

  // Closing the current tab selects the next row shown, as browsers do; its neighbour in tab order may be in a group.
  const close = (tab: Tab) => {
    const key = tabKey(tab)

    const list = displayed()

    const index = list.indexOf(tab)

    const keep = tab === props.currentTab && index !== -1 ? (list[index + 1] ?? list[index - 1]) : undefined

    if (keep) return tabs.closeTabs([key], keep)

    const storeIndex = tabs.store.findIndex((item) => tabKey(item) === key)

    if (storeIndex !== -1) tabs.closeTab(storeIndex)
  }

  const toggle = (id: string) => setView("collapsed", id, !collapsed(id))

  const newGroup = (tab: Tab) => {
    const key = sessionKey(tab)

    if (!key) return

    const existing = groups.groups()

    const number = nextManualGroupNumber(existing, (value) =>
      language.t("navigation.tabGroup.unnamed", { number: value }),
    )

    const group: NavigationGroup = {
      id: uuid(),
      name: language.t("navigation.tabGroup.unnamed", { number }),
      color: nextManualGroupColor(existing),
    }

    groups.create(group, [key])
    setRenaming(group.id)
  }

  const tabMenu = (tab: Tab): JSX.Element | undefined => {
    const key = sessionKey(tab)

    if (!key || tab.type !== "session") return

    const ref = { server: tab.server, sessionId: tab.sessionId }

    const member = () => groups.groupOf(key)

    return (
      <>
        <Menu.Item onSelect={() => (pins.pinned(ref) ? pins.unpin(ref) : pins.pin(ref))}>
          {language.t(pins.pinned(ref) ? "sidebar.recent.unpin" : "sidebar.recent.pin")}
        </Menu.Item>
        <Menu.Sub gutter={4} overflowPadding={16} overlap>
          <Menu.SubTrigger
            data-action="tab-add-to-group"
            class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted"
          >
            <span>{language.t("navigation.tabGroup.add")}</span>
          </Menu.SubTrigger>
          <Menu.Portal>
            <Menu.SubContent class="min-w-[164px]">
              <For each={groups.groups()}>
                {(group) => (
                  <Menu.CheckboxItem
                    closeOnSelect
                    checked={member()?.id === group.id}
                    onChange={(checked) => groups.assign(key, checked ? group.id : undefined)}
                  >
                    <GroupSquare color={group.color} />
                    <span class="min-w-0 truncate" dir="auto">
                      {group.name}
                    </span>
                  </Menu.CheckboxItem>
                )}
              </For>
              <Show when={groups.groups().length > 0}>
                <Menu.Separator />
              </Show>
              <Menu.Item onSelect={() => newGroup(tab)}>
                <Icon name="plus" />
                <span>{language.t("navigation.tabGroup.new")}</span>
              </Menu.Item>
            </Menu.SubContent>
          </Menu.Portal>
        </Menu.Sub>
        <Show when={member()}>
          <Menu.Item onSelect={() => groups.assign(key, undefined)}>
            {language.t("navigation.tabGroup.remove")}
          </Menu.Item>
        </Show>
      </>
    )
  }

  function GroupMenuItems(itemProps: { group: NavigationGroup }) {
    return (
      <>
        <Menu.Item onSelect={() => setRenaming(itemProps.group.id)}>
          {language.t("navigation.tabGroup.rename")}
        </Menu.Item>
        <Menu.Sub gutter={4} overflowPadding={16} overlap>
          <Menu.SubTrigger class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted">
            <span>{language.t("navigation.tabGroup.colorMenu")}</span>
          </Menu.SubTrigger>
          <Menu.Portal>
            <Menu.SubContent class="min-w-[140px]">
              <Menu.RadioGroup
                value={itemProps.group.color}
                onChange={(value) => {
                  const color = GROUP_COLORS.find((item) => item === value)

                  if (color) groups.recolor(itemProps.group.id, color)
                }}
              >
                <For each={GROUP_COLORS}>
                  {(color) => (
                    <Menu.RadioItem closeOnSelect value={color}>
                      <GroupSquare color={color} />
                      <span>{language.t(`common.color.${color}`)}</span>
                    </Menu.RadioItem>
                  )}
                </For>
              </Menu.RadioGroup>
            </Menu.SubContent>
          </Menu.Portal>
        </Menu.Sub>
        <Menu.Separator />
        <Menu.Item onSelect={() => groups.ungroup(itemProps.group.id)}>
          {language.t("navigation.tabGroup.ungroup")}
        </Menu.Item>
      </>
    )
  }

  function GroupNameField(fieldProps: { group: NavigationGroup }) {
    const commit = (value: string) => {
      const name = value.trim()

      if (name) groups.rename(fieldProps.group.id, name)
      setRenaming(undefined)
    }

    return (
      <div
        data-slot="navigation-tab-group-rename"
        class="flex min-w-0"
        classList={{ "w-full": side(), "w-32": !side() }}
      >
        <TextInput
          ref={(el) => {
            // Two frames on, after the closing menu has returned focus to its trigger.
            requestAnimationFrame(() =>
              requestAnimationFrame(() => {
                el.focus()
                el.select()
              }),
            )
          }}
          appearance="base"
          surface="layer-1"
          class="!w-full min-w-0"
          dir="auto"
          value={fieldProps.group.name}
          aria-label={language.t("navigation.tabGroup.name")}
          spellcheck={false}
          autocomplete="off"
          onBlur={(event) => {
            if (renaming() === fieldProps.group.id) commit(event.currentTarget.value)
          }}
          onKeyDown={(event) => {
            event.stopPropagation()

            if (event.key === "Enter") {
              event.preventDefault()
              commit(event.currentTarget.value)

              return
            }

            if (event.key !== "Escape") return
            event.preventDefault()
            setRenaming(undefined)
          }}
        />
      </div>
    )
  }

  function GroupHeader(headerProps: { id: string }) {
    const group = () => groupById(headerProps.id)

    const count = () => plans().find((plan) => plan.group === headerProps.id)?.tabs.length ?? 0

    return (
      <Show when={group()}>
        {(item) => (
          <Show when={renaming() !== headerProps.id} fallback={<GroupNameField group={item()} />}>
            <Menu.Context modal={false}>
              <div
                data-tab-group-header
                data-orientation={side() ? "vertical" : "horizontal"}
                data-group-key={`group:${headerProps.id}`}
                data-group-color={item().color}
                class="group/group-row relative flex min-w-0 shrink-0 select-none items-center gap-1.5 rounded-[6px]"
                classList={{ "w-full": side() }}
              >
                <Menu.Context.Trigger
                  as="button"
                  type="button"
                  aria-expanded={!collapsed(headerProps.id)}
                  onClick={() => toggle(headerProps.id)}
                  class="flex h-full min-w-0 flex-1 items-center gap-1.5 rounded-[6px] text-start focus-visible:-outline-offset-2"
                >
                  <Show
                    when={side()}
                    fallback={
                      <span data-tab-group-chip data-group-color={item().color} class="max-w-full min-w-0">
                        <span class="min-w-0 truncate" dir="auto">
                          {item().name}
                        </span>
                        <Show when={collapsed(headerProps.id)}>
                          <span data-slot="tab-group-chip-count">{count()}</span>
                        </Show>
                      </span>
                    }
                  >
                    <span class="flex size-4 shrink-0 items-center justify-center">
                      <GroupSquare color={item().color} />
                    </span>
                    <span
                      data-slot="tab-group-name"
                      class="min-w-0 truncate text-[13px] leading-[var(--line-height-compact)] font-medium text-v2-text-text-muted"
                      dir="auto"
                    >
                      {item().name}
                    </span>
                    <Show when={collapsed(headerProps.id) && count() > 0}>
                      <span class="shrink-0 text-[11px] leading-[var(--line-height-compact)] text-v2-text-text-faint">
                        {count()}
                      </span>
                    </Show>
                    <Icon
                      name="chevron-down"
                      class="ms-auto shrink-0 text-v2-icon-icon-muted opacity-0 transition-[transform,opacity] duration-[120ms] ease-out motion-reduce:transition-none group-hover/group-row:opacity-100"
                      classList={{ "-rotate-90 rtl:rotate-90 opacity-100": collapsed(headerProps.id) }}
                    />
                  </Show>
                </Menu.Context.Trigger>
                <Show when={side()}>
                  <Menu modal={false} gutter={4} placement="bottom-end">
                    <Menu.Trigger
                      as={IconButton}
                      variant="ghost-muted"
                      size="small"
                      data-group-menu-trigger
                      aria-label={language.t("navigation.group.options")}
                      icon={<Icon name="outline-dots" />}
                      class="shrink-0 opacity-0 group-hover/group-row:opacity-100 data-[expanded]:opacity-100"
                    />
                    <Menu.Portal>
                      <Menu.Content class="w-48" onCloseAutoFocus={(event) => renaming() && event.preventDefault()}>
                        <GroupMenuItems group={item()} />
                      </Menu.Content>
                    </Menu.Portal>
                  </Menu>
                </Show>
              </div>
              <Menu.Context.Portal>
                <Menu.Context.Content class="w-48" onCloseAutoFocus={(event) => renaming() && event.preventDefault()}>
                  <GroupMenuItems group={item()} />
                </Menu.Context.Content>
              </Menu.Context.Portal>
            </Menu.Context>
          </Show>
        )}
      </Show>
    )
  }

  const strip = () => (
    <TitlebarTabStrip
      orientation={side() ? "vertical" : "horizontal"}
      leading={leading()}
      sections={sections()}
      hidden={pins.holds}
      tabContextMenu={tabMenu}
      tabs={tabs.visible}
      currentTab={props.currentTab}
      onNavigate={(tab, el) => {
        tabs.select(tab)
        el?.scrollIntoView({ behavior: "instant", block: "nearest" })
      }}
      onClose={close}
      onCloseTabs={(items, keep) => tabs.closeTabs(items.map(tabKey), keep)}
      onReorder={(keys) => tabs.reorder(keys)}
    />
  )

  return (
    <div data-component="navigation-tabs" data-position={props.position} class="contents">
      <Show when={!side() && pins.visibleItems().length > 0}>
        <PinnedArea orientation="horizontal" />
      </Show>
      {strip()}
    </div>
  )
}
