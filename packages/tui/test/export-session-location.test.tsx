import { expect, test } from "bun:test"
import { readdir } from "node:fs/promises"
import { InputRenderable, TextareaRenderable } from "@opentui/core"
import { createTestRenderer } from "@opentui/core/testing"
import { Effect, FileSystem } from "effect"
import { Global } from "@opencode/util/global"
import { createEventStream, createFetch, json } from "./fixture/tui-client"
import { tmpdir } from "./fixture/fixture"

test("Export session saves to the session's directory, not the launch directory", async () => {
  await using state = await tmpdir()
  await using project = await tmpdir()
  const setup = await createTestRenderer({ width: 100, height: 30, kittyKeyboard: true, targetFps: 60 })
  await setup.renderer.setupTerminal()
  setup.renderer.start()
  Object.defineProperty(setup.renderer, "capabilities", { get: () => null })
  const sessionID = "ses_export_location"
  const info = {
    id: sessionID,
    projectID: "proj_test",
    title: "Export fixture",
    location: { directory: project.path },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
  const events = createEventStream()
  const calls = createFetch((url) => {
    if (url.pathname === `/api/session/${sessionID}`) return json({ data: info })
    if (url.pathname === `/api/experimental/session/${sessionID}/export`) return json({ data: { info, messages: [] } })
    if (url.pathname === `/api/session/${sessionID}/message`) return json({ data: [], cursor: {} })
    if (url.pathname === `/api/session/${sessionID}/inbox` || url.pathname === `/api/session/${sessionID}/permission`)
      return json({ data: [] })
    return undefined
  }, events)
  const server = Bun.serve({ port: 0, idleTimeout: 0, fetch: (request) => calls.fetch(request) })
  const { run } = await import("../src/app")
  const ready = Promise.withResolvers<void>()
  const task = Effect.runPromise(
    run({
      app: { name: "test", version: "test", channel: "test" },
      server: { endpoint: { url: server.url.toString() } },
      config: {
        get: async () => ({ animations: false }),
        update: async () => ({}),
      },
      packages: { prepare: async () => ({ directory: "" }) },
      terminalHandoff: async () => ({ renderer: setup.renderer, mode: "dark", complete: ready.resolve }),
      args: { sessionID },
      log: () => {},
    }).pipe(Effect.provide(Global.layerWith({ state: state.path })), Effect.provide(FileSystem.layerNoop({}))),
  )
  try {
    await Promise.race([ready.promise, task])
    await setup.waitFor(() => setup.renderer.currentFocusedEditor instanceof TextareaRenderable)
    setup.mockInput.pressKey("p", { ctrl: true })
    await setup.waitFor(() => setup.renderer.currentFocusedEditor instanceof InputRenderable)
    await setup.mockInput.typeText("Export session transcript")
    await setup.waitForFrame((frame) => /Export session transcript\s+Session/.test(frame))
    setup.mockInput.pressEnter()
    await setup.waitForFrame((frame) => frame.includes("Export session"))
    setup.mockInput.pressEnter()
    await setup.waitForFrame((frame) => frame.includes("Session exported"))
    const files = await readdir(project.path)
    expect(files.filter((file) => file.startsWith("session-") && file.endsWith(".md"))).toHaveLength(1)
  } finally {
    setup.renderer.destroy()
    await task
    await server.stop()
  }
})
