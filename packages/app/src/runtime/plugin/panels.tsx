import {
  batch,
  createEffect,
  createMemo,
  createRenderEffect,
  createSignal,
  For,
  mergeProps,
  on,
  onCleanup,
  Show,
  untrack,
  type Accessor,
  type JSX,
} from "solid-js"
import { Schema } from "effect"
import { createMediaQuery } from "@solid-primitives/media"
import {
  SESSION_REVIEW_V2_SIDEBAR_WIDTH_DEFAULT,
  SESSION_REVIEW_V2_SIDEBAR_WIDTH_MAX,
  SESSION_REVIEW_V2_SIDEBAR_WIDTH_MIN,
} from "@opencode/session-ui/v2/session-review-v2"
import type { PanelFrame, PanelSidebar, MountedSession, SessionScreen } from "@opencode/plugin/gui"
import { BuiltinPanel, type BuiltinPanelTab } from "@opencode/plugin/gui/builtin"
import { PanelContext } from "@opencode/plugin/gui/host"
import { same } from "@/runtime/persistence/equality"
import { sessionTabPane, type SessionPane, type SessionTabs } from "@/shell/state/session-tabs"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { Persistence } from "@/runtime/persistence/schema"
import { usePluginHost } from "./host"
import { Contribution } from "./render"
import { usePluginAttachment } from "./attachment"
import { legacyKeys, panelKey, pruneTransientKeys } from "./panel-keys"
import { closedEntry, createSideFocus, type ClosedTabs } from "./closed-tabs"
import {
  createNewTabsState,
  selectNewTabFocus,
  selectPaneNewTabs,
  selectShownNewTab,
  transitionNewTabs,
  type NewTabsEvent,
} from "./new-tab-machine"

type Tabs = Accessor<{
  tabs(): SessionTabs
  all(): string[]
  active(): string | undefined
  setAll(all: string[]): void
  setActive(tab: string | undefined): void
  close(tab: string): void
  remap(rewrite: (tab: string) => string): void
  target(pane: SessionPane, plugin?: string, index?: number): void
}>

export type RegionEntry = {
  readonly key: string
  readonly plugin: string
  readonly tab: BuiltinPanelTab
  readonly provider: BuiltinPanel
}

/** One pane of the region: its tabs, in strip order, and the tab it shows. */
export type RegionPane = {
  readonly id: SessionPane
  /** Every tab listed in the pane, stored or not. */
  readonly entries: Accessor<RegionEntry[]>
  /** Drawn strip order by key. Renders iterate keys so a provider's fresh tab objects never remount a trigger. */
  readonly keys: Accessor<string[]>
  readonly active: Accessor<string | undefined>
  readonly selected: Accessor<RegionEntry | undefined>
  /** A plugin's tab ids stored in this pane. */
  readonly openFor: (plugin: string) => string[]
  readonly lead: () => boolean
}

const SidebarState = Persistence.struct({
  sidebarOpened: Schema.Boolean,
  sidebarWidth: Schema.Finite.check(
    Schema.isBetween({ minimum: SESSION_REVIEW_V2_SIDEBAR_WIDTH_MIN, maximum: SESSION_REVIEW_V2_SIDEBAR_WIDTH_MAX }),
  ),
  expandMode: Schema.Literals(["expand", "collapse"]),
  sidebarSide: Schema.Literals(["start", "end"]),
})

/**
 * The inner sidebar preference every side panel shares. The key predates plugins. `Layout.sidebar` reads it while
 * the session screen that created it is mounted.
 */
export function createPanelSidebar(): PanelSidebar {
  const [store, setStore, , ready] = persisted(Persist.global("review-panel-v2"), SidebarState, {
    sidebarOpened: true,
    sidebarWidth: SESSION_REVIEW_V2_SIDEBAR_WIDTH_DEFAULT,
    expandMode: "collapse",
    sidebarSide: "start",
  })

  const sidebar: PanelSidebar = {
    opened: () => store.sidebarOpened,
    width: () => store.sidebarWidth,
    transition: ready,
    resize: (width) =>
      setStore(
        "sidebarWidth",
        Math.min(SESSION_REVIEW_V2_SIDEBAR_WIDTH_MAX, Math.max(SESSION_REVIEW_V2_SIDEBAR_WIDTH_MIN, width)),
      ),
    toggle: () => setStore("sidebarOpened", (opened) => !opened),
    side: () => store.sidebarSide,
    move: (side) => setStore("sidebarSide", side),
  }

  onCleanup(usePluginAttachment().sidebar(sidebar))

  return sidebar
}

/**
 * Every panel plugins offer in one region of the routed session, merged with the stored strip. `view` returns the
 * routed session's object, a new one per routed session.
 */
export function createRegion(input: {
  region: BuiltinPanel["region"]
  view: Accessor<MountedSession>
  screen: SessionScreen
  tabs: Tabs
  closed: ClosedTabs
  /** Opens and selects a stored tab by key, as a reopened tab whose panel has no `restore` comes back. */
  open: (key: string) => void
  /** Whether the side region is open, and the user's toggle for it. */
  side: Accessor<{ opened(): boolean; toggle(): void }>
  /** Runs when a close leaves no stored tab and no New tab, in the same batch as the close. */
  onEmptied?: () => void
  /** Runs work that forces a layout, like moving focus, once the region's open motion lands. */
  settled?: (run: () => void) => void
}) {
  const settled = input.settled ?? ((run: () => void) => run())
  // The text field focus left when the user opened the side region, which a close from inside it returns to.
  let returnFocus: HTMLElement | undefined
  const host = usePluginHost()
  const stored = () => input.tabs().all()
  const providers = createMemo(() => host.items(BuiltinPanel).filter((item) => item.value.region === input.region))

  const entries = createMemo<RegionEntry[]>(
    (previous) => {
      const prior = new Map(previous.map((entry) => [entry.key, entry]))

      return providers().flatMap((item) => {
        const prefix = `${item.plugin}:`
        const open = stored().flatMap((key) => (key.startsWith(prefix) ? [key.slice(prefix.length)] : []))

        return item.value.list(panelInput(input.view, input.screen, { open })).map((tab): RegionEntry => {
          const key = panelKey(item.plugin, tab.id)
          const existing = prior.get(key)

          if (existing && existing.tab === tab && existing.provider === item.value) return existing

          return {
            key,
            plugin: item.plugin,
            tab,
            provider: item.value,
          }
        })
      })
    },
    [],
    { equals: same },
  )

  const byKey = createMemo(() => new Map(entries().map((entry) => [entry.key, entry])))

  // Rewrites stored keys once their panel is present: keys stored before plugins (e.g. "context") or under an
  // plugin's earlier id, and ids a panel writes more than one way. Duplicates collapse, so one file stored two ways
  // is one tab.
  createEffect(() => {
    const legacy = legacyKeys(providers())
    const normalizers = providers().flatMap((item) => (item.value.normalize ? [item] : []))

    if (legacy.size === 0 && normalizers.length === 0) return

    const rewrite = (key: string) => {
      const moved = legacy.get(key)

      if (moved) return moved
      const item = normalizers.find((provider) => key.startsWith(`${provider.plugin}:`))

      if (!item?.value.normalize) return key

      return panelKey(
        item.plugin,
        item.value.normalize(
          panelInput(input.view, input.screen, {
            id: key.slice(item.plugin.length + 1),
          }),
        ),
      )
    }

    // remap reads the stored tabs and writes nothing once every key is canonical, so this settles in one rerun.
    input.tabs().remap(rewrite)
  })

  const strip = createMemo(() => {
    const listed = stored().flatMap((key) => {
      const entry = byKey().get(key)

      return entry && !entry.tab.pinned ? [entry] : []
    })

    return [
      ...entries().filter((entry) => entry.tab.pinned),
      ...listed.filter((entry) => entry.tab.first),
      ...listed.filter((entry) => !entry.tab.first),
    ]
  })

  // A pinned tab shows in the side pane. A listed tab the strip does not store, e.g. a terminal another session opened,
  // belongs with its plugin's last stored tab, so a grouped render stays in one pane.
  const paneOf = (entry: RegionEntry): SessionPane => {
    const tabs = input.tabs().tabs()

    if (entry.tab.pinned) return "side"

    if (tabs.all.includes(entry.key)) return sessionTabPane(tabs, entry.key)
    const sibling = tabs.all.findLast((key) => key.startsWith(`${entry.plugin}:`))

    return sibling ? sessionTabPane(tabs, sibling) : "side"
  }

  const paneOfKey = (key: string) => {
    const entry = byKey().get(key)

    return entry ? paneOf(entry) : sessionTabPane(input.tabs().tabs(), key)
  }

  // Narrow screens never select a transient tab: a stored one falls back like a missing tab.
  const desktop = createMediaQuery("(min-width: 768px)")

  const active = createMemo(() => {
    const value = input.tabs().active()

    if (value && strip().some((entry) => entry.key === value && (desktop() || !entry.tab.transient))) return value

    const eligible = strip().filter(
      (entry) => paneOf(entry) === "side" && entry.tab.fallback && (desktop() || !entry.tab.transient),
    )

    return [
      ...eligible.filter((entry) => !entry.tab.pinned && !entry.tab.first),
      ...eligible.filter((entry) => !entry.tab.pinned && entry.tab.first),
      ...eligible.filter((entry) => entry.tab.pinned),
    ][0]?.key
  })

  // The effect's own value marks its first run: the selection the region mounts with, stored or fallback.
  createEffect(
    on(active, (key, _, restored: boolean = true) => {
      const entry = key ? byKey().get(key) : undefined

      if (entry)
        entry.provider.focus?.(
          panelInput(input.view, input.screen, {
            tab: entry.tab,
            restored,
          }),
        )

      return false
    }),
  )

  const createPane = (pane: SessionPane): RegionPane => {
    const paneStrip = createMemo(() => strip().filter((entry) => paneOf(entry) === pane))
    const drawn = createMemo(() => paneStrip().filter((entry) => !entry.tab.hidden))

    const paneActive = createMemo(() => {
      const key = active()
      const members = paneStrip()

      if (key && members.some((entry) => entry.key === key)) return key
      const shown = input.tabs().tabs().selected?.[pane]

      if (shown && members.some((entry) => entry.key === shown && (desktop() || !entry.tab.transient))) return shown

      if (pane !== "side") return members[0]?.key
      const eligible = members.filter((entry) => entry.tab.fallback && (desktop() || !entry.tab.transient))

      return [
        ...eligible.filter((entry) => !entry.tab.pinned && !entry.tab.first),
        ...eligible.filter((entry) => !entry.tab.pinned && entry.tab.first),
        ...eligible.filter((entry) => entry.tab.pinned),
      ][0]?.key
    })

    return {
      id: pane,
      entries: createMemo(() => entries().filter((entry) => paneOf(entry) === pane)),
      keys: createMemo(() => drawn().map((entry) => entry.key), [], { equals: same }),
      active: paneActive,
      selected: createMemo(() => {
        const key = paneActive()

        return key ? byKey().get(key) : undefined
      }),
      openFor: (plugin: string) =>
        stored().flatMap((key) =>
          key.startsWith(`${plugin}:`) && sessionTabPane(input.tabs().tabs(), key) === pane
            ? [key.slice(plugin.length + 1)]
            : [],
        ),
      lead: () => !!drawn().find((entry) => !entry.tab.pinned)?.tab.first,
    }
  }

  const panes: Record<SessionPane, RegionPane> = {
    side: createPane("side"),
    split: createPane("split"),
    bottom: createPane("bottom"),
  }

  const activePane = createMemo(() => {
    const entry = byKey().get(active() ?? "")

    return entry ? paneOf(entry) : "side"
  })

  // The stored keys of transient tabs their panel no longer lists, which an effect below removes.
  const transientPruned = createMemo(() => {
    const transient = providers().flatMap((item) => (item.value.transient ? [`${item.plugin}:`] : []))

    if (transient.length === 0) return undefined

    return pruneTransientKeys(stored(), new Set(byKey().keys()), transient)
  })

  // A strip whose last tab is a transient one about to leave is not empty yet: its removal closes the region rather
  // than opening a New tab in it.
  const empty = createMemo(() => strip().length === 0 && transientPruned() === undefined)

  // Focus leaves before the close starts, back to where it was; otherwise the panel hands it to its toggle.
  const giveBackFocus = () => {
    const focused = document.activeElement

    // The review toggle in the panel's strip belongs to the session, so the panel hands its focus to the header's copy.
    const inside =
      !!document.getElementById("review-panel")?.contains(focused) &&
      !focused?.closest('[data-slot="session-review-panel-toggle"]')

    const back = returnFocus
    returnFocus = undefined

    if (inside && back?.isConnected) back.focus({ preventScroll: true })
  }

  // Emptying the region closes it, so focus goes back as the user's own close would give it.
  const emptied = () => {
    giveBackFocus()
    input.onEmptied?.()
  }

  // The host's New tab views (`new-tab-machine.ts`). The side region reports whether it is open on screen.
  const [newTabsState, setNewTabsState] = createSignal(createNewTabsState())
  const [sideOpen, setSideOpen] = createSignal(false)
  const [addMenuRequest, setAddMenuRequest] = createSignal<{ readonly pane: SessionPane; readonly seq: number }>()
  let addMenuSeq = 0

  const dispatchNewTabs = (event: NewTabsEvent) => {
    const next = transitionNewTabs(untrack(newTabsState), event)

    setNewTabsState(next.state)

    if (next.effects.length > 0) emptied()
  }

  // Feeds the machine the region's tabs each time they change: a tab that selects itself replaces the New tab its pane
  // shows, a split or bottom pane takes its New tabs when it closes, and an open, empty side region opens one.
  createRenderEffect(() =>
    dispatchNewTabs({
      type: "sync",
      snapshot: {
        session: input.view().key,
        empty: empty(),
        regionActive: active(),
        sideOpen: sideOpen(),
        panes: {
          side: { active: panes.side.active(), keys: panes.side.keys() },
          split: { active: panes.split.active(), keys: panes.split.keys() },
          bottom: { active: panes.bottom.active(), keys: panes.bottom.keys() },
        },
      },
    }),
  )

  // Transient panels are not restored: their stored keys leave once the panel stops listing them. One that leaves
  // the strip empty, like a terminal whose shell exited, closes the region as closing the last tab does.
  createEffect(() => {
    const pruned = transientPruned()

    if (!pruned) return

    batch(() => {
      input.tabs().setAll(pruned.keys)

      if (pruned.emptied && selectPaneNewTabs(untrack(newTabsState), "side").length === 0) emptied()
    })
  })

  const newTabs = (pane: SessionPane) => selectPaneNewTabs(newTabsState(), pane)

  const shownNewTab = (pane: SessionPane) => selectShownNewTab(newTabsState(), pane, panes[pane].active())

  // Closing the last New tab of a strip with no tabs closes the region, as closing its last tab does.
  const dismissNewTab = (id: string) => batch(() => dispatchNewTabs({ type: "dismiss", id, empty: untrack(empty) }))

  return {
    /** Whether a key event belongs to the side region rather than the session around it. */
    focus: createSideFocus(),
    entries,
    /** The drawn strip of the pane that holds the selected tab, by key. */
    keys: () => panes[activePane()].keys(),
    /** The strip holds no tab, hidden ones included. */
    empty,
    entry: (key: string) => byKey().get(key),
    active,
    selected: createMemo(() => {
      const key = active()

      return key ? byKey().get(key) : undefined
    }),
    pane: (pane: SessionPane) => panes[pane],
    paneOf: paneOfKey,
    wide: createMemo(() => providers().some((item) => item.value.wide)),
    /** A plugin's tab ids in the stored strip. */
    openFor: (plugin: string) =>
      stored().flatMap((key) => (key.startsWith(`${plugin}:`) ? [key.slice(plugin.length + 1)] : [])),
    /** Selects a tab and shows it over the New tab its pane showed, which stays in the strip. */
    select(key: string) {
      batch(() => {
        dispatchNewTabs({ type: "select.tab", pane: paneOfKey(key) })
        input.tabs().setActive(key)
      })
    },
    /**
     * A tab is about to open. When its pane already selects it, the open changes no selection, so the New tab the pane
     * shows over it is replaced here; any other open replaces it by becoming the selection.
     */
    opening(key: string) {
      const pane = paneOfKey(key)

      if (untrack(panes[pane].active) === key) dispatchNewTabs({ type: "open.selected", pane })
    },
    /** The new tab views of a pane, by id in strip order. */
    newTabs,
    /** The id of the new tab view a pane shows: the chosen one, else the newest while the pane selects no tab. */
    shownNewTab,
    newTab: (pane: SessionPane) => shownNewTab(pane) !== undefined,
    selectNewTab(pane: SessionPane, id: string) {
      dispatchNewTabs({ type: "select.new", pane, id })
    },
    /** Latest request to open a pane's "+" menu (or run its sole/primary item) from the keyboard. */
    addMenuRequest,
    /** Opens a pane's "+" launcher menu, defaulting to the pane holding the selected tab. */
    openAddMenu(pane: SessionPane = activePane()) {
      addMenuSeq += 1
      setAddMenuRequest({ pane, seq: addMenuSeq })
    },
    /** Adds a new tab view in a pane, by default the one holding the selected tab, and shows it. */
    openNewTab(pane: SessionPane = activePane()) {
      dispatchNewTabs({ type: "open", pane })
    },
    dismissNewTab,
    /** The pane's New tab view should give the keyboard to its first field: the person just asked for it. */
    newTabFocus: (pane: SessionPane) => selectNewTabFocus(newTabsState(), pane),
    /** The New tab view gave the keyboard to its field. */
    newTabFocused: () => dispatchNewTabs({ type: "focus.taken" }),
    /** Runs once the side region stops moving, at once while it is still; hidden contents cannot take focus. */
    settled,
    /** Closes the shown new tab view in the given or active pane; returns whether one was showing. */
    closeNewTab(pane: SessionPane = activePane()) {
      const id = shownNewTab(pane)

      if (!id) return false
      dismissNewTab(id)

      return true
    },
    /** The side region reports whether it is open on screen, which opens a New tab in an empty one. */
    syncSideOpen: (open: boolean) => void setSideOpen(open),
    /** Opens or closes the side region for the user. Opening moves focus into it once it lands; closing gives focus back. */
    toggle() {
      const side = input.side()
      const focused = document.activeElement

      if (side.opened()) {
        giveBackFocus()
        side.toggle()

        return
      }

      returnFocus =
        focused instanceof HTMLElement && (focused.isContentEditable || /^(INPUT|TEXTAREA)$/.test(focused.tagName))
          ? focused
          : undefined
      // A New tab the region opens on takes the keyboard in its field.
      dispatchNewTabs({ type: "focus.requested", pane: "side" })
      side.toggle()
      const key = active()
      const entry = key ? byKey().get(key) : undefined

      if (entry) entry.provider.enter?.(panelInput(input.view, input.screen, { tab: entry.tab }))
      settled(() => {
        const root = document.getElementById("review-panel")
        const current = document.activeElement

        // Focus the reader moved during the motion, such as into a menu they opened, stays where they put it.
        if (!root || root.contains(current) || (current !== focused && current !== document.body)) return
        root.focus({ preventScroll: true, focusVisible: false })
      })
    },
    close(key: string) {
      const entry = byKey().get(key)
      const last = stored().length === 1 && stored()[0] === key
      const closed = entry && closedEntry(key, entry.provider, panelInput(input.view, input.screen, { tab: entry.tab }))
      const index = stored().indexOf(key)

      if (closed)
        input.closed.push(input.view(), { ...closed, pane: paneOfKey(key), index: index === -1 ? undefined : index })
      // New tabs left in the strip keep the region open.
      batch(() => {
        input.tabs().close(key)

        // The strip is empty now, so a split or bottom pane closed and only the side pane's New tabs remain.
        if (last && selectPaneNewTabs(untrack(newTabsState), "side").length === 0) emptied()
      })

      if (entry)
        entry.provider.close?.(
          panelInput(input.view, input.screen, {
            tab: entry.tab,
          }),
        )
    },
    /**
     * The session's closed files that are not open again, newest first, as "Recently closed" lists them. ⌘⇧T still
     * reopens the newest closed tab of any kind.
     */
    recent: createMemo(() => {
      const open = new Set(stored())

      return input.closed.list(input.view()).filter((entry) => !!entry.file && !open.has(entry.key))
    }),
    /** When the tab `reopen()` brings back closed. */
    lastClosedTime: () => input.closed.list(input.view())[0]?.closed,
    /** Brings back the closed tab under `key`, or the newest one, where it closed or in `pane`. */
    reopen(key?: string, pane?: SessionPane) {
      const entry = input.closed.take(input.view(), key)

      if (!entry) return
      const plugin = entry.key.slice(0, entry.key.indexOf(":"))
      const provider = providers().find((item) => item.plugin === plugin)?.value

      if (!stored().includes(entry.key)) input.tabs().target(pane ?? entry.pane ?? "side", plugin, entry.index)

      if (!provider?.restore) return input.open(entry.key)
      provider.restore({
        session: input.view(),
        screen: input.screen,
        id: entry.key.slice(plugin.length + 1),
        data: entry.data,
      })
    },
  }
}

export type Region = ReturnType<typeof createRegion>

/**
 * Grouped content stays mounted while any member is listed; other tabs mount only while selected, and the last one
 * stays mounted, hidden, while the pane selects nothing.
 */
export function RegionContent(props: {
  pane: RegionPane
  view: MountedSession
  screen: SessionScreen
  frame: Omit<PanelFrame, "visible" | "open"> & { shown: Accessor<boolean> }
}) {
  const groups = createMemo(() =>
    Array.from(new Set(props.pane.entries().flatMap((entry) => (entry.tab.group ? [groupKey(entry)] : [])))),
  )

  // A switch to a session with nothing open in this pane keeps the last tab, so switching back shows it again instead of
  // tearing down and building a panel such as the review, its file tree and diffs, on every switch. Closing a tab in
  // the same session still unmounts it.
  const kept = createMemo<{ key: string | undefined; session: string }>((previous) => {
    const entry = props.pane.selected()
    const session = props.view.key

    if (!entry && previous?.key && previous.session !== session) return previous

    return { key: entry && !entry.tab.group ? entry.key : undefined, session }
  })

  const single = () => kept().key

  const shown = () => props.pane.selected()?.key === single()

  return (
    <>
      <For each={groups()}>
        {(group) => {
          const active = () => {
            const entry = props.pane.selected()

            return !!entry && groupKey(entry) === group
          }

          // The last selected member keeps rendering while the group is hidden.
          const member = createMemo<RegionEntry | undefined>((previous) => {
            const members = props.pane.entries().filter((entry) => groupKey(entry) === group)
            const selected = props.pane.selected()

            if (selected && groupKey(selected) === group) return selected

            return members.find((entry) => entry.key === previous?.key) ?? members[0]
          })

          return (
            <Show when={member()?.plugin} keyed>
              {(plugin) => (
                <div
                  id={member()?.tab.dom?.panel}
                  role="tabpanel"
                  aria-labelledby={active() && !member()?.tab.hidden ? member()?.tab.dom?.tab : undefined}
                  data-slot="tabs-content"
                  class="h-full min-h-0 overflow-hidden"
                  classList={{ hidden: !active() }}
                  inert={!active() || undefined}
                >
                  <PanelContext.Provider
                    value={{
                      ...props.frame,
                      visible: () => props.frame.shown() && active(),
                      open: () => props.pane.openFor(plugin),
                    }}
                  >
                    <Contribution plugin={plugin}>
                      {() =>
                        member()!.provider.render(
                          panelInput(() => props.view, props.screen, {
                            get tab() {
                              return member()!.tab
                            },
                          }),
                        )
                      }
                    </Contribution>
                  </PanelContext.Provider>
                </div>
              )}
            </Show>
          )
        }}
      </For>
      <Show when={single()} keyed>
        {(key) => {
          const entry = createMemo(() => props.pane.entries().find((item) => item.key === key))

          return (
            <Show when={entry()?.plugin} keyed>
              {(plugin) => (
                <div
                  id={entry()?.tab.dom?.panel}
                  role="tabpanel"
                  aria-labelledby={entry()?.tab.hidden ? undefined : entry()?.tab.dom?.tab}
                  tabIndex={entry()?.tab.tabbable ? 0 : undefined}
                  data-slot="tabs-content"
                  class="flex flex-col h-full overflow-hidden contain-strict"
                  // Out of the pane's flow and skipped while hidden, so showing it again reuses its style and layout.
                  // Skipped content takes neither focus nor the pointer, and unlike `inert`, flipping it restyles
                  // nothing inside.
                  classList={{ "absolute inset-0 [content-visibility:hidden]": !shown() }}
                  aria-hidden={!shown() || undefined}
                >
                  <PanelContext.Provider
                    value={{
                      ...props.frame,
                      visible: () => props.frame.shown() && shown(),
                      open: () => props.pane.openFor(plugin),
                    }}
                  >
                    <Contribution plugin={plugin}>
                      {() =>
                        entry()!.provider.render(
                          panelInput(() => props.view, props.screen, {
                            get tab() {
                              return entry()!.tab
                            },
                          }),
                        )
                      }
                    </Contribution>
                  </PanelContext.Provider>
                </div>
              )}
            </Show>
          )
        }}
      </Show>
    </>
  )
}

function groupKey(entry: RegionEntry) {
  return `${entry.plugin}/${entry.tab.group ?? entry.key}`
}

/** Keeps session and tab getters live while the owning screen stays constant. Spreading would snapshot getters. */
function panelInput<T extends object>(view: Accessor<MountedSession>, screen: SessionScreen, fields: T) {
  return mergeProps(
    {
      get session() {
        return view()
      },
      screen,
    },
    fields,
  )
}

/** Renders one panel as a narrow-screen view. */
export function MobilePanel(props: {
  entry: RegionEntry
  view: MountedSession
  screen: SessionScreen
  sidebar: PanelSidebar
  visible: boolean
  open: Accessor<readonly string[]>
}): JSX.Element {
  return (
    <PanelContext.Provider
      value={{
        visible: () => props.visible,
        present: () => props.visible,
        placement: () => "mobile",
        reserve: () => false,
        animate: () => true,
        sidebar: props.sidebar,
        open: props.open,
      }}
    >
      <Contribution plugin={props.entry.plugin}>
        {() =>
          props.entry.provider.render(
            panelInput(() => props.view, props.screen, {
              get tab() {
                return props.entry.tab
              },
            }),
          )
        }
      </Contribution>
    </PanelContext.Provider>
  )
}
