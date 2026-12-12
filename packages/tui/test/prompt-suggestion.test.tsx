import { expect, test } from "bun:test"
import { createTestRenderer } from "@opentui/core/testing"
import { Effect, FileSystem } from "effect"
import { Global } from "@opencode/util/global"
import { createEventStream, createFetch, directory, json } from "./fixture/tui-client"
import { tmpdir } from "./fixture/fixture"

async function mountPromptSuggestion(width = 100) {
  const state = await tmpdir()
  const setup = await createTestRenderer({ width, height: 30, kittyKeyboard: true })
  await setup.renderer.setupTerminal()
  setup.renderer.start()
  const ready = Promise.withResolvers<void>()
  const sent: string[] = []
  const events = createEventStream()
  const sessionID = `ses_prompt_suggestion_${crypto.randomUUID()}`
  const location = { directory, project: { id: "project", directory, canonical: directory } }
  const calls = createFetch(async (url, request) => {
    if (url.pathname === `/api/session/${sessionID}`)
      return json({
        data: {
          id: sessionID,
          projectID: "project",
          title: "Suggestion fixture",
          agent: "build",
          model: { providerID: "demo", id: "model" },
          location: { directory },
          cost: 0,
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          time: { created: 0, updated: 0 },
        },
      })
    if (url.pathname === `/api/session/${sessionID}/message`) return json({ data: [], cursor: {} })
    if (url.pathname === `/api/session/${sessionID}/inbox` || url.pathname === `/api/session/${sessionID}/permission`)
      return json({ data: [] })
    if (url.pathname === "/api/agent")
      return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
    if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
    if (url.pathname === "/api/model")
      return json({ location, data: [{ id: "model", providerID: "demo", name: "Demo Model", variants: [] }] })
    if (url.pathname === `/api/session/${sessionID}/prompt`) {
      const body = (await request.json()) as { text?: string }
      if (body.text) sent.push(body.text)
      return json({ data: { accepted: true, messageID: `msg_${sent.length}` } })
    }
    return undefined
  }, events)
  const server = Bun.serve({ port: 0, fetch: (request) => calls.fetch(request) })
  const { run } = await import("../src/app")
  const task = Effect.runPromise(
    run({
      app: { name: "test", version: "test", channel: "test" },
      server: { endpoint: { url: server.url.toString() } },
      config: { get: async () => ({ animations: false }), update: async () => ({}) },
      packages: { prepare: async () => ({ directory: "" }) },
      terminalHandoff: async () => ({ renderer: setup.renderer, mode: "dark", complete: ready.resolve }),
      args: { sessionID },
      log: () => {},
    }).pipe(Effect.provide(Global.layerWith({ state: state.path })), Effect.provide(FileSystem.layerNoop({}))),
  )
  await ready.promise
  await setup.waitForFrame((frame) => frame.includes("Demo Model"))
  return {
    setup,
    events,
    sessionID,
    sent,
    async [Symbol.asyncDispose]() {
      setup.renderer.destroy()
      await task
      await server.stop()
      await state[Symbol.asyncDispose]()
    },
  }
}

test("Tab inserts suggestion into the draft without submitting, and Escape dismisses", async () => {
  await using fixture = await mountPromptSuggestion(100)
  fixture.events.emit({
    id: "evt_suggest_1",
    created: 1,
    type: "session.prompt.suggested",
    data: { sessionID: fixture.sessionID, text: "Run the regression tests" },
  })
  const shown = await fixture.setup.waitForFrame(
    (frame) => frame.includes("Run the regression tests") && frame.includes("tab accept"),
  )
  expect(shown).toContain("enter send")

  fixture.setup.mockInput.pressEscape()
  await fixture.setup.waitForFrame((frame) => !frame.includes("Run the regression tests"))
  expect(fixture.sent).toEqual([])

  fixture.events.emit({
    id: "evt_suggest_2",
    created: 2,
    type: "session.prompt.suggested",
    data: { sessionID: fixture.sessionID, text: "Add unit tests" },
  })
  await fixture.setup.waitForFrame((frame) => frame.includes("Add unit tests"))

  fixture.setup.mockInput.pressTab()
  const accepted = await fixture.setup.waitForFrame(
    (frame) => frame.includes("Add unit tests") && !frame.includes("tab accept"),
  )
  expect(accepted).toContain("Add unit tests")
  expect(fixture.sent).toEqual([])
})

test("Enter on an empty prompt with a suggestion submits it directly", async () => {
  await using fixture = await mountPromptSuggestion(100)
  fixture.events.emit({
    id: "evt_suggest_3",
    created: 3,
    type: "session.prompt.suggested",
    data: { sessionID: fixture.sessionID, text: "Apply the fix" },
  })
  await fixture.setup.waitForFrame((frame) => frame.includes("Apply the fix"))

  fixture.setup.mockInput.pressEnter()
  await fixture.setup.waitForFrame((frame) => !frame.includes("tab accept"))
  expect(fixture.sent).toEqual(["Apply the fix"])
})

test("clears stale suggestions when execution starts and wraps cleanly in narrow terminals", async () => {
  await using fixture = await mountPromptSuggestion(44)
  fixture.events.emit({
    id: "evt_suggest_4",
    created: 4,
    type: "session.prompt.suggested",
    data: { sessionID: fixture.sessionID, text: "Update the docs and add regression tests for the new parser" },
  })
  const frame = await fixture.setup.waitForFrame((f) => f.includes("Update the docs") && f.includes("tab accept"))
  expect(frame).toContain("tab accept")
  expect(frame).not.toContain("enter send")
  expect(frame).toContain("new parser")

  fixture.events.emit({
    id: "evt_exec_started",
    created: 5,
    type: "session.execution.started",
    durable: { aggregateID: fixture.sessionID, seq: 1, version: 1 },
    data: { sessionID: fixture.sessionID },
  })
  await fixture.setup.waitForFrame((f) => !f.includes("Update the docs") && !f.includes("tab accept"))
})

test("typing or entering shell mode overrides the suggestion and submits typed text instead", async () => {
  await using fixture = await mountPromptSuggestion(100)
  fixture.events.emit({
    id: "evt_suggest_5",
    created: 6,
    type: "session.prompt.suggested",
    data: { sessionID: fixture.sessionID, text: "Run the tests" },
  })
  await fixture.setup.waitForFrame((f) => f.includes("Run the tests") && f.includes("tab accept"))

  await fixture.setup.mockInput.typeText("!")
  await fixture.setup.waitForFrame((f) => !f.includes("Run the tests") && !f.includes("tab accept"))
  fixture.setup.mockInput.pressEscape()
  await fixture.setup.waitForFrame((f) => f.includes("Run the tests") && f.includes("tab accept"))

  await fixture.setup.mockInput.typeText("Write docs instead")
  await fixture.setup.waitForFrame((f) => f.includes("Write docs instead") && !f.includes("tab accept"))
  fixture.setup.mockInput.pressEnter()
  await fixture.setup.waitForFrame(() => fixture.sent.includes("Write docs instead"))
  expect(fixture.sent).toEqual(["Write docs instead"])
})
