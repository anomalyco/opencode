import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { waitForHighlightedFrame } from "./fixture/frame"

const session = {
  id: "ses_interrupt_rearm",
  title: "Interrupt rearm",
  projectID: "proj_test",
  agent: "build",
  model: { providerID: "fixture", id: "fixture" },
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const location = { directory, project: { id: "proj_test", directory: "/tmp/opencode", canonical: "/tmp/opencode" } }
const ask = { type: "user", id: "msg_ask", text: "First prompt", time: { created: 1 } }
const INTERRUPT = `POST /api/session/${session.id}/interrupt`

// An escape armed during one run belongs to that run: the next run must start unarmed, so its
// own first escape only arms again instead of interrupting at once.
test("an escape armed during one run does not interrupt the next run", async () => {
  // Drafts are stashed per tab for the whole process, so an earlier test file would prefill the composer.
  for (const id of [undefined, session.id]) takeDraft(id)
  const calls: string[] = []
  const prompts: string[] = []
  await using app = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { enabled: false } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === "/api/session/active") return json({ data: { [session.id]: { type: "running" } } })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: [ask], cursor: {} })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "fixture", name: "Fixture" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "fixture", providerID: "fixture", name: "Fixture", variants: [] }] })
      if (url.pathname === `/api/session/${session.id}/prompt` && request.method === "POST") {
        const body: { text: string } = await request.json()
        prompts.push(body.text)
        return json({
          data: { id: "msg_next", type: "user", delivery: "steer", time: { created: 3 }, payload: { text: body.text } },
        })
      }
      if (url.pathname === `/api/session/${session.id}/agent` && request.method === "POST")
        return new Response(null, { status: 204 })
      if (url.pathname === `/api/session/${session.id}/model` && request.method === "POST")
        return new Response(null, { status: 204 })
      const key = `${request.method} ${url.pathname}`
      if (key === INTERRUPT) {
        calls.push(key)
        return json({ interrupted: false })
      }
    },
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes(ask.text) && frame.includes("interrupt"))

  // One escape during the first run only arms the interrupt.
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => frame.includes("again to interrupt"))

  // The first run finishes on its own...
  app.events.emit({
    id: "evt_done_1",
    created: 2,
    type: "session.execution.succeeded",
    durable: { aggregateID: session.id, seq: 1, version: 1 },
    data: { sessionID: session.id },
  })
  await app.waitForFrame((frame) => !frame.includes("again to interrupt"))

  // ...and a new prompt starts the next run inside the five second arm window.
  app.mockInput.typeText("Second prompt")
  await app.waitForFrame((frame) => frame.includes("Second prompt"))
  app.mockInput.pressEnter()
  await app.waitForFrame(() => prompts.length === 1, { maxPasses: 120 })
  app.events.emit({
    id: "evt_start_2",
    created: 3,
    type: "session.execution.started",
    durable: { aggregateID: session.id, seq: 2, version: 1 },
    data: { sessionID: session.id },
  })
  await app.waitForFrame((frame) => frame.includes("esc interrupt") || frame.includes("again to interrupt"))

  // The new run starts unarmed, so one escape only arms it.
  expect(app.captureCharFrame()).not.toContain("again to interrupt")
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => frame.includes("again to interrupt"))
  expect(calls).toEqual([])

  // A second escape is what interrupts.
  app.mockInput.pressEscape()
  await app.waitForFrame(() => calls.length === 1)
  expect(calls).toEqual([INTERRUPT])
}, 30000)
