import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { waitForHighlightedFrame } from "./fixture/frame"

const session = {
  id: "ses_step_undo",
  title: "Step undo",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const location = { directory, project: { id: "proj_test", directory, canonical: directory } }

const user = (id: string, text: string, created: number) => ({ type: "user", id, text, time: { created } })
const idle = (id: string, created: number) => ({ type: "idle", id, outcome: "succeeded", time: { created } })

const step = (id: string, created: number, content: unknown[], finish = "tool-calls") => ({
  type: "assistant",
  id,
  agent: "build",
  model: { providerID: "fixture", id: "fixture" },
  finish,
  time: { created, completed: created },
  content,
})

const text = (value: string) => ({ type: "text", text: value })
const tool = (id: string, name: string) => ({
  type: "tool",
  id,
  name,
  time: { created: 0, completed: 1 },
  state: { status: "completed", input: {}, content: [{ type: "text", text: "ok" }], metadata: {} },
})

/** One prompt, five steps: the acceptance scenario the requirement describes. */
const messages = [
  step("msg_6", 6, [text("Fixed the bug and added a test.")], "stop"),
  step("msg_5", 5, [tool("call_5", "shell")]),
  step("msg_4", 4, [tool("call_4a", "edit"), tool("call_4b", "edit")]),
  step("msg_3", 3, [text("The failure is in the parser.")]),
  step("msg_2", 2, [tool("call_2", "read")]),
  user("msg_1", "fix the failing test", 1),
]

const preview = {
  messageID: "msg_4",
  kind: "assistant",
  target: {
    messageID: "msg_4",
    ordinal: 3,
    turn: 1,
    total: 5,
    agent: "build",
    model: { providerID: "fixture", id: "fixture" },
    status: "completed",
    summary: "edit ×2",
    tools: ["edit", "edit"],
    files: ["src/parser.ts"],
  },
  mode: "files",
  messages: { total: 3, steps: 3, user: 0, other: 0 },
  steps: [
    {
      messageID: "msg_4",
      ordinal: 3,
      turn: 1,
      total: 5,
      agent: "build",
      model: { providerID: "fixture", id: "fixture" },
      status: "completed",
      summary: "edit ×2",
      tools: ["edit", "edit"],
      files: ["src/parser.ts"],
    },
    {
      messageID: "msg_5",
      ordinal: 4,
      turn: 1,
      total: 5,
      agent: "build",
      model: { providerID: "fixture", id: "fixture" },
      status: "completed",
      summary: "shell",
      tools: ["shell"],
      files: [],
    },
    {
      messageID: "msg_6",
      ordinal: 5,
      turn: 1,
      total: 5,
      agent: "build",
      model: { providerID: "fixture", id: "fixture" },
      status: "completed",
      summary: "Fixed the bug and added a test.",
      tools: [],
      files: [],
    },
  ],
  tools: { total: 3, edits: 2, shell: 1, external: 0, reads: 0, unsettled: 0 },
  files: [{ file: "src/parser.ts", status: "modified", additions: 12, deletions: 3, patch: "" }],
  conflicts: ["src/other.ts"],
  warnings: [
    {
      code: "external-side-effects",
      message: "shell ran commands whose effects outside the project are not undone",
      subjects: ["shell"],
    },
  ],
  head: "msg_6",
  running: false,
}

const routes =
  (extra: (url: URL, request: Request) => Promise<Response | undefined> = async () => undefined) =>
  async (url: URL, request: Request) => {
    if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
    if (url.pathname === "/api/session/active") return json({ data: {} })
    if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
    if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
    if (url.pathname === `/api/session/${session.id}/permission`) return json({ data: [] })
    if (url.pathname === `/api/session/${session.id}/message`) return json({ data: messages, cursor: {} })
    if (url.pathname === "/api/agent")
      return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
    if (url.pathname === "/api/provider") return json({ location, data: [{ id: "fixture", name: "Fixture" }] })
    if (url.pathname === "/api/model")
      return json({ location, data: [{ id: "fixture", providerID: "fixture", name: "Fixture Model", variants: [] }] })
    return extra(url, request)
  }

const config = {
  animations: false,
  tabs: { enabled: false },
  experimental: { step_undo: true },
  session: { steps: "always" as const },
}

test("marks each of a turn's five steps in the transcript", async () => {
  await using app = await createAppFixture({
    width: 100,
    height: 40,
    config,
    args: { sessionID: session.id },
    fetch: routes(),
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes("Fixed the bug"))
  const frame = app.captureCharFrame()
  // Every step is identifiable, numbered within its turn, and summarized from its own parts.
  for (const ordinal of [1, 2, 3, 4, 5]) expect(frame).toContain(`Step ${ordinal}/5`)
  expect(frame).toContain("edit ×2")
  // A text step's own words are on the next row, so the marker does not repeat them.
  expect(frame).toContain("The failure is in the parser.")
  expect(frame.match(/The failure is in the parser\./g)).toHaveLength(1)
  // The prompt that started the turn is not a step and keeps its place above them.
  expect(frame).toContain("fix the failing test")
}, 20000)

test("leaves the transcript unmarked when the flag is off", async () => {
  await using app = await createAppFixture({
    width: 100,
    height: 40,
    config: { animations: false, tabs: { enabled: false }, session: { steps: "always" as const } },
    args: { sessionID: session.id },
    fetch: routes(),
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes("Fixed the bug"))
  expect(app.captureCharFrame()).not.toContain("Step 1/5")
}, 20000)

test("keeps the markers readable on a narrow terminal", async () => {
  await using app = await createAppFixture({
    width: 44,
    height: 40,
    config,
    args: { sessionID: session.id },
    fetch: routes(),
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes("Step 1/5"))
  const frame = app.captureCharFrame()
  // The label survives; the trailing rule is what gives way, so nothing wraps onto a second line.
  expect(frame).toContain("Step 1/5")
  for (const line of frame.split("\n")) expect(line.length).toBeLessThanOrEqual(44)
}, 20000)

test("previews what a step undo would discard without changing anything", async () => {
  const calls: string[] = []
  await using app = await createAppFixture({
    width: 100,
    height: 40,
    config,
    args: { sessionID: session.id },
    fetch: routes(async (url) => {
      if (url.pathname === `/api/experimental/session/${session.id}/revert/preview`) {
        calls.push(`preview:${url.searchParams.get("messageID")}`)
        return json({ data: preview })
      }
      if (url.pathname === `/api/session/${session.id}/revert/stage`) {
        calls.push("stage")
        return json({ data: {} })
      }
      return undefined
    }),
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes("Step 3/5"))

  // Open the step's actions from its marker, then the preview.
  const row = app.captureCharFrame().split("\n").findIndex((line) => line.includes("Step 3/5"))
  expect(row).toBeGreaterThan(-1)
  await app.mockMouse.click(6, row)
  await app.renderOnce()
  expect(app.captureCharFrame()).toContain("Step 3 of 5")
  expect(app.captureCharFrame()).toContain("Undo this step and the rest")

  // "Jump to" is highlighted first; the step actions follow it.
  await app.mockInput.pressArrow("down")
  await app.renderOnce()
  await app.mockInput.pressEnter()
  await app.waitForFrame((captured) => captured.includes("Revert to before step 3"), { maxPasses: 60 })
  const frame = app.captureCharFrame()
  // Which steps go, how many, what files, the conflict, the warning, and where execution resumes.
  expect(frame).toContain("3 steps")
  expect(frame).toContain("3 tool calls")
  expect(frame).toContain("the end of step 2")
  expect(frame).toContain("parser.ts")
  expect(frame).toContain("+12")
  expect(frame).toContain("other.ts")
  expect(frame).toContain("not undone")
  expect(frame).toContain("Undo all")
  expect(frame).toContain("Context only")
  expect(frame).toContain("Cancel")

  // Cancelling applies nothing: the preview was the only request made.
  await app.mockInput.pressEscape()
  await app.renderOnce()
  expect(app.captureCharFrame()).not.toContain("Revert to before step 3")
  expect(calls).toEqual(["preview:msg_4"])
  expect(app.captureCharFrame()).toContain("Step 3/5")
}, 20000)

test("shows reverted steps as recoverable, and does not render them as transcript content", async () => {
  await using app = await createAppFixture({
    width: 100,
    height: 40,
    config,
    args: { sessionID: session.id },
    fetch: routes(),
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes("Fixed the bug"))

  app.events.emit({
    id: "evt_staged",
    created: 0,
    type: "session.revert.staged",
    durable: { aggregateID: session.id, seq: 1, version: 1 },
    location: { directory },
    data: {
      sessionID: session.id,
      revert: {
        messageID: "msg_4",
        files: [{ file: "src/parser.ts", status: "modified", additions: 12, deletions: 3, patch: "" }],
      },
    },
  })
  await app.waitForFrame((frame) => frame.includes("reverted"))

  const frame = app.captureCharFrame()
  // Steps 1 and 2 stay; 3, 4 and 5 are gone from the transcript and counted as reverted steps.
  expect(frame).toContain("Step 1/5")
  expect(frame).toContain("Step 2/5")
  expect(frame).not.toContain("Step 3/5")
  expect(frame).not.toContain("Fixed the bug")
  expect(frame).toContain("3 steps reverted")
  expect(frame).toContain("[Expand]")
  expect(frame).toContain("[Redo]")
  expect(frame).toContain("parser.ts")

  // Expanding lists them for inspection and says plainly that they are out of the model's context.
  const row = frame.split("\n").findIndex((line) => line.includes("[Expand]"))
  const column = frame.split("\n")[row]!.indexOf("[Expand]") + 2
  await app.mockMouse.click(column, row)
  await app.renderOnce()
  const expanded = app.captureCharFrame()
  expect(expanded).toContain("edit ×2")
  expect(expanded).toContain("Not sent to the model")
  expect(expanded).toContain("[Collapse]")
}, 20000)

/** A settled session: the newest message is the `idle` marker the turn ended with, not a step. */
const settled = [idle("msg_7", 7), ...messages]

test("applies a confirmed rollback on a settled session instead of calling the preview stale", async () => {
  const calls: string[] = []
  await using app = await createAppFixture({
    width: 100,
    height: 40,
    config,
    args: { sessionID: session.id },
    fetch: routes(async (url) => {
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: settled, cursor: {} })
      if (url.pathname === `/api/experimental/session/${session.id}/revert/preview`) {
        calls.push("preview")
        return json({ data: preview })
      }
      if (url.pathname === `/api/session/${session.id}/revert/stage`) {
        calls.push("stage")
        return json({ data: {} })
      }
      return undefined
    }),
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes("Step 3/5"))

  const row = app.captureCharFrame().split("\n").findIndex((line) => line.includes("Step 3/5"))
  await app.mockMouse.click(6, row)
  await app.renderOnce()
  await app.mockInput.pressArrow("down")
  await app.renderOnce()
  await app.mockInput.pressEnter()
  await app.waitForFrame((captured) => captured.includes("Revert to before step 3"), { maxPasses: 60 })

  // Confirm "Undo all". The preview's head is the session's newest step, which is not its newest message, so a
  // settled session must not read as one that moved on.
  await app.mockInput.pressEnter()
  await app.waitForFrame(() => calls.includes("stage"), { maxPasses: 60 })
  expect(calls).toEqual(["preview", "stage"])
  expect(app.captureCharFrame()).not.toContain("moved on")
}, 20000)
