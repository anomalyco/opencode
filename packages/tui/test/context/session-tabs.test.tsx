/** @jsxImportSource @opentui/solid */
import { expect, spyOn, test } from "bun:test"
import type { OpenCodeEvent } from "@opencode/client"
import { testRender } from "@opentui/solid"
import { mkdirSync, watch } from "fs"
import path from "path"
import { ConfigProvider, useConfig } from "../../src/config"
import { ClientProvider, useClient } from "../../src/context/client"
import { DataProvider, useData } from "../../src/context/data"
import { LocationProvider } from "../../src/context/location"
import { RouteProvider, useRoute } from "../../src/context/route"
import { TuiAppProvider } from "../../src/context/runtime"
import { SessionTabsProvider, useSessionTabs } from "../../src/context/session-tabs"
import { SessionTerminalsProvider, useSessionTerminals } from "../../src/context/session-terminals"
import { NEW_SESSION_TAB_TITLE } from "../../src/context/session-tabs-model"
import { StorageProvider, useStorage } from "../../src/context/storage"
import { createApi, createEventStream, createFetch, directory, json } from "../fixture/tui-client"
import { TestTuiContexts } from "../fixture/tui-environment"
import { tmpdir } from "../fixture/fixture"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"
import { until } from "../fixture/turn"

const wait = until

async function renderSessionTabs(
  initialSessionID: string,
  options?: {
    state?: string
    serverKey?: string
    scope?: "global" | "cwd"
    title?: string
    home?: boolean
    persisted?: string[]
    sessionGate?: Promise<void>
    sessionDirectories?: Record<string, string>
    sessionParents?: Record<string, string>
    sessionTimes?: Record<string, { idle?: number; viewed?: number }>
    sessionOutcomes?: Record<string, "succeeded" | "failed" | "interrupted">
    newLocation?: "launch" | "inherit"
    launchDirectory?: string
    tabsEnabled?: boolean
    viewFailures?: number
    experimental?: Record<string, boolean>
  },
) {
  const temporary = options?.state ? undefined : await tmpdir()
  const state = options?.state ?? temporary!.path
  if (options?.persisted) {
    const file = path.join(state, "test", "tui", "tabs.json")
    mkdirSync(path.dirname(file), { recursive: true })
    await Bun.write(
      file,
      JSON.stringify({
        global: { tabs: [], unread: { ses_legacy: "error" } },
        cwd: {
          [directory]: {
            tabs: options.persisted.map((sessionID) => ({ sessionID })),
            unread: { ses_legacy: "activity" },
          },
        },
      }),
    )
  }
  const events = createEventStream()
  const sessions: string[] = []
  const views: string[] = []
  const viewWatermarks: number[] = []
  const locations: string[] = []
  const vcsLocations: string[] = []
  const sessionTimes = Object.fromEntries(
    Object.entries(options?.sessionTimes ?? {}).map(([sessionID, time]) => [sessionID, { ...time }]),
  )
  const calls = createFetch(async (url, request) => {
    if (url.pathname === "/api/experimental/session/shared/terminal") return json({ data: [{ id: "pty-1" }] })
    if (url.pathname === "/api/location") {
      const requested = url.searchParams.get("location[directory]") ?? directory
      locations.push(requested)
      return json({
        directory: requested,
        project: { id: "project", directory: requested, canonical: directory },
      })
    }
    if (url.pathname === "/api/vcs") {
      const requested = url.searchParams.get("location[directory]") ?? directory
      vcsLocations.push(requested)
      return json({
        location: { directory: requested },
        data: { branch: { current: "main", default: "main" } },
      })
    }
    if (url.pathname === "/api/session" && url.searchParams.has("parentID")) {
      const parentID = url.searchParams.get("parentID")
      const children = Object.entries(options?.sessionParents ?? {})
        .filter(([, parent]) => parent === parentID)
        .map(([sessionID]) => sessionInfo(sessionID))
      return json({ data: children, cursor: {} })
    }
    const viewed = url.pathname.match(/^\/api\/session\/([^/]+)\/view$/)?.[1]
    if (viewed && request.method === "POST") {
      views.push(viewed)
      const payload: unknown = await request.json()
      if (typeof payload !== "object" || payload === null || !("idle" in payload) || typeof payload.idle !== "number")
        throw new Error("Expected an idle watermark")
      viewWatermarks.push(payload.idle)
      if (views.length <= (options?.viewFailures ?? 0)) return new Response(null, { status: 503 })
      const time = (sessionTimes[viewed] ??= {})
      time.viewed = Math.min(payload.idle, time.idle ?? payload.idle)
      return new Response(null, { status: 204 })
    }
    const sessionID = url.pathname.match(/^\/api\/session\/([^/]+)$/)?.[1]
    if (!sessionID) return undefined
    sessions.push(sessionID)
    await options?.sessionGate
    return json({ data: sessionInfo(sessionID) })
  }, events)

  function sessionInfo(sessionID: string) {
    return {
      id: sessionID,
      parentID: options?.sessionParents?.[sessionID],
      title: sessionID === initialSessionID ? options?.title : undefined,
      projectID: "project",
      location: { directory: options?.sessionDirectories?.[sessionID] ?? directory },
      cost: 0,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      outcome: options?.sessionOutcomes?.[sessionID],
      time: { created: 0, updated: 0, ...sessionTimes[sessionID] },
    }
  }
  let tabs!: ReturnType<typeof useSessionTabs>
  let terminals!: ReturnType<typeof useSessionTerminals>
  let route!: ReturnType<typeof useRoute>
  let client!: ReturnType<typeof useClient>
  let data!: ReturnType<typeof useData>
  let storage!: ReturnType<typeof useStorage>
  let config!: ReturnType<typeof useConfig>
  let configuration = {
    tabs: { mode: options?.tabsEnabled === false ? ("off" as const) : ("on" as const), scope: options?.scope },
    experimental: options?.experimental,
    session: { new_location: options?.newLocation ?? "launch" },
  }

  function Probe() {
    tabs = useSessionTabs()
    terminals = useSessionTerminals()
    route = useRoute()
    client = useClient()
    data = useData()
    storage = useStorage()
    config = useConfig()
    return <box />
  }

  const app = await testRender(
    () => (
      <TestTuiContexts paths={{ state }}>
        <TuiAppProvider value={{ name: "test", version: "test", channel: "test" }}>
          <StorageProvider serverKey={options?.serverKey}>
            <ConfigProvider
              config={createTuiResolvedConfig(configuration)}
              service={{
                get: async () => configuration,
                update: async (update) => {
                  configuration = structuredClone(configuration)
                  update(configuration)
                  return configuration
                },
              }}
            >
              <RouteProvider
                initialRoute={options?.home ? { type: "home" } : { type: "session", sessionID: initialSessionID }}
              >
                <ClientProvider api={createApi(calls.fetch)}>
                  <DataProvider directory={options?.launchDirectory ?? directory}>
                    <LocationProvider>
                      <SessionTabsProvider>
                        <SessionTerminalsProvider>
                          <Probe />
                        </SessionTerminalsProvider>
                      </SessionTabsProvider>
                    </LocationProvider>
                  </DataProvider>
                </ClientProvider>
              </RouteProvider>
            </ConfigProvider>
          </StorageProvider>
        </TuiAppProvider>
      </TestTuiContexts>
    ),
    { targetFps: 240, maxFps: 1000 },
  )

  await wait(() => client.connection.status() === "connected")
  return {
    renderer: app.renderer,
    tabs,
    terminals,
    route,
    data,
    sessions,
    views,
    viewWatermarks,
    locations,
    vcsLocations,
    state,
    setSessionTime(sessionID: string, time: { idle?: number; viewed?: number }) {
      sessionTimes[sessionID] = time
    },
    emit: (event: OpenCodeEvent) => events.emit({ ...event, location: { directory } }),
    focus: () => app.renderer.emit("focus"),
    blur: () => app.renderer.emit("blur"),
    flush: () => storage.flush(),
    setTabsEnabled: (enabled: boolean) =>
      config.update((draft) => {
        draft.tabs ??= {}
        draft.tabs.mode = enabled ? "on" : "off"
      }),
    async destroy() {
      app.renderer.destroy()
      await storage.flush()
      await temporary?.[Symbol.asyncDispose]()
    },
  }
}

function admitted(sessionID: string, inboxID: string): OpenCodeEvent {
  return {
    id: `evt_${inboxID}`,
    created: Date.now(),
    type: "session.inbox.enqueued",
    durable: { aggregateID: sessionID, seq: Number(inboxID.replace(/\D/g, "")), version: 1 },
    data: {
      sessionID,
      inboxID,
      item: { type: "user", payload: { text: inboxID }, delivery: "steer" },
    },
  }
}

test.each(["global", "cwd"] as const)("isolates %s tab layouts between servers", async (scope) => {
  await using tmp = await tmpdir()
  const open = async (session: string, serverKey?: string, home = false) => {
    const setup = await renderSessionTabs(session, { state: tmp.path, scope, serverKey, home })
    try {
      await wait(() => setup.tabs.tabs().some((tab) => tab.sessionID === session))
      await setup.flush()
      return setup.tabs.tabs().map((tab) => tab.sessionID)
    } finally {
      await setup.destroy()
    }
  }

  expect(await open("local")).toEqual(["local"])
  expect(await open("remote", "first")).toEqual(["remote"])
  expect(await open("other", "second")).toEqual(["other"])
  // Reopen on Home so only the persisted layout can supply these tabs.
  expect(await open("remote", "first", true)).toEqual(["remote"])
  expect(await open("local", undefined, true)).toEqual(["local"])
})

test("a selected terminal stays on its server even when both servers use the same IDs", async () => {
  await using tmp = await tmpdir()
  const local = await renderSessionTabs("shared", { state: tmp.path })
  try {
    await local.terminals.refresh("shared")
    await local.terminals.selectTerminal("shared", "pty-1")
    expect(local.terminals.get("shared").selectedTerminalID).toBe("pty-1")

    const remote = await renderSessionTabs("shared", { state: tmp.path, serverKey: "remote" })
    try {
      await remote.terminals.refresh("shared")
      expect(remote.terminals.get("shared").selectedTerminalID).toBeNull()
    } finally {
      await remote.destroy()
    }
  } finally {
    await local.destroy()
  }
})

test("loads persisted tab metadata concurrently on connect", async () => {
  let release!: () => void
  const sessionGate = new Promise<void>((resolve) => (release = resolve))
  const setup = await renderSessionTabs("first", {
    home: true,
    persisted: ["first", "second"],
    sessionGate,
  })

  try {
    await wait(() => setup.sessions.length === 2)
    expect(setup.sessions.toSorted()).toEqual(["first", "second"])
    release()
    await wait(() => setup.data.session.get("first") !== undefined && setup.data.session.get("second") !== undefined)
  } finally {
    release()
    await setup.destroy()
  }
})

test("loads VCS metadata for each persisted tab location", async () => {
  const other = `${directory}/other-worktree`
  const setup = await renderSessionTabs("first", {
    home: true,
    persisted: ["first", "second"],
    sessionDirectories: { second: other },
  })

  try {
    await wait(() => setup.locations.includes(other))
    await wait(() => setup.vcsLocations.includes(other))
  } finally {
    await setup.destroy()
  }
})

test("opens a background tab without changing the current session", async () => {
  const setup = await renderSessionTabs("first")

  try {
    await wait(() => setup.tabs.current() === "first" && setup.tabs.tabs().some((tab) => tab.sessionID === "first"))
    setup.tabs.open("background")
    await wait(() => setup.tabs.tabs().some((tab) => tab.sessionID === "background"))

    expect(setup.tabs.current()).toBe("first")
    setup.tabs.move("background", 0)
    await wait(() => setup.tabs.tabs()[0]?.sessionID === "background")
  } finally {
    await setup.destroy()
  }
})

test("loads location metadata when an open session moves", async () => {
  const destination = `${directory}/moved-worktree`
  const setup = await renderSessionTabs("first")

  try {
    // server.connected loads the default location on its own, so also wait for the session and its tab:
    // a move that arrives before either has loaded is dropped.
    await wait(
      () =>
        setup.data.session.get("first") !== undefined &&
        setup.tabs.tabs().some((tab) => tab.sessionID === "first") &&
        setup.locations.includes(directory) &&
        setup.vcsLocations.includes(directory),
    )
    setup.emit({
      id: "evt_moved",
      created: 1,
      type: "session.moved",
      durable: { aggregateID: "first", seq: 1, version: 1 },
      data: {
        sessionID: "first",
        location: { directory: destination },
        projectID: "project",
      },
    })

    await wait(() => setup.data.session.get("first")?.location.directory === destination)
    await wait(() => setup.locations.includes(destination))
    await wait(() => setup.vcsLocations.includes(destination))
  } finally {
    await setup.destroy()
  }
})

test("program status follows only tabs visited in this terminal until they close", async () => {
  const setup = await renderSessionTabs("root", {
    home: true,
    persisted: ["root", "other"],
    sessionParents: { child: "root" },
  })
  try {
    using report = spyOn(setup.renderer, "setProgramStatus").mockReturnValue(true)
    await wait(() => setup.data.session.get("child") !== undefined)
    setup.emit(admitted("root", "msg_1"))
    await wait(() => setup.tabs.status("root").busy)
    expect(report).not.toHaveBeenCalledWith(expect.objectContaining({ state: "working" }))

    setup.tabs.select("root")
    expect(report).toHaveBeenCalledWith(expect.objectContaining({ state: "working", id: "root" }))
    setup.tabs.select("other")
    setup.emit({
      id: "evt_permission",
      created: 2,
      type: "permission.asked",
      data: { id: "per_command", sessionID: "child", action: "shell", resources: ["bun run test"] },
    })
    await wait(() => setup.tabs.status("root").attention === "permission")
    expect(report).toHaveBeenCalledWith(expect.objectContaining({ state: "blocked", id: "root", kind: "permission" }))

    setup.tabs.close("root")
    await setup.flush()
    expect(report).toHaveBeenCalledWith({ state: "clear", id: "root" })
    report.mockClear()
    setup.tabs.open("root")
    await setup.flush()
    expect(setup.tabs.status("root").attention).toBe("permission")
    expect(report).not.toHaveBeenCalledWith(expect.objectContaining({ state: "blocked" }))
  } finally {
    await setup.destroy()
  }
})

test("program status follows the current session without tabs", async () => {
  const setup = await renderSessionTabs("active", { tabsEnabled: false })
  try {
    using report = spyOn(setup.renderer, "setProgramStatus").mockReturnValue(true)
    setup.emit(admitted("active", "msg_1"))
    await wait(() => setup.tabs.status("active").busy)
    expect(report).toHaveBeenCalledWith(expect.objectContaining({ state: "working", id: "active" }))
    setup.route.navigate({ type: "home" })
    expect(report).toHaveBeenCalledWith({ state: "clear", id: "active" })
  } finally {
    await setup.destroy()
  }
})

test("keeps each visited session open", async () => {
  const setup = await renderSessionTabs("first", { persisted: ["first"] })

  try {
    await wait(() => setup.tabs.tabs().length === 1)
    setup.route.navigate({ type: "session", sessionID: "second" })
    await wait(() => setup.tabs.tabs().some((tab) => tab.sessionID === "second"))
    setup.route.navigate({ type: "session", sessionID: "third" })
    await wait(() => setup.tabs.tabs().some((tab) => tab.sessionID === "third"))

    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["first", "second", "third"])
  } finally {
    await setup.destroy()
  }
})

test("lists closed tabs newest first and reopens a selected entry", async () => {
  const setup = await renderSessionTabs("first", { persisted: ["first", "second", "third"] })
  try {
    await wait(() => setup.tabs.tabs().length === 3)
    setup.tabs.close("second")
    await wait(() => setup.tabs.tabs().length === 2)
    setup.tabs.close("third")
    await wait(() => setup.tabs.tabs().length === 1)
    expect(setup.tabs.recentlyClosed().map((tab) => tab.sessionID)).toEqual(["third", "second"])
    setup.tabs.reopen("second")
    await wait(() => setup.tabs.tabs().some((tab) => tab.sessionID === "second"))
    expect(setup.tabs.current()).toBe("second")
    expect(setup.tabs.recentlyClosed().map((tab) => tab.sessionID)).toEqual(["third"])
    setup.tabs.reopen()
    await wait(() => setup.tabs.tabs().length === 3)
    expect(setup.tabs.current()).toBe("third")
    expect(setup.tabs.recentlyClosed()).toEqual([])
  } finally {
    await setup.destroy()
  }
})

test("closeOthers keeps the current tab and closeAll returns home; reopening restores order", async () => {
  const setup = await renderSessionTabs("first", { persisted: ["first", "second", "third", "fourth"] })
  try {
    await wait(() => setup.tabs.tabs().length === 4)
    const target = { type: "part" as const, ref: { messageID: "msg_1", partID: "text:0" } }
    setup.tabs.setScrollAnchor("second", { target, screenY: -3 })

    setup.tabs.closeOthers()
    await wait(() => setup.tabs.tabs().length === 1)
    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["first"])
    expect(setup.tabs.current()).toBe("first")
    expect(setup.tabs.scrollAnchor("second")).toBeUndefined()
    expect(setup.tabs.recentlyClosed().map((tab) => tab.sessionID)).toEqual(["second", "third", "fourth"])

    setup.tabs.reopen()
    await wait(() => setup.tabs.tabs().length === 2)
    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["first", "second"])
    setup.tabs.reopen()
    await wait(() => setup.tabs.tabs().length === 3)
    setup.tabs.reopen()
    await wait(() => setup.tabs.tabs().length === 4)
    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["first", "second", "third", "fourth"])

    setup.tabs.closeAll()
    await wait(() => setup.tabs.tabs().length === 0)
    expect(setup.route.data).toEqual({ type: "home" })
    expect(setup.tabs.recentlyClosed().map((tab) => tab.sessionID)).toEqual(["first", "second", "third", "fourth"])
  } finally {
    await setup.destroy()
  }
})

test("closeLeft and closeRight keep the anchor tab and reopen in strip order", async () => {
  const setup = await renderSessionTabs("second", { persisted: ["first", "second", "third", "fourth"] })
  try {
    await wait(() => setup.tabs.tabs().length === 4 && setup.tabs.current() === "second")

    setup.tabs.closeRight()
    await wait(() => setup.tabs.tabs().length === 2)
    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["first", "second"])
    expect(setup.tabs.current()).toBe("second")

    setup.tabs.closeLeft("second")
    await wait(() => setup.tabs.tabs().length === 1)
    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["second"])

    setup.tabs.reopen()
    await wait(() => setup.tabs.tabs().length === 2)
    setup.tabs.reopen()
    await wait(() => setup.tabs.tabs().length === 3)
    setup.tabs.reopen()
    await wait(() => setup.tabs.tabs().length === 4)
    // The stack keeps strip order; the strip position a reopen lands on also depends on when its
    // write lands, so assert the set here and the exact order in the model tests.
    expect(
      setup.tabs
        .tabs()
        .map((tab) => tab.sessionID)
        .sort(),
    ).toEqual(["first", "fourth", "second", "third"])
  } finally {
    await setup.destroy()
  }
})

test("closing a side of a tab that is not open changes nothing", async () => {
  const setup = await renderSessionTabs("second", { persisted: ["first", "second", "third"] })
  try {
    await wait(() => setup.tabs.tabs().length === 3)
    setup.tabs.closeLeft("missing")
    setup.tabs.closeRight("missing")
    await Bun.sleep(20)
    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["first", "second", "third"])
  } finally {
    await setup.destroy()
  }
})

test("keeps scroll anchors for open session tabs", async () => {
  const setup = await renderSessionTabs("first")

  try {
    await wait(() => setup.tabs.current() === "first")
    await wait(() => setup.tabs.tabs().some((tab) => tab.sessionID === "first"))
    const target = { type: "part" as const, ref: { messageID: "msg_1", partID: "text:0" } }
    setup.tabs.setScrollAnchor("first", { target, screenY: -3 })
    expect(setup.tabs.scrollAnchor("first")).toEqual({ target, screenY: -3 })
    const group = { type: "group" as const, groupID: "group-1" }
    setup.tabs.setScrollAnchor("first", { target: group, screenY: -3 })
    expect(setup.tabs.scrollAnchor("first")?.target).toEqual(group)
    setup.tabs.setGroupExpanded("first", group.groupID, true)
    expect(setup.tabs.groupExpanded("first", group.groupID)).toBe(true)
    setup.tabs.setGroupExpanded("first", group.groupID, false)
    expect(setup.tabs.groupExpanded("first", group.groupID)).toBe(false)

    setup.tabs.close("first")
    await wait(() => setup.tabs.tabs().every((tab) => tab.sessionID !== "first"))
    expect(setup.tabs.scrollAnchor("first")).toBeUndefined()
    expect(setup.tabs.groupExpanded("first", group.groupID)).toBeUndefined()
  } finally {
    await setup.destroy()
  }
})

test("keeps parent and subagent scroll anchors independent", async () => {
  const setup = await renderSessionTabs("root", {
    persisted: ["root"],
    sessionParents: { child: "root" },
  })

  try {
    await wait(() => setup.data.session.get("child") !== undefined)
    const parent = {
      target: { type: "part" as const, ref: { messageID: "msg_parent", partID: "message" } },
      screenY: -3,
    }
    const child = { target: { type: "part" as const, ref: { messageID: "msg_child", partID: "message" } }, screenY: -5 }
    setup.tabs.setScrollAnchor("root", parent)

    // A short subagent transcript is at the bottom, so it saves no anchor.
    setup.tabs.setScrollAnchor("child", undefined)
    expect(setup.tabs.scrollAnchor("root")).toEqual(parent)
    expect(setup.tabs.scrollAnchor("child")).toBeUndefined()

    setup.tabs.setScrollAnchor("child", child)
    expect(setup.tabs.scrollAnchor("root")).toEqual(parent)
    expect(setup.tabs.scrollAnchor("child")).toEqual(child)

    setup.tabs.setScrollAnchor("root", undefined)
    expect(setup.tabs.scrollAnchor("child")).toEqual(child)

    setup.tabs.close("root")
    await wait(() => setup.tabs.tabs().length === 0)
    setup.route.navigate({ type: "session", sessionID: "root" })
    await wait(() => setup.tabs.tabs().some((tab) => tab.sessionID === "root"))
    expect(setup.tabs.scrollAnchor("root")).toBeUndefined()
    expect(setup.tabs.scrollAnchor("child")).toBeUndefined()
  } finally {
    await setup.destroy()
  }
})

test("derives unread state from server session times", async () => {
  const setup = await renderSessionTabs("first", {
    home: true,
    persisted: ["first", "second"],
    sessionTimes: { second: { idle: 2 } },
  })
  try {
    await wait(() => setup.tabs.status("second").unread === "activity")
    expect(setup.tabs.status("first").unread).toBeUndefined()
  } finally {
    await setup.destroy()
  }
})

test.each([
  ["succeeded", "done"],
  ["failed", "error"],
] as const)("reports an unread %s result only until focus returns, even with tabs off", async (outcome, state) => {
  const setup = await renderSessionTabs("first", {
    tabsEnabled: false,
    experimental: { "terminal-results": true },
    sessionTimes: { first: { idle: 2 } },
    sessionOutcomes: { first: outcome },
    title: "Build",
  })
  try {
    using send = spyOn(setup.renderer, "setProgramStatus").mockReturnValue(true)
    await setup.data.session.sync("first")
    setup.blur()
    expect(send).toHaveBeenCalledWith({ state, app: "opencode", id: "first", title: "Build" })
    setup.focus()
    expect(send).toHaveBeenCalledWith({ state: "clear", id: "first" })
    expect(send).toHaveBeenLastCalledWith({ state: "idle", app: "opencode" })
  } finally {
    await setup.destroy()
  }
})

test.each([
  ["succeeded", false],
  ["interrupted", true],
] as const)("keeps the terminal idle for %s with terminal-results %p", async (outcome, enabled) => {
  const setup = await renderSessionTabs("first", {
    experimental: { "terminal-results": enabled },
    sessionTimes: { first: { idle: 2 } },
    sessionOutcomes: { first: outcome },
  })
  try {
    using send = spyOn(setup.renderer, "setProgramStatus").mockReturnValue(true)
    await setup.data.session.sync("first")
    setup.blur()
    expect(setup.tabs.status("first").unread).toBe("activity")
    expect(send).not.toHaveBeenCalledWith(expect.objectContaining({ state: "done" }))
  } finally {
    await setup.destroy()
  }
})

test("withholds an unread result while a background job can wake the session", async () => {
  const setup = await renderSessionTabs("first", {
    experimental: { "terminal-results": true },
    sessionTimes: { first: { idle: 2 } },
    sessionOutcomes: { first: "succeeded" },
  })
  try {
    using send = spyOn(setup.renderer, "setProgramStatus").mockReturnValue(true)
    await setup.data.session.sync("first")
    const job = { id: "job_a", kind: "codemode", sessionID: "first", time: { started: 1 } } as const
    setup.emit({
      id: "evt_running",
      created: 1,
      type: "experimental.job.updated",
      data: { info: { ...job, status: "running" } },
    })
    await wait(() => setup.data.job.list("first").length === 1)
    setup.blur()
    expect(send).not.toHaveBeenCalledWith(expect.objectContaining({ state: "done" }))
    setup.emit({
      id: "evt_ended",
      created: 3,
      type: "experimental.job.updated",
      data: { info: { ...job, status: "completed" } },
    })
    await wait(() => setup.data.job.list("first").length === 0)
    expect(send).toHaveBeenCalledWith(expect.objectContaining({ state: "done", id: "first" }))
  } finally {
    await setup.destroy()
  }
})

test("marks unread failed sessions with error styling", async () => {
  const setup = await renderSessionTabs("first", {
    home: true,
    persisted: ["first", "second"],
    sessionTimes: { first: { idle: 2 }, second: { idle: 2 } },
    sessionOutcomes: { second: "failed" },
  })
  try {
    await wait(() => setup.tabs.status("second").unread === "error")
    expect(setup.tabs.status("first").unread).toBe("activity")
  } finally {
    await setup.destroy()
  }
})

test("acknowledges viewed sessions even when tabs are disabled", async () => {
  const setup = await renderSessionTabs("first", {
    tabsEnabled: false,
    sessionTimes: { first: { idle: 2 } },
  })
  try {
    setup.focus()
    await setup.data.session.sync("first")
    await wait(() => setup.views.includes("first"))
    expect(setup.tabs.tabs()).toEqual([])
  } finally {
    await setup.destroy()
  }
})

test("empties legacy persisted unread records for rollback compatibility", async () => {
  const setup = await renderSessionTabs("first", { persisted: ["first"] })
  try {
    const file = path.join(setup.state, "test", "tui", "tabs.json")
    // Normalize rewrites the active scope; legacy values must not survive, but older clients require the field.
    await wait(async () => {
      const stored = await Bun.file(file).json()
      return Object.keys(stored.cwd[directory].unread).length === 0
    })
  } finally {
    await setup.destroy()
  }
})

test("refreshes server session times after terminal events", async () => {
  const setup = await renderSessionTabs("first", { home: true, persisted: ["first"] })
  try {
    // Terminal events refresh only already-loaded sessions, so ensure the initial sync landed.
    await wait(() => setup.data.session.get("first") !== undefined)
    setup.setSessionTime("first", { idle: 2 })
    setup.emit({
      id: "evt_done_first",
      created: 2,
      type: "session.execution.succeeded",
      durable: { aggregateID: "first", seq: 1, version: 1 },
      data: { sessionID: "first" },
    })
    await wait(() => setup.tabs.status("first").unread === "activity")
  } finally {
    await setup.destroy()
  }
})

test("views a selected unread session only while focused", async () => {
  const setup = await renderSessionTabs("first", {
    home: true,
    persisted: ["first"],
    sessionTimes: { first: { idle: 2 } },
  })
  try {
    setup.blur()
    setup.route.navigate({ type: "session", sessionID: "first" })
    await wait(() => setup.tabs.current() === "first" && setup.tabs.status("first").unread === "activity")
    await Bun.sleep(20)
    expect(setup.views).toEqual([])

    setup.focus()
    await wait(() => setup.views.includes("first"))
    setup.emit({
      id: "evt_viewed_first",
      created: 3,
      type: "session.viewed",
      durable: { aggregateID: "first", seq: 2, version: 1 },
      data: { sessionID: "first", idle: 2 },
    })
    await wait(() => setup.tabs.status("first").unread === undefined)
    expect(setup.views).toEqual(["first"])
    expect(setup.viewWatermarks).toEqual([2])
  } finally {
    await setup.destroy()
  }
})

test("retries a failed view acknowledgement", async () => {
  const setup = await renderSessionTabs("first", {
    sessionTimes: { first: { idle: 2 } },
    viewFailures: 1,
  })
  try {
    setup.focus()
    await wait(() => setup.views.length === 2)
    expect(setup.views).toEqual(["first", "first"])
    expect(setup.viewWatermarks).toEqual([2, 2])
  } finally {
    await setup.destroy()
  }
})

test("ignores subagent unread state on the root tab", async () => {
  const setup = await renderSessionTabs("root", {
    home: true,
    persisted: ["root"],
    sessionParents: { child: "root" },
    sessionTimes: { child: { idle: 2 } },
  })
  try {
    await wait(() => setup.data.session.get("child") !== undefined)
    expect(setup.tabs.status("root").unread).toBeUndefined()

    setup.route.navigate({ type: "session", sessionID: "root" })
    await Bun.sleep(20)
    expect(setup.views).toEqual([])

    // A background subagent completion wakes the parent; the parent's own idle transition
    // then carries the unread signal and is the only state acknowledged.
    setup.focus()
    setup.setSessionTime("root", { idle: 3 })
    setup.emit({
      id: "evt_done_root",
      created: 3,
      type: "session.execution.succeeded",
      durable: { aggregateID: "root", seq: 1, version: 1 },
      data: { sessionID: "root" },
    })
    await wait(() => setup.views.includes("root"))
    expect(setup.views).toEqual(["root"])
  } finally {
    await setup.destroy()
  }
})

test("distinguishes family questions and permissions without clearing them on selection", async () => {
  const setup = await renderSessionTabs("root", {
    home: true,
    persisted: ["root"],
    sessionParents: { child: "root" },
  })
  try {
    await wait(() => setup.data.session.get("child") !== undefined)
    expect(setup.tabs.status("root").attention).toBe(false)

    setup.emit({
      id: "evt_question",
      created: 1,
      type: "form.created",
      data: {
        form: {
          id: "frm_question",
          sessionID: "child",
          title: "Choose an approach",
          fields: [{ key: "approach", type: "string", title: "Approach" }],
        },
      },
    })
    await wait(() => setup.tabs.status("root").attention === "question")

    setup.tabs.select("root")
    await wait(() => setup.tabs.current() === "root")
    expect(setup.tabs.status("root").attention).toBe("question")

    setup.emit({
      id: "evt_permission",
      created: 2,
      type: "permission.asked",
      data: { id: "per_command", sessionID: "root", action: "shell", resources: ["bun run test"] },
    })
    await wait(() => setup.tabs.status("root").attention === "permission")
    expect(setup.tabs.status("child").attention).toBe("permission")

    setup.emit({
      id: "evt_permission_reply",
      created: 3,
      type: "permission.replied",
      data: { sessionID: "root", requestID: "per_command", reply: "once" },
    })
    await wait(() => setup.tabs.status("root").attention === "question")

    setup.emit({
      id: "evt_question_reply",
      created: 4,
      type: "form.replied",
      data: { sessionID: "child", id: "frm_question", answer: {} },
    })
    await wait(() => setup.tabs.status("root").attention === false)
  } finally {
    await setup.destroy()
  }
})

test("concurrent TUIs do not alternate shared tab titles from divergent session caches", async () => {
  await using temporary = await tmpdir()
  const state = temporary.path
  let titled: Awaited<ReturnType<typeof renderSessionTabs>> | undefined
  let untitled: Awaited<ReturnType<typeof renderSessionTabs>> | undefined

  try {
    titled = await renderSessionTabs("shared", { state, title: "Generated title" })
    untitled = await renderSessionTabs("shared", { state })
    const file = path.join(state, "test", "tui", "tabs.json")
    await titled.data.session.sync("shared")
    await wait(async () => {
      if (!(await Bun.file(file).exists())) return false
      return (await Bun.file(file).json()).cwd[directory]?.tabs[0]?.title === "Generated title"
    })
    const observed = ["Generated title"]
    const pending = new Set<Promise<void>>()
    const watcher = watch(path.dirname(file), (_, name) => {
      if (name !== path.basename(file)) return
      const read = Bun.file(file)
        .json()
        .then((value) => {
          const title = value.cwd[directory]?.tabs[0]?.title
          if (title && observed.at(-1) !== title) observed.push(title)
        })
        .catch(() => undefined)
        .finally(() => pending.delete(read))
      pending.add(read)
    })
    try {
      await untitled.data.session.sync("shared")
      await Bun.sleep(250)
    } finally {
      watcher.close()
      await Promise.allSettled(pending)
    }

    expect(observed).toEqual(["Generated title"])
  } finally {
    if (titled) await titled.destroy()
    if (untitled) await untitled.destroy()
  }
})

test("closing a tab is not undone by another TUI viewing the same session", async () => {
  await using temporary = await tmpdir()
  const clients: Awaited<ReturnType<typeof renderSessionTabs>>[] = []

  try {
    const first = await renderSessionTabs("shared", { state: temporary.path })
    clients.push(first)
    const second = await renderSessionTabs("shared", { state: temporary.path })
    clients.push(second)
    await wait(() => first.tabs.tabs().some((tab) => tab.sessionID === "shared"))
    await wait(() => second.tabs.tabs().some((tab) => tab.sessionID === "shared"))
    await Promise.all([first.flush(), second.flush()])
    first.tabs.close()
    await wait(() => first.route.data.type === "home")
    await first.flush()
    await wait(() => !second.tabs.tabs().some((tab) => tab.sessionID === "shared"))
    await second.flush()

    const stored = await Bun.file(path.join(temporary.path, "test", "tui", "tabs.json")).json()
    expect(stored.cwd[directory].tabs).toEqual([])

    second.route.navigate({ type: "home" })
    await wait(() => second.route.data.type === "home")
    second.route.navigate({ type: "session", sessionID: "shared" })
    await wait(() => second.tabs.tabs().some((tab) => tab.sessionID === "shared"))
    await second.flush()
    await wait(() => first.tabs.tabs().some((tab) => tab.sessionID === "shared"))
  } finally {
    await Promise.allSettled(clients.map((client) => client.destroy()))
  }
})

test("closing a session whose tab another TUI closed selects its former neighbour", async () => {
  await using temporary = await tmpdir()
  const clients: Awaited<ReturnType<typeof renderSessionTabs>>[] = []

  try {
    const first = await renderSessionTabs("one", {
      state: temporary.path,
      persisted: ["one", "two", "three", "four", "five"],
    })
    clients.push(first)
    const second = await renderSessionTabs("three", { state: temporary.path })
    clients.push(second)
    await wait(() => second.tabs.tabs().length === 5)

    first.tabs.close("three")
    await first.flush()
    await wait(() => !second.tabs.tabs().some((tab) => tab.sessionID === "three"))
    // The other client's close leaves this view in place rather than switching sessions under the user.
    expect(second.route.data).toEqual({ type: "session", sessionID: "three" })

    second.tabs.close()
    await wait(() => second.route.data.type !== "session" || second.route.data.sessionID !== "three")
    expect(second.route.data).toEqual({ type: "session", sessionID: "four" })
    expect(second.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["one", "two", "four", "five"])
  } finally {
    await Promise.allSettled(clients.map((client) => client.destroy()))
  }
})

test("user prompt admissions pulse an already-busy background tab", async () => {
  const setup = await renderSessionTabs("background", { persisted: ["background"] })

  try {
    await wait(() => setup.tabs.tabs().some((tab) => tab.sessionID === "background"))
    setup.route.navigate({ type: "session", sessionID: "active" })
    await wait(() => setup.tabs.current() === "active" && setup.tabs.tabs().length === 2)

    setup.emit({
      id: "evt_context",
      created: Date.now(),
      type: "session.inbox.enqueued",
      durable: { aggregateID: "background", seq: 0, version: 1 },
      data: {
        sessionID: "background",
        inboxID: "msg_context",
        item: { type: "synthetic", payload: { text: "editor context" }, delivery: "steer" },
      },
    })
    await Bun.sleep(20)
    expect(setup.tabs.status("background").promptPulse).toBe(0)

    setup.emit(admitted("background", "msg_1"))
    await wait(() => setup.tabs.status("background").promptPulse === 1 && setup.tabs.status("background").busy)

    setup.emit(admitted("background", "msg_2"))
    await wait(() => setup.tabs.status("background").promptPulse === 2)

    setup.emit(admitted("active", "msg_3"))
    await Bun.sleep(20)
    expect(setup.tabs.status("active").promptPulse).toBe(0)
    expect(setup.tabs.status("background")).toMatchObject({ promptPulse: 2, busy: true })
  } finally {
    await setup.destroy()
  }
})

test("tracks a temporary new session tab across close and creation", async () => {
  const setup = await renderSessionTabs("first", { persisted: ["first"] })

  try {
    await wait(() => setup.tabs.current() === "first")
    setup.route.navigate({ type: "session", sessionID: "second" })
    await wait(() => setup.tabs.current() === "second" && setup.tabs.tabs().length === 2)
    setup.route.navigate({ type: "session", sessionID: "first" })
    await wait(() => setup.tabs.current() === "first")

    setup.route.navigate({ type: "home" })
    await wait(() => setup.tabs.newTab() && setup.tabs.current() === undefined)
    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["first", "second"])
    setup.tabs.close()
    await wait(() => setup.route.data.type === "session")

    expect(setup.route.data).toEqual({ type: "session", sessionID: "first" })

    setup.route.navigate({ type: "home" })
    await wait(() => setup.tabs.newTab())
    setup.route.navigate({ type: "session", sessionID: "third" })
    expect(setup.tabs.newTab()).toBe(true)
    await wait(() => setup.tabs.current() === "third" && setup.tabs.tabs().some((tab) => tab.sessionID === "third"))

    expect(setup.tabs.newTab()).toBe(false)
    expect(setup.tabs.tabs().find((tab) => tab.sessionID === "third")?.title).toBe(NEW_SESSION_TAB_TITLE)
  } finally {
    await setup.destroy()
  }
})

test("add opens the new session tab in the resolved server launch directory", async () => {
  const launchDirectory = `${directory}/server`
  const setup = await renderSessionTabs("first", {
    launchDirectory,
    sessionDirectories: { first: `${directory}/worktree` },
  })

  try {
    await wait(() => setup.tabs.current() === "first" && setup.data.session.get("first") !== undefined)
    setup.tabs.add()
    expect(setup.route.data).toEqual({ type: "home", location: { directory: launchDirectory } })
    await wait(() => setup.tabs.newTab())
    expect(setup.tabs.tabs().map((tab) => tab.sessionID)).toEqual(["first"])
  } finally {
    await setup.destroy()
  }
})

test("add inherits the current session location when configured", async () => {
  const worktree = `${directory}/worktree`
  const setup = await renderSessionTabs("first", {
    newLocation: "inherit",
    sessionDirectories: { first: worktree },
  })

  try {
    await wait(() => setup.tabs.current() === "first" && setup.data.session.get("first") !== undefined)
    setup.tabs.add()
    expect(setup.route.data).toEqual({ type: "home", location: { directory: worktree } })
  } finally {
    await setup.destroy()
  }
})
