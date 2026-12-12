import { createComputed, createMemo, createSelector, createSignal, mapArray, onCleanup, untrack } from "solid-js"
import type { Data } from "@opencode/client/solid"
import type { ServerConnection } from "@/runtime/server/registry"
import type { ServerCtx } from "@/runtime/server/runtime"
import { tabKey, type PendingSession, type SessionTab, type Tab, type TabInfo } from "@/shell/tabs/tabs"
import {
  INITIAL_SESSION_TAB_LOADS_STATE,
  sameSessionTabSnapshot,
  sameSessionTabView,
  selectSessionTabView,
  transitionSessionTabLoads,
  type SessionTabLoadsEffect,
  type SessionTabLoadsEvent,
  type SessionTabLoadsState,
  type SessionTabSnapshot,
  type SessionTabView,
} from "./tab-load-machine"
import type { TabStripSection } from "./tab-strip"

// A row the For loop still renders for a tab just removed from the strip.
export const HIDDEN_SESSION_TAB_VIEW: SessionTabView = Object.freeze({
  phase: "loading",
  visible: false,
  session: undefined,
  fallbackTitle: "none",
  fallbackDirectory: undefined,
})

const EMPTY_STRINGS: ReadonlySet<string> = new Set()

function sameList<T>(a: readonly T[], b: readonly T[]) {
  return a.length === b.length && a.every((item, index) => item === b[index])
}

function sameSet<T>(a: ReadonlySet<T>, b: ReadonlySet<T>) {
  if (a === b) return true

  if (a.size !== b.size) return false

  return [...a].every((item) => b.has(item))
}

export type TabStripServerCtx = {
  data: Pick<Data, "session" | "location">
  sdk: { connection: Pick<ServerCtx["sdk"]["connection"], "status"> }
}

export type TabStripModelInput = {
  tabs: () => Tab[]
  sections: () => TabStripSection[] | undefined
  hidden: () => ((tab: Tab) => boolean) | undefined
  vertical: () => boolean
  currentTab: () => Tab | undefined
  serverCtx: (server: ServerConnection.Key) => TabStripServerCtx | undefined
  pendingSession: (key: string) => PendingSession | undefined
  persistedInfo: (key: string) => TabInfo | undefined
}

/**
 * Reactive state for `TitlebarTabStrip`: caches each tab's key once, isolates each session tab's load snapshot and
 * view into per-tab memos, and indexes visible tab positions in one shared map so updates to one session never scan
 * or re-render unrelated rows.
 */
export function createTabStripModel(input: TabStripModelInput) {
  const tabKeys = createMemo(mapArray(input.tabs, (tab) => [tab, tabKey(tab)] as const))

  const keyByTab = createMemo(() => new Map(tabKeys()))

  const tabByKeyMap = createMemo(() => new Map(tabKeys().map(([tab, key]) => [key, tab] as const)))

  const keyOf = (tab: Tab) => keyByTab().get(tab) ?? tabKey(tab)

  const tabByKey = (key: string) => tabByKeyMap().get(key)

  const isCurrentTab = createSelector(input.currentTab)

  const displayTabs = createMemo(
    () => {
      const sections = input.sections()

      if (sections) return sections.flatMap((section) => section.tabs)
      const hidden = input.hidden()

      return hidden ? input.tabs().filter((tab) => !hidden(tab)) : input.tabs()
    },
    undefined,
    { equals: sameList },
  )

  const sectionOf = createMemo(
    () =>
      new Map(input.sections()?.flatMap((section) => section.tabs.map((tab) => [keyOf(tab), section.key] as const))),
  )

  const sessionTabs = createMemo(
    () => input.tabs().filter((tab): tab is SessionTab => tab.type === "session"),
    undefined,
    { equals: sameList },
  )

  // Every session tab this strip owns, shown or hidden in a collapsed group, keeps its status and background load.
  const ownedSessionTabs = createMemo(
    () => {
      const hidden = input.hidden()

      return hidden ? sessionTabs().filter((tab) => !hidden(tab)) : sessionTabs()
    },
    undefined,
    { equals: sameList },
  )

  const [tabLoads, setTabLoads] = createSignal(INITIAL_SESSION_TAB_LOADS_STATE)
  const loadTimers = new Map<number, ReturnType<typeof setTimeout>>()

  const dispatchTabLoads = (event: SessionTabLoadsEvent) =>
    untrack(() => {
      const previous = tabLoads()
      const next = transitionSessionTabLoads(previous, event)

      if (next.state !== previous) setTabLoads(next.state)
      next.effects.forEach(runTabLoadEffect)
    })

  function runTabLoadEffect(effect: SessionTabLoadsEffect) {
    if (effect.type === "load.clear") {
      clearTimeout(loadTimers.get(effect.attempt))
      loadTimers.delete(effect.attempt)

      return
    }

    const ctx = input.serverCtx(effect.server)
    const connected = () => input.serverCtx(effect.server)?.sdk.connection.status() === "connected"

    loadTimers.set(
      effect.attempt,
      setTimeout(
        () =>
          dispatchTabLoads({
            type: "load.timed-out",
            key: effect.key,
            attempt: effect.attempt,
            connected: connected(),
          }),
        effect.timeoutMs,
      ),
    )

    const settle = () => {
      const current = input.serverCtx(effect.server)

      dispatchTabLoads({
        type: "load.settled",
        key: effect.key,
        attempt: effect.attempt,
        cached: !!current?.data.session.get(effect.sessionID),
        missing: !!current?.data.session.missing(effect.sessionID),
        connected: connected(),
      })
    }

    void (ctx?.data.session.sync(effect.sessionID) ?? Promise.resolve()).then(settle, settle)
  }

  // Only "unavailable" entries affect a tab's view; normal load start/settle transitions leave this set unchanged.
  const unavailableByKey = createMemo(
    () => {
      const state = tabLoads()

      if (state.status !== "active") return EMPTY_STRINGS

      const keys = Object.entries(state.entries).flatMap(([key, entry]) =>
        entry.phase === "unavailable" ? [key] : [],
      )

      if (keys.length === 0) return EMPTY_STRINGS

      return new Set(keys)
    },
    undefined,
    { equals: sameSet },
  )

  const tabRecords = createMemo(
    mapArray(sessionTabs, (tab) => {
      const key = untrack(() => keyOf(tab))
      const serverCtx = createMemo(() => input.serverCtx(tab.server))
      const cached = createMemo(() => !!serverCtx()?.data.session.get(tab.sessionId))
      const missing = createMemo(() => !!serverCtx()?.data.session.missing(tab.sessionId))
      const pending = createMemo(() => input.pendingSession(key))
      const persistedTitle = createMemo(() => !!input.persistedInfo(key)?.title)
      const connected = createMemo(() => serverCtx()?.sdk.connection.status() === "connected")
      const unavailable = createMemo(() => unavailableByKey().has(key))

      const snapshot = createMemo(
        (): SessionTabSnapshot => ({
          key,
          server: tab.server,
          sessionID: tab.sessionId,
          active: isCurrentTab(tab),
          pending: !!pending(),
          cached: cached(),
          missing: missing(),
          persistedTitle: persistedTitle(),
          serverReady: !!serverCtx(),
          connected: connected(),
        }),
        undefined,
        { equals: sameSessionTabSnapshot },
      )

      const view = createMemo(
        () => {
          const ctx = serverCtx()

          const loadState: SessionTabLoadsState = unavailable()
            ? { status: "active", issued: 0, entries: { [key]: { phase: "unavailable", connected: false } } }
            : INITIAL_SESSION_TAB_LOADS_STATE

          return selectSessionTabView(loadState, key, {
            active: isCurrentTab(tab),
            pending: pending(),
            session: ctx?.data.session.get(tab.sessionId),
            missing: missing(),
            persisted: input.persistedInfo(key),
            serverReady: !!ctx,
          })
        },
        undefined,
        { equals: sameSessionTabView },
      )

      const visible = createMemo(() => view().visible)

      return { key, snapshot, view, visible }
    }),
  )

  const tabRecordByKey = createMemo(() => new Map(tabRecords().map((record) => [record.key, record] as const)))

  // Runs before the visible order below reads it, so a session tab counts as visible in the same pass it appears.
  createComputed(() => {
    dispatchTabLoads({ type: "sync", tabs: tabRecords().map((record) => record.snapshot()) })
  })

  onCleanup(() => dispatchTabLoads({ type: "disposed" }))

  const view = (key: string) => tabRecordByKey().get(key)?.view() ?? HIDDEN_SESSION_TAB_VIEW

  const visibleTabs = createMemo(
    () =>
      displayTabs().filter((tab) => {
        if (tab.type === "draft") return true

        return !!tabRecordByKey().get(keyOf(tab))?.visible()
      }),
    undefined,
    { equals: sameList },
  )

  const visibleTabIds = createMemo(() => visibleTabs().map(keyOf), undefined, { equals: sameList })

  const visiblePositions = createMemo(() => new Map(visibleTabIds().map((key, index) => [key, index] as const)))

  // A section's divider shows only when a row renders on each side of it, not beside tabs still loading.
  const dividedSections = createMemo(
    () => {
      const list = input.sections()

      if (!list?.length) return EMPTY_STRINGS
      const visible = visiblePositions()

      return list.reduce<{ seen: boolean; divided: Set<string> }>(
        (acc, section) => {
          const rendered = (input.vertical() && !!section.header) || section.tabs.some((tab) => visible.has(keyOf(tab)))

          if (section.separator && rendered && acc.seen) acc.divided.add(section.key)

          if (rendered) acc.seen = true

          return acc
        },
        { seen: false, divided: new Set() },
      ).divided
    },
    undefined,
    { equals: sameSet },
  )

  // Background inactive-tab syncs wait while the active session on that server is still booting its location catalogs.
  const blockingServer = createMemo(() => {
    const current = input.currentTab()

    if (current?.type !== "session") return undefined
    const server = input.serverCtx(current.server)

    if (!server) return undefined
    const active = server.data.session.get(current.sessionId)

    if (
      !active ||
      server.data.location.agent.list(active.location) === undefined ||
      server.data.location.provider.list(active.location) === undefined ||
      server.data.location.model.list(active.location) === undefined ||
      server.data.location.skill.list(active.location) === undefined
    )
      return current.server

    return undefined
  })

  const isServerBlocked = createSelector(blockingServer)

  return {
    keyOf,
    tabByKey,
    displayTabs,
    ownedSessionTabs,
    visibleTabs,
    visibleTabIds,
    visiblePositions,
    sectionOf,
    dividedSections,
    isCurrentTab,
    isServerBlocked,
    view,
  }
}
