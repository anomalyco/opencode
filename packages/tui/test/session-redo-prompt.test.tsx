import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { waitForHighlightedFrame } from "./fixture/frame"

const session = {
  id: "ses_redo_prompt",
  title: "Redo prompt",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const ask = { type: "user", id: "msg_alpha", text: "alpha", time: { created: 1 } }
const reply = {
  type: "assistant",
  id: "msg_reply",
  agent: "build",
  model: { providerID: "fixture", id: "fixture" },
  finish: "stop",
  time: { created: 2, completed: 3 },
  content: [{ type: "text", text: "Answered" }],
}

const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
const durable = (seq: number) => ({ aggregateID: session.id, seq, version: 1 as const })

const INTERRUPT = `POST /api/session/${session.id}/interrupt`
const WAIT = `POST /api/experimental/session/${session.id}/wait`
const STAGE = `POST /api/session/${session.id}/revert/stage`
const CLEAR = `DELETE /api/session/${session.id}/revert`
const PROMPT = `/api/session/${session.id}/prompt`

/** Runs /undo, optionally types before or after the redo, then submits and returns the prompt body. */
async function redo(input: { beforeRedo?: string; afterRedo?: string }) {
  // Drafts are stashed per tab for the whole process, so an earlier test or test file would prefill the composer.
  for (const id of [undefined, session.id]) takeDraft(id)
  const calls: string[] = []
  const prompted = Promise.withResolvers<string>()
  await using app = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { enabled: false } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === "/api/session/active") return json({ data: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission`) return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "fixture", name: "Fixture" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "fixture", providerID: "fixture", name: "Fixture Model", variants: [] }] })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: [reply, ask], cursor: {} })
      if (url.pathname === PROMPT) {
        const body = await request.json()
        prompted.resolve(body.text)
        return json({
          data: {
            id: body.id,
            sessionID: session.id,
            type: "user",
            time: { created: 4 },
            payload: { text: body.text },
          },
        })
      }
      const key = `${request.method} ${url.pathname}`
      if (key === INTERRUPT) {
        calls.push(key)
        return json({ interrupted: true })
      }
      if (key === WAIT || key === CLEAR) {
        calls.push(key)
        return new Response(null, { status: 204 })
      }
      if (key === STAGE) {
        calls.push(key)
        return json({ data: session })
      }
      if (key === `POST /api/session/${session.id}/agent`) return new Response(null, { status: 204 })
      if (key === `POST /api/session/${session.id}/model`) return new Response(null, { status: 204 })
      return undefined
    },
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes(ask.text) && frame.includes("Answered"))

  // /undo rewinds the message and puts its text back in the composer.
  await app.mockInput.typeText("/undo")
  app.mockInput.pressEnter()
  await app.waitForFrame(() => app.renderer.currentFocusedEditor?.plainText === "alpha")
  app.events.emit({
    id: "evt_staged",
    created: 0,
    type: "session.revert.staged",
    durable: durable(1),
    location: { directory },
    data: { sessionID: session.id, revert: { messageID: ask.id } },
  })
  await app.waitForFrame((frame) => frame.includes("1 message reverted"))

  if (input.beforeRedo) await app.mockInput.typeText(input.beforeRedo)

  // The redo shortcut, rather than /redo, since the composer already holds alpha and a slash there is plain text.
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("r")
  await app.waitForFrame(() => calls.includes(CLEAR))
  app.events.emit({
    id: "evt_cleared",
    created: 0,
    type: "session.revert.cleared",
    durable: durable(2),
    location: { directory },
    data: { sessionID: session.id },
  })
  await app.waitForFrame((frame) => !frame.includes("1 message reverted"))

  if (input.afterRedo) await app.mockInput.typeText(input.afterRedo)
  app.mockInput.pressEnter()
  return await prompted.promise
}

test("redo clears the prompt an undo put back, so the next submit sends only what was typed", async () => {
  expect(await redo({ afterRedo: "bravo" })).toBe("bravo")
}, 20000)

test("redo keeps text typed after the undo", async () => {
  expect(await redo({ beforeRedo: "bravo" })).toBe("bravo")
}, 20000)
