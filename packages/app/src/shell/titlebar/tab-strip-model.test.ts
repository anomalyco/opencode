import { afterEach, describe, expect, jest, spyOn, test } from "bun:test"
import { createEffect, createMemo, createRoot, createSignal } from "solid-js"
import { createStore } from "solid-js/store"
import { OpenCode, type SessionInfo } from "@opencode/client/promise"
import { createData, type CreateDataInput } from "@opencode/client/solid"
import { ServerConnection } from "@/runtime/server/registry"
import { tabKey, type SessionTab, type Tab, type TabInfo } from "@/shell/tabs/tabs"
import { createTabStripModel, HIDDEN_SESSION_TAB_VIEW, type TabStripServerCtx } from "./tab-strip-model"
import type { TabStripSection } from "./tab-strip"

const SERVER = ServerConnection.Key.make("local\nhttp://localhost:4096")

const LOCATION = { directory: "/project" }

const sessionInfo = (id: string, title = `Session ${id}`, extra: Partial<SessionInfo> = {}): SessionInfo => ({
  id,
  projectID: "prj_1",
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 1, updated: 1 },
  title,
  location: LOCATION,
  ...extra,
})

const sessionTab = (sessionId: string): SessionTab => ({ type: "session", server: SERVER, sessionId })

function createTestServer(options?: { readyLocation?: boolean; sync?: TabStripServerCtx["data"]["session"]["sync"] }) {
  const [status, setStatus] = createSignal<"connected" | "connecting" | "reconnecting">("connected")
  const [locationReady, setLocationReady] = createSignal(options?.readyLocation ?? true)

  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: Object.assign(
      async () => Response.json({ data: [] }),
      { preconnect: () => {} },
    ),
  })

  const events: CreateDataInput["event"] = {
    on: () => () => {},
    listen: () => () => {},
  }

  const data = createData({
    api: () => api,
    directory: LOCATION.directory,
    connection: { status },
    event: events,
  })

  const ctx: TabStripServerCtx = {
    data: {
      session: options?.sync ? { ...data.session, sync: options.sync } : data.session,
      location: {
        ...data.location,
        agent: { ...data.location.agent, list: () => (locationReady() ? [] : undefined) },
        provider: { ...data.location.provider, list: () => (locationReady() ? [] : undefined) },
        model: { ...data.location.model, list: () => (locationReady() ? [] : undefined) },
        skill: { ...data.location.skill, list: () => (locationReady() ? [] : undefined) },
      },
    },
    sdk: {
      connection: { status },
    },
  }

  return { ctx, data, setStatus, setLocationReady }
}

const restores: Array<() => void> = []

afterEach(() => {
  while (restores.length > 0) restores.pop()?.()
})

describe("createTabStripModel", () => {
  test("updating 1 of 50 open session tabs does not re-run view, index, active, or block observers for the other 49 tabs", () => {
    const count = 50

    const state = createRoot((dispose) => {
      restores.push(dispose)

      const server = createTestServer()
      const initialTabs = Array.from({ length: count }, (_, index) => sessionTab(`ses_${index}`))
      const initialInfo: Record<string, TabInfo> = {}

      initialTabs.forEach((tab, index) => {
        server.data.session.remember(sessionInfo(tab.sessionId, `Title ${index}`))
        initialInfo[tabKey(tab)] = { title: `Title ${index}`, directory: LOCATION.directory, prompted: true }
      })

      const [tabs, setTabs] = createSignal<Tab[]>(initialTabs)
      const [currentTab, setCurrentTab] = createSignal<Tab | undefined>(initialTabs[0])
      const [persisted, setPersisted] = createStore<Record<string, TabInfo | undefined>>(initialInfo)

      const model = createTabStripModel({
        tabs,
        sections: () => undefined,
        hidden: () => undefined,
        vertical: () => false,
        currentTab,
        serverCtx: (key) => (key === SERVER ? server.ctx : undefined),
        pendingSession: () => undefined,
        persistedInfo: (key) => persisted[key],
      })

      const viewRuns = Array.from({ length: count }, () => 0)
      const indexRuns = Array.from({ length: count }, () => 0)
      const activeRuns = Array.from({ length: count }, () => 0)
      const blockedRuns = Array.from({ length: count }, () => 0)

      initialTabs.forEach((tab, i) => {
        const key = model.keyOf(tab)
        const view = createMemo(() => model.view(key))
        const visibleIndex = createMemo(() => model.visiblePositions().get(key) ?? -1)

        createEffect(() => {
          view()
          viewRuns[i] += 1
        })

        createEffect(() => {
          visibleIndex()
          indexRuns[i] += 1
        })

        createEffect(() => {
          model.isCurrentTab(tab)
          activeRuns[i] += 1
        })

        createEffect(() => {
          model.isServerBlocked(tab.server)
          blockedRuns[i] += 1
        })
      })

      return {
        server,
        initialTabs,
        tabs,
        setTabs,
        setCurrentTab,
        setPersisted,
        model,
        viewRuns,
        indexRuns,
        activeRuns,
        blockedRuns,
      }
    })

    // Initial effects flushed once per tab.
    expect(state.viewRuns).toEqual(Array.from({ length: count }, () => 1))
    expect(state.activeRuns).toEqual(Array.from({ length: count }, () => 1))

    state.viewRuns.fill(0)
    state.indexRuns.fill(0)
    state.activeRuns.fill(0)
    state.blockedRuns.fill(0)

    // Update session 0's info, persisted title, status, and add a subagent child.
    state.server.data.session.remember(
      sessionInfo("ses_0", "Renamed title", {
        cost: 1.5,
        time: { created: 1, updated: 99 },
      }),
    )
    state.setPersisted(state.model.keyOf(state.initialTabs[0]), {
      title: "Renamed title",
      directory: LOCATION.directory,
      prompted: true,
    })
    state.server.data.session.setStatus("ses_0", "running")
    state.server.data.session.remember(sessionInfo("ses_0_child", "Child", { parentID: "ses_0" }))
    state.server.data.session.setStatus("ses_0_child", "running")
    state.server.data.session.setStatus("ses_0", "idle")

    expect(state.viewRuns.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.indexRuns).toEqual(Array.from({ length: count }, () => 0))
    expect(state.activeRuns).toEqual(Array.from({ length: count }, () => 0))
    expect(state.blockedRuns).toEqual(Array.from({ length: count }, () => 0))

    // Switching between two already-loaded tabs notifies only those 2 tabs' active observers.
    state.setCurrentTab(state.initialTabs[1])

    expect(state.activeRuns[0]).toBe(1)
    expect(state.activeRuns[1]).toBe(1)
    expect(state.activeRuns.slice(2)).toEqual(Array.from({ length: count - 2 }, () => 0))
    expect(state.viewRuns.slice(2)).toEqual(Array.from({ length: count - 2 }, () => 0))
    expect(state.indexRuns).toEqual(Array.from({ length: count }, () => 0))
    expect(state.blockedRuns).toEqual(Array.from({ length: count }, () => 0))

    // Opening a deferred background tab and loading it does not re-run view observers for the other 50 tabs.
    const deferred = sessionTab("ses_50")
    const deferredKey = tabKey(deferred)
    state.setPersisted(deferredKey, { title: "Deferred", directory: LOCATION.directory, prompted: true })
    state.setTabs([...state.tabs(), deferred])

    state.viewRuns.fill(0)
    state.indexRuns.fill(0)

    expect(state.model.view(deferredKey).phase).toBe("deferred")
    state.server.data.session.remember(sessionInfo("ses_50", "Deferred"))
    expect(state.model.view(deferredKey).phase).toBe("loaded")

    expect(state.viewRuns).toEqual(Array.from({ length: count }, () => 0))
    expect(state.indexRuns).toEqual(Array.from({ length: count }, () => 0))
  })

  test("key and base64 encoding scale linearly O(N) on mount and do 0 encodings on lookups, updates, switches, and reorders", () => {
    const count = 50
    const spy = spyOn(window, "btoa")
    restores.push(() => spy.mockRestore())

    const state = createRoot((dispose) => {
      restores.push(dispose)

      const server = createTestServer()
      const initialTabs = Array.from({ length: count }, (_, index) => sessionTab(`ses_${index}`))

      initialTabs.forEach((tab, index) => {
        server.data.session.remember(sessionInfo(tab.sessionId, `Title ${index}`))
      })

      const [tabs, setTabs] = createSignal<Tab[]>(initialTabs)
      const [currentTab, setCurrentTab] = createSignal<Tab | undefined>(initialTabs[0])

      const sections = createMemo<TabStripSection[]>(() => [
        { key: "s1", tabs: tabs().slice(0, 25), separator: false },
        { key: "s2", tabs: tabs().slice(25), separator: true },
      ])

      const model = createTabStripModel({
        tabs,
        sections,
        hidden: () => undefined,
        vertical: () => false,
        currentTab,
        serverCtx: (key) => (key === SERVER ? server.ctx : undefined),
        pendingSession: () => undefined,
        persistedInfo: () => undefined,
      })

      return { server, initialTabs, tabs, setTabs, setCurrentTab, model }
    })

    // Read every tab's key, position, view, section, and dividers.
    const positions = state.model.visiblePositions()
    state.initialTabs.forEach((tab, index) => {
      const key = state.model.keyOf(tab)
      expect(positions.get(key)).toBe(index)
      expect(state.model.view(key).visible).toBe(true)
    })
    expect(state.model.visibleTabIds()).toHaveLength(count)
    expect(state.model.dividedSections().has("s2")).toBe(true)

    // Exactly 1 base64Encode per tab on mount (O(N), never O(N^2)).
    expect(spy.mock.calls.length).toBe(count)

    spy.mockClear()

    // Updating a session, switching tabs, reordering all 50 tabs, and closing a tab perform 0 encodings.
    state.server.data.session.remember(sessionInfo("ses_10", "Updated", { time: { created: 1, updated: 42 } }))
    state.setCurrentTab(state.initialTabs[20])
    state.setTabs([...state.initialTabs].reverse())
    expect(state.model.visiblePositions().get(state.model.keyOf(state.initialTabs[0]))).toBe(count - 1)
    expect(state.model.dividedSections().has("s2")).toBe(true)

    state.setTabs(state.tabs().slice(1))
    expect(state.model.visibleTabs()).toHaveLength(count - 1)
    expect(spy.mock.calls.length).toBe(0)

    // Appending 1 new tab encodes only that 1 new tab.
    const added = sessionTab("ses_added")
    state.server.data.session.remember(sessionInfo(added.sessionId, "Added"))
    state.setTabs([...state.tabs(), added])
    expect(state.model.visiblePositions().get(state.model.keyOf(added))).toBe(count - 1)
    expect(spy.mock.calls.length).toBe(1)
  })

  test("reordering, closing, pinning, switching, dividers, server readiness, and empty lists stay accurate", () => {
    const state = createRoot((dispose) => {
      restores.push(dispose)

      const server = createTestServer({ readyLocation: false })
      const a = sessionTab("ses_a")
      const b = sessionTab("ses_b")
      const c = sessionTab("ses_c")
      const draft: Tab = { type: "draft", server: SERVER, draftID: "draft_1", directory: LOCATION.directory }

      server.data.session.remember(sessionInfo("ses_a", "A"))
      server.data.session.remember(sessionInfo("ses_b", "B"))
      server.data.session.remember(sessionInfo("ses_c", "C"))

      const [tabs, setTabs] = createSignal<Tab[]>([a, b, c, draft])
      const [sections, setSections] = createSignal<TabStripSection[] | undefined>(undefined)
      const [currentTab, setCurrentTab] = createSignal<Tab | undefined>(a)
      const [pinned, setPinned] = createSignal<ReadonlySet<Tab>>(new Set())

      const model = createTabStripModel({
        tabs,
        sections,
        hidden: () => (tab) => pinned().has(tab),
        vertical: () => false,
        currentTab,
        serverCtx: (key) => (key === SERVER ? server.ctx : undefined),
        pendingSession: () => undefined,
        persistedInfo: () => undefined,
      })

      return { server, a, b, c, draft, setTabs, setSections, setCurrentTab, setPinned, model }
    })

    const keyA = state.model.keyOf(state.a)
    const keyB = state.model.keyOf(state.b)
    const keyC = state.model.keyOf(state.c)
    const keyDraft = state.model.keyOf(state.draft)

    // Active session on server whose location catalogs are still undefined blocks background syncs on that server.
    expect(state.model.isServerBlocked(SERVER)).toBe(true)
    state.server.setLocationReady(true)
    expect(state.model.isServerBlocked(SERVER)).toBe(false)

    // Initial positions.
    expect(state.model.visibleTabIds()).toEqual([keyA, keyB, keyC, keyDraft])
    expect(state.model.visiblePositions().get(keyB)).toBe(1)
    expect(state.model.tabByKey(keyB)).toBe(state.b)

    // Section dividers only render when a visible section precedes them.
    const loadingTab = sessionTab("ses_loading")
    state.setTabs([loadingTab, state.a, state.b, state.c, state.draft])
    state.setSections([
      { key: "empty-loading", tabs: [loadingTab], separator: false },
      { key: "first-visible", tabs: [state.a, state.b], separator: true },
      { key: "second-visible", tabs: [state.c, state.draft], separator: true },
    ])
    expect(state.model.dividedSections().has("first-visible")).toBe(false)
    expect(state.model.dividedSections().has("second-visible")).toBe(true)

    // Once the loading tab loads, the divider before first-visible appears.
    state.server.data.session.remember(sessionInfo("ses_loading", "Loaded"))
    expect(state.model.dividedSections().has("first-visible")).toBe(true)
    expect(state.model.dividedSections().has("second-visible")).toBe(true)

    state.setSections(undefined)

    // Reorder tabs: move c to front.
    state.setTabs([state.c, state.a, state.b, state.draft])
    expect(state.model.visibleTabIds()).toEqual([keyC, keyA, keyB, keyDraft])
    expect(state.model.visiblePositions().get(keyC)).toBe(0)
    expect(state.model.visiblePositions().get(keyA)).toBe(1)
    expect(state.model.visiblePositions().get(keyB)).toBe(2)

    // Pin tab a (hides it from strip and ownedSessionTabs).
    state.setPinned(new Set([state.a]))
    expect(state.model.visibleTabIds()).toEqual([keyC, keyB, keyDraft])
    expect(state.model.visiblePositions().get(keyA)).toBeUndefined()
    expect(state.model.visiblePositions().get(keyB)).toBe(1)
    expect(state.model.ownedSessionTabs()).toEqual([state.c, state.b])

    // Unpin tab a.
    state.setPinned(new Set<Tab>())
    expect(state.model.visibleTabIds()).toEqual([keyC, keyA, keyB, keyDraft])
    expect(state.model.ownedSessionTabs()).toEqual([state.c, state.a, state.b])

    // Close active tab a and switch to b.
    state.setTabs([state.c, state.b, state.draft])
    state.setCurrentTab(state.b)
    expect(state.model.isCurrentTab(state.a)).toBe(false)
    expect(state.model.isCurrentTab(state.b)).toBe(true)
    expect(state.model.view(keyA)).toBe(HIDDEN_SESSION_TAB_VIEW)
    expect(state.model.visibleTabIds()).toEqual([keyC, keyB, keyDraft])

    // Rebuilding sections with identical divided keys keeps dividedSections referentially stable.
    let dividerRuns = 0
    state.setTabs([state.a, state.b, state.c])
    state.setSections([
      { key: "g1", tabs: [state.a, state.b], separator: false },
      { key: "g2", tabs: [state.c], separator: true },
    ])

    const stopDivider = createRoot((dispose) => {
      createEffect(() => {
        state.model.dividedSections()
        dividerRuns += 1
      })

      return dispose
    })

    restores.push(stopDivider)
    expect(dividerRuns).toBe(1)

    state.setSections([
      { key: "g1", tabs: [state.a, state.b], separator: false },
      { key: "g2", tabs: [state.c], separator: true },
    ])
    expect(dividerRuns).toBe(1)

    // Empty tab list.
    state.setTabs([])
    state.setCurrentTab(undefined)
    expect(state.model.visibleTabs()).toEqual([])
    expect(state.model.visibleTabIds()).toEqual([])
    expect(state.model.visiblePositions().size).toBe(0)
    expect(state.model.isServerBlocked(SERVER)).toBe(false)
  })

  test("load.timed-out unavailable transition on 1 of 50 tabs isolates the other 49 tabs", () => {
    jest.useFakeTimers()
    restores.push(() => jest.useRealTimers())

    const count = 50
    const pendingSync = new Promise<void>(() => {})

    const state = createRoot((dispose) => {
      restores.push(dispose)

      const server = createTestServer({ sync: () => pendingSync })
      const initialTabs = Array.from({ length: count }, (_, index) => sessionTab(`ses_${index}`))

      // Tab 0 is uncached and has no persisted title so it enters loading; tabs 1..49 are cached.
      initialTabs.slice(1).forEach((tab, index) => {
        server.data.session.remember(sessionInfo(tab.sessionId, `Title ${index + 1}`))
      })

      const [tabs] = createSignal<Tab[]>(initialTabs)
      const [currentTab] = createSignal<Tab | undefined>(initialTabs[0])

      const model = createTabStripModel({
        tabs,
        sections: () => undefined,
        hidden: () => undefined,
        vertical: () => false,
        currentTab,
        serverCtx: (key) => (key === SERVER ? server.ctx : undefined),
        pendingSession: () => undefined,
        persistedInfo: () => undefined,
      })

      const viewRuns = Array.from({ length: count }, () => 0)

      initialTabs.forEach((tab, i) => {
        const key = model.keyOf(tab)
        const view = createMemo(() => model.view(key))

        createEffect(() => {
          view()
          viewRuns[i] += 1
        })
      })

      return { initialTabs, model, viewRuns }
    })

    const key0 = state.model.keyOf(state.initialTabs[0])
    expect(state.model.view(key0).phase).toBe("loading")

    state.viewRuns.fill(0)

    jest.advanceTimersToNextTimer()

    expect(state.model.view(key0).phase).toBe("unavailable")
    expect(state.viewRuns[0]).toBe(1)
    expect(state.viewRuns.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
  })
})
