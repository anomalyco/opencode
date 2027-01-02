import { expect, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { createAppFixture } from "./fixture/app"
import { waitForHighlightedFrame } from "./fixture/frame"
import { directory, json } from "./fixture/tui-client"

const session = {
  id: "ses_undo_history",
  title: "Undo history",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const user = (id: string): SessionMessageInfo => ({ type: "user", id, text: `prompt ${id}`, time: { created: 1 } })
const replies = (turn: string, count: number) =>
  Array.from(
    { length: count },
    (_, index): SessionMessageInfo => ({
      type: "assistant",
      id: `msg_${turn}_${index}`,
      agent: "build",
      model: { providerID: "fixture", id: "fixture" },
      finish: "stop",
      time: { created: 2, completed: 3 },
      content: [{ type: "text", text: `${turn} reply ${index}` }],
    }),
  )

/** Opens a session with only its newest 20 messages loaded, runs /undo, and reports what it did. */
async function undo(input: { messages: SessionMessageInfo[]; revert?: string }) {
  // Drafts are stashed per tab for the whole process, so an earlier test would prefill the composer.
  for (const id of [undefined, session.id]) takeDraft(id)
  const info = { ...session, ...(input.revert ? { revert: { messageID: input.revert } } : {}) }
  const staged: string[] = []
  await using app = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { enabled: false } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      const path = url.pathname.replace(`/api/session/${session.id}`, "")
      if (url.pathname === "/api/session") return json({ data: [info], cursor: {} })
      if (path === "") return json({ data: info })
      if (path === "/inbox" || path === "/permission") return json({ data: [] })
      if (path === "/message") {
        const end = Number(url.searchParams.get("cursor") ?? input.messages.length)
        const start = Math.max(0, end - 20)
        return json({
          data: input.messages.slice(start, end).toReversed(),
          cursor: start ? { next: String(start) } : {},
        })
      }
      if (path === "/interrupt") return json({ interrupted: true })
      if (url.pathname === `/api/experimental/session/${session.id}/wait`) return new Response(null, { status: 204 })
      if (path === "/revert/stage") {
        staged.push((await request.json()).messageID)
        return json({ data: info })
      }
      return undefined
    },
  })
  await app.ready
  await waitForHighlightedFrame(app, (frame) => frame.includes(input.revert ? "reverted" : "last reply"))
  await app.mockInput.typeText("/undo")
  app.mockInput.pressEnter()
  const nothing = () => app.captureCharFrame().includes("Nothing to undo")
  await app.waitForFrame(() => nothing() || !!app.renderer.currentFocusedEditor?.plainText.startsWith("prompt "), {
    maxPasses: 60,
  })
  return { staged, nothing: nothing(), text: app.renderer.currentFocusedEditor?.plainText }
}

test("undo loads older pages until it finds the last prompt", async () => {
  expect(
    await undo({ messages: [user("msg_old"), ...replies("old", 2), user("msg_last"), ...replies("last", 45)] }),
  ).toEqual({ staged: ["msg_last"], nothing: false, text: "prompt msg_last" })
})

test("undo goes back from a staged revert that is not loaded", async () => {
  expect(
    await undo({
      messages: [
        user("msg_a"),
        ...replies("a", 2),
        user("msg_b"),
        ...replies("b", 25),
        user("msg_c"),
        ...replies("last", 2),
      ],
      revert: "msg_b",
    }),
  ).toEqual({ staged: ["msg_a"], nothing: false, text: "prompt msg_a" })
})

test("undo reports nothing to undo once all history is loaded without a prompt", async () => {
  expect(await undo({ messages: replies("last", 45) })).toEqual({ staged: [], nothing: true, text: "" })
})
