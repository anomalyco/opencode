import { test } from "bun:test"
import { InputRenderable } from "@opentui/core"
import type { SessionMessageInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { waitForHighlightedFrame } from "./fixture/frame"
import { directory, json } from "./fixture/tui-client"

const id = "ses_compaction_fold"
const time = { created: 1, updated: 1 }
const prompts = (name: string, count: number) =>
  Array.from({ length: count }, (_, index) => ({
    type: "user",
    id: name + index,
    text: `Prompt ${name}${index}`,
    time,
  }))
const compaction = (name: string, status = "completed") => ({
  type: "compaction",
  id: name,
  status,
  reason: "auto",
  summary: Array.from({ length: 40 }, (_, index) => `- ${name} step ${index}`).join("\n"),
  time,
})

const open = (messages: object[], verbosity: "medium" | "high") =>
  createAppFixture({
    width: 80,
    height: 30,
    args: { sessionID: id },
    config: {
      animations: false,
      session: { verbosity },
      tabs: { enabled: true },
      experimental: { compaction_fold: true, "session-find": true },
    },
    fetch: (url) => {
      const tokens = { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } }
      const session = { id, projectID: "project", title: "Folds", location: { directory }, cost: 0, tokens, time }
      if (url.pathname === `/api/session/${id}`) return json({ data: session })
      if (url.pathname === `/api/session/${id}/message`)
        return json({ data: messages.toReversed() as SessionMessageInfo[], cursor: {} })
      if (url.pathname === `/api/session/${id}/inbox`) return json({ data: [] })
      return undefined
    },
  })
type App = Awaited<ReturnType<typeof open>>

// Below the tab strip.
const top = 1
const rowOf = (frame: string, text: string) => frame.split("\n").findIndex((line) => line.includes(text))

async function command(app: App, title: string) {
  app.mockInput.pressKey("p", { ctrl: true })
  await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)
  await app.mockInput.typeText(title)
  await app.waitForFrame((frame) => frame.split(title).length === 3)
  app.mockInput.pressEnter()
}

async function find(app: App, query: string) {
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("f")
  await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)
  await app.mockInput.pasteBracketedText(query)
  await waitForHighlightedFrame(app, (frame) => frame.includes("Find · 1 of 1") && frame.split(query).length === 3)
}

/** Its match stays on screen. */
async function closeFind(app: App, query: string) {
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => !frame.includes("Find ·") && frame.includes(query))
}

test("a summary opens and closes in place, and the last one opens from its start", async () => {
  await using app = await open(
    [...prompts("a", 8), compaction("first"), ...prompts("b", 2), compaction("last")],
    "medium",
  )
  const row = rowOf(await app.waitForFrame((frame) => frame.split("+ Compaction").length === 3), "+ Compaction")
  for (const sign of ["−", "+"]) {
    // Without this, a second click on the same cell within 500ms selects a word.
    app.renderer.clearSelection()
    await app.mockMouse.click(40, row)
    await app.waitForFrame(
      (frame) => rowOf(frame, `${sign} Compaction`) === row && frame.includes("Jump to latest") === (sign === "−"),
    )
  }
  // Find ends at a match without moving a reader at the bottom.
  await find(app, "b1")
  await closeFind(app, "b1")
  await command(app, "Toggle compaction summary")
  await waitForHighlightedFrame(app, (frame) => rowOf(frame, "− Compaction") === top && frame.includes("last step 0"))
})

test("a summary that folds around its reader leaves them on its line", async () => {
  await using app = await open([compaction("long"), ...prompts("b", 12), compaction("live", "running")], "high")
  const line = () => app.waitForFrame((frame) => rowOf(frame, "+ Compaction") === top)
  const step = "long step 30"
  await waitForHighlightedFrame(app, (frame) => frame.includes("live step 39"))

  // High shows it anyway, so closing Find leaves nothing that keeps it open at Low.
  await find(app, step)
  await closeFind(app, step)
  await command(app, "Verbosity: High")
  await line()

  // Find opens it, but does not survive a tab switch. The scroll position is saved a tick after the scroll.
  await find(app, step)
  await app.waitForVisualIdle({ quietFrames: 2 })
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("n")
  await app.waitForFrame((frame) => !frame.includes("long step"))
  app.mockInput.pressKey("1", { ctrl: true })
  await line()

  await find(app, step)
  await closeFind(app, step)
  await command(app, "Toggle compaction summary")
  await line()

  // A running one never folds. With the composer focused End moves its cursor, so the jump uses the session.last default.
  app.mockInput.pressKey("G", { ctrl: true, meta: true })
  await waitForHighlightedFrame(app, (frame) => frame.includes("live step 39"))
})
