import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show, type JSX } from "solid-js"
import type { SessionInfo } from "@opencode/client/promise"
import { ActivityRing } from "@opencode/ui/activity-ring"
import { useDialog } from "@opencode/ui/context/dialog"
import { Icon } from "@opencode/ui/icon"
import { Menu } from "@opencode/ui/menu"
import { displayName } from "@opencode/ui/project-avatar"
import { Tooltip } from "@opencode/ui/tooltip"
import { getFilename } from "@opencode/util/path"
import { useLanguage } from "@/runtime/i18n/language"
import { useGlobal } from "@/runtime/server/runtime"
import { SessionReadMenuItem } from "@/session/session-read-menu-item"
import { SessionTabAvatarView } from "@/shell/layout/session-tab-avatar"
import { draftHref, tabHref } from "@/shell/tabs/tabs"
import { GroupSquare } from "@/shell/titlebar/pinned-area"
import { DeleteSessionDialog } from "@/shell/titlebar/recent-sessions"
import {
  isSidebarSelectionModifier,
  SidebarBulkMenuItems,
  sidebarSelectableItem,
  useSidebarSelection,
  type SidebarSelectableHandlers,
} from "@/shell/titlebar/sidebar-selection"
import { DraftTabItem, TabNavItem } from "@/shell/titlebar/tab-nav"
import { sessionTabTitle } from "@/shell/titlebar/tab-title"
import type {
  DraftKey,
  DraftRow,
  FormItem,
  ItemForm,
  NavigationGroup,
  NavigationKey,
  NavServer,
  RowItem,
  RowKey,
  RowLayout,
  Section,
  SessionRow,
  Status,
} from "./model"
import { layoutLines } from "./row-layout"

/** What a row can do. The list passes its own props; every write goes back to the caller. */
export type NavigationRowActions = {
  onOpen: (key: RowKey) => void
  onPin: (key: NavigationKey, pinned: boolean) => void
  /** Moves the session into a manual group, or out of every group with `group: undefined`. */
  onAssignGroup: (key: NavigationKey, group: string | undefined) => void
  /** New group… from the row menu: a new manual group holding this session. */
  onNewGroup: (key: NavigationKey) => void
  /** Detailed rows rename through this; Compact rows save through the row (`TabNavItem`). */
  onRename: (key: NavigationKey, title: string) => void
  /** After the confirmation dialog. */
  onDelete: (key: NavigationKey) => void
  onCloseDraft: (key: DraftKey) => void
  /** Archives with `archived: true`, restores otherwise; for sidebar multi-select's bulk actions. */
  onArchive?: (key: NavigationKey, archived: boolean) => void
  /** Hide until reply; for sidebar multi-select's bulk actions. */
  onHide?: (key: NavigationKey) => void
  /** For sidebar multi-select's bulk actions. */
  onMarkRead?: (key: NavigationKey, read: boolean) => void
  /** The row menu's Hide until reply and Archive items, each placed in `ROW_ACTIONS` order. */
  rowMenu?: (row: SessionRow, item: "hideUntilReply" | "archive") => JSX.Element
  /** Inline row buttons at the row's end. */
  rowActions?: (row: SessionRow) => JSX.Element
}

/** What the list shares with every row. */
export type NavigationRowContext = {
  actions: NavigationRowActions
  groups: NavigationGroup[]
  servers: NavServer[]
  now: number
  /** The row layout Detailed and Custom rows draw; undefined for Compact. */
  layout: RowLayout | undefined
  /** Below `NARROW_WIDTH`. */
  narrow: boolean
  /** ⌘1–9 number for a row, following `ListView.order`. */
  shortcut: (key: RowKey) => number | undefined
  /** Deletes, then moves focus to the row that takes its place. */
  remove: (key: NavigationKey) => void
  focusRow: (key: RowKey) => void
}

/** Every row's link, compact and detailed: keyboard navigation, roving focus and ⌘1–9 reveal find rows by these. */
export const ROW_LINK = '[data-slot="navigation-row"] :is([data-titlebar-tab-link], [data-slot="navigation-row-link"])'

/** Below this sidebar width the list is narrow. */
export const NARROW_WIDTH = 200

/**
 * Subagent rows show no icon but keep its empty slot, so one level of nesting already starts a child's title just past
 * its parent's icon; each deeper level adds one avatar slot. A guide line runs through the empty slot. Where parents
 * show no icon either, children indent by a fixed step and the line runs under the parent's title, or through the
 * project avatar when it leads one of the row's lines.
 */
const INDENT = { compact: 22, layout: 24, iconless: 16, named: 22 }

/** Where the guide line sits in the first empty slot: the centre of the parent's icon, or the start of its title. */
const GUIDE = { compact: 15.5, layout: 15.5, iconless: 8, named: 15.5 }

/** Statuses that take the time slot as a mark with no word. Unread keeps the age and a dot follows it. */
const SLOT_STATUSES: Status[] = ["working", "approval", "question", "failed"]

/**
 * One session. Compact is the one-line row (`TabNavItem`); Detailed draws `ctx.layout`, the Inbox
 * card's two lines by default. Status is a mark only. Subagent rows draw the same layout as their parents.
 */
export function NavigationSessionRow(props: { ctx: NavigationRowContext; row: SessionRow; section: Section }) {
  const language = useLanguage()

  const global = useGlobal()

  const dialog = useDialog()

  const session = () => props.row.session

  const key = () => props.row.key

  // The server's own copy when it has one, so rename, export and read state act on the real session.
  const info = createMemo((): SessionInfo => {
    const current = session()

    const cached = global.serverCtx(current.server)?.data.session.get(current.id)

    if (cached) return cached

    return {
      id: current.id,
      parentID: current.parentID,
      projectID: current.projectID ?? "global",
      location: { directory: current.directory },
      title: current.title,
      outcome: current.status === "failed" ? "failed" : undefined,
      time: {
        created: current.created,
        updated: current.activity,
        busy: current.runSince,
        idle: current.status === "working" ? undefined : current.activity,
        viewed: current.status === "unread" || current.status === "failed" ? undefined : current.activity,
      },
      cost: 0,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    }
  })

  const underProject = () => props.section.heading?.type === "project"

  const nesting = () => nestingOf(props.ctx, props.section)

  const indent = () => indentAt(nesting(), props.row.depth)

  const guideAt = (depth: number) => guideFor(nesting(), depth)

  // The last child ends the line at the bottom of its title, by the row's padding: 6px in Compact rows, 8px in Detailed.
  const guideEnd = () => {
    const rows = props.section.rows

    const next = rows[rows.findIndex((row) => row.key === key()) + 1]

    if (next?.kind === "session" && next.depth >= props.row.depth) return 0

    // A View all row below continues the line.
    if (props.row.more?.some((more) => more.depth === props.row.depth)) return 0

    return props.ctx.layout ? 8 : 6
  }

  // A parent carries the top of its children's line, from just below its icon (or title) down to its first child.
  const stem = () => {
    const rows = props.section.rows

    const next = rows[rows.findIndex((row) => row.key === key()) + 1]

    if (next?.kind !== "session" || next.depth <= props.row.depth) return

    // Below the icon by the same gap as above the next row's icon: 6px in Compact rows, 8px in Detailed ones.
    if (!props.ctx.layout) return 22 + 6

    // Below the project's avatar: the row's padding, the lines above it with their gaps, the avatar, then the gap.
    const line = props.ctx.layout ? avatarLine(props.ctx.layout) : undefined

    if (nesting() === "named" && line !== undefined) return 8 + line * 22 + 16 + 8

    if (props.row.depth > 0 || nesting() === "layout") return 24 + 8
  }

  const hideIcon = () => underProject() || props.row.depth > 0

  // Detailed rows drop the icon and its indent, so titles line up with headings; subagent rows keep the slot.
  const headed = () => props.row.depth === 0

  const confirmDelete = () =>
    void dialog.show(() => <DeleteSessionDialog title={session().title} onConfirm={() => props.ctx.remove(key())} />)

  const menu = (rename: () => void): JSX.Element => (
    <>
      <Menu.Item onSelect={() => props.ctx.actions.onOpen(key())}>{language.t("common.open")}</Menu.Item>
      <Menu.Separator />
      <SessionReadMenuItem server={session().server} session={info()} />
      <Show when={props.ctx.actions.rowMenu}>{(extra) => extra()(props.row, "hideUntilReply")}</Show>
      <Menu.Item onSelect={() => props.ctx.actions.onPin(key(), !props.row.pinned)}>
        {language.t(props.row.pinned ? "sidebar.recent.unpin" : "sidebar.recent.pin")}
      </Menu.Item>
      <Menu.Sub gutter={4} overflowPadding={16} overlap>
        <Menu.SubTrigger class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted">
          <span>{language.t("navigation.tabGroup.add")}</span>
        </Menu.SubTrigger>
        <Menu.Portal>
          <Menu.SubContent class="min-w-[164px]">
            <Menu.Item onSelect={() => props.ctx.actions.onNewGroup(key())}>
              <Icon name="plus" />
              <span>{language.t("navigation.tabGroup.new")}</span>
            </Menu.Item>
            <Show when={props.ctx.groups.length > 0}>
              <Menu.Separator />
            </Show>
            <For each={props.ctx.groups}>
              {(group) => (
                <Menu.CheckboxItem
                  closeOnSelect
                  checked={props.row.group?.id === group.id}
                  onChange={(checked) => props.ctx.actions.onAssignGroup(key(), checked ? group.id : undefined)}
                >
                  <GroupSquare color={group.color} />
                  <span class="min-w-0 truncate" dir="auto">
                    {group.name}
                  </span>
                </Menu.CheckboxItem>
              )}
            </For>
            <Show when={props.row.group}>
              <Menu.Separator />
              <Menu.Item onSelect={() => props.ctx.actions.onAssignGroup(key(), undefined)}>
                <span>{language.t("navigation.tabGroup.remove")}</span>
              </Menu.Item>
            </Show>
          </Menu.SubContent>
        </Menu.Portal>
      </Menu.Sub>
      <Show when={props.ctx.actions.rowMenu}>{(extra) => extra()(props.row, "archive")}</Show>
      <Menu.Separator />
      <Menu.Item onSelect={rename}>{language.t("common.rename")}</Menu.Item>
      <Menu.Item onSelect={confirmDelete}>{language.t("common.delete")}…</Menu.Item>
    </>
  )

  return (
    <div
      data-titlebar-tab-slot
      data-orientation="vertical"
      data-active={props.row.selected}
      data-slot="navigation-row"
      data-row={key()}
      data-status={props.row.status}
      data-selected={props.row.selected ? "" : undefined}
      data-surfaced={props.row.surfaced ? "" : undefined}
      data-archived={props.row.archived ? "" : undefined}
      data-subagent={props.row.depth > 0 ? "" : undefined}
      data-under-project={underProject() ? "" : undefined}
      data-details={props.ctx.layout ? "detailed" : "compact"}
      class="relative flex w-full shrink-0"
      style={{ "padding-inline-start": indent() ? `${indent()}px` : undefined }}
    >
      <Show when={props.row.depth > 0}>
        <span
          aria-hidden="true"
          data-slot="navigation-subagent-guide"
          class="pointer-events-none absolute top-0 z-[1] w-px bg-v2-border-border-strong"
          style={{ "inset-inline-start": `${guideAt(props.row.depth)}px`, bottom: `${guideEnd()}px` }}
        />
      </Show>
      <Show when={stem()}>
        {(top) => (
          <span
            aria-hidden="true"
            data-slot="navigation-subagent-stem"
            data-nesting={nesting()}
            class="pointer-events-none absolute bottom-0 z-[1] w-px bg-v2-border-border-strong"
            style={{ top: `${top()}px`, "inset-inline-start": `${guideAt(props.row.depth + 1)}px` }}
          />
        )}
      </Show>
      <Show
        when={props.ctx.layout}
        fallback={
          <TabNavItem
            href={tabHref({ type: "session", server: session().server, sessionId: session().id })}
            server={session().server}
            session={info()}
            preparing={false}
            label={(() => {
              if (props.row.surfaced && session().archived) return language.t("navigation.section.archived")

              if (props.row.archived && !session().archived) return language.t("navigation.archived.hidden")
            })()}
            hideAvatar={hideIcon()}
            unread={props.row.status === "unread" || props.row.status === "failed"}
            attention={props.row.status === "approval" || props.row.status === "question"}
            loading={props.row.status === "working"}
            muted={session().muted}
            shortcut={props.ctx.shortcut(key())}
            onNavigate={() => props.ctx.actions.onOpen(key())}
            active={props.row.selected}
            orientation="vertical"
            menu={menu}
            selection={navigationSelection(props.ctx, props.row)}
          />
        }
      >
        {(layout) => (
          <DetailedRow
            ctx={props.ctx}
            row={props.row}
            info={info()}
            layout={layout()}
            hideIcon={hideIcon() || headed()}
            flush
            underProject={underProject()}
            underServer={props.section.heading?.type === "server"}
            menu={menu}
          />
        )}
      </Show>
      <Show when={props.ctx.actions.rowActions}>{(actions) => actions()(props.row)}</Show>
    </div>
  )
}

type Nesting = keyof typeof INDENT

/** How subagent rows indent in this section, from what their parents show. */
function nestingOf(ctx: NavigationRowContext, section: Section): Nesting {
  const layout = ctx.layout

  const underProject = section.heading?.type === "project"

  // Rows here show no row icon: Detailed rows always, Compact rows under a project.
  if (!!layout || underProject) {
    // Outside a project header, Detailed rows can lead a line with the project's avatar; the guide runs through it.
    return !!layout && !underProject && avatarLine(layout) !== undefined ? "named" : "iconless"
  }

  return "compact"
}

/** The line whose first item is the project's avatar, counting only lines the layout fills. */
function avatarLine(layout: RowLayout) {
  if (layout.forms.projectName === "text") return undefined

  const index = layoutLines(layout).findIndex((line) => line[0] === "projectName")

  return index === -1 ? undefined : index
}

function indentAt(nesting: Nesting, depth: number) {
  if (depth === 0) return 0

  if (nesting === "iconless" || nesting === "named") return depth * INDENT[nesting]

  return (depth - 1) * INDENT[nesting]
}

function guideFor(nesting: Nesting, depth: number) {
  return (depth - 1) * INDENT[nesting] + GUIDE[nesting]
}

/**
 * View all, below the subagents a parent shows when it has more than `SUBAGENT_LIMIT`: opens the parent, whose
 * session lists every one. Sits where one more subagent would, the line ending at its text.
 */
export function NavigationSubagentMore(props: {
  ctx: NavigationRowContext
  section: Section
  more: NonNullable<SessionRow["more"]>[number]
}) {
  const language = useLanguage()

  const nesting = () => nestingOf(props.ctx, props.section)

  // In line with the subagents' titles: past their empty icon slot where parents show an icon, else past the padding.
  const start = () =>
    indentAt(nesting(), props.more.depth) + (nesting() === "compact" || nesting() === "layout" ? 32 : 8)

  return (
    <div data-slot="navigation-subagent-more" class="relative flex w-full shrink-0">
      <span
        aria-hidden="true"
        data-slot="navigation-subagent-guide"
        class="pointer-events-none absolute top-0 bottom-1.5 z-[1] w-px bg-v2-border-border-strong"
        style={{ "inset-inline-start": `${guideFor(nesting(), props.more.depth)}px` }}
      />
      <button
        type="button"
        data-action="navigation-subagent-view-all"
        class="flex h-7 w-full items-center rounded-[6px] text-start text-[13px] leading-4 text-v2-text-text-faint hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base focus-visible:-outline-offset-2"
        style={{ "padding-inline-start": `${start()}px` }}
        onClick={() => props.ctx.actions.onOpen(props.more.parent)}
      >
        {language.t("navigation.subagents.viewAll", { count: props.more.count })}
      </button>
    </div>
  )
}

/** A draft: the draft row with its pencil icon, on top of the list. */
export function NavigationDraftRow(props: { ctx: NavigationRowContext; row: DraftRow }) {
  const language = useLanguage()

  return (
    <div
      data-titlebar-tab-slot
      data-orientation="vertical"
      data-active={props.row.selected}
      data-slot="navigation-row"
      data-row={props.row.key}
      data-draft=""
      data-selected={props.row.selected ? "" : undefined}
      class="relative flex w-full shrink-0"
    >
      <DraftTabItem
        href={draftHref(props.row.draft.draftID)}
        title={props.row.draft.preview.trim() || language.t("command.session.new")}
        shortcut={props.ctx.shortcut(props.row.key)}
        active={props.row.selected}
        orientation="vertical"
        onNavigate={() => props.ctx.actions.onOpen(props.row.key)}
        onClose={() => props.ctx.actions.onCloseDraft(props.row.key)}
      />
    </div>
  )
}

/** The Inbox card's markup (`InboxSessionCard`), one line per non-empty lane of the layout. */
function DetailedRow(props: {
  ctx: NavigationRowContext
  row: SessionRow
  info: SessionInfo
  layout: RowLayout
  hideIcon: boolean
  flush: boolean
  underProject: boolean
  underServer: boolean
  menu: (rename: () => void) => JSX.Element
}) {
  const language = useLanguage()
  const sidebarSelection = useSidebarSelection()

  const [renaming, setRenaming] = createSignal(false)

  const selectionKey = () => `nav:${props.row.key}`

  createEffect(() => {
    if (!sidebarSelection) return
    const key = selectionKey()

    onCleanup(
      sidebarSelection.register(
        sidebarSelectableItem({
          key,
          active: () => props.row.selected,
          handlers: () => navigationSelection(props.ctx, props.row),
          session: () => ({ server: props.row.session.server, session: props.info }),
        }),
      ),
    )
  })

  const multiSelected = () => !!sidebarSelection?.isSelected(selectionKey())

  const stopRenaming = () => {
    setRenaming(false)
    props.ctx.focusRow(props.row.key)
  }

  return (
    <Show
      when={!renaming()}
      fallback={
        <div class="flex h-[54px] w-full items-center p-1">
          <RenameField
            value={props.row.session.title}
            label={language.t("common.rename")}
            onCommit={(title) => {
              props.ctx.actions.onRename(props.row.key, title)
              stopRenaming()
            }}
            onCancel={stopRenaming}
          />
        </div>
      }
    >
      <Menu.Context modal={false}>
        <Menu.Context.Trigger
          as="button"
          type="button"
          data-slot="navigation-row-link"
          data-sidebar-select-key={sidebarSelection ? selectionKey() : undefined}
          data-selected={multiSelected() ? "true" : undefined}
          aria-selected={multiSelected() ? "true" : undefined}
          aria-current={props.row.selected ? "page" : undefined}
          data-status={props.row.status}
          data-state={props.row.selected ? "active" : undefined}
          class="group flex w-full min-w-0 shrink-0 rounded-[6px] text-start hover:bg-v2-overlay-simple-overlay-hover focus-visible:-outline-offset-2 data-[state=active]:bg-v2-overlay-simple-overlay-pressed"
          classList={{
            "select-none": !!sidebarSelection,
            "opacity-50 hover:opacity-100 focus-visible:opacity-100": props.row.archived && !props.row.selected,
          }}
          onContextMenu={() => sidebarSelection?.prepareContextMenu(selectionKey())}
          onMouseDown={(event: MouseEvent) => {
            if (event.button === 0 && sidebarSelection && isSidebarSelectionModifier(event)) event.preventDefault()
          }}
          onClick={(event: MouseEvent) => {
            if (sidebarSelection?.handleClick(selectionKey(), event)) return
            sidebarSelection?.clear()
            props.ctx.actions.onOpen(props.row.key)
          }}
        >
          <RowLines
            ctx={props.ctx}
            row={props.row}
            info={props.info}
            layout={props.layout}
            hideIcon={props.hideIcon}
            flush={props.flush}
            underProject={props.underProject}
            underServer={props.underServer}
          />
        </Menu.Context.Trigger>
        <Menu.Context.Portal>
          <Menu.Context.Content>
            <Show
              when={sidebarSelection?.isBulkMenu(selectionKey())}
              fallback={props.menu(() => setRenaming(true))}
            >
              <SidebarBulkMenuItems />
            </Show>
          </Menu.Context.Content>
        </Menu.Context.Portal>
      </Menu.Context>
    </Show>
  )
}

/**
 * What a Detailed row shows. While a session works, needs you or failed, its mark takes the time slot; unread marks
 * the end of the first line, after the time. Items with nothing to say leave no gap.
 */
function RowLines(props: {
  ctx: NavigationRowContext
  row: SessionRow
  info: SessionInfo
  layout: RowLayout
  hideIcon: boolean
  flush: boolean
  underProject: boolean
  underServer: boolean
}) {
  const language = useLanguage()

  const global = useGlobal()

  const session = () => props.row.session

  const status = () => props.row.status

  const branch = () => session().branch ?? (session().detached ? language.t("navigation.detached") : undefined)

  const project = createMemo(() => global.serverCtx(session().server)?.projects.forSession(props.info))

  const projectName = () => displayName(project() ?? { worktree: session().directory })

  const servers = () => props.ctx.servers.length > 1 && !props.underServer

  const running = () => props.row.runningChildren ?? 0

  const shows = (item: RowItem) => {
    if (item === "projectName") return !props.underProject

    if (item === "branch") return !!branch()

    if (item === "worktree") return session().worktree !== undefined

    if (item === "server") return servers()

    if (item === "subagents") return running() > 0

    return true
  }

  // The project's avatar sits beside its name, unless the layout shows the name only.
  const namedProject = () => props.flush && !props.underProject && props.layout.forms.projectName !== "text"

  const lines = () => {
    return layoutLines(props.layout)
      .map((line) => line.filter(shows))
      .filter((line) => line.length > 0)
  }

  const inSlot = () => SLOT_STATUSES.includes(status()) && lines().some((line) => line.includes("time"))

  const form = (item: Exclude<FormItem, "projectName">) => props.layout.forms[item]

  // Beside a project name, the project name truncates first, down to about 56px (80px with its avatar), and only then the branch name. Only a
  // worktree may sit between them; items outside the run (status, time, subagents) keep their place.
  const fitsBranch = (line: RowItem[]) => {
    const start = line.indexOf("projectName")

    const end = line.indexOf("branch")

    return (
      start !== -1 &&
      start < end &&
      props.layout.forms.projectName !== "icon" &&
      line.slice(start + 1, end).every((item) => item === "worktree") &&
      !line.includes("title") &&
      form("branch") === "name"
    )
  }

  const branchRun = (line: RowItem[]) =>
    fitsBranch(line) ? ([line.indexOf("projectName"), line.indexOf("branch") + 1] as const) : undefined

  const inBranchRun = (line: RowItem[], item: RowItem) => {
    const run = branchRun(line)

    return run !== undefined && line.indexOf(item) >= run[0] && line.indexOf(item) < run[1]
  }

  const age = () => {
    const seconds = Math.max(0, Math.floor((props.ctx.now - session().activity) / 1000))

    if (seconds < 60) return language.t("sidebar.inbox.time.now")

    if (seconds < 3600) return language.plural("sidebar.inbox.elapsed.minutes", Math.floor(seconds / 60))

    if (seconds < 86_400) return language.plural("sidebar.inbox.elapsed.hours", Math.floor(seconds / 3600))

    return language.plural("sidebar.inbox.elapsed.days", Math.floor(seconds / 86_400))
  }

  const serverName = () => props.ctx.servers.find((server) => server.key === session().server)?.name ?? session().server

  const entry = (item: RowItem, line: RowItem[]): JSX.Element => {
    if (item === "title")
      return (
        <>
          <span
            data-slot="navigation-row-title"
            dir="auto"
            class="min-w-0 flex-1 truncate text-[13px] leading-4 font-normal tracking-[-0.04px] text-v2-text-text-base"
          >
            {sessionTabTitle(session().title, language.t("session.tab.session"))}
          </span>
          <Show when={props.row.pinned}>
            <span class="sr-only">{language.t("sidebar.recent.pinned")}</span>
          </Show>
        </>
      )

    if (item === "time")
      return (
        <Show
          when={inSlot()}
          fallback={
            <span data-slot="navigation-row-age" class="shrink-0 text-[12px] tabular-nums text-v2-text-text-faint">
              {age()}
            </span>
          }
        >
          <span
            data-slot="navigation-row-age"
            data-status-slot={status()}
            class="flex size-4 shrink-0 items-center justify-center"
          >
            <StatusMark status={status()} />
          </span>
        </Show>
      )

    if (item === "projectName" && props.layout.forms.projectName === "icon")
      return (
        <Tooltip placement="top" value={projectName()}>
          <span
            data-slot="navigation-row-meta"
            data-form="icon"
            class="flex size-4 shrink-0 items-center justify-center"
          >
            <SessionTabAvatarView project={project()} directory={session().directory} unread={false} />
            <span class="sr-only">{projectName()}</span>
          </span>
        </Tooltip>
      )

    if (item === "projectName")
      return (
        <span
          class="flex min-w-0 items-center gap-1.5"
          classList={{
            "max-w-[45%] shrink-0": !namedProject() && !fitsBranch(line),
            shrink: namedProject() && !fitsBranch(line),
            "max-w-max shrink-0 grow": fitsBranch(line),
            "basis-14": fitsBranch(line) && !namedProject(),
            "basis-20": fitsBranch(line) && namedProject(),
          }}
        >
          <Show when={namedProject()}>
            <span class="flex size-4 shrink-0 items-center justify-center">
              <SessionTabAvatarView project={project()} directory={session().directory} unread={false} />
            </span>
          </Show>
          <span dir="auto" class="min-w-0 truncate">
            {projectName()}
          </span>
        </span>
      )

    if (item === "branch" && fitsBranch(line))
      return (
        <>
          <Tooltip placement="top" value={branch()}>
            <span data-slot="navigation-row-meta" data-form="icon" class="flex shrink-0 items-center">
              <Icon name="branch" size="small" class="shrink-0 text-v2-icon-icon-muted" />
            </span>
          </Tooltip>
          <span data-slot="navigation-row-branch-name" dir="auto" class="-ms-1 min-w-0 truncate">
            {branch()}
          </span>
        </>
      )

    if (item === "branch") return <Meta icon="branch" text={branch() ?? ""} form={form("branch")} />

    // In the branch run a long worktree name truncates rather than squeezing out the project and branch names.
    if (item === "worktree")
      return (
        <Meta
          icon="outline-worktree"
          text={getFilename(session().worktree ?? "")}
          tooltip={session().worktree}
          form={form("worktree")}
          class={inBranchRun(line, "worktree") ? "max-w-[40%]" : undefined}
        />
      )

    if (item === "server") return <Meta icon="server" text={serverName()} form={form("server")} />

    if (item === "subagents")
      return (
        <span data-slot="navigation-row-meta" data-form="name" class="max-w-[45%] min-w-0 shrink-0 truncate">
          {language.plural("navigation.running", running())}
        </span>
      )
  }

  return (
    <span data-slot="navigation-row-lines" data-lines={lines().length} class="flex w-full min-w-0 flex-col gap-1.5 p-2">
      <Show when={status() !== "idle"}>
        <span class="sr-only">{language.t(`navigation.status.${status()}`)}</span>
      </Show>
      <For each={lines()}>
        {(line, index) => (
          <span
            data-slot="navigation-row-line"
            class="flex h-4 w-full min-w-0 shrink-0 items-center gap-2 text-[13px] leading-4 tracking-[-0.04px]"
            classList={{
              "text-v2-text-text-muted": index() > 0,
              "text-v2-text-text-faint": index() === 0,
            }}
          >
            <Show when={branchRun(line)} fallback={<For each={line}>{(item) => entry(item, line)}</For>}>
              {(run) => (
                <>
                  <For each={line.slice(0, run()[0])}>{(item) => entry(item, line)}</For>
                  <span
                    data-slot="navigation-row-branch-run"
                    class="flex h-4 min-w-20 shrink-[1000] items-center gap-2 overflow-hidden"
                  >
                    <For each={line.slice(run()[0], run()[1])}>{(item) => entry(item, line)}</For>
                  </span>
                  <For each={line.slice(run()[1])}>{(item) => entry(item, line)}</For>
                </>
              )}
            </Show>
            <Show when={index() === 0}>
              <Show when={!line.includes("title")}>
                <span class="min-w-0 flex-1" />
              </Show>
              <Show when={!inSlot() && status() !== "idle"}>
                <span data-slot="navigation-row-status" class="flex size-4 shrink-0 items-center justify-center">
                  <StatusMark status={status()} />
                </span>
              </Show>
            </Show>
          </span>
        )}
      </For>
    </span>
  )
}

/**
 * An item with an icon, and its name unless it shows as an icon only. The tooltip, the name by default, shows on hover
 * of the icon alone, or of the icon and name when it says more than the name.
 */
function Meta(props: { icon: string; text: string; form: ItemForm; tooltip?: string; class?: string }) {
  const named = (cls = props.class) => (
    <span
      data-slot="navigation-row-meta"
      data-form="name"
      class={`flex min-w-0 shrink items-center gap-1 ${cls ?? ""}`}
    >
      <Icon name={props.icon} size="small" class="shrink-0 text-v2-icon-icon-muted" />
      <span dir="auto" class="min-w-0 truncate">
        {props.text}
      </span>
    </span>
  )

  return (
    <Show
      when={props.form !== "icon"}
      fallback={
        <Tooltip placement="top" value={props.tooltip ?? props.text}>
          <span data-slot="navigation-row-meta" data-form="icon" class="flex shrink-0 items-center">
            <Icon name={props.icon} size="small" class="shrink-0 text-v2-icon-icon-muted" />
            <span class="sr-only">{props.text}</span>
          </span>
        </Tooltip>
      }
    >
      <Show when={props.tooltip && props.tooltip !== props.text} fallback={named()}>
        <Tooltip placement="top" value={props.tooltip} class={`min-w-0 shrink ${props.class ?? ""}`}>
          {named("w-full")}
        </Tooltip>
      </Show>
    </Show>
  )
}

const dotColor = (status: Status) => ({
  "bg-v2-state-fg-warning": status === "approval" || status === "question",
  "bg-v2-state-fg-danger": status === "failed",
  "bg-v2-background-bg-accent": status === "unread",
})

function StatusMark(props: { status: Status }) {
  return (
    <Show
      when={props.status === "working"}
      fallback={<span aria-hidden="true" class="size-[7px] shrink-0 rounded-full" classList={dotColor(props.status)} />}
    >
      <ActivityRing class="shrink-0 text-v2-icon-icon-muted" />
    </Show>
  )
}

/** An inline name field: Enter or leaving it saves, Escape cancels. */
function RenameField(props: { value: string; label: string; onCommit: (value: string) => void; onCancel: () => void }) {
  let input: HTMLInputElement | undefined

  let done = false

  const finish = (save: boolean) => {
    if (done) return
    done = true

    const value = input?.value.trim() ?? ""

    if (save && value && value !== props.value) return props.onCommit(value)

    props.onCancel()
  }

  onMount(() => {
    input?.focus({ preventScroll: true })
    input?.select()
  })

  return (
    <input
      ref={input}
      type="text"
      dir="auto"
      autocomplete="off"
      spellcheck={false}
      data-slot="navigation-rename"
      aria-label={props.label}
      value={props.value}
      class="h-7 min-w-0 flex-1 rounded-[6px] border border-v2-border-border-base bg-v2-background-bg-base px-2 text-[13px] leading-[var(--line-height-compact)] text-v2-text-text-base outline-none focus-visible:border-v2-border-border-focus"
      onKeyDown={(event) => {
        event.stopPropagation()

        if (event.key === "Enter") {
          event.preventDefault()
          finish(true)

          return
        }

        if (event.key !== "Escape") return
        event.preventDefault()
        finish(false)
      }}
      onBlur={() => finish(true)}
    />
  )
}

// Bulk actions go through the list's own archive, hide and read paths, which skip what the row menu skips.
function navigationSelection(ctx: NavigationRowContext, row: SessionRow): SidebarSelectableHandlers {
  const actions = ctx.actions
  const key = row.key
  // Archived, or hidden in the Archived section: archiving restores it.
  const away = row.session.archived || row.archived

  return {
    key: `nav:${key}`,
    archived: away,
    // Only roots archive; a hidden subagent in Archived still restores.
    canArchive: !!actions.onArchive && (row.session.parentID === undefined || (row.archived && !row.session.archived)),
    onArchive: () => actions.onArchive?.(key, true),
    onUnarchive: () => actions.onArchive?.(key, false),
    onHide: actions.onHide && !away && !row.surfaced ? () => actions.onHide?.(key) : undefined,
    onMarkRead: actions.onMarkRead ? (read) => actions.onMarkRead?.(key, read) : undefined,
    pin: {
      pinned: () => row.pinned,
      pin: () => actions.onPin(key, true),
      unpin: () => actions.onPin(key, false),
    },
    canMute: true,
    onDelete: () => ctx.remove(key),
  }
}
