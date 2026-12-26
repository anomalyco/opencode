/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import type { ModelInfo, SessionInfo } from "@opencode/client"
import { afterAll, expect, test } from "bun:test"
import { onMount } from "solid-js"
import { ConfigProvider } from "../../src/config"
import { ClientProvider } from "../../src/context/client"
import { DataProvider, useData } from "../../src/context/data"
import { Keymap } from "../../src/context/keymap"
import { LocationProvider } from "../../src/context/location"
import { RouteProvider } from "../../src/context/route"
import { StorageProvider } from "../../src/context/storage"
import { ThemeProvider } from "../../src/context/theme"
import { Composer } from "../../src/routes/session/composer"
import { DialogProvider } from "../../src/ui/dialog"
import { ToastProvider } from "../../src/ui/toast"
import { tmpdir } from "../fixture/fixture"
import { createApi, createEventStream, createFetch, directory, json } from "../fixture/tui-client"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"
import { until } from "../fixture/turn"

const state = await tmpdir()
afterAll(() => state[Symbol.asyncDispose]())

const model: ModelInfo = {
  id: "model",
  modelID: "model",
  providerID: "provider",
  name: "Model",
  capabilities: { input: ["text"], output: ["text"], tools: true },
  cost: [],
  limit: { context: 10_000, output: 1_000 },
  status: "active",
  enabled: true,
  variants: [],
  time: { released: 0 },
}

function assistant(id: string, tokens: number) {
  return {
    id,
    type: "assistant",
    agent: "build",
    model: { providerID: "provider", id: "model" },
    tokens: { input: tokens, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    content: [],
    time: { created: 0, completed: 1 },
  }
}

function session(id: string, title: string, parentID?: string, cost = 0, revert?: string): SessionInfo {
  return {
    id,
    projectID: "proj_test",
    title,
    agent: "build",
    model: { providerID: "provider", id: "model" },
    location: { directory },
    cost,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
    ...(parentID ? { parentID } : {}),
    ...(revert ? { revert: { messageID: revert } } : {}),
  }
}

type ChildInput = {
  id: string
  title: string
  parentID?: string
  cost?: number
  tokens?: SessionInfo["tokens"]
  messages?: unknown[]
  models?: ModelInfo[]
  failMessages?: boolean
  revert?: string
  running?: boolean
}

async function renderSubagents(
  input: {
    children?: ChildInput[]
    models?: ModelInfo[]
    open?: boolean
    connect?: boolean
  } = {},
) {
  const events = createEventStream()
  const messageRequests: string[] = []
  const children = input.children ?? [{ id: "child", title: "Child", parentID: "parent", running: true }]
  const sessions = new Map<string, SessionInfo>([
    ["parent", session("parent", "Parent")],
    ...children.map(
      (child) =>
        [
          child.id,
          {
            ...session(child.id, child.title, child.parentID, child.cost ?? 0, child.revert),
            ...(child.tokens ? { tokens: child.tokens } : {}),
          },
        ] as const,
    ),
  ])
  const active = Object.fromEntries(
    children.flatMap((child) => (child.running === false ? [] : [[child.id, { type: "running" as const }]])),
  )
  const ready = Promise.withResolvers<void>()
  const calls = createFetch(async (url) => {
    if (url.pathname === "/api/event" && input.connect === false)
      return new Response(new ReadableStream({ start() {} }), { headers: { "content-type": "text/event-stream" } })
    if (url.pathname === "/api/session/active") return json({ data: active })
    const sessionID = url.pathname.match(/^\/api\/session\/([^/]+)$/)?.[1]
    if (sessionID && sessions.has(sessionID)) return json({ data: sessions.get(sessionID) })
    const messageID = url.pathname.match(/^\/api\/session\/([^/]+)\/message$/)?.[1]
    if (messageID) {
      messageRequests.push(messageID)
      const child = children.find((item) => item.id === messageID)
      if (child?.failMessages) return json({ message: "message read failed" }, { status: 500 })
      return json({ data: (child?.messages ?? []).toReversed(), cursor: {} })
    }
    if (url.pathname === "/api/model")
      return json({
        location: { directory, project: { id: "proj_test", directory } },
        data: input.models ?? [model],
      })
  }, events)

  function Content() {
    const data = useData()
    onMount(() => {
      void (async () => {
        for (const id of ["parent", ...children.map((child) => child.id)]) {
          if (data.session.get(id)) continue
          await data.session.sync(id).catch(() => undefined)
        }
        await data.location.model.sync({ directory })
        ready.resolve()
      })().catch(ready.reject)
    })
    return <Composer sessionID="parent" open={input.open ?? true} defaultTab="subagents" />
  }

  const app = await testRender(
    () => (
      <TestTuiContexts directory={directory} paths={{ state: state.path }}>
        <StorageProvider>
          <ConfigProvider config={createTuiResolvedConfig()}>
            <Keymap.Provider>
              <ClientProvider api={createApi(calls.fetch)}>
                <DataProvider directory={process.cwd()}>
                  <LocationProvider>
                    <RouteProvider initialRoute={{ type: "session", sessionID: "parent" }}>
                      <ThemeProvider mode="dark" source={{ discover: async () => ({}) }}>
                        <ToastProvider>
                          <DialogProvider>
                            <Content />
                          </DialogProvider>
                        </ToastProvider>
                      </ThemeProvider>
                    </RouteProvider>
                  </LocationProvider>
                </DataProvider>
              </ClientProvider>
            </Keymap.Provider>
          </ConfigProvider>
        </StorageProvider>
      </TestTuiContexts>
    ),
    { width: 120, height: 20, kittyKeyboard: true },
  )
  await ready.promise
  await app.renderOnce()
  return { app, messageRequests, events }
}

test("subagent rows show context usage, total tokens, cost, and Running in order", async () => {
  const composer = await renderSubagents({
    children: [
      {
        id: "child",
        title: "Child",
        parentID: "parent",
        cost: 0.45,
        tokens: { input: 3_000, output: 200, reasoning: 100, cache: { read: 1_000, write: 500 } },
        messages: [assistant("msg_assistant", 1_200)],
        running: true,
      },
    ],
  })
  try {
    await until(async () => {
      await composer.app.renderOnce()
      return composer.app.captureCharFrame().includes("1.2K (12%) · 4.8K total · $0.45 · Running")
    })
    expect(composer.messageRequests).toContain("child")
    expect(composer.app.captureCharFrame()).toContain("Build: Child")
  } finally {
    composer.app.renderer.destroy()
  }
})

test("subagent rows omit the percentage when the model is unknown and cost when zero", async () => {
  const composer = await renderSubagents({
    children: [
      {
        id: "child",
        title: "Child",
        parentID: "parent",
        messages: [assistant("msg_assistant", 1_200)],
        running: true,
      },
    ],
    models: [],
  })
  try {
    await until(async () => {
      await composer.app.renderOnce()
      return composer.app.captureCharFrame().includes("1.2K · Running")
    })
    const frame = composer.app.captureCharFrame()
    expect(frame).not.toContain("(12%)")
    expect(frame).not.toContain("total")
    expect(frame).not.toContain("$")
  } finally {
    composer.app.renderer.destroy()
  }
})

test("subagent rows show total tokens and cost when no context usage is available", async () => {
  const composer = await renderSubagents({
    children: [
      {
        id: "child",
        title: "Child",
        parentID: "parent",
        cost: 0.45,
        tokens: { input: 1_200, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        running: true,
      },
    ],
  })
  try {
    await until(async () => {
      await composer.app.renderOnce()
      return composer.app.captureCharFrame().includes("1.2K total · $0.45 · Running")
    })
    expect(composer.app.captureCharFrame()).not.toContain("(12%)")
  } finally {
    composer.app.renderer.destroy()
  }
})

test("subagent rows use usage before the revert boundary and idle rows omit Running", async () => {
  const composer = await renderSubagents({
    children: [
      {
        id: "child",
        title: "Child",
        parentID: "parent",
        cost: 0.2,
        revert: "msg_boundary",
        messages: [
          assistant("msg_before", 2_400),
          { id: "msg_boundary", type: "user", text: "Boundary", time: { created: 1 } },
          assistant("msg_after", 9_600),
        ],
        running: false,
      },
    ],
  })
  try {
    composer.app.mockInput.pressKey("a", { ctrl: true })
    await until(async () => {
      await composer.app.renderOnce()
      return composer.app.captureCharFrame().includes("2.4K (24%) · $0.20")
    })
    const frame = composer.app.captureCharFrame()
    expect(frame).not.toContain("9.6K")
    expect(frame).not.toContain("Running")
  } finally {
    composer.app.renderer.destroy()
  }
})

test("a closed composer does not read subagent messages", async () => {
  const composer = await renderSubagents({
    children: [
      {
        id: "child",
        title: "Child",
        parentID: "parent",
        messages: [assistant("msg_assistant", 1_200)],
        running: true,
      },
    ],
    open: false,
  })
  try {
    await composer.app.renderOnce()
    expect(composer.messageRequests).toEqual([])
  } finally {
    composer.app.renderer.destroy()
  }
})

test("a connecting client does not read subagent messages", async () => {
  const composer = await renderSubagents({
    children: [
      {
        id: "child",
        title: "Child",
        parentID: "parent",
        messages: [assistant("msg_assistant", 1_200)],
        running: true,
      },
    ],
    connect: false,
  })
  try {
    await composer.app.renderOnce()
    expect(composer.messageRequests).toEqual([])
  } finally {
    composer.app.renderer.destroy()
  }
})

test("a failed child message read does not stop another subagent row from syncing", async () => {
  const composer = await renderSubagents({
    children: [
      { id: "child-fail", title: "Failing", parentID: "parent", cost: 0.2, failMessages: true, running: true },
      {
        id: "child-ok",
        title: "Working",
        parentID: "parent",
        cost: 0.1,
        messages: [assistant("msg_assistant", 1_200)],
        running: true,
      },
    ],
  })
  try {
    await until(async () => {
      await composer.app.renderOnce()
      const frame = composer.app.captureCharFrame()
      return (
        frame.includes("Failing") &&
        frame.includes("$0.20 · Running") &&
        frame.includes("Working") &&
        frame.includes("1.2K (12%) · $0.10 · Running")
      )
    })
    expect(composer.messageRequests).toEqual(["child-fail", "child-ok"])
  } finally {
    composer.app.renderer.destroy()
  }
})
