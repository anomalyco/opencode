import {
  createEffect,
  createMemo,
  createSignal,
  createUniqueId,
  For,
  Match,
  onCleanup,
  Show,
  Switch,
  type JSX,
} from "solid-js"
import { ActivityRing } from "@opencode/ui/activity-ring"
import { createResizeObserver } from "@solid-primitives/resize-observer"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Keybind } from "@opencode/ui/keybind"
import { Loader } from "@opencode/ui/loader"
import { Menu } from "@opencode/ui/menu"
import { TextInput } from "@opencode/ui/text-input"
import { useLanguage } from "@/runtime/i18n/language"
import type { ServerConnection } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { useCommand } from "@/shell/commands/command"
import { SessionTabAvatarView } from "@/shell/layout/session-tab-avatar"
import { GroupSquare } from "@/shell/titlebar/pinned-area"
import { adjacentTabKey } from "@/shell/titlebar/tab-order"
import { createSessionRowNavigation } from "@/shell/titlebar/tab-strip"
import {
  type DateSection,
  GROUP_COLORS,
  NEXT_ATTENTION_COMMAND,
  type GroupColor,
  type ListView,
  type NavigationGroup,
  type NavigationKey,
  type NavigationSettings,
  type NavServer,
  type Row,
  type RowKey,
  type Section,
  type SectionHeading,
} from "./model"
import {
  NARROW_WIDTH,
  NavigationDraftRow,
  NavigationSessionRow,
  NavigationSubagentMore,
  ROW_LINK,
  type NavigationRowActions,
  type NavigationRowContext,
} from "./row"
import { shownLayout } from "./row-layout"
import "@/shell/titlebar/tab-groups.css"
import "@/shell/titlebar/titlebar.css"
import "./navigation.css"

export type NavigationListProps = NavigationRowActions & {
  view: ListView
  settings: NavigationSettings
  /** The clock rows measure their age against. */
  now: number
  /** In display order. Server names and icons show only with more than one. */
  servers: NavServer[]
  /** Manual groups, for the row menu's Add to group. */
  groups: NavigationGroup[]
  /** Shows a loader instead of the empty state while the first sessions load. */
  loading?: boolean
  onToggleSection: (id: string) => void
  onShowMore: (id: string) => void
  onNewSession: () => void
  /** The Filter button, at the end of the last action row (Settings). */
  options?: JSX.Element
  /** The shell's own sidebar buttons (All sessions, Automations, Settings), after New session. */
  actions?: JSX.Element
  /** Under the actions, such as an inline search field. */
  search?: JSX.Element
} & NavigationGroupActions

/** The group header menu; each item shows only when its handler is given. */
export type NavigationGroupActions = {
  onRenameGroup?: (id: string, name: string) => void
  onRecolorGroup?: (id: string, color: GroupColor) => void
  onUngroup?: (id: string) => void
  onEditProject?: (server: ServerConnection.Key, projectID: string) => void
  onCloseProject?: (server: ServerConnection.Key, projectID: string) => void
  /** Marks every session a section holds read or unread, from its header's menu. */
  onMarkSectionRead?: (keys: NavigationKey[], read: boolean) => void
}

const NEEDS_YOU = new Set(["approval", "question", "unread", "failed"])

/**
 * The New navigation Sessions list: New session and the shell's actions (with Filter at the end of the last), then drafts,
 * Pinned, the grouped list and Archived in one scroller; the Running shelf stays pinned to the bottom edge, like the
 * Inbox Working shelf. Renders a `ListView` only; every change goes back through the props.
 */
export function NavigationList(props: NavigationListProps) {
  const language = useLanguage()

  const command = useCommand()

  const [width, setWidth] = createSignal(280)

  let root: HTMLDivElement | undefined

  let scroller: HTMLDivElement | undefined

  // The last row keyboard or pointer focus was on, which keeps the list's one Tab stop.
  let focused: RowKey | undefined

  createResizeObserver(
    () => root,
    (rect) => setWidth(rect.width),
  )

  const rows = createMemo(() => {
    const map = new Map<RowKey, Row>()

    props.view.sections.forEach((section) => section.rows.forEach((row) => map.set(row.key, row)))

    return map
  })

  const sections = createMemo(() => new Map(props.view.sections.map((section) => [section.id, section])))

  const shelf = () => props.view.sections.find((section) => section.kind === "working")

  const selected = () => props.view.order.find((key) => rows().get(key)?.selected)

  const links = () => Array.from(root?.querySelectorAll<HTMLElement>(ROW_LINK) ?? [])

  const keyOf = (link: Element) => link.closest<HTMLElement>('[data-slot="navigation-row"]')?.dataset.row

  const linkOf = (key: RowKey | undefined) => links().find((link) => keyOf(link) === key)

  // Roving focus: Tab enters the list on one row, the arrow keys move within it.
  const syncTabStops = () => {
    const all = links()

    const stop = linkOf(focused) ?? linkOf(selected()) ?? all[0]

    all.forEach((link) => (link.tabIndex = link === stop ? 0 : -1))
  }

  let frame: number | undefined

  const scheduleTabStops = () => {
    if (frame !== undefined) cancelAnimationFrame(frame)
    frame = requestAnimationFrame(() => {
      frame = undefined
      syncTabStops()
    })
  }

  onCleanup(() => {
    if (frame !== undefined) cancelAnimationFrame(frame)
  })

  createEffect(() => {
    props.view
    props.settings.rowDetails
    scheduleTabStops()
  })

  // Rows can re-render or move after an action, so focus waits a frame and finds the row again by key.
  const focusRow = (key: RowKey | undefined) =>
    requestAnimationFrame(() => {
      const link = linkOf(key)

      if (link) return link.focus({ preventScroll: false })

      scroller?.focus({ preventScroll: true })
    })

  const remove = (key: NavigationKey) => {
    const order = props.view.order

    const index = order.indexOf(key)

    focused = order[index + 1] ?? order[index - 1]
    props.onDelete(key)
    focusRow(focused)
  }

  const navigate = (key: RowKey, reveal: boolean) => {
    props.onOpen(key)

    if (reveal) requestAnimationFrame(() => linkOf(key)?.scrollIntoView({ block: "nearest" }))
  }

  const hints = createSessionRowNavigation({
    keys: () => props.view.order,
    current: selected,
    // Next unread also stops at sessions that need you.
    unread: (key) => {
      const row = rows().get(key)

      return row?.kind === "session" && NEEDS_YOU.has(row.status)
    },
    navigate,
  })

  const needsYou = (key: RowKey) => {
    const row = rows().get(key)

    return row?.kind === "session" && row.request !== undefined
  }

  // Next needs you skips unread rows; with nothing selected it starts at the top.
  command.register("navigation-next-attention", () => [
    {
      ...NEXT_ATTENTION_COMMAND,
      category: language.t("command.category.session"),
      title: language.t("command.session.next.attention"),
      onSelect: () => {
        const order = props.view.order

        const current = selected()

        const key = current ? adjacentTabKey(order, current, 1, needsYou) : order.find(needsYou)

        if (key) navigate(key, true)
      },
    },
  ])

  const ctx: NavigationRowContext = {
    actions: props,
    get groups() {
      return props.groups
    },
    get servers() {
      return props.servers
    },
    get now() {
      return props.now
    },
    get layout() {
      return shownLayout(props.settings)
    },
    get narrow() {
      return width() < NARROW_WIDTH
    },
    shortcut: (key) => {
      const index = props.view.order.indexOf(key)

      return index !== -1 && index < 9 ? index + 1 : undefined
    },
    remove,
    focusRow,
  }

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return

    if (!(event.target instanceof Element) || event.target.matches("input, [contenteditable]")) return

    const all = links()

    // From a row's link or its other controls, such as a draft's close button.
    const key = keyOf(event.target)

    const index = all.findIndex((link) => keyOf(link) === key)

    if (key === undefined || index === -1) return

    const next = (() => {
      if (event.key === "Home") return 0

      if (event.key === "End") return all.length - 1

      if (event.key === "ArrowUp") return Math.max(0, index - 1)

      if (event.key === "ArrowDown") return Math.min(all.length - 1, index + 1)
    })()

    if (next === undefined) return
    event.preventDefault()
    all[next].focus({ preventScroll: true })
    all[next].scrollIntoView({ block: "nearest" })
  }

  const onFocusIn = (event: FocusEvent) => {
    if (!(event.target instanceof Element) || !event.target.matches(ROW_LINK)) return
    focused = keyOf(event.target)
    syncTabStops()
  }

  return (
    <div
      ref={root}
      data-component="navigation-list"
      data-details={ctx.layout ? "detailed" : "compact"}
      data-shortcut-hints={hints() ? "" : undefined}
      data-narrow={ctx.narrow ? "" : undefined}
      class="flex size-full min-h-0 flex-col [app-region:no-drag]"
      onKeyDown={onKeyDown}
      onFocusIn={onFocusIn}
    >
      <div
        class="relative flex w-full shrink-0 flex-col gap-[3px]"
        classList={{ "[&>button:last-of-type]:pe-8": !!props.options }}
      >
        <div data-slot="navigation-new-session-row" class="relative flex w-full">
          <ListAction
            action="navigation-new-session"
            icon="edit"
            label={language.t("command.session.new")}
            keybind={command.keybindParts("tab.new")}
            onClick={props.onNewSession}
          />
        </div>
        {props.actions}
        <Show when={props.options}>
          <div class="absolute end-0 bottom-0 flex h-7 items-center pe-0.5">{props.options}</div>
        </Show>
      </div>
      <Show when={props.search} fallback={<div class="h-2 w-full shrink-0" aria-hidden="true" />}>
        <div class="flex w-full shrink-0 flex-col py-2">{props.search}</div>
      </Show>
      <div
        ref={scroller}
        data-slot="navigation-scroll"
        data-scrollable
        data-focus-scope
        tabIndex={-1}
        aria-label={language.t("sidebar.sessions")}
        role="region"
        class="no-scrollbar flex min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto pb-1 outline-none"
      >
        <div class="flex shrink-0 flex-col gap-3 pb-2.5">
          <Switch>
            <Match when={props.view.empty && props.loading}>
              <div class="flex justify-center p-2">
                <Loader role="img" aria-hidden="false" aria-label={language.t("common.loading")} />
              </div>
            </Match>
            <Match when={props.view.empty}>
              <div data-slot="navigation-empty" class="flex flex-col gap-1 px-2 py-2 text-[13px] leading-4">
                <span class="font-medium text-v2-text-text-muted">{language.t("navigation.empty.title")}</span>
                <span class="text-v2-text-text-faint">{language.t("navigation.empty.description")}</span>
              </div>
            </Match>
          </Switch>
          {/* Keyed by id so a new view doesn't remount sections and their rows. */}
          <For each={props.view.sections.flatMap((section) => (section.kind === "working" ? [] : [section.id]))}>
            {(id) => (
              <Show when={sections().get(id)}>
                {(section) => (
                  <SectionView
                    ctx={ctx}
                    section={section()}
                    rows={rows()}
                    groupActions={props}
                    onToggle={() => props.onToggleSection(id)}
                    onMore={() => props.onShowMore(id)}
                  />
                )}
              </Show>
            )}
          </For>
        </div>
      </div>
      <Show when={shelf()}>
        {(section) => (
          <div data-slot="navigation-running-shelf" class="relative flex max-h-[40%] shrink-0 flex-col pt-[7px]">
            <span aria-hidden="true" data-slot="navigation-running-divider" />
            <div data-scrollable data-focus-scope class="no-scrollbar flex min-h-0 flex-col overflow-y-auto">
              <SectionView
                ctx={ctx}
                section={section()}
                rows={rows()}
                groupActions={props}
                onToggle={() => props.onToggleSection(section().id)}
                onMore={() => props.onShowMore(section().id)}
              />
            </div>
          </div>
        )}
      </Show>
    </div>
  )
}

function SectionView(props: {
  ctx: NavigationRowContext
  section: Section
  rows: Map<RowKey, Row>
  groupActions: NavigationGroupActions
  onToggle: () => void
  onMore: () => void
}) {
  const language = useLanguage()

  const global = useGlobal()

  const headerId = createUniqueId()

  const [renaming, setRenaming] = createSignal(false)

  const group = () => (props.section.heading?.type === "group" ? props.section.heading.group : undefined)

  const actions = () => props.groupActions

  const project = () => {
    const heading = props.section.heading

    return heading?.type === "project" && heading.projectID
      ? { server: heading.server, projectID: heading.projectID }
      : undefined
  }

  const marks = () =>
    !!actions().onMarkSectionRead && (props.section.unread.length > 0 || props.section.read.length > 0)

  const hasMenu = () =>
    marks() ||
    (!!group() && !!(actions().onRenameGroup || actions().onRecolorGroup || actions().onUngroup)) ||
    (!!project() && !!(actions().onEditProject || actions().onCloseProject))

  const stopRenaming = () => {
    setRenaming(false)
    requestAnimationFrame(() => document.getElementById(headerId)?.focus())
  }

  const groupMenu = () => (
    <>
      <Show when={group()}>
        {(item) => <GroupMenuItems group={item()} actions={actions()} onRename={() => setRenaming(true)} />}
      </Show>
      <Show when={project()}>{(item) => <ProjectMenuItems {...item()} actions={actions()} />}</Show>
      <Show when={marks() && actions().onMarkSectionRead}>
        {(mark) => (
          <>
            <Show when={group() || project()}>
              <Menu.Separator />
            </Show>
            <Show when={props.section.unread.length > 0}>
              <Menu.Item data-action="navigation-section-mark-read" onSelect={() => mark()(props.section.unread, true)}>
                {language.t("navigation.section.markAllRead")}
              </Menu.Item>
            </Show>
            <Show when={props.section.read.length > 0}>
              <Menu.Item
                data-action="navigation-section-mark-unread"
                onSelect={() => mark()(props.section.read, false)}
              >
                {language.t("navigation.section.markAllUnread")}
              </Menu.Item>
            </Show>
          </>
        )}
      </Show>
    </>
  )

  const label = () => headingLabel(props.section.heading, (key) => language.t(key))

  const projectLeading = (heading: Extract<SectionHeading, { type: "project" }>) => {
    const ctx = global.serverCtx(heading.server)

    const project = ctx?.projects.list().find((item) => item.id === heading.projectID)

    const first = props.section.rows.find((row) => row.kind === "session")

    const directory = project?.worktree ?? (first?.kind === "session" ? first.session.directory : undefined)

    if (!heading.projectID || !directory) return

    return <SessionTabAvatarView project={project} directory={directory} unread={false} />
  }

  const leading = () => {
    const heading = props.section.heading

    if (heading?.type === "group")
      return (
        <span data-slot="navigation-group-mark" data-group-color={heading.group.color} aria-hidden="true">
          <GroupSquare color={heading.group.color} />
        </span>
      )

    if (heading?.type === "project") return projectLeading(heading)

    if (heading?.type === "server") return <Icon name="server" class="shrink-0 text-v2-icon-icon-muted" />
  }

  return (
    <div
      role="group"
      data-section={props.section.id}
      data-kind={props.section.kind}
      data-collapsed={props.section.collapsed && props.section.rows.length === 0 ? "" : undefined}
      aria-label={label() === undefined ? language.t("sidebar.sessions") : undefined}
      aria-labelledby={label() === undefined ? undefined : headerId}
      class="flex shrink-0 flex-col"
    >
      <Show when={label()}>
        {(text) => (
          <Show
            when={!renaming() || !group()}
            fallback={
              <Show when={group()}>
                {(item) => (
                  <GroupNameField
                    group={item()}
                    onCommit={(name) => {
                      if (name !== item().name) actions().onRenameGroup?.(item().id, name)
                      stopRenaming()
                    }}
                    onCancel={stopRenaming}
                  />
                )}
              </Show>
            }
          >
            <SectionHeader
              id={headerId}
              label={text()}
              leading={leading()}
              collapsible={props.section.collapsible}
              collapsed={props.section.collapsed}
              mark={props.section.collapsed ? props.section.hiddenMark : undefined}
              tray={props.section.heading?.type === "running"}
              trayLabel={
                props.section.collapsed && props.section.running > 0
                  ? language.plural("navigation.running", props.section.running)
                  : undefined
              }
              menu={hasMenu() ? groupMenu : undefined}
              renaming={renaming()}
              onToggle={props.onToggle}
            />
          </Show>
        )}
      </Show>
      <Show when={props.section.rows.length > 0}>
        <div
          data-titlebar-tab-list
          data-orientation="vertical"
          data-group-rail={
            props.section.heading?.type === "group" ? (props.ctx.layout ? "detailed" : "compact") : undefined
          }
          class="flex w-full min-w-0 flex-col"
        >
          <For each={props.section.rows.map((row) => row.key)}>
            {(key) => (
              <Switch>
                <Match when={sessionRow(props.rows.get(key))}>
                  {(row) => (
                    <>
                      <NavigationSessionRow ctx={props.ctx} row={row()} section={props.section} />
                      <For each={row().more?.toSorted((a, b) => b.depth - a.depth)}>
                        {(more) => <NavigationSubagentMore ctx={props.ctx} section={props.section} more={more} />}
                      </For>
                    </>
                  )}
                </Match>
                <Match when={draftRow(props.rows.get(key))}>
                  {(row) => <NavigationDraftRow ctx={props.ctx} row={row()} />}
                </Match>
              </Switch>
            )}
          </For>
        </div>
      </Show>
      <Show when={props.section.more > 0 && !props.section.collapsed}>
        <Button
          variant="ghost-muted"
          size="normal"
          class="w-full justify-start px-2 focus-visible:-outline-offset-2"
          onClick={() => props.onMore()}
        >
          {language.t("navigation.section.showMore")}
        </Button>
      </Show>
    </div>
  )
}

const sessionRow = (row: Row | undefined) => (row?.kind === "session" ? row : undefined)

const draftRow = (row: Row | undefined) => (row?.kind === "draft" ? row : undefined)

type HeadingKey =
  | "navigation.section.pinned"
  | "navigation.section.attention"
  | "navigation.section.running"
  | "navigation.section.recent"
  | "navigation.section.archived"
  | "navigation.section.noProject"
  | `navigation.section.date.${DateSection}`

function headingLabel(heading: SectionHeading | undefined, t: (key: HeadingKey) => string) {
  if (!heading) return

  if (heading.type === "pinned") return t("navigation.section.pinned")

  if (heading.type === "status") return t(`navigation.section.${heading.status}`)

  if (heading.type === "project") return heading.projectID ? heading.name : t("navigation.section.noProject")

  if (heading.type === "server") return heading.name

  if (heading.type === "date") return t(`navigation.section.date.${heading.date}`)

  if (heading.type === "group") return heading.group.name

  if (heading.type === "running") return t("navigation.section.running")

  return t("navigation.section.archived")
}

/** The Recent heading (`GroupHeader`) with a leading project avatar, group square or server icon. */
function SectionHeader(props: {
  id: string
  label: string
  leading: JSX.Element
  collapsible: boolean
  collapsed: boolean
  mark: "attention" | "unread" | "working" | undefined
  /**
   * The Running tray at the bottom: a chevron at the end, in the column of the other headers' marks, that points up
   * while collapsed; while collapsed it says how many are running, followed by the activity ring.
   */
  tray?: boolean
  /** What a collapsed Running tray says in place of its name, such as "4 running". */
  trayLabel?: string
  /** The header's menu items, for its options button and its context menu. */
  menu?: () => JSX.Element
  /** Keeps focus off the header while its rename field takes over. */
  renaming?: boolean
  onToggle: () => void
}) {
  const language = useLanguage()

  const leading = () => (
    <Show when={props.leading}>
      <span data-slot="navigation-section-leading" class="flex size-4 shrink-0 items-center justify-center">
        {props.leading}
      </span>
    </Show>
  )

  const holdFocus = (event: Event) => {
    if (props.renaming) event.preventDefault()
  }

  const body = () => (
    <>
      <Show
        when={props.collapsible}
        fallback={
          <div
            id={props.id}
            class="flex h-6 min-w-0 flex-1 items-center gap-2 ps-2 text-[13px] leading-4 font-medium text-v2-text-text-faint"
            classList={{ "pe-2": !props.menu, "pe-8": !!props.menu }}
          >
            {leading()}
            <span class="min-w-0 truncate">{props.label}</span>
          </div>
        }
      >
        <button
          type="button"
          id={props.id}
          aria-expanded={!props.collapsed}
          class="group/toggle flex h-6 min-w-0 flex-1 items-center gap-1 rounded-[6px] ps-2 text-start text-[13px] leading-4 font-medium text-v2-text-text-faint hover:text-v2-text-text-base focus-visible:-outline-offset-2"
          classList={{ "pe-8": !props.tray, "pe-2": !!props.tray }}
          onClick={() => props.onToggle()}
        >
          {leading()}
          <span class="min-w-0 truncate" classList={{ "ms-1": !!props.leading }}>
            {props.trayLabel ?? props.label}
          </span>
          <Show
            when={props.tray}
            fallback={
              <Icon
                name="fill-triangle-down"
                class="shrink-0 text-v2-icon-icon-muted transition-transform motion-reduce:transition-none"
                classList={{ "-rotate-90 rtl:rotate-90": props.collapsed }}
              />
            }
          >
            <Show when={props.trayLabel}>
              <ActivityRing class="ms-1 shrink-0 text-v2-icon-icon-muted" />
            </Show>
            <span class="min-w-0 flex-1" />
            <Icon
              name="chevron-down"
              size="small"
              class="shrink-0 text-v2-icon-icon-muted transition-transform motion-reduce:transition-none"
              classList={{ "rotate-180": props.collapsed }}
            />
          </Show>
        </button>
      </Show>
      <Show when={!props.tray && props.mark}>
        {(value) => (
          <span
            aria-hidden="true"
            data-slot="navigation-section-mark"
            class="pointer-events-none absolute inset-y-0 end-2 flex w-4 items-center justify-center"
            classList={{
              "group-hover/header:opacity-0 group-focus-within/header:opacity-0 group-has-[[data-expanded]]/header:opacity-0":
                !!props.menu,
            }}
          >
            <Show when={value() !== "working"} fallback={<ActivityRing class="shrink-0 text-v2-icon-icon-muted" />}>
              <span
                class="size-[7px] rounded-full"
                classList={{
                  "bg-v2-background-bg-accent": value() === "unread",
                  "bg-v2-state-fg-warning": value() === "attention",
                }}
              />
            </Show>
          </span>
        )}
      </Show>
      <Show when={props.menu}>
        {(items) => (
          <div class="absolute inset-y-0 end-0.5 flex items-center">
            <Menu modal={false} gutter={4} placement="bottom-end">
              <Menu.Trigger
                as={IconButton}
                variant="ghost-muted"
                size="small"
                data-action="navigation-group-options"
                aria-label={language.t("navigation.group.options")}
                icon={<Icon name="outline-dots" />}
                class="shrink-0 opacity-0 group-hover/header:opacity-100 group-focus-within/header:opacity-100 data-[expanded]:opacity-100"
              />
              <Menu.Portal>
                <Menu.Content class="w-48" onCloseAutoFocus={holdFocus}>
                  {items()()}
                </Menu.Content>
              </Menu.Portal>
            </Menu>
          </div>
        )}
      </Show>
    </>
  )

  return (
    <Show
      when={props.menu}
      fallback={
        <div data-slot="navigation-section-header" class="group/header relative flex h-6 shrink-0 items-center">
          {body()}
        </div>
      }
    >
      {(items) => (
        <Menu.Context modal={false}>
          <Menu.Context.Trigger
            as="div"
            data-slot="navigation-section-header"
            class="group/header relative flex h-6 shrink-0 items-center"
          >
            {body()}
          </Menu.Context.Trigger>
          <Menu.Context.Portal>
            <Menu.Context.Content class="w-48" onCloseAutoFocus={holdFocus}>
              {items()()}
            </Menu.Context.Content>
          </Menu.Context.Portal>
        </Menu.Context>
      )}
    </Show>
  )
}

/** Rename group, Group color and Ungroup: the same items as a tab group's header (`NavigationTabs`). */
function GroupMenuItems(props: { group: NavigationGroup; actions: NavigationGroupActions; onRename: () => void }) {
  const language = useLanguage()

  return (
    <>
      <Show when={props.actions.onRenameGroup}>
        <Menu.Item onSelect={() => props.onRename()}>{language.t("navigation.tabGroup.rename")}</Menu.Item>
      </Show>
      <Show when={props.actions.onRecolorGroup}>
        {(recolor) => (
          <Menu.Sub gutter={4} overflowPadding={16} overlap>
            <Menu.SubTrigger class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted">
              <span>{language.t("navigation.tabGroup.colorMenu")}</span>
            </Menu.SubTrigger>
            <Menu.Portal>
              <Menu.SubContent class="min-w-[140px]">
                <Menu.RadioGroup
                  value={props.group.color}
                  onChange={(value) => {
                    const color = GROUP_COLORS.find((item) => item === value)

                    if (color) recolor()(props.group.id, color)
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
        )}
      </Show>
      <Show when={props.actions.onUngroup}>
        {(ungroup) => (
          <>
            <Show when={props.actions.onRenameGroup || props.actions.onRecolorGroup}>
              <Menu.Separator />
            </Show>
            <Menu.Item onSelect={() => ungroup()(props.group.id)}>
              {language.t("navigation.tabGroup.ungroup")}
            </Menu.Item>
          </>
        )}
      </Show>
    </>
  )
}

/** Edit project and Close, for a project section's header. */
function ProjectMenuItems(props: { server: ServerConnection.Key; projectID: string; actions: NavigationGroupActions }) {
  const language = useLanguage()

  return (
    <>
      <Show when={props.actions.onEditProject}>
        {(edit) => (
          <Menu.Item onSelect={() => edit()(props.server, props.projectID)}>
            {language.t("dialog.project.edit.title")}
          </Menu.Item>
        )}
      </Show>
      <Show when={props.actions.onCloseProject}>
        {(close) => (
          <>
            <Show when={props.actions.onEditProject}>
              <Menu.Separator />
            </Show>
            <Menu.Item onSelect={() => close()(props.server, props.projectID)}>{language.t("common.close")}</Menu.Item>
          </>
        )}
      </Show>
    </>
  )
}

/** The group header's inline rename: Enter or leaving saves a non-empty name, Escape cancels. */
function GroupNameField(props: { group: NavigationGroup; onCommit: (name: string) => void; onCancel: () => void }) {
  const language = useLanguage()

  // Enter and Escape unmount the field, and its blur must not commit a second time.
  let done = false

  const commit = (value: string) => {
    if (done) return
    done = true

    const name = value.trim()

    if (!name) return props.onCancel()

    props.onCommit(name)
  }

  return (
    <div data-slot="navigation-group-rename" class="flex h-6 w-full min-w-0 shrink-0 items-center">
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
        value={props.group.name}
        aria-label={language.t("navigation.tabGroup.name")}
        spellcheck={false}
        autocomplete="off"
        onBlur={(event) => commit(event.currentTarget.value)}
        onKeyDown={(event) => {
          event.stopPropagation()

          if (event.key === "Enter") {
            event.preventDefault()
            commit(event.currentTarget.value)

            return
          }

          if (event.key !== "Escape") return
          event.preventDefault()
          done = true
          props.onCancel()
        }}
      />
    </div>
  )
}

/** The sidebar's action button (`SidebarAction` in titlebar.tsx). */
function ListAction(props: { action: string; icon: string; label: string; keybind: string[]; onClick: () => void }) {
  return (
    <button
      type="button"
      data-titlebar-tab-action
      data-action={props.action}
      class="group flex h-7 w-full shrink-0 items-center gap-2 rounded-[6px] px-2 text-[13px] leading-[var(--line-height-compact)] text-v2-text-text-faint hover:text-v2-text-text-base"
      aria-label={props.label}
      onClick={() => props.onClick()}
    >
      <Icon name={props.icon} class="shrink-0" />
      <span class="min-w-0 truncate">{props.label}</span>
      <Show when={props.keybind.length > 0}>
        <div class="ms-auto hidden shrink-0 group-hover:block group-focus-visible:block" aria-hidden="true">
          <Keybind keys={props.keybind} variant="neutral" dir="ltr" />
        </div>
      </Show>
    </button>
  )
}
