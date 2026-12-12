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
const steps = (id: string, count: number) =>
  Array.from({ length: count }, (_, index) => `- ${id} step ${index}`).join("\n")
const compaction = (id: string, count = 40): SessionMessageInfo => ({
  type: "compaction",
  id,
  status: "completed",
  reason: "auto",
  summary: steps(id, count),
  time,
})

const open = (messages: SessionMessageInfo[], config: Config.Info = {}) =>
  createAppFixture({
    width: 80,
    height: 30,
    args: { sessionID },
    config: {
      animations: false,
      tabs: { mode: "off" },
      experimental: { compaction_fold: true, "session-find": true },
      ...config,
    },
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

async function find(app: Awaited<ReturnType<typeof open>>, query: string) {
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("f")
  await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)
  await app.mockInput.pasteBracketedText(query)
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

  // A match at the bottom leaves the reader there, so the last one still opens as it does for a reader who follows.
  await find(app, "b-1")
  await app.waitForFrame((frame) => frame.includes("Find · 1 of 1"))
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => !frame.includes("Find ·"))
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
  await using app = await open([compaction("first", 1), compaction("last", 1), running as SessionMessageInfo])
  // Only the finished ones fold.
  await waitForHighlightedFrame(
    app,
    (frame) => frame.split("+ Compaction").length === 3 && frame.includes("Still going"),
  )
  await find(app, "step")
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

test("Find counts what a folded summary would show, not its source", async () => {
  const summary = "```foobar\ncode\n```\n\n**foo**bar foo**bar**"
  const messages = [
    { ...prompts("a", 1)[0], text: "foobar" },
    { ...compaction("only"), summary },
  ]
  await using app = await open(messages as SessionMessageInfo[])
  await app.waitForFrame((frame) => frame.includes("+ Compaction"))
  await find(app, "foobar")
  await app.waitForFrame((frame) => frame.includes("Find · 1 of 3") && frame.includes("+ Compaction · 2 matches"))
})

test("a summary folds once Find no longer holds it open, and a reader inside it comes back to its line", async () => {
  const messages = [...prompts("a", 4), { ...compaction("live", 60), status: "running" } as SessionMessageInfo]
  await using app = await open(messages, { tabs: { enabled: true } })
  const findStep = async () => {
    await find(app, "step 40")
    await waitForHighlightedFrame(app, (frame) => frame.includes("Find · 1 of 1") && frame.includes("live step 40"))
  }
  await waitForHighlightedFrame(app, (frame) => frame.includes("live step 59"))
  // It is open while it runs, so closing Find does not keep it open after.
  await findStep()
  app.mockInput.pressEscape()
  messages[4] = compaction("live", 60)
  app.events.emit({
    id: "evt_ended",
    created: 2,
    type: "session.compaction.ended",
    durable: { aggregateID: sessionID, seq: 1, version: 1 },
    data: { sessionID, reason: "auto", text: steps("live", 60) },
  })
  await app.waitForFrame((frame) => frame.includes("+ Compaction"))

  // Find does not survive a tab switch, so the place deep in the summary is gone on return.
  await findStep()
  // The scroll position is saved a tick after the scroll.
  await app.waitForVisualIdle({ quietFrames: 2 })
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("n")
  await app.waitForFrame((frame) => !frame.includes("live step"))
  app.mockInput.pressKey("1", { ctrl: true })
  await app.waitForFrame((frame) => frame.includes("Prompt a-3"))
  // The place is restored after the first frames, which start at the bottom.
  await app.waitForVisualIdle({ quietFrames: 3 })
  expect(app.captureCharFrame()).toContain("+ Compaction")
})
