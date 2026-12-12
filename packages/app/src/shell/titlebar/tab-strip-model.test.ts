import { afterEach, describe, expect, jest, spyOn, test } from "bun:test"
import { createEffect, createMemo, createRoot, createSignal } from "solid-js"
import { createStore } from "solid-js/store"
import { OpenCode, type SessionInfo } from "@opencode/client/promise"
import { createData, type CreateDataInput } from "@opencode/client/solid"
import { ServerConnection } from "@/runtime/server/registry"
import type { SessionTab, Tab, TabInfo } from "@/shell/tabs/tabs"
import { createTabStripModel, type TabStripServerCtx } from "./tab-strip-model"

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

function createTestServer(sync?: TabStripServerCtx["data"]["session"]["sync"]) {
  const [status] = createSignal<"connected">("connected")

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
      session: sync ? { ...data.session, sync } : data.session,
      location: {
        ...data.location,
        agent: { ...data.location.agent, list: () => [] },
        provider: { ...data.location.provider, list: () => [] },
        model: { ...data.location.model, list: () => [] },
        skill: { ...data.location.skill, list: () => [] },
      },
    },
    sdk: { connection: { status } },
  }

  return { ctx, data }
}

const restores: Array<() => void> = []

afterEach(() => {
  while (restores.length > 0) restores.pop()?.()
})

function mountTabs(count: number, options?: { skipFirst?: boolean; sync?: TabStripServerCtx["data"]["session"]["sync"] }) {
  return createRoot((dispose) => {
    restores.push(dispose)

    const server = createTestServer(options?.sync)
    const initialTabs = Array.from({ length: count }, (_, index) => sessionTab(`ses_${index}`))

    initialTabs.forEach((tab, index) => {
      if (options?.skipFirst && index === 0) return
      server.data.session.remember(sessionInfo(tab.sessionId, `Title ${index}`))
    })

    const [tabs, setTabs] = createSignal<Tab[]>(initialTabs)
    const [currentTab, setCurrentTab] = createSignal<Tab | undefined>(initialTabs[0])
    const [persisted, setPersisted] = createStore<Record<string, TabInfo | undefined>>({})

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
    const activeRuns = Array.from({ length: count }, () => 0)

    initialTabs.forEach((tab, index) => {
      const key = model.keyOf(tab)
      const view = createMemo(() => model.view(key))

      createEffect(() => {
        view()
        viewRuns[index] += 1
      })

      createEffect(() => {
        model.isCurrentTab(tab)
        activeRuns[index] += 1
      })
    })

    return { server, initialTabs, tabs, setTabs, setCurrentTab, setPersisted, model, viewRuns, activeRuns }
  })
}

describe("createTabStripModel", () => {
  test("updating 1 session and switching tabs keep reactive fan-out O(1) across 50 open tabs", () => {
    const count = 50
    const state = mountTabs(count)

    state.viewRuns.fill(0)
    state.activeRuns.fill(0)

    // Updating 1 session (info, persisted title, and status) does not re-run the other 49 rows.
    state.server.data.session.remember(sessionInfo("ses_0", "Renamed", { time: { created: 1, updated: 99 } }))
    state.setPersisted(state.model.keyOf(state.initialTabs[0]), {
      title: "Renamed",
      directory: LOCATION.directory,
      prompted: true,
    })
    state.server.data.session.setStatus("ses_0", "running")

    expect(state.viewRuns.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.activeRuns).toEqual(Array.from({ length: count }, () => 0))

    // Switching tabs notifies only the outgoing and incoming tabs' active observers.
    state.setCurrentTab(state.initialTabs[1])

    expect(state.activeRuns[0]).toBe(1)
    expect(state.activeRuns[1]).toBe(1)
    expect(state.activeRuns.slice(2)).toEqual(Array.from({ length: count - 2 }, () => 0))
    expect(state.viewRuns.slice(2)).toEqual(Array.from({ length: count - 2 }, () => 0))
  })

  test("key encoding scales O(N) on mount and performs 0 encodings on lookups, updates, switches, and reorders", () => {
    const count = 50
    const spy = spyOn(window, "btoa")
    restores.push(() => spy.mockRestore())

    const state = mountTabs(count)

    expect(state.model.visibleTabIds()).toHaveLength(count)
    expect(spy.mock.calls.length).toBe(count)

    spy.mockClear()

    state.server.data.session.remember(sessionInfo("ses_10", "Updated", { time: { created: 1, updated: 42 } }))
    state.setCurrentTab(state.initialTabs[20])
    state.setTabs([...state.initialTabs].reverse())
    expect(state.model.visiblePositions().get(state.model.keyOf(state.initialTabs[0]))).toBe(count - 1)
    state.setTabs(state.tabs().slice(1))
    expect(spy.mock.calls.length).toBe(0)

    const added = sessionTab("ses_added")
    state.server.data.session.remember(sessionInfo(added.sessionId, "Added"))
    state.setTabs([...state.tabs(), added])
    expect(state.model.visiblePositions().get(state.model.keyOf(added))).toBe(count - 1)
    expect(spy.mock.calls.length).toBe(1)
  })

  test("load.timed-out unavailable transition on 1 of 50 tabs isolates the other 49 tabs", () => {
    jest.useFakeTimers()
    restores.push(() => jest.useRealTimers())

    const count = 50
    const pendingSync = new Promise<void>(() => {})
    const state = mountTabs(count, { skipFirst: true, sync: () => pendingSync })
    const key0 = state.model.keyOf(state.initialTabs[0])

    expect(state.model.view(key0).phase).toBe("loading")

    state.viewRuns.fill(0)
    jest.advanceTimersToNextTimer()

    expect(state.model.view(key0).phase).toBe("unavailable")
    expect(state.viewRuns[0]).toBe(1)
    expect(state.viewRuns.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
  })
})
