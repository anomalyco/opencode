import { expect, test } from "bun:test"
import { InputRenderable } from "@opentui/core"
import type { SessionMessageInfo } from "@opencode/client"
import type { Config } from "../src/config"
import { createAppFixture } from "./fixture/app"
import { waitForHighlightedFrame } from "./fixture/frame"
import { directory, json } from "./fixture/tui-client"

type App = Awaited<ReturnType<typeof createAppFixture>>

const sessionID = "ses_compaction_fold"
const tokens = { input: 12_000, output: 1_200, reasoning: 0, cache: { read: 0, write: 0 } }
const prompts = (name: string, count: number) =>
  Array.from({ length: count }, (_, index) => ({
    type: "user" as const,
    id: `${name}-${index}`,
    text: `Prompt ${name}-${index}`,
    time: { created: 1 },
  }))
const summary = (id: string, steps: number) =>
  [...Array.from({ length: steps }, (_, index) => `- ${id} step ${index}`), "", `The **needle** of ${id}`].join("\n")
const compaction = (id: string, steps = 40): SessionMessageInfo => ({
  type: "compaction",
  id,
  status: "completed",
  reason: "auto",
  summary: summary(id, steps),
  tokens,
  time: { created: 1 },
})

const open = (messages: SessionMessageInfo[], config: Config.Info = {}) =>
  createAppFixture({
    width: 80,
    height: 30,
    args: { sessionID },
    config: { animations: false, tabs: { mode: "off" }, experimental: { compaction_fold: true }, ...config },
    fetch: (url) => {
      if (url.pathname === `/api/session/${sessionID}`)
        return json({
          data: {
            id: sessionID,
            projectID: "project",
            title: "Folds",
            location: { directory },
            cost: 0,
            tokens,
            time: { created: 0, updated: 0 },
          },
        })
      if (url.pathname === `/api/session/${sessionID}/message`) return json({ data: messages.toReversed(), cursor: {} })
      if (url.pathname === `/api/session/${sessionID}/inbox`) return json({ data: [] })
      return undefined
    },
  })

const rowOf = (frame: string, text: string) => frame.split("\n").findIndex((line) => line.includes(text))

async function click(app: App, row: number) {
  // A second click on the same cell within 500ms would select a word instead.
  app.renderer.clearSelection()
  await app.mockMouse.click(40, row)
}

async function toggleFromPalette(app: App) {
  app.mockInput.pressKey("p", { ctrl: true })
  await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)
  await app.mockInput.typeText("Toggle compaction")
  await app.waitForFrame((frame) => frame.includes("Toggle compaction summary"))
  app.mockInput.pressEnter()
  await app.waitForFrame((frame) => !frame.includes("Toggle compaction summary"))
}

test("a finished compaction folds under its line", async () => {
  await using app = await open([...prompts("a", 8), compaction("first"), ...prompts("b", 2), compaction("last")])
  const line = "+ Compaction · 12.0K in · 1.2K out"
  const folded = await waitForHighlightedFrame(app, (frame) => frame.split(line).length === 3)
  expect(folded).not.toContain("step")

  // The line keeps its row, and the end of the transcript moves out of view.
  const row = rowOf(folded, line)
  await click(app, row)
  const opened = await waitForHighlightedFrame(
    app,
    (frame) => frame.includes("first step 0") && frame.includes("Jump to latest"),
  )
  expect(rowOf(opened, "− Compaction")).toBe(row)
  await click(app, row)
  const closed = await app.waitForFrame((frame) => !frame.includes("first step") && !frame.includes("Jump"))
  expect(rowOf(closed, line)).toBe(row)

  // The command takes the lowest one. It ends the transcript, so it opens from its start, not where the tail ends.
  await toggleFromPalette(app)
  const start = await waitForHighlightedFrame(app, (frame) => frame.includes("last step 0"))
  expect(rowOf(start, "− Compaction")).toBe(0)

  await toggleFromPalette(app)
  await app.waitForFrame((frame) => frame.split(line).length === 3)

  // A running one shows its text until it ends.
  const text = summary("live", 3)
  app.events.emit({
    id: "evt_live",
    created: 2,
    type: "session.compaction.started",
    durable: { aggregateID: sessionID, seq: 1, version: 1 },
    data: { sessionID, reason: "auto" },
  })
  app.events.emit({ id: "evt_delta", created: 3, type: "session.compaction.delta", data: { sessionID, text } })
  await waitForHighlightedFrame(app, (frame) => frame.includes("live step 2"))
  app.events.emit({
    id: "evt_ended",
    created: 4,
    type: "session.compaction.ended",
    durable: { aggregateID: sessionID, seq: 2, version: 1 },
    data: { sessionID, reason: "auto", text, tokens },
  })
  await app.waitForFrame((frame) => frame.split(line).length === 4 && !frame.includes("live step"))
})

test("a compaction closed from inside goes back to its line", async () => {
  // High starts it open.
  await using app = await open([compaction("long"), ...prompts("b", 12)], { session: { verbosity: "high" } })
  await app.waitForFrame((frame) => frame.includes("Prompt b-11"))
  app.mockInput.pressKey("HOME")
  await waitForHighlightedFrame(app, (frame) => frame.includes("− Compaction") && frame.includes("long step 0"))
  app.mockInput.pressKey("\x1b[6~")
  await waitForHighlightedFrame(app, (frame) => !frame.includes("Compaction") && frame.includes("long step 20"))
  await toggleFromPalette(app)
  const closed = await app.waitForFrame((frame) => frame.includes("+ Compaction"))
  expect(rowOf(closed, "+ Compaction")).toBe(0)
  expect(closed).toContain("Prompt b-0")
})

test("Find opens the compaction that holds its match and folds it again after", async () => {
  await using app = await open(
    [...prompts("a", 8), compaction("first", 3), ...prompts("b", 1), compaction("last", 3)],
    {
      experimental: { compaction_fold: true, "session-find": true },
    },
  )
  await app.waitForFrame((frame) => frame.split("+ Compaction").length === 3)
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("f")
  await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)
  await app.mockInput.typeText("needle")
  const shows = (match: string, open: string[], folded: number) =>
    waitForHighlightedFrame(
      app,
      (frame) =>
        frame.includes(match) &&
        ["first", "last"].every((id) => frame.includes(`The needle of ${id}`) === open.includes(id)) &&
        frame.split("out · 1 match").length === folded + 1,
    )
  const first = await shows("Find · 1 of 2", ["first"], 1)
  // The reader can close it, until Find comes to it again.
  await click(app, rowOf(first, "− Compaction"))
  await shows("Find · 1 of 2", [], 2)
  app.mockInput.pressEnter()
  await shows("Find · 2 of 2", ["last"], 1)
  app.mockInput.pressArrow("up")
  await shows("Find · 1 of 2", ["first"], 1)
  // Its match stays on screen once Find closes.
  app.mockInput.pressEscape()
  await shows("ctrl+p commands", ["first"], 0)
})

test("a finished compaction stays open without the experiment", async () => {
  await using app = await open([compaction("only", 3)], { experimental: {} })
  await waitForHighlightedFrame(
    app,
    (frame) => frame.includes("─ Compaction · 12.0K") && frame.includes("The needle of only"),
  )
})
