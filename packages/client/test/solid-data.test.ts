import { expect, test } from "bun:test"
import { getEventListeners } from "node:events"
import { createRoot, createSignal } from "solid-js"
import { unwrap } from "solid-js/store"
import { createData, type CreateDataInput } from "../src/solid"
import {
  OpenCode,
  type ModelInfo,
  type OpenCodeEvent,
  type Project,
  type SessionInfo,
  type SessionMessageInfo,
} from "../src/promise"
import { turn, until } from "./fixture/turn"

const session = (viewed: number): SessionInfo => ({
  id: "ses_refresh",
  projectID: "project",
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  outcome: "succeeded",
  time: { created: 0, updated: 0, idle: 2, viewed },
  location: { directory: "/project" },
})

test("uses the configured initial window and retains normal cursor page sizes", async () => {
  const requests: { limit: string | null; cursor: string | null }[] = []
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const url = new URL((input instanceof Request ? input : new Request(input, init)).url)
      const cursor = url.searchParams.get("cursor")
      requests.push({ limit: url.searchParams.get("limit"), cursor })
      return Response.json({
        data: [{ id: cursor ? "msg_1" : "msg_2", type: "user", text: "History", time: { created: cursor ? 1 : 2 } }],
        cursor: cursor ? {} : { next: "older" },
      })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      initialMessageLimit: () => 40,
      event: { on: () => () => {}, listen: () => () => {} },
    }),
    dispose,
  }))
  try {
    await setup.data.session.message.sync("ses_refresh")
    await setup.data.session.message.sync("ses_refresh")
    expect(requests).toEqual([{ limit: "40", cursor: null }])
    await setup.data.session.message.loadMore("ses_refresh")
    expect(requests).toEqual([
      { limit: "40", cursor: null },
      { limit: "20", cursor: "older" },
    ])
    expect(setup.data.session.message.list("ses_refresh").map((message) => message.id)).toEqual(["msg_1", "msg_2"])
  } finally {
    setup.dispose()
  }
})

test("counts every subagent page in a root session's cost", async () => {
  const child = (index: number): SessionInfo => ({
    ...session(0),
    id: `ses_child_${index}`,
    parentID: "ses_root",
    cost: 1,
  })
  const requests: string[] = []
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const url = new URL((input instanceof Request ? input : new Request(input, init)).url)
      requests.push(`${url.pathname}?${url.searchParams}`)

      if (url.pathname === "/api/session/ses_root")
        return Response.json({ data: { ...session(0), id: "ses_root", cost: 0.5 } })

      if (url.searchParams.get("cursor") === "page_2")
        return Response.json({
          data: Array.from({ length: 50 }, (_, index) => child(200 + index)),
          cursor: { next: "page_3" },
        })

      return Response.json({
        data: Array.from({ length: 200 }, (_, index) => child(index)),
        cursor: { next: "page_2" },
      })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({ api: () => api, directory: "/project", event: { on: () => () => {}, listen: () => () => {} } }),
    dispose,
  }))

  try {
    await setup.data.session.sync("ses_root", { children: true })
    expect(setup.data.session.family("ses_root")).toHaveLength(251)
    expect(setup.data.session.cost("ses_root")).toBe(250.5)
    expect(requests.toSorted()).toEqual([
      "/api/session/ses_root?",
      "/api/session?limit=200&cursor=page_2",
      "/api/session?limit=200&order=desc&parentID=ses_root",
    ])
  } finally {
    setup.dispose()
  }
})

test("keeps the previous model in a live variant notice until the projected message arrives", async () => {
  const projected = Promise.withResolvers<void>()
  const previous = { providerID: "provider", id: "model", variant: "high" }
  const model = { providerID: "provider", id: "model" }
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      const pathname = new URL(request.url).pathname
      if (pathname === "/api/session/ses_refresh/message") return Response.json({ data: [], cursor: {} })
      if (pathname === "/api/session/ses_refresh/message/msg_variant") {
        await projected.promise
        return Response.json({
          data: {
            id: "msg_variant",
            type: "model-switched",
            model,
            previous,
            metadata: { refetched: true },
            time: { created: 2 },
          },
        })
      }
      throw new Error(`Unexpected request: ${request.url}`)
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))

  try {
    await setup.data.session.message.sync("ses_refresh")
    const event: OpenCodeEvent = {
      id: "evt_variant",
      created: 2,
      type: "session.model.selected",
      durable: { aggregateID: "ses_refresh", seq: 1, version: 1 },
      data: { sessionID: "ses_refresh", model, previous },
    }
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
    expect(setup.data.session.message.get("ses_refresh", "msg_variant")).toMatchObject({
      type: "model-switched",
      model,
      previous,
    })
    projected.resolve()
    await wait(() => setup.data.session.message.get("ses_refresh", "msg_variant")?.metadata?.refetched === true)
  } finally {
    projected.resolve()
    setup.dispose()
  }
})

test("reconciles a stale running tool when execution settles", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  let completed = false
  let requests = 0
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () => {
      requests++
      return Response.json({
        data: [
          {
            id: "msg_assistant",
            type: "assistant",
            agent: "build",
            model: { providerID: "provider", id: "model" },
            time: { created: 1, ...(completed ? { completed: 2 } : {}) },
            content: [
              {
                type: "tool",
                id: "call_execute",
                name: "execute",
                time: { created: 1, ran: 1, ...(completed ? { completed: 2 } : {}) },
                state: completed
                  ? { status: "completed", input: {}, metadata: {}, content: [] }
                  : { status: "running", input: {}, metadata: {} },
              },
            ],
          },
        ],
        cursor: {},
      })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
      connection: { status: () => "connected" },
    }),
    dispose,
  }))
  try {
    await setup.data.session.message.sync("ses_refresh")
    completed = true
    const interrupted: OpenCodeEvent = {
      id: "evt_interrupted",
      created: 3,
      type: "session.execution.interrupted",
      durable: { aggregateID: "ses_refresh", seq: 1, version: 1 },
      data: { sessionID: "ses_refresh", reason: "user" },
    }
    listeners.forEach((listener) => listener({ name: interrupted.type, details: interrupted }))

    await wait(
      () =>
        setup.data.session.message.get("ses_refresh", "msg_assistant")?.content[0]?.type === "tool" &&
        setup.data.session.message.get("ses_refresh", "msg_assistant")?.content[0]?.state.status === "completed",
    )
    expect(requests).toBe(2)
    expect(setup.data.session.message.get("ses_refresh", "msg_assistant")?.content[0]).toMatchObject({
      state: { status: "completed" },
    })
  } finally {
    setup.dispose()
  }
})

test("omits inline tool-result file payloads from read and live tool results when asked", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const screenshot = `data:image/png;base64,${"A".repeat(4096)}`
  const tool = (id: string, state: object) => ({
    type: "tool",
    id,
    name: "execute",
    time: { created: 1, ran: 1 },
    state,
  })
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () =>
      Response.json({
        data: [
          {
            id: "msg_assistant",
            type: "assistant",
            agent: "build",
            model: { providerID: "provider", id: "model" },
            time: { created: 1 },
            content: [
              tool("call_read", {
                status: "completed",
                input: {},
                content: [
                  { type: "text", text: "Took a screenshot" },
                  { type: "file", uri: screenshot, mime: "image/png", name: "page.png" },
                  { type: "file", uri: "file:///project/notes.md", mime: "text/markdown" },
                ],
              }),
              tool("call_live", { status: "running", input: {}, metadata: {} }),
            ],
          },
        ],
        cursor: {},
      }),
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      omitToolFileData: true,
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  try {
    await setup.data.session.message.sync("ses_refresh")
    const success: OpenCodeEvent = {
      id: "evt_success",
      created: 2,
      type: "session.tool.success",
      durable: { aggregateID: "ses_refresh", seq: 1, version: 2 },
      data: {
        sessionID: "ses_refresh",
        assistantMessageID: "msg_assistant",
        id: "call_live",
        executed: true,
        content: [{ type: "file", uri: screenshot, mime: "image/png" }],
      },
    }
    listeners.forEach((listener) => listener({ name: success.type, details: success }))

    expect(setup.data.session.message.get("ses_refresh", "msg_assistant")).toMatchObject({
      content: [
        {
          state: {
            content: [
              { type: "text", text: "Took a screenshot" },
              { type: "file", uri: "data:image/png;base64,", mime: "image/png", name: "page.png" },
              { type: "file", uri: "file:///project/notes.md", mime: "text/markdown" },
            ],
          },
        },
        {
          state: { status: "completed", content: [{ type: "file", uri: "data:image/png;base64,", mime: "image/png" }] },
        },
      ],
    })
  } finally {
    setup.dispose()
  }
})

test("reads a function omitToolFileData for each live tool result", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const screenshot = `data:image/png;base64,${"A".repeat(4096)}`
  const running = (id: string) => ({
    type: "tool",
    id,
    name: "execute",
    time: { created: 1, ran: 1 },
    state: { status: "running", input: {}, metadata: {} },
  })
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () =>
      Response.json({
        data: [
          {
            id: "msg_assistant",
            type: "assistant",
            agent: "build",
            model: { providerID: "provider", id: "model" },
            time: { created: 1 },
            content: [running("call_off"), running("call_on")],
          },
        ],
        cursor: {},
      }),
  })
  const [omit, setOmit] = createSignal(true)
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      omitToolFileData: omit,
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  const succeed = (id: string, seq: number) => {
    const event: OpenCodeEvent = {
      id: `evt_${id}`,
      created: 2,
      type: "session.tool.success",
      durable: { aggregateID: "ses_toggle", seq, version: 2 },
      data: {
        sessionID: "ses_toggle",
        assistantMessageID: "msg_assistant",
        id,
        executed: true,
        content: [{ type: "file", uri: screenshot, mime: "image/png" }],
      },
    }
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
  }
  try {
    await setup.data.session.message.sync("ses_toggle")
    succeed("call_off", 1)
    setOmit(false)
    succeed("call_on", 2)

    expect(setup.data.session.message.get("ses_toggle", "msg_assistant")).toMatchObject({
      content: [
        { state: { content: [{ type: "file", uri: "data:image/png;base64,", mime: "image/png" }] } },
        { state: { content: [{ type: "file", uri: screenshot, mime: "image/png" }] } },
      ],
    })
  } finally {
    setup.dispose()
  }
})

test("restores dropped tool files from the server once they are shown again", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const screenshot = `data:image/png;base64,${"A".repeat(4096)}`
  const assistant = (state: object) => ({
    id: "msg_assistant",
    type: "assistant",
    agent: "build",
    model: { providerID: "provider", id: "model" },
    time: { created: 1 },
    content: [{ type: "tool", id: "call_shot", name: "execute", time: { created: 1, ran: 1 }, state }],
  })
  const requests: string[] = []
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input) => {
      const url = new URL(input instanceof Request ? input.url : String(input))
      requests.push(url.pathname)
      if (url.pathname.endsWith("/message/msg_assistant"))
        return Response.json({
          data: assistant({
            status: "completed",
            input: {},
            content: [{ type: "file", uri: screenshot, mime: "image/png" }],
          }),
        })
      return Response.json({ data: [assistant({ status: "running", input: {}, metadata: {} })], cursor: {} })
    },
  })
  const [omit, setOmit] = createSignal(true)
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      omitToolFileData: omit,
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  try {
    await setup.data.session.message.sync("ses_restore")
    const success: OpenCodeEvent = {
      id: "evt_shot",
      created: 2,
      type: "session.tool.success",
      durable: { aggregateID: "ses_restore", seq: 1, version: 2 },
      data: {
        sessionID: "ses_restore",
        assistantMessageID: "msg_assistant",
        id: "call_shot",
        executed: true,
        content: [{ type: "file", uri: screenshot, mime: "image/png" }],
      },
    }
    listeners.forEach((listener) => listener({ name: success.type, details: success }))
    expect(setup.data.session.message.get("ses_restore", "msg_assistant")).toMatchObject({
      content: [{ state: { content: [{ uri: "data:image/png;base64," }] } }],
    })

    setOmit(false)
    await setup.data.session.message.restoreFiles()

    expect(requests.filter((path) => path.endsWith("/message/msg_assistant"))).toHaveLength(1)
    expect(setup.data.session.message.get("ses_restore", "msg_assistant")).toMatchObject({
      content: [{ state: { content: [{ type: "file", uri: screenshot, mime: "image/png" }] } }],
    })
    // Nothing is left to restore, so a second call reads nothing.
    await setup.data.session.message.restoreFiles()
    expect(requests.filter((path) => path.endsWith("/message/msg_assistant"))).toHaveLength(1)
  } finally {
    setup.dispose()
  }
})

test("restoring dropped tool files keeps live progress made while the server read was in flight", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const screenshot = `data:image/png;base64,${"A".repeat(4096)}`
  const tool = (id: string, state: object) => ({
    type: "tool",
    id,
    name: "execute",
    time: { created: 1, ran: 1 },
    state,
  })
  const running = { status: "running", input: {}, metadata: {} }
  const assistant = (content: object[]) => ({
    id: "msg_assistant",
    type: "assistant",
    agent: "build",
    model: { providerID: "provider", id: "model" },
    time: { created: 1 },
    content,
  })
  const read = Promise.withResolvers<Response>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input) => {
      const url = new URL(input instanceof Request ? input.url : String(input))
      if (url.pathname.endsWith("/message/msg_assistant")) return read.promise
      return Response.json({ data: [assistant([tool("call_shot", running), tool("call_work", running)])], cursor: {} })
    },
  })
  const [omit, setOmit] = createSignal(true)
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      omitToolFileData: omit,
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  const succeed = (
    id: string,
    seq: number,
    content: Extract<OpenCodeEvent, { type: "session.tool.success" }>["data"]["content"],
  ) => {
    const event: OpenCodeEvent = {
      id: `evt_${id}`,
      created: 2,
      type: "session.tool.success",
      durable: { aggregateID: "ses_inflight", seq, version: 2 },
      data: { sessionID: "ses_inflight", assistantMessageID: "msg_assistant", id, executed: true, content },
    }
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
  }
  try {
    await setup.data.session.message.sync("ses_inflight")
    succeed("call_shot", 1, [{ type: "file", uri: screenshot, mime: "image/png" }])
    setOmit(false)
    const restoring = setup.data.session.message.restoreFiles()
    // The second tool finishes while the read is in flight; the server's snapshot predates it.
    succeed("call_work", 2, [{ type: "text", text: "done" }])
    read.resolve(
      Response.json({
        data: assistant([
          tool("call_shot", {
            status: "completed",
            input: {},
            content: [{ type: "file", uri: screenshot, mime: "image/png" }],
          }),
          tool("call_work", running),
        ]),
      }),
    )
    await restoring

    expect(setup.data.session.message.get("ses_inflight", "msg_assistant")).toMatchObject({
      content: [
        { id: "call_shot", state: { status: "completed", content: [{ type: "file", uri: screenshot }] } },
        { id: "call_work", state: { status: "completed", content: [{ type: "text", text: "done" }] } },
      ],
    })
  } finally {
    setup.dispose()
  }
})

test("refreshes a loaded session's execution start when it starts running", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (!request.url.endsWith("/api/session/ses_refresh")) throw new Error(`Unexpected request: ${request.url}`)
      return Response.json({ data: { ...session(2), time: { ...session(2).time, busy: 3 } } })
    },
  })
  const event: CreateDataInput["event"] = {
    on:
      <Type extends OpenCodeEvent["type"]>(
        _type: Type,
        _handler: (event: Extract<OpenCodeEvent, { type: Type }>) => void,
      ) =>
      () => {},
    listen(handler) {
      listeners.add(handler)
      return () => listeners.delete(handler)
    },
  }
  const setup = createRoot((dispose) => ({
    data: createData({ api: () => api, directory: "/project", event, connection: { status: () => "connected" } }),
    dispose,
  }))

  try {
    setup.data.session.remember(session(2))
    const started: OpenCodeEvent = {
      id: "evt_started",
      created: 3,
      type: "session.execution.started",
      durable: { aggregateID: "ses_refresh", seq: 1, version: 1 },
      data: { sessionID: "ses_refresh" },
    }
    listeners.forEach((listener) => listener({ name: started.type, details: started }))
    expect(setup.data.session.status("ses_refresh")).toBe("running")
    await wait(() => setup.data.session.get("ses_refresh")?.time.busy === 3)
  } finally {
    setup.dispose()
  }
})

test("revalidates after an event overtakes an active session read", async () => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => (release = resolve))
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  let requests = 0
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (!request.url.endsWith("/api/session/ses_refresh")) throw new Error(`Unexpected request: ${request.url}`)
      requests++
      if (requests === 1) {
        await gate
        return Response.json({ data: session(1) })
      }
      return Response.json({ data: session(2) })
    },
  })
  const event: CreateDataInput["event"] = {
    on:
      <Type extends OpenCodeEvent["type"]>(
        _type: Type,
        _handler: (event: Extract<OpenCodeEvent, { type: Type }>) => void,
      ) =>
      () => {},
    listen(handler) {
      listeners.add(handler)
      return () => listeners.delete(handler)
    },
  }
  const setup = createRoot((dispose) => ({
    data: createData({ api: () => api, directory: "/project", event, connection: { status: () => "connected" } }),
    dispose,
  }))

  try {
    setup.data.session.remember(session(1))
    setup.data.session.invalidate("ses_refresh")
    const initial = setup.data.session.sync("ses_refresh")
    await wait(() => requests === 1)

    const viewed: OpenCodeEvent = {
      id: "evt_viewed",
      created: 2,
      type: "session.viewed",
      durable: { aggregateID: "ses_refresh", seq: 1, version: 1 },
      data: { sessionID: "ses_refresh", idle: 2 },
    }
    listeners.forEach((listener) => listener({ name: viewed.type, details: viewed }))
    await turn()
    release()
    await initial

    await wait(() => requests === 2 && setup.data.session.get("ses_refresh")?.time.viewed === 2)
  } finally {
    setup.dispose()
  }
})

test("preserves a live session rename across concurrent session and family reads", async () => {
  const family = Promise.withResolvers<void>()
  const renamed = Promise.withResolvers<void>()
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  let requests = 0
  const stale = { ...session(0), title: undefined }
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (!request.url.endsWith(`/api/session/${stale.id}`)) return Response.json({ data: [], cursor: {} })
      requests++
      await (requests === 1 ? family.promise : renamed.promise)
      return Response.json({ data: stale })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))

  try {
    const initial = setup.data.session.sync(stale.id, { children: true })
    await wait(() => requests === 1)
    const event: OpenCodeEvent = {
      id: "evt_renamed",
      created: 1,
      type: "session.renamed",
      durable: { aggregateID: stale.id, seq: 1, version: 1 },
      data: { sessionID: stale.id, title: "Generated title" },
    }
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
    await wait(() => requests === 2)
    renamed.resolve()
    await wait(() => setup.data.session.get(stale.id) !== undefined)
    family.resolve()
    await initial
    await turn()

    expect(setup.data.session.get(stale.id)?.title).toBe("Generated title")
  } finally {
    family.resolve()
    renamed.resolve()
    setup.dispose()
  }
})

test("updates authoritative cached project metadata from live events", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const original: Project = {
    id: "project_renamed",
    canonical: "/projects/original",
    name: "Original custom name",
    time: { created: 1, updated: 1 },
    sandboxes: [],
  }
  const unrelated: Project = {
    id: "project_unrelated",
    canonical: "/projects/unrelated",
    name: "Unrelated project",
    time: { created: 1, updated: 1 },
    sandboxes: [],
  }
  let requests = 0
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (!request.url.endsWith("/api/project")) throw new Error(`Unexpected request: ${request.url}`)
      requests++
      return Response.json([original, unrelated])
    },
  })
  const event: CreateDataInput["event"] = {
    on: () => () => {},
    listen(handler) {
      listeners.add(handler)
      return () => listeners.delete(handler)
    },
  }
  const setup = createRoot((dispose) => ({
    data: createData({ api: () => api, directory: "/projects/original", event }),
    dispose,
  }))

  try {
    await setup.data.project.sync()
    expect(setup.data.project.get(original.id)).toEqual(original)

    const updated: OpenCodeEvent = {
      id: "evt_project_renamed",
      created: 2,
      type: "project.updated",
      data: {
        ...original,
        canonical: "/projects/renamed",
        name: "Updated custom name",
        time: { ...original.time, updated: 2 },
      },
    }
    listeners.forEach((listener) => listener({ name: updated.type, details: updated }))

    expect(setup.data.project.get(original.id)?.canonical).toBe("/projects/renamed")
    expect(setup.data.project.get(original.id)?.name).toBe("Updated custom name")
    expect(setup.data.project.get(unrelated.id)).toEqual(unrelated)
    expect(requests).toBe(1)

    const reset: OpenCodeEvent = {
      id: "evt_project_name_reset",
      created: 3,
      type: "project.updated",
      data: {
        id: original.id,
        canonical: "/projects/renamed-again",
        time: { ...original.time, updated: 3 },
        sandboxes: [],
      },
    }
    listeners.forEach((listener) => listener({ name: reset.type, details: reset }))

    expect(setup.data.project.get(original.id)?.canonical).toBe("/projects/renamed-again")
    expect(setup.data.project.get(original.id)?.name).toBeUndefined()
    expect(setup.data.project.get(unrelated.id)).toEqual(unrelated)
    expect(requests).toBe(1)
  } finally {
    setup.dispose()
  }
})

test("adopts cached directory-project sessions when their repository is resolved", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const refreshed: SessionInfo = {
    ...session(0),
    id: "ses_uncached",
    projectID: "repository",
    location: { directory: "/unknown-alias" },
    subpath: "app",
  }
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (!request.url.endsWith("/api/session/ses_uncached")) throw new Error(`Unexpected request: ${request.url}`)
      return Response.json({ data: refreshed })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/repo",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))

  try {
    const sessions: SessionInfo[] = [
      { ...session(0), id: "ses_root", projectID: "directory-root", location: { directory: "/repo" } },
      { ...session(0), id: "ses_nested", projectID: "directory-nested", location: { directory: "/repo/app" } },
      {
        ...session(0),
        id: "ses_alias",
        projectID: "directory-nested",
        location: { directory: "/repo/alias/../app" },
      },
      { ...session(0), id: "ses_symlink", projectID: "directory-nested", location: { directory: "/shortcut" } },
      { ...refreshed, projectID: "directory-uncached" },
      { ...session(0), id: "ses_global", projectID: "global", location: { directory: "/repo/legacy" } },
      { ...session(0), id: "ses_escaped", projectID: "global", location: { directory: "/repo/../other" } },
      { ...session(0), id: "ses_other", projectID: "other-repository", location: { directory: "/repo/vendor" } },
      { ...session(0), id: "ses_sibling", projectID: "global", location: { directory: "/repo-other" } },
      {
        ...session(0),
        id: "ses_remote",
        projectID: "directory-root",
        location: { directory: "/repo" },
      },
    ]
    sessions.forEach((item) => setup.data.session.remember(item))
    for (const project of [
      { id: "directory-root", canonical: "/repo" },
      { id: "directory-nested", canonical: "/repo/app" },
    ]) {
      const updated: OpenCodeEvent = {
        id: `evt_${project.id}`,
        created: 0,
        type: "project.updated",
        data: { ...project, time: { created: 0, updated: 0 }, sandboxes: [] },
      }
      listeners.forEach((listener) => listener({ name: updated.type, details: updated }))
    }

    const resolved: OpenCodeEvent = {
      id: "evt_repository_resolved",
      created: 1,
      type: "worktree.resolved",
      durable: { aggregateID: "repository", seq: 0, version: 1 },
      data: {
        projectID: "repository",
        directory: "/repo",
        previous: "global",
        adopted: ["directory-root", "directory-nested", "directory-uncached"],
      },
    }
    listeners.forEach((listener) => listener({ name: resolved.type, details: resolved }))

    expect(setup.data.session.get("ses_root")?.projectID).toBe("repository")
    expect(setup.data.session.get("ses_root")?.subpath).toBeUndefined()
    expect(setup.data.session.get("ses_nested")).toMatchObject({ projectID: "repository", subpath: "app" })
    expect(setup.data.session.get("ses_alias")).toMatchObject({ projectID: "repository", subpath: "app" })
    expect(setup.data.session.get("ses_symlink")).toMatchObject({ projectID: "repository", subpath: "app" })
    expect(setup.data.session.get("ses_global")).toMatchObject({ projectID: "repository", subpath: "legacy" })
    expect(setup.data.session.get("ses_escaped")?.projectID).toBe("global")
    expect(setup.data.session.get("ses_other")?.projectID).toBe("other-repository")
    expect(setup.data.session.get("ses_sibling")?.projectID).toBe("global")
    expect(setup.data.session.get("ses_remote")?.projectID).toBe("repository")
    await wait(() => setup.data.session.get("ses_uncached")?.projectID === "repository")
    expect(setup.data.session.get("ses_uncached")?.subpath).toBe("app")
  } finally {
    setup.dispose()
  }
})

test("refreshes global credential events across every loaded location", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const requests: URL[] = []
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      const url = new URL(request.url)
      requests.push(url)
      const directory = url.searchParams.get("location[directory]") ?? "/project"
      return Response.json({
        location: {
          directory,
          project: { id: "project", directory, canonical: directory },
        },
        data: [],
      })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
      connection: { status: () => "connected" },
    }),
    dispose,
  }))
  const locations = [{ directory: "/project" }, { directory: "/other" }]

  try {
    await Promise.all(
      locations.flatMap((location) => [
        setup.data.location.integration.sync(location),
        setup.data.location.model.sync(location),
        setup.data.location.provider.sync(location),
        setup.data.location.reference.sync(location),
      ]),
    )
    const references = locations.map((location) => setup.data.location.reference.list(location))
    requests.length = 0

    const updated: OpenCodeEvent = {
      id: "evt_credential.updated",
      created: 1,
      type: "credential.updated",
      data: {},
    }
    listeners.forEach((listener) => listener({ name: updated.type, details: updated }))
    await wait(() => requests.length === 2)
    expect(requests.map((url) => [url.pathname, url.searchParams.get("location[directory]")])).toEqual([
      ["/api/integration", "/project"],
      ["/api/integration", "/other"],
    ])
    requests.length = 0

    for (const credentialID of ["credential", null]) {
      const switched: OpenCodeEvent = {
        id: `evt_credential.switched.${credentialID}`,
        created: 2,
        type: "credential.switched",
        data: { credentialID, integrationID: "integration" },
      }
      listeners.forEach((listener) => listener({ name: switched.type, details: switched }))
      await wait(() => requests.length === 4)
      expect(requests.map((url) => [url.pathname, url.searchParams.get("location[directory]")])).toEqual(
        expect.arrayContaining([
          ["/api/model", "/project"],
          ["/api/provider", "/project"],
          ["/api/model", "/other"],
          ["/api/provider", "/other"],
        ]),
      )
      locations.forEach((location, index) =>
        expect(setup.data.location.reference.list(location)).toBe(references[index]),
      )
      requests.length = 0
    }
  } finally {
    setup.dispose()
  }
})

for (const resource of ["provider", "model"] as const) {
  test(`refreshes ${resource} values only at the location named by ${resource}.updated`, async () => {
    const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
    const requests: URL[] = []
    const current = { name: "Before" }
    const api = OpenCode.make({
      baseUrl: "http://opencode.local",
      fetch: async (input, init) => {
        const request = input instanceof Request ? input : new Request(input, init)
        const url = new URL(request.url)
        requests.push(url)
        const directory = url.searchParams.get("location[directory]") ?? "/project"
        if (url.pathname !== "/api/provider" && url.pathname !== "/api/model")
          throw new Error(`Unexpected request: ${request.url}`)
        return Response.json({
          location: { directory, project: { id: directory, directory, canonical: directory } },
          data:
            url.pathname === "/api/provider"
              ? [{ id: "company", name: current.name, activation: "enabled", package: "aisdk:@ai-sdk/openai" }]
              : [modelInfo(current.name)],
        })
      },
    })
    const setup = createRoot((dispose) => ({
      data: createData({
        api: () => api,
        directory: "/project",
        event: {
          on: () => () => {},
          listen(handler) {
            listeners.add(handler)
            return () => listeners.delete(handler)
          },
        },
        connection: { status: () => "connected" },
      }),
      dispose,
    }))
    const project = { directory: "/project" }
    const other = { directory: "/other" }
    const unaffected = resource === "provider" ? "model" : "provider"

    try {
      await Promise.all(
        [project, other].flatMap((location) => [
          setup.data.location.provider.sync(location),
          setup.data.location.model.sync(location),
        ]),
      )
      const untouchedResource = setup.data.location[unaffected].list(project)
      const untouchedLocation = setup.data.location[resource].list(other)
      requests.length = 0
      current.name = "After"
      const event: OpenCodeEvent = {
        id: `evt_${resource}_updated`,
        created: 1,
        type: `${resource}.updated`,
        location: project,
        data: {},
      }
      listeners.forEach((listener) => listener({ name: event.type, details: event }))

      await wait(() => setup.data.location[resource].list(project)?.[0]?.name === "After")
      expect(requests.map((url) => [url.pathname, url.searchParams.get("location[directory]")])).toEqual([
        [`/api/${resource}`, "/project"],
      ])
      expect(setup.data.location[unaffected].list(project)).toBe(untouchedResource)
      expect(setup.data.location[resource].list(other)).toBe(untouchedLocation)
      expect(setup.data.location[unaffected].list(project)?.[0]?.name).toBe("Before")
      expect(setup.data.location[resource].list(other)?.[0]?.name).toBe("Before")
    } finally {
      setup.dispose()
    }
  })
}

test("ignores catalog updates for unloaded locations while refreshing loaded locations", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const requests: Array<[string, string | null]> = []
  const current = { version: "v1" }
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      const url = new URL(request.url)
      const directory = url.searchParams.get("location[directory]") ?? "/project"
      requests.push([url.pathname, directory])
      const location = { directory, project: { id: directory, directory, canonical: directory } }
      if (url.pathname === "/api/vcs")
        return Response.json({ location, data: { branch: { current: "main", default: "main" } } })
      if (url.pathname === "/api/provider")
        return Response.json({
          location,
          data: [{ id: "company", name: current.version, activation: "enabled", package: "aisdk:@ai-sdk/openai" }],
        })
      if (url.pathname === "/api/model") return Response.json({ location, data: [modelInfo(current.version)] })
      if (url.pathname === "/api/command")
        return Response.json({
          location,
          data: [{ name: current.version, source: "command", template: "run", hints: [] }],
        })
      if (url.pathname === "/api/agent")
        return Response.json({
          location,
          data: [
            {
              id: current.version,
              name: current.version,
              mode: "primary",
              hidden: false,
              request: { headers: {}, body: {} },
              permissions: [],
            },
          ],
        })
      throw new Error(`Unexpected request: ${request.url}`)
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
      connection: { status: () => "connected" },
    }),
    dispose,
  }))
  const emit = (details: OpenCodeEvent) => listeners.forEach((listener) => listener({ name: details.type, details }))
  const loaded = { directory: "/project" }
  const vcsOnly = { directory: "/vcs-only" }
  const unloaded = { directory: "/unloaded" }

  try {
    await Promise.all([
      setup.data.location.provider.sync(loaded),
      setup.data.location.model.sync(loaded),
      setup.data.location.command.sync(loaded),
      setup.data.location.agent.sync(loaded),
      setup.data.location.vcs.sync(vcsOnly),
    ])
    requests.length = 0
    current.version = "v2"

    for (const location of [vcsOnly, unloaded]) {
      for (const type of ["provider.updated", "model.updated", "command.updated", "agent.updated"] as const) {
        emit({ id: `evt_${type}_${location.directory}`, created: 1, type, location, data: {} })
      }
    }
    await turn()
    expect(requests).toEqual([])

    for (const type of ["provider.updated", "model.updated", "command.updated", "agent.updated"] as const) {
      emit({ id: `evt_${type}_loaded`, created: 2, type, location: loaded, data: {} })
    }
    await wait(
      () =>
        setup.data.location.provider.list(loaded)?.[0]?.name === "v2" &&
        setup.data.location.model.list(loaded)?.[0]?.name === "v2" &&
        setup.data.location.command.list(loaded)?.[0]?.name === "v2" &&
        setup.data.location.agent.list(loaded)?.[0]?.id === "v2",
    )
    expect(requests).toEqual([
      ["/api/provider", "/project"],
      ["/api/model", "/project"],
      ["/api/command", "/project"],
      ["/api/agent", "/project"],
    ])
  } finally {
    setup.dispose()
  }
})

test("an agent update without a location refreshes the agents of every loaded location", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const requests: string[] = []
  const current = { agent: "build" }
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const url = new URL((input instanceof Request ? input : new Request(input, init)).url)
      const directory = url.searchParams.get("location[directory]") ?? "/project"
      requests.push(`${url.pathname} ${directory}`)
      if (url.pathname !== "/api/agent") throw new Error(`Unexpected request: ${url}`)
      return Response.json({
        location: { directory, project: { id: directory, directory, canonical: directory } },
        data: [
          {
            id: current.agent,
            name: current.agent,
            mode: "primary",
            hidden: false,
            request: { headers: {}, body: {} },
            permissions: [],
          },
        ],
      })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
      connection: { status: () => "connected" },
    }),
    dispose,
  }))
  const project = { directory: "/project" }
  const other = { directory: "/other" }

  try {
    await Promise.all([setup.data.location.agent.sync(project), setup.data.location.agent.sync(other)])
    requests.length = 0
    current.agent = "orchestrator"
    const event: OpenCodeEvent = { id: "evt_agents_registered", created: 1, type: "agent.updated", data: {} }
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
    await wait(
      () =>
        setup.data.location.agent.list(project)?.[0]?.id === "orchestrator" &&
        setup.data.location.agent.list(other)?.[0]?.id === "orchestrator",
    )
    expect(requests.toSorted()).toEqual(["/api/agent /other", "/api/agent /project"])
  } finally {
    setup.dispose()
  }
})

test("revalidates model discovery when an update overtakes an in-flight model list", async () => {
  const started = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  let requests = 0
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (new URL(request.url).pathname !== "/api/model") throw new Error(`Unexpected request: ${request.url}`)
      const initial = ++requests === 1
      if (initial) {
        started.resolve()
        await release.promise
      }
      return Response.json({
        location: { directory: "/project" },
        data: [modelInfo(initial ? "Before discovery" : "Discovered model")],
      })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
      connection: { status: () => "connected" },
    }),
    dispose,
  }))

  try {
    const initial = setup.data.location.model.sync()
    await started.promise
    const event: OpenCodeEvent = {
      id: "evt_models_discovered",
      created: 1,
      type: "model.updated",
      location: { directory: "/project" },
      data: {},
    }
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
    release.resolve()
    await initial
    await wait(() => setup.data.location.model.list()?.[0]?.name === "Discovered model")
    expect(requests).toBe(2)
  } finally {
    release.resolve()
    setup.dispose()
  }
})

test("refreshes references for the location an update names", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const requests: URL[] = []
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      const url = new URL(request.url)
      requests.push(url)
      const directory = url.searchParams.get("location[directory]") ?? "/project"
      return Response.json({
        location: {
          directory,
          project: { id: "project", directory, canonical: directory },
        },
        data: [],
      })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
      connection: { status: () => "connected" },
    }),
    dispose,
  }))
  const other = { directory: "/other" }

  try {
    await Promise.all([setup.data.location.reference.sync(), setup.data.location.reference.sync(other)])
    requests.length = 0

    const updated: OpenCodeEvent = {
      id: "evt_reference.updated",
      created: 1,
      type: "reference.updated",
      location: other,
      data: {},
    }
    listeners.forEach((listener) => listener({ name: updated.type, details: updated }))
    await wait(() => requests.length === 1)
    expect([requests[0]!.pathname, requests[0]!.searchParams.get("location[directory]")]).toEqual([
      "/api/reference",
      "/other",
    ])
  } finally {
    setup.dispose()
  }
})

test("reloads VCS info when the branch changes", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const location = { directory: "/worktree", project: { id: "project", directory: "/worktree", canonical: "/main" } }
  // A location's first read can land before its VCS provider loads, and so has no branches.
  const responses = [{ branch: {} }, { provider: "git", branch: { current: "feature", default: "dev" } }]
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () => Response.json({ location, data: responses.shift() }),
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: location.directory,
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
      connection: { status: () => "connected" },
    }),
    dispose,
  }))

  try {
    await setup.data.location.vcs.sync()
    expect(setup.data.location.vcs.info()).toEqual({ branch: {} })

    const updated: OpenCodeEvent = {
      id: "evt_vcs.branch.updated",
      created: 1,
      type: "vcs.branch.updated",
      location: { directory: location.directory },
      data: { branch: "feature" },
    }
    listeners.forEach((listener) => listener({ name: updated.type, details: updated }))
    await wait(() => setup.data.location.vcs.info()?.provider === "git")
    expect(setup.data.location.vcs.info()).toEqual({ provider: "git", branch: { current: "feature", default: "dev" } })
  } finally {
    setup.dispose()
  }
})

test("preserves sibling catalogs through location preload, branch, shell, and websearch updates", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const location = { directory: "/project", project: { id: "project", directory: "/project", canonical: "/project" } }
  const requests: string[] = []
  let branch = "main"
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const pathname = new URL((input instanceof Request ? input : new Request(input, init)).url).pathname
      requests.push(pathname)
      if (pathname === "/api/session/active") return Response.json({})
      if (pathname === "/api/project") return Response.json([])
      if (pathname === "/api/location") return Response.json(location)
      if (pathname === "/api/vcs")
        return Response.json({ location, data: { branch: { current: branch, default: "main" } } })
      if (pathname === "/api/reference")
        return Response.json({
          location,
          data: [{ name: "docs", path: "/docs", source: { type: "local", path: "/docs" } }],
        })
      if (pathname === "/api/websearch/provider")
        return Response.json({ location, data: [{ id: "search", name: "Search" }] })
      throw new Error(`Unexpected request: ${pathname}`)
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: location.directory,
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  const emit = (details: OpenCodeEvent) => listeners.forEach((listener) => listener({ name: details.type, details }))
  const shell = {
    id: "sh_first",
    status: "running" as const,
    command: "echo hello",
    cwd: location.directory,
    shell: "/bin/sh",
    file: "/shell-output",
    metadata: {},
    time: { started: 1 },
  }

  try {
    // A live event may arrive before any location reads have populated this key.
    emit({ type: "shell.created", location, data: { info: shell } })
    expect(setup.data.shell.get(shell.id)).toMatchObject(shell)
    const first = setup.data.shell.get(shell.id)
    await Promise.all([setup.data.location.reference.sync(), setup.data.location.vcs.sync()])
    const references = setup.data.location.reference.list()
    expect(references?.map((reference) => [reference.name, reference.path])).toEqual([["docs", "/docs"]])
    expect(setup.data.shell.get(shell.id)).toBe(first)

    branch = "feature"
    emit({ type: "vcs.branch.updated", location, data: { branch: "feature" } })
    await wait(() => setup.data.location.vcs.info()?.branch.current === "feature")
    expect(setup.data.location.vcs.info()?.branch).toEqual({ current: "feature", default: "main" })
    expect(setup.data.location.reference.list()).toBe(references)
    emit({ type: "shell.created", location, data: { info: { ...shell, id: "sh_second" } } })
    expect(setup.data.shell.list().map((shell) => shell.id)).toEqual(["sh_first", "sh_second"])
    expect(setup.data.location.reference.list()).toBe(references)
    emit({ type: "shell.deleted", location, data: { id: "sh_second" } })
    expect(setup.data.shell.list().map((shell) => shell.id)).toEqual(["sh_first"])
    expect(setup.data.shell.get(shell.id)).toBe(first)
    expect(setup.data.location.reference.list()).toBe(references)

    await setup.data.location.websearch.refresh()
    expect(setup.data.location.websearch.list()).toEqual([{ id: "search", name: "Search" }])
    expect(setup.data.location.reference.list()).toBe(references)
    emit({ type: "server.connected", data: {} })
    await wait(() => setup.data.location.info() !== undefined)
    expect(setup.data.location.info()).toMatchObject(location)
    expect(setup.data.location.reference.list()).toBe(references)
    expect(setup.data.shell.get(shell.id)).toBe(first)
    expect(setup.data.location.vcs.info()?.branch).toEqual({ current: "feature", default: "main" })
    expect(requests.toSorted()).toEqual([
      "/api/location",
      "/api/project",
      "/api/reference",
      "/api/session/active",
      // The branch update reloads VCS info.
      "/api/vcs",
      "/api/vcs",
      "/api/websearch/provider",
    ])
  } finally {
    setup.dispose()
  }
})

test("reports optimistic sessions as creating until the request settles", async () => {
  const release = Promise.withResolvers<void>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (!request.url.endsWith("/api/session")) throw new Error(`Unexpected request: ${request.url}`)
      await release.promise
      return Response.json({ data: session(0) })
    },
  })
  const event: CreateDataInput["event"] = {
    on: () => () => {},
    listen: () => () => {},
  }
  const setup = createRoot((dispose) => ({
    data: createData({ api: () => api, directory: "/project", event, connection: { status: () => "connected" } }),
    dispose,
  }))

  try {
    const created = setup.data.session.create({ id: "ses_refresh", location: { directory: "/project" } })
    expect(setup.data.session.creating(created.id)).toBe(true)
    release.resolve()
    await created.request
    expect(setup.data.session.creating(created.id)).toBe(false)
  } finally {
    setup.dispose()
  }
})

test("loads bounded message pages", async () => {
  const requests: URL[] = []
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      const url = new URL(request.url)
      requests.push(url)
      return Response.json({ data: [], cursor: requests.length === 1 ? { next: "next" } : {} })
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: { on: () => () => {}, listen: () => () => {} },
    }),
    dispose,
  }))

  try {
    await setup.data.session.message.sync("ses_refresh")
    await setup.data.session.message.loadMore("ses_refresh")

    expect(requests).toHaveLength(2)
    expect(Object.fromEntries(requests[0].searchParams)).toEqual({ limit: "20", order: "desc" })
    expect(Object.fromEntries(requests[1].searchParams)).toEqual({ cursor: "next", limit: "20" })
  } finally {
    setup.dispose()
  }
})

test.each(["success", "failure", "cancel", "cancel-retry", "cancel-page", "join-cancel", "join-failure"])(
  "bulk history (%s)",
  async (mode) => {
    const messages = [1, 2, 3].map((index) => ({
      id: `msg_${index}`,
      type: "user",
      text: `Message ${index}`,
      time: { created: index },
    }))
    const release = Promise.withResolvers<void>()
    const controller = new AbortController()
    const requests: URL[] = []
    const publications: string[][] = []
    const api = OpenCode.make({
      baseUrl: "http://opencode.local",
      fetch: async (input, init) => {
        const url = new URL(input instanceof Request ? input.url : String(input))
        requests.push(url)
        const cursor = url.searchParams.get("cursor")
        if (!cursor) return Response.json({ data: [messages[2]], cursor: { next: "recent" } })
        if (cursor === "recent") {
          if (mode.startsWith("join")) await release.promise
          if (mode === "join-failure") return Response.json({ message: "offline" }, { status: 503 })
          return Response.json({ data: [messages[2], messages[1]], cursor: { next: "oldest" } })
        }
        if (cursor === "oldest") return Response.json({ data: [messages[0]], cursor: { next: "empty" } })
        expect(init?.signal).toBe(requests.length === 4 ? controller.signal : undefined)
        await release.promise
        if (mode === "failure") return Response.json({ message: "offline" }, { status: 503 })
        return Response.json({ data: [], cursor: {} })
      },
    })
    const setup = createRoot((dispose) => {
      const data = createData({
        api: () => api,
        directory: "/project",
        event: { on: () => () => {}, listen: () => () => {} },
      })
      return { data, dispose }
    })

    try {
      await setup.data.session.message.sync("ses_refresh")
      const newest = setup.data.session.message.get("ses_refresh", "msg_3")
      const load = setup.data.session.message.loadMore(
        "ses_refresh",
        mode.startsWith("join")
          ? undefined
          : {
              all: true,
              signal: controller.signal,
              beforePublish: () => {
                publications.push(setup.data.session.message.list("ses_refresh").map((message) => message.id))
                expect(setup.data.session.message.get("ses_refresh", "msg_3")).toBe(newest)
              },
            },
      )
      const joined = setup.data.session.message.loadMore("ses_refresh", { all: true, signal: controller.signal })
      const settled = Promise.allSettled([load, joined])
      if (mode.startsWith("join")) {
        await wait(() => requests.length === 2)
        expect(getEventListeners(controller.signal, "abort")).toHaveLength(1)
        controller.abort()
        let cancelled = false
        void joined.then(() => {
          cancelled = true
        })
        await wait(() => cancelled)
        expect(setup.data.session.message.loading("ses_refresh")).toBe(true)
        expect(getEventListeners(controller.signal, "abort")).toHaveLength(0)
        release.resolve()
        expect((await settled).map((result) => result.status)).toEqual(
          mode === "join-failure" ? ["rejected", "fulfilled"] : ["fulfilled", "fulfilled"],
        )
        expect(requests.at(-1)?.searchParams.get("limit")).toBe("20")
        expect(requests).toHaveLength(2)
        expect(setup.data.session.message.more("ses_refresh")).toBe(true)
        expect(setup.data.session.message.list("ses_refresh").map((message) => message.id)).toEqual(
          mode === "join-failure" ? ["msg_3"] : ["msg_2", "msg_3"],
        )
        return
      }
      await wait(() => requests.length === 4)
      expect(setup.data.session.message.loading("ses_refresh")).toBe(true)
      expect(setup.data.session.message.list("ses_refresh").map((message) => message.id)).toEqual(["msg_3"])
      expect(requests.slice(1).map((url) => url.searchParams.get("limit"))).toEqual(["200", "200", "200"])
      if (mode.startsWith("cancel")) controller.abort()
      const retry =
        mode === "cancel-retry" || mode === "cancel-page"
          ? setup.data.session.message.loadMore("ses_refresh", mode === "cancel-retry" ? { all: true } : undefined)
          : undefined
      release.resolve()
      expect((await settled).map((result) => result.status)).toEqual(
        mode === "failure" ? ["rejected", "rejected"] : ["fulfilled", "fulfilled"],
      )
      await retry
      const success = mode === "success" || mode === "cancel-retry"
      expect(setup.data.session.message.loading("ses_refresh")).toBe(false)
      expect(setup.data.session.message.more("ses_refresh")).toBe(!success)
      expect(setup.data.session.message.list("ses_refresh").map((message) => message.id)).toEqual(
        success ? ["msg_1", "msg_2", "msg_3"] : mode === "cancel-page" ? ["msg_2", "msg_3"] : ["msg_3"],
      )
      expect(setup.data.session.message.get("ses_refresh", "msg_3")).toBe(newest)
      expect(requests).toHaveLength(mode === "cancel-retry" ? 7 : mode === "cancel-page" ? 5 : 4)
      if (mode === "cancel-page") expect(requests.at(-1)?.searchParams.get("limit")).toBe("20")
      expect(publications).toEqual(mode === "success" ? [["msg_3"]] : [])
      expect(getEventListeners(controller.signal, "abort")).toHaveLength(0)
    } finally {
      release.resolve()
      setup.dispose()
    }
  },
)

test.each([
  {
    name: "after fewer new messages than a page",
    loaded: 30,
    server: notes(1, 35),
    requests: ["message?limit=20&order=desc"],
  },
  {
    name: "after more new messages than a page",
    loaded: 30,
    server: notes(1, 60),
    requests: ["message?limit=20&order=desc", "message?limit=20&cursor=msg_041"],
  },
  {
    name: "without the messages a revert removed",
    loaded: 30,
    server: [...notes(1, 25), ...notes(36, 38)],
    requests: ["message?limit=20&order=desc"],
  },
])("reading the newest page again keeps the loaded history $name", async (item) => {
  const setup = transcript(notes(1, item.loaded))
  try {
    await setup.data.session.message.sync("ses_refresh")
    await setup.data.session.message.loadMore("ses_refresh", { all: true })
    expect(setup.ids()).toEqual(notes(1, item.loaded).map((message) => message.id))

    setup.server.messages = item.server
    setup.server.requests.length = 0
    setup.data.session.message.invalidate("ses_refresh")
    await setup.data.session.message.sync("ses_refresh")

    expect(setup.ids()).toEqual(item.server.map((message) => message.id))
    expect(setup.server.requests).toEqual(item.requests)
    // The history was loaded to its start, and still is.
    expect(setup.data.session.message.more("ses_refresh")).toBe(false)
  } finally {
    setup.dispose()
  }
})

test("a committed revert at a queued prompt keeps the replies delivered before it", async () => {
  // msg_3 was queued during the first turn, so it keeps an ID older than msg_4, the reply delivered ahead of it.
  const order = [1, 2, 4, 3, 5]
  const setup = transcript(order.map((index) => notes(index, index)[0]))
  try {
    await setup.data.session.message.sync("ses_refresh")
    expect(setup.ids()).toEqual(order.map((index) => `msg_00${index}`))

    setup.emit({
      id: "evt_revert",
      created: 1,
      type: "session.revert.committed",
      durable: { aggregateID: "ses_refresh", seq: 1, version: 1 },
      data: { sessionID: "ses_refresh", to: "msg_003" },
    } as OpenCodeEvent)

    expect(setup.ids()).toEqual(["msg_001", "msg_002", "msg_004"])
  } finally {
    setup.dispose()
  }
})
test("a committed revert removes the messages from its boundary, not from an automation message before it", async () => {
  const automation: SessionMessageInfo = {
    id: "msg_aut_1_1",
    type: "user",
    text: "Automation prompt",
    time: { created: 2 },
  }
  const setup = transcript([notes(1, 1)[0], automation, ...notes(3, 5)])
  try {
    await setup.data.session.message.sync("ses_refresh")
    expect(setup.ids()).toEqual(["msg_001", "msg_aut_1_1", "msg_003", "msg_004", "msg_005"])
    setup.emit({
      id: "evt_revert",
      created: 6,
      type: "session.revert.committed",
      durable: { aggregateID: "ses_refresh", seq: 6, version: 1 },
      data: { sessionID: "ses_refresh", to: "msg_004" },
    })
    expect(setup.ids()).toEqual(["msg_001", "msg_aut_1_1", "msg_003"])
  } finally {
    setup.dispose()
  }
})

test("a committed revert at a synthetic automation message reads the inbox again for prompts queued after it", async () => {
  const automation: SessionMessageInfo = {
    id: "msg_aut_1_1",
    type: "synthetic",
    description: 'Automation "Build"',
    metadata: { source: "automation" },
    text: "Automation prompt",
    time: { created: 2 },
  }
  const setup = transcript([notes(1, 1)[0], automation])
  try {
    await setup.data.session.message.sync("ses_refresh")
    // An `ascending()` ID minted after the automation prompt sorts below it.
    setup.emit({
      id: "evt_input",
      created: 3,
      type: "session.inbox.enqueued",
      durable: { aggregateID: "ses_refresh", seq: 3, version: 1 },
      data: {
        sessionID: "ses_refresh",
        inboxID: "msg_002",
        item: { type: "user", delivery: "queue", payload: { text: "Queued" } },
      },
    })
    expect(setup.data.session.input.list("ses_refresh")).toEqual(["msg_002"])
    setup.emit({
      id: "evt_revert",
      created: 4,
      type: "session.revert.committed",
      durable: { aggregateID: "ses_refresh", seq: 4, version: 1 },
      data: { sessionID: "ses_refresh", to: automation.id },
    })
    // The projector deleted the queued prompt, which the inbox no longer lists.
    await wait(() => !setup.data.session.input.has("ses_refresh", "msg_002"))
    expect(setup.ids()).toEqual(["msg_001"])
  } finally {
    setup.dispose()
  }
})

test("a committed revert older than the loaded history reads the transcript again", async () => {
  const setup = transcript(notes(1, 30))
  try {
    await setup.data.session.message.sync("ses_refresh")
    expect(setup.ids()).toEqual(notes(11, 30).map((message) => message.id))
    setup.server.messages = notes(1, 4)
    setup.server.requests.length = 0
    setup.emit({
      id: "evt_revert",
      created: 31,
      type: "session.revert.committed",
      durable: { aggregateID: "ses_refresh", seq: 31, version: 1 },
      data: { sessionID: "ses_refresh", to: "msg_005" },
    })
    await wait(
      () =>
        setup.ids().join() ===
        notes(1, 4)
          .map((message) => message.id)
          .join(),
    )
    expect(setup.server.requests).toEqual(["message?limit=20&order=desc"])
  } finally {
    setup.dispose()
  }
})

test("a newest page too far ahead of the loaded history replaces it, and the older page that continued it", async () => {
  const older = Promise.withResolvers<void>()
  const setup = transcript(notes(1, 40))
  try {
    await setup.data.session.message.sync("ses_refresh")
    setup.server.hold = (request) => (request.endsWith("cursor=msg_021") ? older.promise : undefined)
    const paging = setup.data.session.message.loadMore("ses_refresh")
    await wait(() => setup.server.requests.length === 2)

    setup.server.messages = notes(1, 340)
    setup.data.session.message.invalidate("ses_refresh")
    await setup.data.session.message.sync("ses_refresh")
    older.resolve()
    await paging

    // Messages 41 to 120 were never read, so nothing before them may show.
    expect(setup.ids()).toEqual(notes(121, 340).map((message) => message.id))
    // The read gives up after three older pages.
    expect(setup.server.requests.slice(2)).toEqual([
      "message?limit=20&order=desc",
      "message?limit=20&cursor=msg_321",
      "message?limit=40&cursor=msg_301",
      "message?limit=140&cursor=msg_261",
    ])
    await setup.data.session.message.loadMore("ses_refresh")
    expect(setup.ids()).toEqual(notes(101, 340).map((message) => message.id))
  } finally {
    older.resolve()
    setup.dispose()
  }
})

test("a kept message that was still running is read again", async () => {
  const tool = (state: object): SessionMessageInfo =>
    ({
      id: "msg_005",
      type: "assistant",
      agent: "build",
      model: { providerID: "provider", id: "model" },
      time: { created: 5, completed: 5 },
      content: [{ type: "tool", id: "call_shell", name: "shell", time: { created: 5, ran: 5 }, state }],
    }) as SessionMessageInfo
  const setup = transcript([...notes(1, 4), tool({ status: "running", input: {}, metadata: {} }), ...notes(6, 30)])
  try {
    await setup.data.session.message.sync("ses_refresh")
    await setup.data.session.message.loadMore("ses_refresh", { all: true })

    setup.server.messages = [
      ...notes(1, 4),
      tool({ status: "completed", input: {}, content: [{ type: "text", text: "done" }] }),
      ...notes(6, 33),
    ]
    setup.server.requests.length = 0
    setup.data.session.message.invalidate("ses_refresh")
    await setup.data.session.message.sync("ses_refresh")

    expect(setup.data.session.message.get("ses_refresh", "msg_005")).toMatchObject({
      content: [{ state: { status: "completed" } }],
    })
    expect(setup.server.requests).toEqual(["message?limit=20&order=desc", "message/msg_005"])
  } finally {
    setup.dispose()
  }
})

test.each([
  { name: "that events alone built is replaced by its first read", created: undefined, first: 16, more: true },
  { name: "built since another client created the session keeps its start", created: "event", first: 11, more: false },
  { name: "built since this client created the session keeps its start", created: "here", first: 11, more: false },
])("a transcript $name", async (item) => {
  const setup = transcript(notes(item.created ? 11 : 1, 35))
  try {
    if (item.created === "here")
      await setup.data.session.create({ id: "ses_refresh", location: { directory: "/project" } }).request
    if (item.created === "event")
      setup.emit({
        id: "evt_created",
        created: 0,
        type: "session.created",
        durable: { aggregateID: "ses_refresh", seq: 0, version: 1 },
        data: {
          sessionID: "ses_refresh",
          projectID: "project",
          location: { directory: "/project" },
          slug: "refresh",
          version: "2",
        },
      })
    notes(11, 35).forEach((message, index) =>
      setup.emit({
        id: message.id.replace("msg_", "evt_"),
        created: message.time.created,
        type: "session.synthetic",
        durable: { aggregateID: "ses_refresh", seq: index + 1, version: 1 },
        data: { sessionID: "ses_refresh", text: "Synthetic" },
      }),
    )
    expect(setup.ids()).toEqual(notes(11, 35).map((message) => message.id))

    setup.data.session.message.invalidate("ses_refresh")
    await setup.data.session.message.sync("ses_refresh")

    // Only a read gives a cursor to the messages before a transcript that events built.
    expect(setup.ids()).toEqual(notes(item.first, 35).map((message) => message.id))
    expect(setup.data.session.message.more("ses_refresh")).toBe(item.more)
  } finally {
    setup.dispose()
  }
})

test.each([
  { name: "that still waits stays one row, after the newest page", delivered: false },
  { name: "delivered while its events were missed is placed by the server", delivered: true },
])("an input $name", async (item) => {
  const input: SessionMessageInfo = { id: "msg_input", type: "user", text: "Queued", time: { created: 31 } }
  const steps: SessionMessageInfo[] = Array.from({ length: 25 }, (_, index) => ({
    id: `msg_step_${String(index + 1).padStart(2, "0")}`,
    type: "synthetic",
    text: "Synthetic",
    time: { created: 32 + index },
  }))
  const setup = transcript(notes(1, 30))
  try {
    await setup.data.session.message.sync("ses_refresh")
    setup.emit({
      id: "evt_input",
      created: 31,
      type: "session.inbox.enqueued",
      durable: { aggregateID: "ses_refresh", seq: 1, version: 1 },
      data: {
        sessionID: "ses_refresh",
        inboxID: input.id,
        item: { type: "user", delivery: "queue", payload: { text: "Queued" } },
      },
    })
    steps.forEach((message, index) =>
      setup.emit({
        id: message.id.replace("msg_", "evt_"),
        created: message.time.created,
        type: "session.synthetic",
        durable: { aggregateID: "ses_refresh", seq: index + 2, version: 1 },
        data: { sessionID: "ses_refresh", text: "Synthetic" },
      }),
    )
    // The row sits where the input was admitted: before the steps that ran while it waited.
    expect(setup.ids()).toEqual([...notes(11, 30), input, ...steps].map((message) => message.id))

    // Delivered, the input follows the steps on the server and is the oldest message of the newest page.
    setup.server.messages = [...notes(1, 30), ...steps, ...(item.delivered ? [input, ...notes(57, 75)] : [])]
    // An inbox read that lands first stops listing a delivered input, and leaves its row where it was admitted.
    if (item.delivered) await setup.data.session.pending.sync("ses_refresh")
    expect(setup.data.session.input.has("ses_refresh", input.id)).toBe(!item.delivered)
    setup.data.session.message.invalidate("ses_refresh")
    await setup.data.session.message.sync("ses_refresh")

    expect(setup.ids()).toEqual(
      (item.delivered ? setup.server.messages.slice(10) : [...notes(11, 30), ...steps, input]).map(
        (message) => message.id,
      ),
    )
    if (!item.delivered) return

    // The read placed the input, so the next read keeps it with the rest of the history.
    setup.server.messages = [...setup.server.messages, ...notes(76, 85)]
    setup.data.session.message.invalidate("ses_refresh")
    await setup.data.session.message.sync("ses_refresh")
    expect(setup.ids()).toEqual(setup.server.messages.slice(10).map((message) => message.id))
  } finally {
    setup.dispose()
  }
})

test.each([
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
  "session.execution.started",
  "session.deleted",
] as const)("preserves %s activity when an older snapshot arrives", async (type) => {
  const release = Promise.withResolvers<void>()
  const requested = Promise.withResolvers<void>()
  const setup = activityFixture(async () => {
    requested.resolve()
    await release.promise
    return Response.json({
      data: {
        ...(type === "session.execution.started" ? {} : { ses_refresh: { type: "running" } }),
        ses_hydrated: { type: "running" },
      },
    })
  })

  try {
    if (type !== "session.execution.started") setup.data.session.setStatus("ses_refresh", "running")
    setup.emit({ type: "server.connected", data: {} })
    await requested.promise
    setup.emit({
      id: "evt_activity",
      created: 2,
      type,
      durable: { aggregateID: "ses_refresh", seq: 2, version: 1 },
      data: {
        sessionID: "ses_refresh",
        reason: "user",
        ...(type === "session.execution.failed"
          ? { error: { type: "provider.no-route", message: "Model unavailable: opencode/gpt-5.2" } }
          : {}),
      },
    })
    expect(setup.data.session.status("ses_refresh")).toBe(type === "session.execution.started" ? "running" : "idle")
    if (type === "session.execution.failed") {
      expect(setup.data.session.message.list("ses_refresh").at(-1)).toEqual({
        id: "msg_activity",
        type: "idle",
        outcome: "failed",
        error: { type: "provider.no-route", message: "Model unavailable: opencode/gpt-5.2" },
        time: { created: 2 },
      })
    }
    release.resolve()
    await wait(() => setup.data.session.status("ses_hydrated") === "running")
    expect(setup.data.session.status("ses_refresh")).toBe(type === "session.execution.started" ? "running" : "idle")
  } finally {
    release.resolve()
    setup.dispose()
  }
})

test("clears retry from a completed assistant when a user interrupt leaves the backoff", async () => {
  const setup = activityFixture(() => Response.json({ data: {} }))
  try {
    const sessionID = "ses_refresh"
    const assistantMessageID = "msg_retry_after_output"
    const model = { providerID: "provider", id: "model" }
    setup.emit({
      id: "evt_retry_start",
      created: 1,
      type: "session.step.started",
      durable: { aggregateID: sessionID, seq: 1, version: 1 },
      data: { sessionID, assistantMessageID, agent: "build", model, started: 1 },
    } as OpenCodeEvent)
    setup.emit({
      id: "evt_retry_failed",
      created: 2,
      type: "session.step.failed",
      durable: { aggregateID: sessionID, seq: 2, version: 1 },
      data: { sessionID, assistantMessageID, error: { type: "provider.transport", message: "Disconnected" } },
    } as OpenCodeEvent)
    setup.emit({
      id: "evt_retry_scheduled",
      created: 3,
      type: "session.retry.scheduled",
      durable: { aggregateID: sessionID, seq: 3, version: 1 },
      data: {
        sessionID,
        assistantMessageID,
        attempt: 2,
        at: 2_000,
        error: { type: "provider.transport", message: "Disconnected" },
      },
    } as OpenCodeEvent)
    expect(setup.data.session.message.get(sessionID, assistantMessageID)?.retry).toBeDefined()

    setup.emit({
      id: "evt_retry_interrupted",
      created: 4,
      type: "session.execution.interrupted",
      durable: { aggregateID: sessionID, seq: 4, version: 1 },
      data: { sessionID, reason: "user" },
    } as OpenCodeEvent)

    expect(setup.data.session.message.get(sessionID, assistantMessageID)?.retry).toBeUndefined()
  } finally {
    setup.dispose()
  }
})

test("adds running sessions created while disconnected to their family", async () => {
  const root = { ...session(0), id: "ses_root" }
  const child = { ...session(0), id: "ses_child", parentID: "ses_root" }
  const setup = activityFixture(() => Response.json({ data: { ses_child: { type: "running" } } }), [child])

  try {
    setup.data.session.remember(root)
    setup.emit({ type: "server.connected", data: {} })
    await wait(() => setup.data.session.family("ses_root").includes("ses_child"))
    expect(setup.data.session.status("ses_child")).toBe("running")
  } finally {
    setup.dispose()
  }
})

test("ignores activity snapshots from an older connection", async () => {
  const reads: ReturnType<typeof Promise.withResolvers<Response>>[] = []
  const setup = activityFixture(() => {
    const read = Promise.withResolvers<Response>()
    reads.push(read)
    return read.promise
  })

  try {
    setup.emit({ type: "server.connected", data: {} })
    await wait(() => reads.length === 1)
    setup.emit({ type: "server.connected", data: {} })
    await wait(() => reads.length === 2)
    reads[1]?.resolve(Response.json({ data: { ses_new: { type: "running" } } }))
    await wait(() => setup.data.session.status("ses_new") === "running")
    reads[0]?.resolve(Response.json({ data: { ses_old: { type: "running" } } }))
    await turn()
    expect(setup.data.session.status("ses_new")).toBe("running")
    expect(setup.data.session.status("ses_old")).toBe("idle")
  } finally {
    reads.forEach((read) => read.resolve(Response.json({ data: {} })))
    setup.dispose()
  }
})

test("projects background user shell metadata from durable shell data", () => {
  const setup = activityFixture(() => Response.json({ data: {} }))
  try {
    setup.emit({
      id: "evt_user_shell",
      created: 1,
      type: "session.shell.started",
      durable: { aggregateID: "ses_refresh", seq: 1, version: 1 },
      data: {
        sessionID: "ses_refresh",
        shell: {
          id: "sh_user",
          status: "running",
          command: "pwd",
          cwd: "/project",
          shell: "/bin/sh",
          file: "/project/shell.out",
          metadata: { sessionID: "ses_refresh", background: true },
          time: { started: 1 },
        },
      },
    })
    expect(setup.data.session.message.list("ses_refresh")).toMatchObject([
      { type: "shell", shellID: "sh_user", status: "running", metadata: { background: true } },
    ])
  } finally {
    setup.dispose()
  }
})

function modelInfo(name: string): ModelInfo {
  return {
    id: "chat",
    modelID: "chat",
    providerID: "company",
    name,
    capabilities: { tools: true, input: ["text"], output: ["text"] },
    variants: [],
    time: { released: 0 },
    cost: [],
    status: "active",
    enabled: true,
    limit: { context: 8192, output: 1024 },
  }
}

function activityFixture(read: () => Response | Promise<Response>, sessions: SessionInfo[] = []) {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      const path = new URL(request.url).pathname
      if (path === "/api/session/active") return read()
      const known = sessions.find((item) => path === `/api/session/${item.id}`)
      if (known) return Response.json({ data: known })
      if (path === "/api/project") return Response.json([])
      if (path === "/api/location") return Response.json({ directory: "/project" })
      return Response.json({ location: { directory: "/project" }, data: { branch: "main" } })
    },
  })
  return createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    emit: (details: OpenCodeEvent) => listeners.forEach((listener) => listener({ name: details.type, details })),
    dispose,
  }))
}

function stream() {
  const setup = transcript(notes(1, 1))
  const sessionID = "ses_refresh"
  setup.data.session.remember(session(0))
  const assistantMessageID = "msg_assistant"
  let seq = 0
  const send = (type: OpenCodeEvent["type"], data: object) => {
    const event = {
      id: `evt_${++seq}`,
      created: seq,
      type,
      location: { directory: "/project" },
      durable: type.endsWith(".delta")
        ? undefined
        : {
            aggregateID: sessionID,
            seq,
            version: type === "session.tool.success" || type === "session.tool.failed" ? 2 : 1,
          },
      data:
        type.startsWith("session.execution.") || type.startsWith("session.inbox.")
          ? { sessionID, ...data }
          : { sessionID, assistantMessageID, ...data },
    } as OpenCodeEvent
    setup.emit(event)
    return event
  }
  const model = { providerID: "demo", id: "model" }
  return {
    ...setup,
    [Symbol.dispose]: setup.dispose,
    send,
    async hold(path = "message?") {
      const requested = Promise.withResolvers<void>()
      const release = Promise.withResolvers<void>()
      setup.server.hold = (request) => {
        if (!request.startsWith(path)) return
        requested.resolve()
        return release.promise
      }
      const message = setup.data.session.message
      message.invalidate(sessionID)
      const reading = message.sync(sessionID)
      await requested.promise
      return () => {
        release.resolve()
        return reading
      }
    },
    start: (started = 1) => send("session.step.started", { started, agent: "build", model }),
    end: () => send("session.step.ended", { finish: "stop", rawFinish: "end", cost: 0, tokens: session(0).tokens }),
    assistant: () => {
      const row = setup.data.session.message.get(sessionID, assistantMessageID)
      if (row?.type !== "assistant") throw new Error("Missing assistant message")
      return unwrap(row)
    },
  }
}

test.each(["text", "reasoning"] as const)("replaying a %s start preserves each block and its deltas", (kind) => {
  using setup = stream()
  setup.start()
  const start = setup.send(`session.${kind}.started`, { ordinal: 0 })
  const delta = setup.send(`session.${kind}.delta`, { ordinal: 0, delta: "a" })
  setup.emit(start)
  setup.send(`session.${kind}.delta`, { ordinal: 0, delta: "b" })
  expect(setup.assistant()).toMatchObject({ content: [{ type: kind, text: "ab" }] })
  const end = setup.send(`session.${kind}.ended`, { ordinal: 0, text: "ab" })
  setup.send(`session.${kind}.started`, { ordinal: 1 })
  setup.emit(start)
  setup.send(`session.${kind}.delta`, { ordinal: 1, delta: "c" })
  setup.emit(delta)
  expect(setup.assistant().content[1]).toMatchObject({ text: "c" })
  setup.emit(end)
  setup.send(`session.${kind}.delta`, { ordinal: 1, delta: "d" })
  expect(setup.assistant()).toMatchObject({
    content: [
      { type: kind, text: "ab" },
      { type: kind, text: "cd" },
    ],
  })
  setup.send(`session.${kind}.ended`, { ordinal: 1, text: "cde" })
  expect(setup.assistant().content[1]).toMatchObject({ text: "cde" })
})

test("replaying tool input preserves its arguments and distinct calls", () => {
  using setup = stream()
  setup.start()
  const first = setup.send("session.tool.input.started", { id: "one", name: "read" })
  setup.send("session.tool.input.delta", { id: "one", delta: "{}" })
  setup.emit(first)
  setup.send("session.tool.input.started", { id: "two", name: "read" })
  expect(setup.assistant()).toMatchObject({ content: [{ id: "one", state: { input: "{}" } }, { id: "two" }] })
})

test.each(["success", "failed"] as const)("replaying a tool call after %s preserves its result", (outcome) => {
  using setup = stream()
  setup.start()
  const start = setup.send("session.tool.input.started", { id: "one", name: "read" })
  const call = setup.send("session.tool.called", { id: "one", input: {}, executed: false })
  const content = [{ type: "file", uri: "data:image/png;base64,YQ==", mime: "image/png" }]
  const error = { type: "aborted", message: "Cancelled" }
  setup.send(`session.tool.${outcome}`, { id: "one", executed: true, content, ...(outcome === "failed" && { error }) })
  setup.emit(call)
  setup.emit(start)
  const state = outcome === "success" ? { status: "completed", content } : { status: "error", content, error }
  expect(setup.assistant()).toMatchObject({ content: [{ executed: true, state }] })
})

test.each(["ended", "failed"])("replaying step start after a retry and step.%s preserves settlement", (outcome) => {
  using setup = stream()
  const start = setup.start()
  const error = { type: "aborted", message: "Cancelled" }
  setup.send("session.retry.scheduled", { attempt: 2, at: 3, error })
  setup.start(3)
  expect(setup.assistant().retry).toBeUndefined()
  expect(setup.assistant().time.created).toBe(3)
  if (outcome === "ended") setup.end()
  else setup.send("session.step.failed", { error })
  setup.emit(start)
  expect(setup.assistant()).toMatchObject({
    time: { created: 3, completed: 4 },
    ...(outcome === "ended" ? { finish: "stop", rawFinish: "end" } : { finish: "error", error }),
  })
})

test("an older step start cannot clear backoff or rewind a retry in progress", () => {
  using setup = stream()
  const original = setup.start()
  setup.send("session.retry.scheduled", { attempt: 2, at: 3, error: { type: "aborted", message: "Cancelled" } })
  setup.emit(original)
  expect(setup.assistant().retry?.attempt).toBe(2)
  const retry = setup.start(3)
  setup.send("session.step.first-token", {})
  setup.emit(original)
  setup.emit(retry)
  expect(setup.assistant().retry).toBeUndefined()
  expect(setup.assistant().time).toEqual({ created: 3, firstToken: 4 })
})

test("a replayed text delta cannot extend a completed answer", () => {
  using setup = stream()
  setup.start()
  setup.send("session.text.started", { ordinal: 0 })
  const delta = setup.send("session.text.delta", { ordinal: 0, delta: "Late" })
  setup.send("session.text.ended", { ordinal: 0, text: "Final" })
  setup.end()
  setup.emit(delta)
  expect(setup.assistant().content).toEqual([{ type: "text", text: "Final" }])
})

test.each(["text", "reasoning"] as const)(
  "reconnect revalidates missed %s starts on a cached assistant",
  async (kind) => {
    using setup = stream()
    setup.start()
    const row = structuredClone(setup.assistant())
    setup.server.messages.push({ ...row, content: [{ type: kind, text: "Short" }] })
    const release = await setup.hold()
    setup.send(`session.${kind}.ended`, { ordinal: 0, text: "Full answer" })
    setup.end()
    setup.send("session.execution.succeeded", {})
    setup.server.hold = () => {
      setup.server.messages = [
        { ...row, content: [{ type: kind, text: "Full answer" }], finish: "stop", time: { created: 1, completed: 3 } },
        { id: "msg_4", type: "idle", outcome: "succeeded", time: { created: 4 } },
      ]
      return undefined
    }
    await release()
    await setup.data.session.message.sync("ses_refresh")
    expect(setup.assistant()).toMatchObject({ content: [{ text: "Full answer" }], finish: "stop" })
    expect(setup.server.requests).toHaveLength(2)
  },
)

test.each(["text", "reasoning"] as const)("reconnect does not renumber %s blocks across a gap", async (kind) => {
  using setup = stream()
  setup.start()
  const row = structuredClone(setup.assistant())
  const first = { type: kind, text: "First" }
  setup.server.messages.push({ ...row, content: [first] })
  const release = await setup.hold()
  const start = setup.send(`session.${kind}.started`, { ordinal: 1 })
  setup.emit(start)
  setup.send(`session.${kind}.delta`, { ordinal: 1, delta: "Second" })
  setup.send(`session.${kind}.ended`, { ordinal: 1, text: "Second" })
  expect(setup.assistant().content).toEqual([])
  setup.server.hold = () => {
    setup.server.messages = [{ ...row, content: [first, { type: kind, text: "Second" }] }]
    return undefined
  }
  await release()
  await setup.data.session.message.sync("ses_refresh")
  setup.emit(start)
  expect(setup.assistant().content).toMatchObject([first, { type: kind, text: "Second" }])
  expect(setup.server.requests).toHaveLength(2)
})

test("a missing ordinal cannot overwrite the previous text during reconnect", async () => {
  using setup = stream()
  setup.start()
  setup.send("session.text.started", { ordinal: 0 })
  setup.send("session.text.ended", { ordinal: 0, text: "First" })
  const row = structuredClone(setup.assistant())
  setup.server.messages.push(row)
  const release = await setup.hold()
  setup.send("session.text.delta", { ordinal: 1, delta: "Partial" })
  setup.send("session.text.ended", { ordinal: 1, text: "Second" })
  expect(setup.assistant().content).toEqual([{ type: "text", text: "First" }])
  setup.server.hold = () => {
    row.content.push({ type: "text", text: "Second" })
    return undefined
  }
  await release()
  await setup.data.session.message.sync("ses_refresh")
  expect(setup.assistant().content).toEqual(row.content)
  expect(setup.server.requests).toHaveLength(2)
})

test.each(["start", "call"])("reconnect revalidates a tool result after missing the %s", async (missed) => {
  using setup = stream()
  setup.start()
  if (missed === "call") setup.send("session.tool.input.started", { id: "one", name: "read" })
  const row = structuredClone(setup.assistant())
  const tool = { type: "tool" as const, id: "one", name: "read", time: { created: 2, ran: 3 } }
  setup.server.messages.push({ ...row, content: [{ ...tool, state: { status: "running", input: {}, metadata: {} } }] })
  const release = await setup.hold()
  const content = [{ type: "text" as const, text: "Result" }]
  setup.send("session.tool.success", { id: "one", executed: true, content })
  setup.end()
  if (missed === "start") setup.send("session.execution.succeeded", {})
  setup.server.hold = () => {
    setup.server.messages = [
      {
        ...row,
        content: [{ ...tool, state: { status: "completed", input: {}, content } }],
        time: { created: 1, completed: 4 },
      },
    ]
    return undefined
  }
  await release()
  await setup.data.session.message.sync("ses_refresh")
  expect(setup.assistant().content).toMatchObject([{ id: "one", state: { status: "completed", content } }])
  expect(setup.server.requests).toHaveLength(2)
})

test("reconnect preserves a missed text ending when the next block streams during the read", async () => {
  using setup = stream()
  setup.start()
  setup.send("session.text.started", { ordinal: 0 })
  setup.send("session.text.delta", { ordinal: 0, delta: "Draft reply" })
  setup.server.messages.push({ ...structuredClone(setup.assistant()), content: [{ type: "text", text: "Final" }] })
  const release = await setup.hold()
  setup.send("session.text.started", { ordinal: 1 })
  setup.send("session.text.ended", { ordinal: 1, text: "More" })
  setup.end()
  setup.send("session.execution.succeeded", {})
  await release()
  expect(setup.assistant().content).toEqual([
    { type: "text", text: "Final" },
    { type: "text", text: "More" },
  ])
  expect(setup.server.requests).toHaveLength(1)
})

test("reconnect waits for the full text of an untouched open block after a sibling update", async () => {
  using setup = stream()
  setup.start()
  setup.send("session.tool.input.started", { id: "one", name: "read" })
  setup.send("session.tool.called", { id: "one", input: {}, executed: false })
  setup.send("session.text.started", { ordinal: 0 })
  setup.server.messages.push(structuredClone(setup.assistant()))
  setup.send("session.text.delta", { ordinal: 0, delta: "Hel" })
  const release = await setup.hold()
  setup.send("session.tool.success", { id: "one", executed: true, content: [{ type: "text", text: "Done" }] })
  await release()
  setup.send("session.text.delta", { ordinal: 0, delta: "lo" })
  expect(setup.assistant().content[1]).toEqual({ type: "text", text: "" })
  setup.send("session.text.ended", { ordinal: 0, text: "Hello" })
  expect(setup.assistant().content[1]).toEqual({ type: "text", text: "Hello" })
})

test("reconnect merges only live tool progress and settlements over the snapshot", async () => {
  using setup = stream()
  setup.start()
  for (const id of ["server", "local", "settled"]) {
    setup.send("session.tool.input.started", { id, name: "read" })
    setup.send("session.tool.called", { id, input: {}, executed: false })
  }
  const row = structuredClone(setup.assistant())
  for (const part of row.content) {
    if (part.type === "tool" && part.state.status === "running") part.state.metadata = { progress: 10 }
  }
  setup.server.messages.push(row)
  const release = await setup.hold()
  setup.send("session.tool.progress", { id: "local", metadata: { progress: 20 } })
  setup.send("session.tool.success", { id: "settled", executed: true, content: [{ type: "text", text: "Done" }] })
  await release()
  expect(setup.assistant().content).toMatchObject([
    { id: "server", state: { metadata: { progress: 10 } } },
    { id: "local", state: { metadata: { progress: 20 } } },
    { id: "settled", state: { status: "completed" } },
  ])
  expect(setup.server.requests).toHaveLength(1)
})

test("reconnect revalidates a missed same-ID retry start when the answer settles during the read", async () => {
  using setup = stream()
  setup.start()
  setup.send("session.retry.scheduled", { attempt: 2, at: 3, error: { type: "aborted", message: "Cancelled" } })
  const row = { ...setup.assistant(), retry: undefined, time: { created: 3 }, content: [] }
  setup.server.messages.push(row)
  const release = await setup.hold()
  setup.send("session.step.first-token", {})
  setup.send("session.text.started", { ordinal: 0 })
  setup.send("session.text.ended", { ordinal: 0, text: "Full answer" })
  setup.end()
  setup.send("session.execution.succeeded", {})
  const next = Promise.withResolvers<void>()
  setup.server.hold = () => next.promise
  await release()
  expect(setup.assistant()).toMatchObject({ content: [{ text: "Full answer" }], finish: "stop" })
  setup.server.messages = [
    ...notes(1, 1),
    {
      ...row,
      time: { created: 3, firstToken: 3, completed: 6 },
      finish: "stop",
      content: [{ type: "text", text: "Full answer" }],
    },
    { id: "msg_7", type: "idle", outcome: "succeeded", time: { created: 7 } },
  ]
  next.resolve()
  await setup.data.session.message.sync("ses_refresh")
  expect(setup.assistant()).toMatchObject({
    time: { created: 3, firstToken: 3, completed: 6 },
    finish: "stop",
    content: [{ text: "Full answer" }],
  })
  expect(setup.ids()).toEqual(["msg_001", "msg_assistant", "msg_7"])
  expect(setup.server.requests).toHaveLength(2)
})

test("a same-ID retry that finishes during a read survives until a later refresh", async () => {
  using setup = stream()
  setup.start()
  setup.send("session.retry.scheduled", { attempt: 2, at: 3, error: { type: "aborted", message: "Cancelled" } })
  setup.server.messages.push(structuredClone(setup.assistant()))
  const release = await setup.hold()
  setup.start(3)
  setup.send("session.text.started", { ordinal: 0 })
  setup.send("session.text.ended", { ordinal: 0, text: "Done" })
  setup.end()
  setup.send("session.execution.succeeded", {})
  await release()
  expect(setup.ids()).toEqual(["msg_001", "msg_assistant", "msg_7"])
  expect(setup.assistant().retry).toBeUndefined()
  expect(setup.assistant()).toMatchObject({
    time: { created: 3, completed: 6 },
    finish: "stop",
    content: [{ text: "Done" }],
  })
  const message = setup.data.session.message
  message.invalidate("ses_refresh")
  await message.sync("ses_refresh")
  expect(setup.assistant().retry?.attempt).toBe(2)
  expect(setup.assistant().content).toEqual([])
})

test("a delayed read cannot restore a retry cleared after a failed step", async () => {
  using setup = stream()
  setup.start()
  const error = { type: "provider.transport", message: "Disconnected" }
  setup.send("session.step.failed", { error })
  setup.send("session.retry.scheduled", { attempt: 2, at: 4, error })
  setup.server.messages.push(structuredClone(setup.assistant()))
  const release = await setup.hold()
  setup.send("session.execution.interrupted", { reason: "user" })
  await release()
  expect(setup.assistant().retry).toBeUndefined()
})

test.each(["new", "existing", "kept"])("a delayed read merges tool settlements (%s assistant)", async (row) => {
  using setup = stream()
  const start = () => {
    setup.start()
    for (const id of ["server", "local"]) {
      setup.send("session.tool.input.started", { id, name: "read" })
      setup.send("session.tool.called", { id, input: {}, executed: false })
    }
    const snapshot = structuredClone(setup.assistant())
    setup.server.messages.push(snapshot)
    return snapshot
  }
  const before = row === "new" ? undefined : start()
  if (row === "kept") {
    setup.server.messages.push(...notes(2, 21))
    const message = setup.data.session.message
    await message.sync("ses_refresh")
    await message.loadMore("ses_refresh", { all: true })
  }
  const release = await setup.hold(row === "kept" ? "message/msg_assistant" : "message?")
  const snapshot = before ?? start()
  const tool = snapshot.content[0]
  if (tool.type !== "tool") throw new Error("Missing tool")
  const file = { type: "file" as const, uri: "data:image/png;base64,YQ==", mime: "image/png" }
  tool.state = { status: "completed", input: {}, content: [file] }
  tool.time.completed = 6
  const content = [{ type: "text", text: "Local" }]
  setup.send("session.tool.success", { id: "local", executed: true, content })
  await release()
  expect(setup.assistant().content).toMatchObject([
    { id: "server", state: { status: "completed", content: [file] } },
    { id: "local", state: { status: "completed", content } },
  ])
  expect(setup.ids()).toEqual(setup.server.messages.map((item) => item.id))
})

test.each(["final", "done"])("an open snapshot cannot undo authoritative text %s", async (text) => {
  using setup = stream()
  setup.start()
  setup.send("session.text.started", { ordinal: 0 })
  setup.send("session.text.delta", { ordinal: 0, delta: "draft" })
  setup.server.messages.push(structuredClone(setup.assistant()))
  const release = await setup.hold()
  setup.send("session.text.ended", { ordinal: 0, text })
  if (text === "done") setup.end()
  await release()
  expect(setup.assistant().content).toEqual([{ type: "text", text }])
})

test("delivery, answer and idle boundary survive an earlier transcript read in order", async () => {
  using setup = stream()
  const release = await setup.hold()
  setup.send("session.inbox.enqueued", {
    inboxID: "msg_prompt",
    item: { type: "user", delivery: "steer", payload: { text: "Continue" } },
  })
  setup.send("session.inbox.delivered", { inboxID: "msg_prompt" })
  setup.start(3)
  setup.send("session.text.started", { ordinal: 0 })
  setup.send("session.text.ended", { ordinal: 0, text: "Done" })
  setup.end()
  setup.send("session.execution.succeeded", {})
  await release()
  expect(unwrap(setup.data.session.message.list("ses_refresh"))).toMatchObject([
    { id: "msg_001" },
    { id: "msg_prompt", type: "user", text: "Continue", time: { created: 2 } },
    { type: "assistant", content: [{ text: "Done" }], finish: "stop" },
    { type: "idle", outcome: "succeeded" },
  ])
})

test("joining mid-step revalidates the first page when the assistant settles before it loads", async () => {
  using setup = stream()
  const row = {
    id: "msg_assistant",
    type: "assistant" as const,
    agent: "build",
    model: { providerID: "demo", id: "model" },
    time: { created: 1 },
    content: [],
  }
  setup.server.messages.push(row)
  const release = await setup.hold()
  setup.send("session.text.started", { ordinal: 0 })
  setup.send("session.text.ended", { ordinal: 0, text: "Done" })
  setup.end()
  setup.send("session.execution.succeeded", {})
  const requested = Promise.withResolvers<void>()
  setup.server.hold = () => {
    requested.resolve()
    setup.server.messages = [
      ...notes(1, 1),
      { ...row, time: { created: 1, completed: 3 }, finish: "stop", content: [{ type: "text", text: "Done" }] },
      { id: "msg_4", type: "idle", outcome: "succeeded", time: { created: 4 } },
    ]
    return undefined
  }
  await release()
  await requested.promise
  await setup.data.session.message.sync("ses_refresh")
  expect(setup.assistant()).toMatchObject({ content: [{ text: "Done" }], finish: "stop", time: { completed: 3 } })
  expect(setup.ids()).toEqual(["msg_001", "msg_assistant", "msg_4"])
  expect(setup.server.requests).toHaveLength(2)
})

test.each(["server", "local"])("a delayed read keeps the longer %s text prefix", async (side) => {
  using setup = stream()
  const release = await setup.hold()
  setup.start()
  setup.send("session.text.started", { ordinal: 0 })
  setup.send("session.text.delta", { ordinal: 0, delta: side === "local" ? "Hello" : "He" })
  setup.server.messages.push({
    ...setup.assistant(),
    content: [{ type: "text", text: side === "server" ? "Hello" : "He" }],
  })
  await release()
  setup.send("session.text.delta", { ordinal: 0, delta: "!" })
  expect(setup.assistant().content).toEqual([{ type: "text", text: "Hello!" }])
})

test.each(["missing", "empty", "settled"])(
  "a delayed transcript (assistant %s) keeps live progress or a newer server settlement",
  async (state) => {
    using setup = stream()
    const message = setup.data.session.message
    const release = await setup.hold()
    setup.send("session.execution.started", {})
    setup.start()
    if (state !== "missing")
      setup.server.messages.push({
        ...setup.assistant(),
        content: state === "settled" ? [{ type: "text", text: "Done" }] : [],
        time: state === "settled" ? { created: 1, completed: 5 } : { created: 1 },
      })
    setup.send("session.text.started", { ordinal: 0 })
    await release()
    if (state === "settled") {
      expect(setup.assistant()).toMatchObject({ time: { completed: 5 }, content: [{ text: "Done" }] })
      return
    }
    setup.send("session.text.delta", { ordinal: 0, delta: "Hi" })
    expect(setup.ids()).toEqual(["msg_001", "msg_assistant"])
    expect(setup.assistant()).toMatchObject({ content: [{ text: "Hi" }] })
    setup.send("session.text.ended", { ordinal: 0, text: "Hi!" })
    setup.end()
    setup.send("session.execution.succeeded", {})
    expect(setup.assistant()).toMatchObject({ finish: "stop", content: [{ text: "Hi!" }] })
    setup.server.messages = notes(1, 1)
    message.invalidate("ses_refresh")
    await message.sync("ses_refresh")
    expect(setup.ids()).toEqual(["msg_001"])
  },
)

function notes(first: number, last: number): SessionMessageInfo[] {
  return Array.from({ length: last - first + 1 }, (_, index) => ({
    id: `msg_${String(first + index).padStart(3, "0")}`,
    type: "user",
    text: `Message ${first + index}`,
    time: { created: first + index },
  }))
}

// A server transcript that a test changes between reads. Pages follow the server's rules: newest first, and a cursor
// names the message that a page continues from.
function transcript(messages: SessionMessageInfo[]) {
  const server: {
    messages: SessionMessageInfo[]
    requests: string[]
    hold?: (request: string) => Promise<void> | undefined
  } = { messages, requests: [] }
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const url = new URL((input instanceof Request ? input : new Request(input, init)).url)
      const path = url.pathname.replace(/^\/api\/session(\/ses_refresh)?\/?/, "")
      if (path === "") return Response.json({ data: session(0) })
      if (path === "inbox") return Response.json({ data: [] })
      const request = path + decodeURIComponent(url.search)
      server.requests.push(request)
      await server.hold?.(request)
      if (path !== "message")
        return Response.json({ data: server.messages.find((message) => `message/${message.id}` === path) })
      const cursor = url.searchParams.get("cursor")
      const end = cursor ? server.messages.findIndex((message) => message.id === cursor) : server.messages.length
      const page = server.messages.slice(Math.max(0, end - Number(url.searchParams.get("limit"))), end).toReversed()
      return Response.json({ data: page, cursor: page.length > 0 ? { next: page.at(-1)?.id } : {} })
    },
  })
  return createRoot((dispose) => {
    const data = createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    })
    return {
      data,
      server,
      ids: () => data.session.message.list("ses_refresh").map((message) => message.id),
      emit: (details: OpenCodeEvent) => listeners.forEach((listener) => listener({ name: details.type, details })),
      dispose,
    }
  })
}

const wait = until

test("a text or reasoning part already open when its message was read waits for its full text", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () =>
      Response.json({
        data: [
          {
            id: "msg_assistant",
            type: "assistant",
            agent: "build",
            model: { providerID: "provider", id: "model" },
            time: { created: 1 },
            // Mid-stream, the server reads open parts back empty: their deltas so far are not stored.
            content: [
              { type: "reasoning", text: "", time: { created: 1 } },
              { type: "text", text: "" },
            ],
          },
        ],
        cursor: {},
      }),
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  let seq = 0
  const emit = (type: string, data: object) => {
    const event = {
      id: `evt_${++seq}`,
      created: 2,
      type,
      durable: { aggregateID: "ses_midstream", seq, version: 1 },
      data: { sessionID: "ses_midstream", assistantMessageID: "msg_assistant", ordinal: 0, ...data },
    } as OpenCodeEvent
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
  }
  const content = () => setup.data.session.message.get("ses_midstream", "msg_assistant")
  try {
    await setup.data.session.message.sync("ses_midstream")
    emit("session.reasoning.delta", { delta: "nking" })
    emit("session.text.delta", { delta: "lo" })
    // Only the tail of each part arrived here, so neither shows it.
    expect(content()).toMatchObject({
      content: [
        { type: "reasoning", text: "" },
        { type: "text", text: "" },
      ],
    })

    emit("session.reasoning.ended", { text: "Thinking" })
    emit("session.text.ended", { text: "Hello" })
    expect(content()).toMatchObject({
      content: [
        { type: "reasoning", text: "Thinking" },
        { type: "text", text: "Hello" },
      ],
    })

    // A part this client saw start streams as usual.
    emit("session.text.started", { ordinal: 1 })
    emit("session.text.delta", { ordinal: 1, delta: "Hi" })
    expect(content()).toMatchObject({ content: [{}, {}, { type: "text", text: "Hi" }] })
  } finally {
    setup.dispose()
  }
})

test("a start seen before its message was read does not mark the loaded part as streaming", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () =>
      Response.json({
        data: [
          {
            id: "msg_assistant",
            type: "assistant",
            agent: "build",
            model: { providerID: "provider", id: "model" },
            time: { created: 1 },
            content: [
              { type: "reasoning", text: "", time: { created: 1 } },
              { type: "text", text: "" },
            ],
          },
        ],
        cursor: {},
      }),
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  let seq = 0
  const emit = (type: string, data: object) => {
    const event = {
      id: `evt_${++seq}`,
      created: 2,
      type,
      durable: { aggregateID: "ses_midstream", seq, version: 1 },
      data: { sessionID: "ses_midstream", assistantMessageID: "msg_assistant", ordinal: 0, ...data },
    } as OpenCodeEvent
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
  }
  const content = () => setup.data.session.message.get("ses_midstream", "msg_assistant")
  try {
    // The session is not loaded yet, so this start must not make the later read look streamable.
    emit("session.text.started", { ordinal: 0 })
    emit("session.text.delta", { delta: "Hel" })
    await setup.data.session.message.sync("ses_midstream")
    emit("session.text.delta", { delta: "lo" })
    expect(content()).toMatchObject({ content: [{}, { type: "text", text: "" }] })

    emit("session.text.ended", { text: "Hello" })
    expect(content()).toMatchObject({ content: [{}, { type: "text", text: "Hello" }] })

    // A reload replaces the open part with the server's empty read, so its key must not survive.
    emit("session.text.started", { ordinal: 1 })
    emit("session.text.delta", { ordinal: 1, delta: "Hi" })
    expect(content()).toMatchObject({ content: [{}, {}, { type: "text", text: "Hi" }] })
    setup.data.session.message.invalidate("ses_midstream")
    await setup.data.session.message.sync("ses_midstream")
    expect(content()).toMatchObject({ content: [{}, { type: "text", text: "" }] })
    emit("session.text.delta", { ordinal: 1, delta: "lo" })
    expect(content()).toMatchObject({ content: [{}, { type: "text", text: "" }] })

    emit("session.text.ended", { ordinal: 1, text: "Hello" })
    expect(content()).toMatchObject({ content: [{}, { type: "text", text: "Hello" }] })
  } finally {
    setup.dispose()
  }
})

test("session.model.selected replaces the stored model without keeping a stale variant", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () =>
      Response.json({
        data: {
          id: "ses_model",
          projectID: "prj_1",
          agent: "build",
          model: { providerID: "provider-a", id: "model-one", variant: "high" },
          cost: 0,
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          location: { directory: "/project" },
          metadata: {},
          time: { created: 1, updated: 1 },
        },
      }),
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  try {
    await setup.data.session.sync("ses_model")
    expect(setup.data.session.get("ses_model")?.model).toEqual({
      providerID: "provider-a",
      id: "model-one",
      variant: "high",
    })
    const event: OpenCodeEvent = {
      id: "evt_switch",
      created: 2,
      type: "session.model.selected",
      durable: { aggregateID: "ses_model", seq: 1, version: 1 },
      data: {
        sessionID: "ses_model",
        model: { providerID: "provider-b", id: "model-two" },
      },
    }
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
    expect(setup.data.session.get("ses_model")?.model).toEqual({
      providerID: "provider-b",
      id: "model-two",
    })
  } finally {
    setup.dispose()
  }
})

test("preserves non-empty model and provider catalogs across transient empty reconnect reads", async () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  let phase: "ready" | "activating" | "recovered" | "empty" = "ready"
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      const url = new URL(request.url)
      const location = { directory: "/project", project: { id: "proj", directory: "/project", canonical: "/project" } }
      if (url.pathname === "/api/session/active") return Response.json({})
      if (url.pathname === "/api/location") return Response.json(location)
      if (url.pathname === "/api/vcs") return Response.json({ location, data: { branch: { current: "main", default: "main" } } })
      if (url.pathname === "/api/project") return Response.json([location.project])
      if (url.pathname === "/api/provider") {
        const data =
          phase === "activating" || phase === "empty"
            ? []
            : [{ id: "anthropic", name: "Anthropic", activation: "enabled", package: "aisdk:@ai-sdk/anthropic" }]
        return Response.json({ location, data })
      }
      if (url.pathname === "/api/model") {
        const data = phase === "activating" || phase === "empty" ? [] : [modelInfo("Claude Opus 4.6")]
        return Response.json({ location, data })
      }
      throw new Error(`Unexpected request: ${request.url}`)
    },
  })
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
      connection: { status: () => "connected" },
    }),
    dispose,
  }))
  const emit = (details: OpenCodeEvent) => listeners.forEach((listener) => listener({ name: details.type, details }))

  try {
    await Promise.all([setup.data.location.provider.sync(), setup.data.location.model.sync()])
    expect(setup.data.location.provider.list()?.length).toBe(1)
    expect(setup.data.location.model.list()?.[0]?.name).toBe("Claude Opus 4.6")

    // Reconnect while remote plugins are still activating (endpoints answer [] briefly).
    phase = "activating"
    setup.data.location.provider.invalidate()
    setup.data.location.model.invalidate()
    await Promise.all([setup.data.location.provider.sync(), setup.data.location.model.sync()])
    // Cached catalogs stay intact instead of flipping to [].
    expect(setup.data.location.provider.list()?.length).toBe(1)
    expect(setup.data.location.model.list()?.[0]?.name).toBe("Claude Opus 4.6")

    // Plugins finish activating and publish *.updated.
    phase = "recovered"
    emit({ id: "evt_p", created: 2, type: "provider.updated", location: { directory: "/project" }, data: {} })
    emit({ id: "evt_m", created: 3, type: "model.updated", location: { directory: "/project" }, data: {} })
    await wait(() => setup.data.location.model.list()?.[0]?.name === "Claude Opus 4.6")
    expect(setup.data.location.provider.list()?.length).toBe(1)

    // Legitimately empty catalogs still clear after the 1s confirmation check.
    phase = "empty"
    setup.data.location.model.invalidate()
    await setup.data.location.model.sync()
    expect(setup.data.location.model.list()?.length).toBe(1)
    await wait(() => setup.data.location.model.list()?.length === 0, 2_500)
  } finally {
    setup.dispose()
  }
})
