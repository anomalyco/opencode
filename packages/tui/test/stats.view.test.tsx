import { expect, test } from "bun:test"
import { createTestRenderer } from "@opentui/core/testing"
import { Global } from "@opencode/util/global"
import { Effect, FileSystem } from "effect"
import { createEventStream, createFetch, json } from "./fixture/tui-client"
import { tmpdir } from "./fixture/fixture"
import { takeDraft } from "../src/component/prompt/draft-stash"

test("Home previews yearly activity and stats returns after errors or success", async () => {
  // Other app tests can leave a home draft in the process-wide stash.
  takeDraft(undefined)
  await using state = await tmpdir()
  const setup = await createTestRenderer({ width: 100, height: 34, kittyKeyboard: true, targetFps: 60 })
  await setup.renderer.setupTerminal()
  setup.renderer.start()
  const requests: URL[] = []
  const calls = createFetch((url) => {
    if (url.pathname !== "/api/experimental/session/stats") return undefined
    requests.push(url)
    if (requests.length === 2) return json({ message: "offline" }, { status: 503 })
    return json({
      data: {
        range: { from: new Date(new Date().getFullYear(), 0, 1).getTime(), to: Date.now() },
        sessions: 123,
        subagents: 0,
        prompts: 1,
        steps: 1,
        tokens: { input: 10, output: 5, reasoning: 2, cache: { read: 20, write: 0 } },
        cost: 0,
        tools: { mode: "none" },
        activeDays: 1,
        streak: 1,
        activity: [{ date: `${new Date().getFullYear()}-01-01`, steps: 1 }],
        models: [
          {
            model: { providerID: "anthropic", id: "claude-sonnet" },
            steps: 1,
            tokens: { input: 10, output: 5, reasoning: 2, cache: { read: 20, write: 0 } },
            cost: 0,
          },
        ],
      },
    })
  }, createEventStream())
  const server = Bun.serve({ port: 0, idleTimeout: 0, fetch: (request) => calls.fetch(request) })
  const { run } = await import("../src/app")
  const ready = Promise.withResolvers<void>()
  const task = Effect.runPromise(
    run({
      app: { name: "test", version: "test", channel: "test" },
      server: { endpoint: { url: server.url.toString() } },
      config: {
        get: async () => ({
          animations: false,
          tabs: { mode: "off" },
          experimental: { home_activity: true },
        }),
        update: async () => ({}),
      },
      packages: { prepare: async () => ({ directory: "" }) },
      terminalHandoff: async () => ({ renderer: setup.renderer, mode: "dark", complete: ready.resolve }),
      args: {},
      log: () => {},
    }).pipe(Effect.provide(Global.layerWith({ state: state.path })), Effect.provide(FileSystem.layerNoop({}))),
  )
  try {
    await Promise.race([ready.promise, task])
    await setup.waitForFrame(
      (frame) => frame.includes("commands") && frame.includes("tokens in") && frame.includes("Tokens by model"),
    )
    await setup.mockInput.typeText("/stats")
    await setup.waitForFrame((frame) => frame.includes("Usage statistics"))
    setup.mockInput.pressKey("RETURN")
    await setup.waitForFrame((frame) => frame.includes("Could not load stats"))
    setup.mockInput.pressKey("ESCAPE")
    await setup.waitForFrame((frame) => frame.includes("commands") && !frame.includes("Could not load stats"))
    await setup.mockInput.typeText("/stats")
    await setup.waitForFrame((frame) => frame.includes("Usage statistics"))
    setup.mockInput.pressKey("RETURN")
    await setup.waitForFrame((frame) => frame.includes("TOKENS") && frame.includes("123"))
    expect(requests[3].searchParams.get("tools")).toBe("none")
    expect(Number(requests[3].searchParams.get("from"))).toBe(new Date(new Date().getFullYear(), 0, 1).getTime())
    expect(requests[3].searchParams.has("to")).toBe(false)
    expect(setup.captureCharFrame()).toContain("Tokens by model")
    expect(setup.captureCharFrame()).toContain("anthropic / claude-sonnet")
    expect(setup.captureCharFrame()).not.toContain("all time")
    expect(setup.captureCharFrame()).not.toContain("All projects")
    expect(setup.captureCharFrame()).not.toContain("show this year")
    expect(setup.captureCharFrame()).not.toContain("esc")
    expect(
      setup
        .captureCharFrame()
        .split("\n")
        .find((line) => line.includes("opencode / stats")),
    ).not.toContain("tab")
    setup.mockInput.pressKey("RETURN")
    setup.mockInput.pressKey("SPACE")
    await setup.mockInput.typeText("rhp")
    setup.mockInput.pressKey("TAB")
    setup.mockInput.pressKey("RIGHT")
    await setup.waitForVisualIdle()
    expect(requests).toHaveLength(4)
    expect(setup.captureCharFrame()).toContain("TOKENS")
    expect(setup.captureCharFrame()).not.toContain("headline")
    setup.mockInput.pressKey("ESCAPE")
    await setup.waitForFrame((frame) => frame.includes("commands") && !frame.includes("opencode / stats"))
  } finally {
    if (!setup.renderer.isDestroyed) setup.renderer.destroy()
    await task.finally(() => server.stop(true))
  }
})
