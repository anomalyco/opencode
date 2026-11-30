import { Schema } from "effect"
import { Persistence } from "@/runtime/persistence/schema"
import {
  createContext,
  createEffect,
  createMemo,
  createUniqueId,
  For,
  on,
  onCleanup,
  Show,
  useContext,
  type Accessor,
  type JSX,
} from "solid-js"
import { createStore } from "solid-js/store"
import { Button } from "@opencode/ui/button"
import { ActivityRing } from "@opencode/ui/activity-ring"
import { useDialog, useDialogLayer } from "@opencode/ui/context/dialog"
import { Dialog, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { Menu } from "@opencode/ui/menu"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { Tooltip } from "@opencode/ui/tooltip"
import { Loader } from "@opencode/ui/loader"
import { displayName } from "@opencode/ui/project-avatar"
import type { SessionInfo } from "@opencode/client/promise"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { useLanguage } from "@/runtime/i18n/language"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { SessionTabAvatarView } from "@/shell/layout/session-tab-avatar"
import type { LocalProject } from "@/shell/state/layout"
import { sessionTabTitle } from "./tab-title"
import { sessionLabel, sessionTitle } from "@/session/title"
import { createSessionExporter } from "@/session/commands/export-session"
import { SessionCopyMenu } from "@/session/session-copy-menu"
import { SessionReadMenuItem } from "@/session/session-read-menu-item"
import { RenameDialog } from "./project-session-row"
import { createSessionInbox, inboxArchived, inboxWaiting, type InboxEntry, type InboxStatus } from "./inbox-model"
import { compareWorking, workingSince } from "./inbox-working"
import { useGlobal } from "@/runtime/server/runtime"
import { useLayout } from "@/shell/state/layout"
import { tabKey, useTabs, type DraftTab } from "@/shell/tabs/tabs"
import { createDraftComposerState } from "@/composer/state"
import { pinnedRefs, pinKey } from "@/shell/tabs/pins"
import { usePins } from "./pinned-area"
import { createSessionRowNavigation } from "./tab-strip"
import { inboxSuccessor } from "./inbox-successor"
import { isAttachment } from "@/composer/prompt-parts"
import { SessionDecision } from "@opencode/schema/session-decision"
import { decisionSections } from "./decision-sections"

const RECENT_LIMIT = 10

const InboxState = Persistence.struct({
  workingExpanded: Schema.Boolean,
  recentExpanded: Schema.Boolean,
  archivedExpanded: Schema.Boolean,
  workingPlacement: Schema.Literals(["shelf", "inline"]),
})

const InboxNavigation = createContext<Accessor<string | undefined>>()

/** The experimental Inbox interface mode: the session inbox in place of vertical tabs. */
export function SidebarInbox() {
  const language = useLanguage()
  const dialog = useDialog()
  const servers = useServers()
  const inbox = createSessionInbox({ archived: true })
  const tabs = useTabs()
  const layout = useLayout()
  const global = useGlobal()
  const pins = usePins()

  const [state, setState, , ready] = persisted(Persist.global("sidebar.inbox"), InboxState, {
    workingExpanded: true,
    recentExpanded: false,
    archivedExpanded: false,
    workingPlacement: "shelf",
  })

  const shelf = () => state.workingPlacement === "shelf"

  const [announcement, setAnnouncement] = createStore({ text: "" })

  createEffect((previous: { underway: Map<string, number>; statuses: Map<string, InboxStatus> } | undefined) => {
    if (inbox.loading()) return

    const entries = inbox.entries()

    // Runs the server's index shows as started at the first paint, keyed by their start. The running-session snapshot
    // can land after that paint and move them into Working; they had already started, so they are not announced.
    const underway =
      previous?.underway ??
      new Map(
        entries.flatMap((entry) => {
          const since = workingSince(entry.session)

          return since === undefined ? [] : [[entry.key, since] as const]
        }),
      )

    if (previous) {
      const text = entries
        .flatMap((entry) => {
          const status = previous.statuses.get(entry.key)

          if (status === undefined || status === entry.status || entry.status === "ready") return []

          const since = workingSince(entry.session)

          if (entry.status === "working" && since !== undefined && underway.get(entry.key) === since) return []

          return [
            language.t(`sidebar.inbox.announce.${entry.status}`, {
              title: sessionTabTitle(entry.session.title, language.t("session.tab.session")),
            }),
          ]
        })
        .join("\n")

      if (text) setAnnouncement("text", text)
    }

    return { underway, statuses: new Map(entries.map((entry) => [entry.key, entry.status])) }
  })

  const pinRef = (entry: InboxEntry) => ({ server: entry.server, sessionId: entry.session.id })

  const pinned = (entry: InboxEntry) => pins.pinned(pinRef(entry))

  const sections = createMemo(() => {
    // Decision inbox items lead the list, agent sessions leave it; everything else keeps the usual sections.
    const split = decisionSections(inbox.entries(), inbox.now("done"))
    const decisions = split.decisions.map((item) => item.row)
    const inboxed = [...decisions, ...(split.digest ? [split.digest] : [])]
    const list = split.rest

    // Pins are shared with the other sidebar layouts. They lead Recent in their own order, whatever the session's state.
    const order = new Map(pinnedRefs(pins.state).map((ref, index) => [pinKey(ref), index]))

    const top = list
      .filter((entry) => order.has(entry.key))
      .toSorted((a, b) => (order.get(a.key) ?? 0) - (order.get(b.key) ?? 0))

    const rest = list.filter((entry) => !order.has(entry.key))

    // An archived session that asks for something joins Needs attention until it's answered, then goes back to Archived.
    const needs = rest.filter(inboxWaiting).toSorted((a, b) => (a.since ?? Infinity) - (b.since ?? Infinity))

    const active = rest.filter((entry) => !inboxArchived(entry))

    // Unread results stay in Recent at their own place, so reading one doesn't move it.
    const settled = active
      .filter((entry) => entry.status === "done" || entry.status === "failed" || entry.status === "ready")
      .toSorted((a, b) => (b.since ?? 0) - (a.since ?? 0))

    const recent = [...top, ...(state.recentExpanded ? settled : settled.slice(0, RECENT_LIMIT))]

    // `time.updated` moves with every message of a run, so keep Working ordered by run start.
    const working = active.filter((entry) => entry.status === "working").toSorted(compareWorking)

    const archived = rest
      .filter((entry) => inboxArchived(entry) && !inboxWaiting(entry))
      .toSorted((a, b) => (b.session.time.archived ?? 0) - (a.session.time.archived ?? 0))

    const shown = [...inboxed, ...needs, ...recent, ...working, ...(state.archivedExpanded ? archived : [])]

    // Includes agent sessions, so one opened from search or the overseer stays reachable while it's open.
    const current = inbox.entries().find((entry) => inbox.selected(entry))

    return {
      decisions,
      digest: split.digest,
      decisionsEnabled: split.enabled,
      inboxed,
      needs,
      recent,
      more: settled.length > RECENT_LIMIT,
      current: current && !shown.some((entry) => entry.key === current.key) ? [current] : [],
      archived,
      working,
      shown,
    }
  })

  const selectedWorking = createMemo(() => sections().working.find((entry) => inbox.selected(entry))?.key)

  // Collapsed, Working still shows the selected session, so the open session never drops out of the list.
  const workingPeek = () => !state.workingExpanded && selectedWorking() !== undefined

  const workingRows = () =>
    state.workingExpanded ? sections().working : sections().working.filter((entry) => entry.key === selectedWorking())

  // The vertical tab strip's shortcuts, over the session rows in the order they show: ⌘1-9, ⌥↑/⌥↓ and ⇧⌥↑/⇧⌥↓.
  const rowRefs = new Map<string, HTMLElement>()

  const navigationKeys = () => {
    const visible = sections()

    const working = workingRows()

    return [
      ...visible.current,
      ...visible.inboxed,
      ...visible.needs,
      ...visible.recent,
      ...(shelf() ? [] : working),
      ...(state.archivedExpanded ? visible.archived : []),
      ...(shelf() ? working : []),
    ].map((entry) => entry.key)
  }

  createSessionRowNavigation({
    keys: navigationKeys,
    current: () => inbox.entries().find((entry) => inbox.selected(entry))?.key,
    unread: (key) => {
      const status = inbox.byKey().get(key)?.status

      return status === "done" || status === "failed"
    },
    navigate: (key, reveal) => {
      const entry = inbox.byKey().get(key)

      if (!entry) return
      inbox.open(entry)

      if (reveal) rowRefs.get(key)?.scrollIntoView({ behavior: "instant", block: "nearest" })
    },
  })

  // Archiving or deleting the open session opens the row below it, as the list showed before the session left, rather
  // than its neighbour in the hidden tab order. Neither a row moving to Archived nor one leaving updates the snapshot.
  let shown: { entry: InboxEntry; keys: string[] } | undefined

  createEffect(() => {
    const keys = navigationKeys()
    const current = inbox.entries().find((entry) => inbox.selected(entry))

    if (!current || !keys.includes(current.key)) return

    if (inboxArchived(current) && shown?.entry.key === current.key) return
    shown = { entry: current, keys }
  })

  onCleanup(
    tabs.setRemovedSessionSuccessor((detail) => {
      const gone = (entry: InboxEntry) => entry.server === detail.server && detail.sessionIDs.includes(entry.session.id)

      if (!shown || !gone(shown.entry)) return false

      // Only a row the list still shows, so a session that left alongside it is skipped.
      const visible = new Set(navigationKeys())

      const key = inboxSuccessor(shown.keys, shown.entry.key, (key) => {
        const entry = inbox.byKey().get(key)

        return !!entry && visible.has(key) && !gone(entry)
      })

      const next = key && inbox.byKey().get(key)

      if (!next) return false
      inbox.open(next)

      return true
    }),
  )

  // The inbox lists sessions, not tabs, so drafts get their own group: the open one and every other still holding
  // something, newest first. Without it a draft left for a session can't be reached again.
  const draftComposer = (tab: DraftTab) => tabs.state(tab, "prompt", () => createDraftComposerState(tab.draftID))

  const draftText = (tab: DraftTab) =>
    draftComposer(tab)
      .current()
      .flatMap((part) => (part.type === "text" ? [part.content] : []))
      .join("")
      .trim()

  const draftSelected = (tab: DraftTab) => {
    const route = layout.route()

    return route.type === "draft" && route.draftID === tab.draftID
  }

  // The store's own tab objects, so typing in a draft doesn't remount its row.
  const drafts = createMemo(() =>
    tabs.store
      .filter((tab): tab is DraftTab => {
        if (tab.type !== "draft") return false

        if (draftSelected(tab)) return true

        const composer = draftComposer(tab)

        return !!draftText(tab) || composer.current().some(isAttachment) || composer.context.items().length > 0
      })
      .toReversed(),
  )

  const discardDraft = (tab: DraftTab) => {
    const index = tabs.store.findIndex((item) => tabKey(item) === tabKey(tab))

    if (index !== -1) tabs.closeTab(index)
  }

  // Expand when a working session becomes current, not on each update or manual collapse.
  createEffect(() => {
    if (!ready() || !selectedWorking()) return
    setState("workingExpanded", true)
  })

  // The client only refreshes `time.idle` for loaded sessions when a run ends, so load every working one.
  createEffect(() => {
    sections().working.forEach((entry) => {
      if (entry.ctx.data.session.get(entry.session.id)) return
      void entry.ctx.data.session.sync(entry.session.id).catch(() => undefined)
    })
  })

  // Git info is not stored on the session, so eagerly load it for every shown row.
  createEffect(() => {
    const visible = sections()

    inbox.loadBranches([...visible.current, ...visible.shown])
  })

  // Takes an accessor so only the For tracks the section. Reading it here would recreate the For, remounting every
  // row on any session change and resetting the list's scroll.
  const rows = (list: () => InboxEntry[]) => (
    <For each={list().map((entry) => entry.key)}>
      {(key) => (
        <Show when={inbox.byKey().get(key)}>
          {(entry) => (
            <InboxSessionCard
              ref={(element) => {
                rowRefs.set(key, element)
                onCleanup(() => rowRefs.get(key) === element && rowRefs.delete(key))
              }}
              focusKey={`inbox:${key}`}
              project={entry().ctx.projects.forSession(entry().session)}
              directory={entry().session.location.directory}
              title={entry().session.title}
              status={entry().status}
              server={servers.tag(entry().conn)}
              since={entry().since}
              selected={inbox.selected(entry())}
              now={inbox.now(entry().status)}
              branch={inbox.branch(entry())}
              worktree={inbox.inWorktree(entry())}
              archived={inboxArchived(entry())}
              pinned={pinned(entry())}
              actions={
                <InboxSessionMenuItems
                  server={entry().server}
                  session={entry().session}
                  pinned={pinned(entry())}
                  onRename={() => {
                    const current = entry()

                    void dialog.show(() => (
                      <RenameDialog
                        title={sessionLabel(current.session)}
                        onRename={(title) => inbox.rename(current, title)}
                      />
                    ))
                  }}
                  onTogglePin={() => (pinned(entry()) ? pins.unpin(pinRef(entry())) : pins.pin(pinRef(entry())))}
                />
              }
              onOpen={() => inbox.open(entry())}
              onArchive={() => void inbox.archive(entry())}
              onUnarchive={() => void inbox.unarchive(entry())}
              onDelete={() => {
                const current = entry()

                void dialog.show(() => (
                  <DeleteDialog title={current.session.title} onConfirm={() => void inbox.remove(current)} />
                ))
              }}
            />
          )}
        </Show>
      )}
    </For>
  )

  // An answered decision leaves the section at once; the next one opens and takes focus, as in a mail triage queue.
  const answer = (entry: InboxEntry, index: number) => {
    const next = inboxSuccessor(
      sections().decisions.map((item) => item.key),
      entry.key,
      () => true,
    )

    void inbox.answer(entry, index)

    const target = next === undefined ? undefined : inbox.byKey().get(next)

    if (!target) return
    inbox.open(target)
    requestAnimationFrame(() => rowRefs.get(target.key)?.focus({ preventScroll: true }))
  }

  const decisionRow = (key: string) => (
    <Show when={inbox.byKey().get(key)}>
      {(entry) => (
        <InboxDecisionCard
          ref={(element) => {
            rowRefs.set(key, element)
            onCleanup(() => rowRefs.get(key) === element && rowRefs.delete(key))
          }}
          focusKey={`inbox:${key}`}
          project={entry().ctx.projects.forSession(entry().session)}
          directory={entry().session.location.directory}
          title={entry().session.title}
          info={SessionDecision.read(entry().session.metadata)}
          selected={inbox.selected(entry())}
          onOpen={() => inbox.open(entry())}
          onAnswer={(index) => answer(entry(), index)}
        />
      )}
    </Show>
  )

  // Render slots inside InboxNavigation without recreating section objects on updates.
  const groups = [
    {
      id: "decisions",
      get label() {
        return language.t("sidebar.inbox.section.decisions")
      },
      get count() {
        return sections().decisionsEnabled ? 1 : 0
      },
      get badge() {
        return sections().decisions.length
      },
      rows: () => (
        <>
          <Show when={sections().decisions.length === 0}>
            <div class="px-2 py-1 text-[13px] leading-4 text-v2-text-text-faint">
              {language.t("sidebar.inbox.decisions.zero")}
            </div>
          </Show>
          <For each={sections().decisions.map((entry) => entry.key)}>{decisionRow}</For>
          <Show when={sections().digest?.key} keyed>
            {decisionRow}
          </Show>
        </>
      ),
    },
    {
      id: "drafts",
      get label() {
        return language.t("sidebar.inbox.section.drafts")
      },
      get count() {
        return drafts().length
      },
      rows: () => (
        <For each={drafts()}>
          {(tab) => (
            <InboxDraftCard
              project={global.serverCtx(tab.server)?.projects.forDirectory(tab.directory)}
              directory={tab.directory}
              title={draftText(tab).split("\n")[0]}
              selected={draftSelected(tab)}
              onOpen={() => tabs.select(tab)}
              onDiscard={() => discardDraft(tab)}
            />
          )}
        </For>
      ),
    },
    {
      id: "needs",
      get label() {
        return language.t("sidebar.inbox.section.needsAttention")
      },
      get count() {
        return sections().needs.length
      },
      rows: () => rows(() => sections().needs),
    },
    {
      id: "recent",
      get label() {
        return language.t("sidebar.inbox.section.recent")
      },
      get count() {
        return sections().recent.length
      },
      rows: () => rows(() => sections().recent),
      more: () => (
        <Show when={sections().more}>
          <Button
            variant="ghost-muted"
            size="normal"
            class="w-full justify-start px-2 focus-visible:-outline-offset-2"
            aria-expanded={state.recentExpanded}
            onClick={() => setState("recentExpanded", !state.recentExpanded)}
          >
            {language.t(state.recentExpanded ? "sidebar.inbox.showLess" : "sidebar.inbox.showMore")}
          </Button>
        </Show>
      ),
    },
    {
      id: "working",
      get label() {
        return language.t("sidebar.inbox.section.working")
      },
      // Between active and archived sessions when Working is not the bottom shelf.
      get count() {
        return shelf() ? 0 : sections().working.length
      },
      rows: () => rows(workingRows),
      get expanded() {
        return state.workingExpanded
      },
      get peek() {
        return workingPeek()
      },
      get shimmer() {
        return !state.workingExpanded
      },
      onToggle: () => setState("workingExpanded", !state.workingExpanded),
    },
    {
      id: "archived",
      get label() {
        return language.t("sidebar.inbox.section.archived")
      },
      get count() {
        return sections().archived.length
      },
      rows: () => rows(() => sections().archived),
      get expanded() {
        return state.archivedExpanded
      },
      onToggle: () => setState("archivedExpanded", !state.archivedExpanded),
    },
  ]

  return (
    <InboxSessionList
      loading={inbox.loading()}
      announcement={announcement.text}
      current={{
        get count() {
          return sections().current.length
        },
        rows: () => rows(() => sections().current),
      }}
      sections={groups}
      working={{
        get count() {
          return shelf() ? sections().working.length : 0
        },
        rows: () => rows(workingRows),
        get expanded() {
          return state.workingExpanded
        },
        get peek() {
          return workingPeek()
        },
        onToggle: () => setState("workingExpanded", !state.workingExpanded),
      }}
      menu={() => (
        <Menu.Sub gutter={4} overflowPadding={16} overlap>
          <Menu.SubTrigger class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted">
            <span>{language.t("sidebar.inbox.working.placement")}</span>
          </Menu.SubTrigger>
          <Menu.Portal>
            <Menu.SubContent>
              <Menu.RadioGroup
                value={state.workingPlacement}
                onChange={(value) => setState("workingPlacement", value === "inline" ? "inline" : "shelf")}
              >
                <Menu.RadioItem value="shelf" closeOnSelect>
                  {language.t("sidebar.inbox.working.shelf")}
                </Menu.RadioItem>
                <Menu.RadioItem value="inline" closeOnSelect>
                  {language.t("sidebar.inbox.working.inline")}
                </Menu.RadioItem>
              </Menu.RadioGroup>
            </Menu.SubContent>
          </Menu.Portal>
        </Menu.Sub>
      )}
    />
  )
}

// The session leaves the list at once, so the dialog closes before the delete request instead of after it.
function DeleteDialog(props: { title: string | undefined; onConfirm: () => void }) {
  const language = useLanguage()
  const dialog = useDialog()
  const layer = useDialogLayer()

  const close = () => dialog.close(layer?.id)

  const confirm = () => {
    if (dialog.closing) return
    close()
    props.onConfirm()
  }

  return (
    <Dialog fit>
      <DialogHeader hideClose>
        <DialogTitleGroup
          title={language.t("session.delete.title")}
          description={language.t("session.delete.confirm", {
            name: sessionTitle(props.title) ?? language.t("command.session.new"),
          })}
        />
      </DialogHeader>
      <DialogFooter>
        <Button variant="ghost" autofocus disabled={dialog.closing} onClick={close}>
          {language.t("common.cancel")}
        </Button>
        <Button variant="danger" disabled={dialog.closing} onClick={confirm}>
          {language.t("session.delete.button")}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}

export function InboxSessionList(props: {
  loading?: boolean
  announcement?: string
  current: { count: number; rows: () => JSX.Element }
  sections: {
    id: string
    label: string
    count: number
    /** A count shown beside the label. */
    badge?: number
    rows: () => JSX.Element
    more?: () => JSX.Element
    expanded?: boolean
    /** Collapsed, but its rows still render: the section passes only the selected session's row. */
    peek?: boolean
    shimmer?: boolean
    onToggle?: () => void
  }[]
  working: { count: number; rows: () => JSX.Element; expanded: boolean; peek?: boolean; onToggle: () => void }
  /** Items for the list's own context menu, opened anywhere outside a card. */
  menu?: () => JSX.Element
}) {
  const language = useLanguage()
  const id = createUniqueId()

  const [navigation, setNavigation] = createStore<{ focused?: string }>({})

  let container: HTMLDivElement | undefined

  createEffect(
    on(
      () => [
        props.loading,
        props.current.count,
        ...props.sections.flatMap((section) => [section.count, section.badge, section.expanded, section.peek]),
        props.working.count,
        props.working.expanded,
        props.working.peek,
      ],
      () => {
        if (props.loading) return

        const rows = Array.from(
          container?.querySelectorAll<HTMLButtonElement>('[data-slot="sidebar-inbox-item"]') ?? [],
        )

        const target =
          rows.find((row) => row.id === navigation.focused) ??
          rows.find((row) => row.dataset.state === "active") ??
          rows[0]

        setNavigation("focused", target?.id)
      },
    ),
  )

  return (
    <InboxNavigation.Provider value={() => navigation.focused}>
      <Menu.Context modal={false}>
        <Menu.Context.Trigger as="div" disabled={!props.menu} class="flex min-h-0 flex-1 flex-col">
          <div
            ref={container}
            data-slot="sidebar-inbox"
            data-focus-scope
            aria-busy={props.loading}
            class="flex min-h-0 flex-1 flex-col"
            onFocusIn={(event) => {
              const row = event.target.closest<HTMLButtonElement>('[data-slot="sidebar-inbox-item"]')

              if (row) setNavigation("focused", row.id)
            }}
            onKeyDown={(event) => {
              if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return

              const rows = Array.from(
                event.currentTarget.querySelectorAll<HTMLButtonElement>('[data-slot="sidebar-inbox-item"]'),
              )

              const index = rows.findIndex((row) => row === event.target)

              if (index === -1) return

              let next = index

              switch (event.key) {
                case "Home":
                  next = 0
                  break
                case "End":
                  next = rows.length - 1
                  break
                case "ArrowUp":
                case "k":
                  next = Math.max(0, index - 1)
                  break
                case "ArrowDown":
                case "j":
                  next = Math.min(rows.length - 1, index + 1)
                  break
                default:
                  return
              }

              event.preventDefault()

              rows[next].focus({ preventScroll: true })
              rows[next].scrollIntoView({ block: "nearest" })
            }}
          >
            <span class="sr-only" role="status" aria-atomic="true">
              {props.announcement}
            </span>
            <Show
              when={!props.loading}
              fallback={
                <div class="flex justify-center p-2">
                  <Loader role="img" aria-hidden="false" aria-label={language.t("common.loading")} />
                </div>
              }
            >
              <div
                data-slot="sidebar-inbox-scroll"
                data-scrollable
                class="flex min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto pb-1"
              >
                <Show when={props.current.count > 0}>
                  <div class="flex shrink-0 flex-col gap-0.5 pb-2.5">{props.current.rows()}</div>
                </Show>
                <For each={props.sections}>
                  {(section) => (
                    <Show when={section.count > 0}>
                      <div
                        role="group"
                        aria-labelledby={`${id}-${section.id}`}
                        class="flex shrink-0 flex-col gap-2 pb-2.5"
                      >
                        <SectionHeader
                          id={`${id}-${section.id}`}
                          label={section.label}
                          badge={section.badge}
                          expanded={section.expanded}
                          shimmer={section.shimmer}
                          onToggle={section.onToggle}
                        />
                        <Show when={section.expanded !== false || section.peek}>
                          <div class="flex flex-col gap-0.5">{section.rows()}</div>
                        </Show>
                        <Show when={section.expanded !== false}>{section.more?.()}</Show>
                      </div>
                    </Show>
                  )}
                </For>
                <Show
                  when={
                    props.current.count === 0 &&
                    props.working.count === 0 &&
                    props.sections.every((section) => section.count === 0)
                  }
                >
                  <div class="px-1.5 py-2 text-[13px] leading-4 text-v2-text-text-faint">
                    {language.t("sidebar.inbox.empty")}
                  </div>
                </Show>
              </div>
              {/* Working sessions sit in a shelf pinned below the scrolling list. */}
              <Show when={props.working.count > 0}>
                <div
                  data-slot="sidebar-inbox-working"
                  role="group"
                  aria-labelledby={`${id}-working`}
                  class="relative flex max-h-[40%] shrink-0 flex-col gap-2 pt-[7px]"
                >
                  <span
                    aria-hidden="true"
                    class="pointer-events-none absolute top-0 h-px bg-v2-border-border-muted"
                    style={{
                      "inset-inline-start": "calc(1px - var(--sidebar-inset-start, 11px))",
                      "inset-inline-end":
                        "calc(1px - (var(--sidebar-inset-end, 3px) + var(--sidebar-divider-bleed, 0px)))",
                    }}
                  />
                  <SectionHeader
                    id={`${id}-working`}
                    label={language.t("sidebar.inbox.section.working")}
                    expanded={props.working.expanded}
                    shimmer={!props.working.expanded}
                    onToggle={props.working.onToggle}
                  />
                  <Show when={props.working.expanded || props.working.peek}>
                    <div data-scrollable class="flex min-h-0 flex-col gap-0.5 overflow-y-auto">
                      {props.working.rows()}
                    </div>
                  </Show>
                </div>
              </Show>
            </Show>
          </div>
        </Menu.Context.Trigger>
        <Show when={props.menu}>
          {(menu) => (
            <Menu.Context.Portal>
              <Menu.Context.Content>{menu()()}</Menu.Context.Content>
            </Menu.Context.Portal>
          )}
        </Show>
      </Menu.Context>
    </InboxNavigation.Provider>
  )
}

function SectionHeader(props: {
  id: string
  label: string
  badge?: number
  expanded?: boolean
  shimmer?: boolean
  onToggle?: () => void
}) {
  const content = (): JSX.Element => (
    <>
      <span class="min-w-0 truncate">
        <Show when={props.shimmer} fallback={props.label}>
          <TextShimmer text={props.label} active />
        </Show>
      </span>
      <Show when={props.badge}>
        {(badge) => (
          <span class="shrink-0 rounded-full bg-v2-overlay-simple-overlay-pressed px-1.5 text-[11px] leading-4 tabular-nums text-v2-text-text-base">
            {badge()}
          </span>
        )}
      </Show>
      <Show when={props.onToggle}>
        <Icon
          name="fill-triangle-down"
          class="shrink-0 transition-transform"
          classList={{ "-rotate-90 rtl:rotate-90": !props.expanded }}
        />
      </Show>
    </>
  )

  return (
    <Show
      when={props.onToggle}
      fallback={
        <div
          id={props.id}
          class="flex h-6 shrink-0 items-center gap-1.5 px-2 text-[13px] leading-4 font-medium text-v2-text-text-muted"
        >
          {content()}
        </div>
      }
    >
      {(toggle) => (
        <button
          id={props.id}
          type="button"
          aria-expanded={props.expanded}
          class="flex h-6 w-full shrink-0 items-center gap-1.5 rounded-[6px] px-2 text-start text-[13px] leading-4 font-medium text-v2-text-text-muted hover:text-v2-text-text-base focus-visible:-outline-offset-2"
          onClick={toggle()}
        >
          {content()}
        </button>
      )}
    </Show>
  )
}

export function InboxDraftCard(props: {
  project?: LocalProject
  directory: string
  title: string
  selected: boolean
  onOpen: () => void
  onDiscard: () => void
}) {
  const language = useLanguage()
  const navigation = useContext(InboxNavigation)
  const id = createUniqueId()

  return (
    <Menu.Context modal={false}>
      <Menu.Context.Trigger
        as="button"
        type="button"
        id={id}
        tabIndex={navigation ? (navigation() === id ? 0 : -1) : 0}
        aria-current={props.selected ? "page" : undefined}
        data-slot="sidebar-inbox-item"
        data-roving
        onPointerDown={(event: PointerEvent) => event.stopPropagation()}
        data-state={props.selected ? "active" : undefined}
        class="group flex h-[54px] w-full shrink-0 flex-col gap-1.5 rounded-[6px] p-2 text-start hover:bg-v2-overlay-simple-overlay-hover focus-visible:-outline-offset-2 data-[state=active]:bg-v2-overlay-simple-overlay-pressed"
        onClick={props.onOpen}
      >
        <span class="flex h-4 w-full min-w-0 shrink-0 items-center gap-2">
          <span class="flex size-4 shrink-0 items-center justify-center">
            <SessionTabAvatarView project={props.project} directory={props.directory} unread={false} />
          </span>
          <span
            dir="auto"
            class="min-w-0 flex-1 truncate text-[13px] leading-4 font-medium tracking-[-0.04px] text-v2-text-text-base"
          >
            {props.title || language.t("command.session.new")}
          </span>
        </span>
        <span class="flex h-4 w-full min-w-0 shrink-0 items-center ps-6 text-[13px] leading-4 tracking-[-0.04px] text-v2-text-text-muted">
          <span dir="auto" class="min-w-0 truncate">
            {displayName(props.project ?? { worktree: props.directory })}
          </span>
        </span>
      </Menu.Context.Trigger>
      <Menu.Context.Portal>
        <Menu.Context.Content>
          <Menu.Item onSelect={props.onDiscard}>{language.t("sidebar.inbox.discardDraft")}</Menu.Item>
        </Menu.Context.Content>
      </Menu.Context.Portal>
    </Menu.Context>
  )
}

export function InboxSessionMenuItems(props: {
  server: ServerConnection.Key
  session: SessionInfo
  pinned: boolean
  onRename: () => void
  onTogglePin: () => void
}) {
  const language = useLanguage()

  const exporter = createSessionExporter()

  return (
    <>
      <Menu.Item onSelect={props.onRename}>{language.t("common.rename")}</Menu.Item>
      <Menu.Item onSelect={props.onTogglePin}>
        {language.t(props.pinned ? "sidebar.recent.unpin" : "sidebar.recent.pin")}
      </Menu.Item>
      <SessionReadMenuItem server={props.server} session={props.session} />
      <Menu.Separator />
      <SessionCopyMenu server={props.server} session={props.session} />
      <Menu.Item
        disabled={exporter.exporting({ server: props.server, sessionID: props.session.id })}
        onSelect={() => exporter.export({ server: props.server, sessionID: props.session.id })}
      >
        {language.t("common.export")}…
      </Menu.Item>
    </>
  )
}

export function InboxSessionCard(props: {
  ref?: (element: HTMLButtonElement) => void
  // A session changing section remounts its card, and focus rescue follows this key to the new one.
  focusKey?: string
  project?: LocalProject
  directory: string
  title?: string
  status: InboxStatus
  server?: string
  since: number | undefined
  selected: boolean
  now: number
  branch: string | undefined
  worktree: boolean
  archived: boolean
  pinned?: boolean
  onOpen: () => void
  onArchive: () => void
  onUnarchive: () => void
  onDelete: () => void
  actions?: JSX.Element
}) {
  const language = useLanguage()
  const navigation = useContext(InboxNavigation)
  const id = createUniqueId()

  const status = () => props.status

  const compact = (seconds: number) => {
    if (seconds < 3600) return language.plural("sidebar.inbox.elapsed.minutes", Math.floor(seconds / 60))

    if (seconds < 86_400) return language.plural("sidebar.inbox.elapsed.hours", Math.floor(seconds / 3600))

    return language.plural("sidebar.inbox.elapsed.days", Math.floor(seconds / 86_400))
  }

  const statusLabel = (value: InboxStatus) =>
    value === "ready" ? undefined : language.t(`sidebar.inbox.status.${value}`)

  const age = () => {
    if (props.since === undefined) return

    const seconds = Math.max(0, Math.floor((props.now - props.since) / 1000))

    if (status() === "working" && seconds < 60) return language.plural("sidebar.inbox.elapsed.seconds", seconds)

    return seconds < 60 ? language.t("sidebar.inbox.time.now") : compact(seconds)
  }

  return (
    <Menu.Context modal={false}>
      <Menu.Context.Trigger
        ref={props.ref}
        as="button"
        type="button"
        id={id}
        tabIndex={navigation ? (navigation() === id ? 0 : -1) : 0}
        aria-current={props.selected ? "page" : undefined}
        data-slot="sidebar-inbox-item"
        data-focus-key={props.focusKey}
        data-roving
        onPointerDown={(event: PointerEvent) => event.stopPropagation()}
        data-status={status()}
        data-state={props.selected ? "active" : undefined}
        class="group flex h-[54px] w-full shrink-0 flex-col gap-1.5 rounded-[6px] p-2 text-start hover:bg-v2-overlay-simple-overlay-hover focus-visible:-outline-offset-2 data-[state=active]:bg-v2-overlay-simple-overlay-pressed"
        classList={{
          "transition-opacity hover:opacity-100 focus-visible:opacity-100": !props.selected,
          "opacity-50": props.archived && !props.selected && !inboxWaiting(props),
        }}
        onClick={props.onOpen}
      >
        <span class="flex h-4 w-full min-w-0 shrink-0 items-center gap-2">
          <span class="flex size-4 shrink-0 items-center justify-center">
            <SessionTabAvatarView project={props.project} directory={props.directory} unread={false} />
          </span>
          <span
            dir="auto"
            class="min-w-0 flex-1 truncate text-[13px] leading-4 font-medium tracking-[-0.04px] text-v2-text-text-base"
          >
            {sessionTabTitle(props.title, language.t("session.tab.session"))}
          </span>
          <Show when={props.pinned}>
            <Icon name="pin" class="shrink-0 text-v2-icon-icon-muted" />
            <span class="sr-only">{language.t("sidebar.recent.pinned")}</span>
          </Show>
        </span>
        <span class="relative flex h-4 w-full min-w-0 shrink-0 items-center gap-2 ps-6 text-[13px] leading-4 tracking-[-0.04px] text-v2-text-text-muted">
          <Show when={props.server}>
            {(name) => (
              <Tooltip placement="right" value={name()} class="absolute start-0 top-0 flex size-4 shrink-0">
                <Icon name="server" aria-label={name()} class="text-v2-icon-icon-muted" />
              </Tooltip>
            )}
          </Show>
          <span class="flex min-w-0 flex-1 items-center gap-2 overflow-hidden text-v2-icon-icon-muted">
            <span dir="auto" class="min-w-0 truncate text-v2-text-text-muted">
              {displayName(props.project ?? { worktree: props.directory })}
            </span>
            <Show when={props.worktree}>
              <Tooltip placement="right" value={props.directory} class="flex shrink-0">
                <Icon name="outline-worktree" />
              </Tooltip>
            </Show>
            <Show when={props.branch}>
              {(name) => (
                <Tooltip placement="right" value={name()} class="flex shrink-0">
                  <Icon name="branch" />
                </Tooltip>
              )}
            </Show>
          </span>
          <span class="ms-auto flex shrink-0 items-center gap-1.5 text-[12px] tabular-nums">
            <Show when={status() !== "ready"}>
              <span class="sr-only">{statusLabel(status())}</span>
              <Show
                when={status() === "working"}
                fallback={
                  <span
                    aria-hidden="true"
                    class="size-[7px] shrink-0 rounded-full"
                    classList={{
                      "bg-v2-state-fg-warning": status() === "approval" || status() === "input",
                      "bg-v2-state-fg-danger": status() === "failed",
                      "bg-v2-background-bg-accent": status() === "done",
                    }}
                  />
                }
              >
                <ActivityRing class="shrink-0 text-v2-icon-icon-muted" />
              </Show>
            </Show>
            {/* Announce only the state, not each age update. */}
            <Show when={age()}>
              {(label) => (
                <span aria-hidden={status() === "ready" ? undefined : "true"} class="text-v2-text-text-faint">
                  {label()}
                </span>
              )}
            </Show>
          </span>
        </span>
      </Menu.Context.Trigger>
      <Menu.Context.Portal>
        <Menu.Context.Content>
          {props.actions}
          <Menu.Separator />
          <Show
            when={props.archived}
            fallback={<Menu.Item onSelect={props.onArchive}>{language.t("common.archive")}</Menu.Item>}
          >
            <Menu.Item onSelect={props.onUnarchive}>{language.t("sidebar.inbox.unarchive")}</Menu.Item>
          </Show>
          <Menu.Item onSelect={props.onDelete}>{language.t("common.delete")}…</Menu.Item>
        </Menu.Context.Content>
      </Menu.Context.Portal>
    </Menu.Context>
  )
}

/** A decision inbox row: what needs doing, the recommendation and numbered options, or the "Done for you" digest. */
export function InboxDecisionCard(props: {
  ref?: (element: HTMLButtonElement) => void
  focusKey?: string
  project?: LocalProject
  directory: string
  title?: string
  info: SessionDecision.Info | undefined
  selected: boolean
  onOpen: () => void
  onAnswer: (index: number) => void
}) {
  const language = useLanguage()
  const navigation = useContext(InboxNavigation)
  const id = createUniqueId()

  const decision = () => (props.info?.kind === "decision" ? props.info : undefined)

  const summary = () => (props.info?.kind === "agent" ? undefined : props.info?.summary)

  const links = () => (props.info?.kind === "agent" ? [] : (props.info?.links ?? []))

  const title = () =>
    props.info?.kind === "digest"
      ? language.t("sidebar.inbox.decisions.digest")
      : sessionTabTitle(props.title, language.t("session.tab.session"))

  return (
    <div
      data-slot="sidebar-inbox-decision"
      data-state={props.selected ? "active" : undefined}
      class="flex w-full shrink-0 flex-col gap-1 rounded-[6px] pb-1.5 hover:bg-v2-overlay-simple-overlay-hover data-[state=active]:bg-v2-overlay-simple-overlay-pressed"
    >
      <button
        ref={props.ref}
        type="button"
        id={id}
        tabIndex={navigation ? (navigation() === id ? 0 : -1) : 0}
        aria-current={props.selected ? "page" : undefined}
        aria-keyshortcuts={decision()
          ?.options?.map((_, index) => String(index + 1))
          .join(" ")}
        data-slot="sidebar-inbox-item"
        data-focus-key={props.focusKey}
        data-roving
        data-state={props.selected ? "active" : undefined}
        class="flex w-full flex-col gap-1 rounded-[6px] px-2 pt-2 text-start focus-visible:-outline-offset-2"
        onPointerDown={(event) => event.stopPropagation()}
        onClick={props.onOpen}
        onKeyDown={(event) => {
          if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
          const index = Number(event.key) - 1

          if (!Number.isInteger(index) || index < 0 || !decision()?.options?.[index]) return
          event.preventDefault()
          event.stopPropagation()
          props.onAnswer(index)
        }}
      >
        <span class="flex h-4 w-full min-w-0 items-center gap-2">
          <span class="flex size-4 shrink-0 items-center justify-center">
            <Show
              when={props.info?.kind === "digest"}
              fallback={<SessionTabAvatarView project={props.project} directory={props.directory} unread={false} />}
            >
              <Icon name="check" class="text-v2-icon-icon-muted" />
            </Show>
          </span>
          <span
            dir="auto"
            class="min-w-0 flex-1 truncate text-[13px] leading-4 font-medium tracking-[-0.04px] text-v2-text-text-base"
          >
            {title()}
          </span>
        </span>
        <Show when={summary()}>
          {(text) => (
            <span dir="auto" class="line-clamp-2 ps-6 text-[13px] leading-4 text-v2-text-text-muted">
              {text()}
            </span>
          )}
        </Show>
        <Show when={decision()?.recommendation}>
          {(text) => (
            <span dir="auto" class="line-clamp-2 ps-6 text-[12px] leading-4 text-v2-text-text-faint">
              {language.t("sidebar.inbox.decisions.recommended", { text: text() })}
            </span>
          )}
        </Show>
      </button>
      <Show when={decision()?.options?.length}>
        <ol class="flex flex-col gap-0.5 ps-6 pe-2">
          <For each={decision()?.options}>
            {(option, index) => (
              <li>
                <button
                  type="button"
                  tabIndex={-1}
                  aria-label={language.t("sidebar.inbox.decisions.answer", {
                    number: index() + 1,
                    label: option.label,
                  })}
                  class="flex w-full min-w-0 items-center gap-1.5 rounded-[4px] px-1 text-start text-[12px] leading-5 text-v2-text-text-base hover:bg-v2-overlay-simple-overlay-hover"
                  onPointerDown={(event) => event.stopPropagation()}
                  onClick={() => props.onAnswer(index())}
                >
                  <kbd class="shrink-0 rounded-[3px] border border-v2-border-border-muted px-1 text-[11px] leading-4 tabular-nums text-v2-text-text-muted">
                    {index() + 1}
                  </kbd>
                  <span dir="auto" class="min-w-0 truncate">
                    {option.label}
                  </span>
                </button>
              </li>
            )}
          </For>
        </ol>
      </Show>
      <Show when={links().length}>
        <span class="flex flex-wrap gap-x-2 ps-8 pe-2 text-[12px] leading-4">
          <For each={links()}>
            {(link) => (
              <a
                href={link.url}
                target="_blank"
                rel="noreferrer"
                tabIndex={-1}
                class="truncate text-v2-text-text-muted underline hover:text-v2-text-text-base"
              >
                {link.label}
              </a>
            )}
          </For>
        </span>
      </Show>
    </div>
  )
}
