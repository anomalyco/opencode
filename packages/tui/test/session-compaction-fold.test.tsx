import { expect, test } from "bun:test"
import { InputRenderable } from "@opentui/core"
import type { SessionMessageInfo } from "@opencode/client"
import type { Config } from "../src/config"
import { createAppFixture } from "./fixture/app"
import { waitForHighlightedFrame } from "./fixture/frame"
import { directory, json } from "./fixture/tui-client"

const sessionID = "ses_compaction_fold"
const time = { created: 1, updated: 1 }
const prompts = (name: string, count: number) =>
  Array.from({ length: count }, (_, index) => ({
    type: "user" as const,
    id: `${name}-${index}`,
    text: `Prompt ${name}-${index}`,
    time,
  }))
const compaction = (id: string, steps = 40): SessionMessageInfo => ({
  type: "compaction",
  id,
  status: "completed",
  reason: "auto",
  summary: Array.from({ length: steps }, (_, index) => `- ${id} step ${index}`).join("\n"),
  time,
})

const open = (messages: SessionMessageInfo[], config: Config.Info = {}) =>
  createAppFixture({
    width: 80,
    height: 30,
    args: { sessionID },
    config: { animations: false, tabs: { mode: "off" }, experimental: { compaction_fold: true }, ...config },
    fetch: (url) => {
      const tokens = { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } }
      const session = { id: sessionID, projectID: "project", title: "Folds", location: { directory }, cost: 0, tokens }
      if (url.pathname === `/api/session/${sessionID}`) return json({ data: { ...session, time } })
      if (url.pathname === `/api/session/${sessionID}/message`) return json({ data: messages.toReversed(), cursor: {} })
      if (url.pathname === `/api/session/${sessionID}/inbox`) return json({ data: [] })
      return undefined
    },
  })

const rowOf = (frame: string, text: string) => frame.split("\n").findIndex((line) => line.includes(text))

async function toggleFromPalette(app: Awaited<ReturnType<typeof open>>) {
  app.mockInput.pressKey("p", { ctrl: true })
  await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)
  await app.mockInput.typeText("Toggle compaction")
  await app.waitForFrame((frame) => frame.includes("Toggle compaction summary"))
  app.mockInput.pressEnter()
}

test("a compaction opens and closes in place, and the last one opens from its start", async () => {
  await using app = await open([...prompts("a", 8), compaction("first"), ...prompts("b", 2), compaction("last")])
  const folded = await app.waitForFrame((frame) => frame.split("+ Compaction").length === 3)
  expect(folded).not.toContain("step")
  const row = rowOf(folded, "+ Compaction")
  await app.mockMouse.click(40, row)
  const opened = await waitForHighlightedFrame(
    app,
    (frame) => frame.includes("first step 0") && frame.includes("Jump to latest"),
  )
  expect(rowOf(opened, "− Compaction")).toBe(row)
  // Without this, a second click on the same cell within 500ms selects a word.
  app.renderer.clearSelection()
  await app.mockMouse.click(40, row)
  const closed = await app.waitForFrame((frame) => !frame.includes("step") && !frame.includes("Jump to latest"))
  expect(rowOf(closed, "+ Compaction")).toBe(row)

  await toggleFromPalette(app)
  const last = await waitForHighlightedFrame(app, (frame) => frame.includes("last step 0"))
  expect(rowOf(last, "− Compaction")).toBe(0)
})

test("High starts a compaction open, and closing it from inside goes back to its line", async () => {
  await using app = await open([compaction("long"), ...prompts("b", 12)], { session: { verbosity: "high" } })
  await app.waitForFrame((frame) => frame.includes("Prompt b-11"))
  app.mockInput.pressKey("HOME")
  await waitForHighlightedFrame(app, (frame) => frame.includes("− Compaction") && frame.includes("long step 0"))
  app.mockInput.pressKey("\x1b[6~")
  await waitForHighlightedFrame(app, (frame) => !frame.includes("Compaction") && frame.includes("long step 20"))
  await toggleFromPalette(app)
  const closed = await app.waitForFrame((frame) => frame.includes("+ Compaction") && frame.includes("Prompt b-0"))
  expect(rowOf(closed, "+ Compaction")).toBe(0)
})

test("Find opens the compaction that holds its match and folds it again after", async () => {
  const running = { type: "compaction", id: "live", status: "running", reason: "auto", summary: "Still going", time }
  await using app = await open([compaction("first", 1), compaction("last", 1), running as SessionMessageInfo], {
    experimental: { compaction_fold: true, "session-find": true },
  })
  // Only the finished ones fold.
  await waitForHighlightedFrame(
    app,
    (frame) => frame.split("+ Compaction").length === 3 && frame.includes("Still going"),
  )
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("f")
  await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)
  await app.mockInput.typeText("step")
  const shows = (text: string, open: string | undefined, counts: number) =>
    waitForHighlightedFrame(
      app,
      (frame) =>
        frame.includes(text) &&
        ["first", "last"].every((id) => frame.includes(`${id} step 0`) === (id === open)) &&
        frame.split("· 1 match ").length === counts + 1,
    )
  await shows("Find · 1 of 2", "first", 1)
  app.mockInput.pressEnter()
  const last = await shows("Find · 2 of 2", "last", 1)
  // The reader can close it, until Find comes to a match again.
  await app.mockMouse.click(40, rowOf(last, "− Compaction"))
  await shows("Find · 2 of 2", undefined, 2)
  app.mockInput.pressEnter()
  await shows("Find · 1 of 2", "first", 1)
  // Its match stays on screen once Find closes.
  app.mockInput.pressEscape()
  await shows("ctrl+p commands", "first", 0)
})
