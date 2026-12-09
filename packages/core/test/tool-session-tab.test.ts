import fs from "fs/promises"
import path from "path"
import { expect } from "bun:test"
import { Location } from "@opencode/core/location"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { Tool } from "@opencode/core/tool"
import { SessionTabTools } from "@opencode/core/tool/plugin/session-tab"
import { Model } from "@opencode/schema/model"
import { SessionTab } from "@opencode/schema/session-tab"
import { Effect, Fiber, Stream } from "effect"
import { TestClock } from "effect/testing"
import { testEffect } from "./lib/effect"
import { executeTool, toolIdentity } from "./lib/tool"
import { PluginTestLayer } from "./plugin/fixture"

const it = testEffect(PluginTestLayer)

type Answer = "open" | "fail" | "ignore"

/** The tab plugin with one client that answers every request as `answer` says, recording what it was asked. */
const setup = Effect.fnUntraced(function* (answer: Answer = "open") {
  const plugins = yield* Plugin.Service
  const sessions = yield* Session.Service
  const location = yield* Location.Service
  const host = yield* PluginHost.make(plugins, "test")
  yield* SessionTabTools.Plugin.effect(host)
  const rpc = host.rpc(SessionTab.Definition)
  const opens: { sessionID: string; focus: boolean }[] = []
  const closes: string[] = []
  yield* rpc.events.subscribe("open").pipe(
    Stream.runForEach((event) =>
      Effect.gen(function* () {
        opens.push({ sessionID: event.data.sessionID, focus: event.data.focus })
        if (answer === "open") yield* rpc.opened({ requestID: event.data.requestID })
        if (answer === "fail") yield* rpc.opened({ requestID: event.data.requestID, error: "No room for tabs." })
      }),
    ),
    Effect.forkScoped,
  )
  yield* rpc.events.subscribe("close").pipe(
    Stream.runForEach((event) =>
      Effect.gen(function* () {
        closes.push(event.data.sessionID)
        if (answer === "open") yield* rpc.closed({ requestID: event.data.requestID })
      }),
    ),
    Effect.forkScoped,
  )
  // Let the subscriptions start before anything emits.
  yield* Effect.yieldNow
  const model = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("alpha") })
  const caller = yield* sessions.create({ location: Location.Ref.make({ directory: location.directory }), model })
  const registry = yield* Tool.Service
  const call = (name: string, input: Record<string, unknown>) =>
    executeTool(registry, {
      sessionID: caller.id,
      ...toolIdentity,
      call: {
        type: "tool-call",
        id: `call-${name}-${JSON.stringify(input)}`,
        name: "execute",
        input: { code: `return await tools.opencode.${name}(${JSON.stringify(input)})` },
      },
    }).pipe(Effect.map((result) => (result.content?.[0]?.type === "text" ? result.content[0].text : "")))
  const run = (name: string, input: Record<string, unknown>) => call(name, input).pipe(Effect.map(JSON.parse))
  return { caller, sessions, location, opens, closes, call, run }
})

it.effect("opens a tab in the background, or focused, once a client confirms", () =>
  Effect.gen(function* () {
    const state = yield* setup()
    const other = yield* state.sessions.create({ location: Location.Ref.make({ directory: state.location.directory }) })
    expect(yield* state.run("tab.open", { sessionID: other.id })).toEqual({
      sessionID: other.id,
      opened: true,
      focused: false,
    })
    expect(yield* state.run("tab.open", { sessionID: other.id, focus: true })).toMatchObject({ focused: true })
    expect(state.opens).toEqual([
      { sessionID: other.id, focus: false },
      { sessionID: other.id, focus: true },
    ])
  }),
)

it.effect("rejects an unknown session before asking any client", () =>
  Effect.gen(function* () {
    const state = yield* setup()
    expect(yield* state.call("tab.open", { sessionID: "ses_missing" })).toStartWith(
      "Error: Unable to open a tab for ses_missing",
    )
    expect(state.opens).toEqual([])
  }),
)

for (const [answer, message] of [
  ["fail", "No room for tabs."],
  ["ignore", "No desktop window or TUI confirmed the tab."],
] as const)
  it.effect(`reports "${message}" when clients ${answer === "fail" ? "fail" : "don't answer"}`, () =>
    Effect.gen(function* () {
      const state = yield* setup(answer)
      const fiber = yield* state.call("tab.open", { sessionID: state.caller.id }).pipe(Effect.forkScoped)
      yield* Effect.yieldNow
      yield* TestClock.adjust(SessionTabTools.ACK_TIMEOUT)
      expect(yield* Fiber.join(fiber)).toContain(message)
    }),
  )

it.effect("closes the current session's tab by default", () =>
  Effect.gen(function* () {
    const state = yield* setup()
    expect(yield* state.run("tab.close", {})).toEqual({ sessionID: state.caller.id, closed: true })
    expect(state.closes).toEqual([state.caller.id])
  }),
)

it.effect("creates a session with the caller's model and opens its tab in the background", () =>
  Effect.gen(function* () {
    const state = yield* setup("ignore")
    const created = yield* state.run("session.create", { title: "Investigate login" })
    expect(created).toEqual({ sessionID: expect.stringMatching(/^ses/), directory: state.location.directory })
    const session = yield* state.sessions.get(created.sessionID)
    expect(session).toMatchObject({ title: "Investigate login", model: state.caller.model })
    // No client answered, and creation did not wait for one.
    expect(state.opens).toEqual([{ sessionID: created.sessionID, focus: false }])
  }),
)

it.effect("creates a session with a focused tab, or none, and parses a requested model", () =>
  Effect.gen(function* () {
    const state = yield* setup()
    const focused = yield* state.run("session.create", { tab: "focus", model: "other/beta#fast" })
    expect((yield* state.sessions.get(focused.sessionID)).model).toEqual(Model.Ref.parse("other/beta#fast"))
    yield* state.run("session.create", { tab: "none" })
    expect(state.opens).toEqual([{ sessionID: focused.sessionID, focus: true }])
    expect(yield* state.call("session.create", { model: "beta" })).toContain("Invalid model reference: beta")
  }),
)

it.effect("creates a session in a relative directory, and refuses one that does not exist", () =>
  Effect.gen(function* () {
    const state = yield* setup()
    const directory = path.join(state.location.directory, "packages", "app")
    yield* Effect.promise(() => fs.mkdir(directory, { recursive: true }))
    expect(yield* state.run("session.create", { directory: "packages/app", tab: "none" })).toMatchObject({ directory })
    expect(yield* state.call("session.create", { directory: "missing", tab: "none" })).toStartWith(
      "Error: Directory does not exist:",
    )
  }),
)
