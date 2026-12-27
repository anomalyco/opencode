import { expect, test } from "bun:test"
import type { SessionMessageAssistant, SessionMessageInfo } from "@opencode/client"
import { SessionTurn } from "@opencode/util/session-turn"
import { messageBoundaryIDs, reduceSessionRows, type SessionRow } from "../../../src/routes/session/rows"
import { findMessageBoundary } from "../../../src/routes/session/message-navigation"

const rows = (messages: SessionMessageInfo[], steps: "auto" | "always" | "off") =>
  reduceSessionRows(messages, new Set(), false, "medium", steps)

const markers = (messages: SessionMessageInfo[], steps: "auto" | "always" | "off") =>
  rows(messages, steps).flatMap((row) => (row.type === "step-boundary" ? [row] : []))

test("marks every step of a multi-step turn, numbered as the server numbers them", () => {
  const messages = [
    user("prompt", "Do the work"),
    assistant("step-1", [tool("read")]),
    assistant("step-2", [tool("edit"), tool("edit")]),
    assistant("step-3", [text("All done.")]),
  ]
  expect(markers(messages, "auto").map((row) => [row.messageID, row.ordinal, row.turn, row.total])).toEqual([
    ["step-1", 1, 1, 3],
    ["step-2", 2, 1, 3],
    ["step-3", 3, 1, 3],
  ])
  // The marker a user can select is the message ID the server reverts by, which is the contract
  // that keeps the highlighted target and the rolled-back target from drifting apart.
  const positions = SessionTurn.steps(messages)
  for (const row of markers(messages, "auto"))
    expect(positions.get(row.messageID)).toEqual({ ordinal: row.ordinal, turn: row.turn, total: row.total })
})

test("auto leaves a single-step turn unmarked and always marks it", () => {
  const messages = [user("prompt", "Hi"), assistant("only", [text("Hello.")])]
  expect(markers(messages, "auto")).toEqual([])
  expect(markers(messages, "always").map((row) => [row.ordinal, row.total])).toEqual([[1, 1]])
  expect(markers(messages, "off")).toEqual([])
})

test("numbers each turn from one and keeps a steered prompt inside its turn", () => {
  const messages = [
    user("prompt-1", "First"),
    assistant("a", [tool("read")]),
    user("steer", "Also this"),
    assistant("b", [tool("edit")]),
    idle("idle-1"),
    user("prompt-2", "Second"),
    assistant("c", [tool("read")]),
    assistant("d", [text("Done.")]),
  ]
  expect(markers(messages, "auto").map((row) => [row.messageID, row.ordinal, row.turn])).toEqual([
    ["a", 1, 1],
    ["b", 2, 1],
    ["c", 1, 2],
    ["d", 2, 2],
  ])
})

test("places a marker before the step's own content and after what came before it", () => {
  const messages = [
    user("prompt", "Go"),
    assistant("step-1", [text("Looking.")]),
    assistant("step-2", [text("Found it.")]),
  ]
  const order = rows(messages, "always").map((row) =>
    row.type === "step-boundary"
      ? `marker:${row.ordinal}`
      : row.type === "part"
        ? `part:${row.ref.messageID}`
        : row.type === "message"
          ? `message:${row.messageID}`
          : row.type,
  )
  expect(order).toEqual(["message:prompt", "marker:1", "part:step-1", "marker:2", "part:step-2"])
})

test("a marker is a navigation target for its own step", () => {
  const messages = [user("prompt", "Go"), assistant("step-1", [tool("read")]), assistant("step-2", [text("Done.")])]
  const projected = rows(messages, "always")
  const boundaries = messageBoundaryIDs(projected, messages)
  const marked = projected.flatMap((row, index) =>
    row.type === "step-boundary" ? [[row.messageID, boundaries[index]]] : [],
  )
  expect(marked).toEqual([
    ["step-1", "step-1"],
    ["step-2", "step-2"],
  ])
})

test("step navigation reaches a tool-only step that message navigation skips", () => {
  const messages = [user("prompt", "Go"), assistant("tools-only", [tool("read")]), assistant("spoke", [text("Done.")])]
  const children = [
    { id: "prompt", y: 0 },
    { id: "tools-only", y: 4 },
    { id: "spoke", y: 8 },
  ]
  const input = { children, messages, scrollTop: 0, viewportY: 0 }
  // Without stepOnly a tool-only step is not a stop, so "next" skips past it.
  expect(findMessageBoundary({ ...input, direction: "next", currentID: "prompt" })?.id).toBe("spoke")
  // With stepOnly every step is a stop, and prompts are not.
  expect(findMessageBoundary({ ...input, direction: "next", stepOnly: true })?.id).toBe("tools-only")
  expect(findMessageBoundary({ ...input, direction: "next", stepOnly: true, currentID: "tools-only" })?.id).toBe(
    "spoke",
  )
  expect(findMessageBoundary({ ...input, direction: "prev", stepOnly: true, currentID: "spoke" })?.id).toBe(
    "tools-only",
  )
  expect(findMessageBoundary({ ...input, direction: "prev", stepOnly: true, currentID: "tools-only" })).toBeNull()
})

test("summarizes a step from its own parts, with no model request", () => {
  // Each summary is a pure function of the step's recorded content, so a marker costs nothing to draw.
  expect(SessionTurn.summarize(assistant("a", [tool("read"), tool("read"), tool("grep")]))).toBe("read ×2, grep")
  expect(SessionTurn.summarize(assistant("b", [text("Done.\nDetails follow.")]))).toBe("Done.")
  expect(SessionTurn.summarize(assistant("c", [{ type: "reasoning", text: "thinking" }]))).toBe("Reasoning only")
  expect(SessionTurn.summarize(assistant("d", []))).toBe("No visible output")
  // A narrow terminal gets a shorter summary rather than a wrapped marker.
  expect(SessionTurn.summarize(assistant("e", [text("A sentence that runs well past the limit")]), 12)).toBe(
    "A sentence…",
  )
})

test("a staged revert hides the steps from the boundary on", () => {
  // The transcript slices at the boundary exactly as index.tsx does, so reverted steps are not
  // rendered as transcript content and get no markers.
  const messages = [
    user("prompt", "Go"),
    assistant("step-1", [tool("read")]),
    assistant("step-2", [tool("edit")]),
    assistant("step-3", [text("Done.")]),
  ]
  const cut = messages.findIndex((message) => message.id === "step-2")
  const visible = rows(messages.slice(0, cut), "always")
  expect(visible.flatMap((row) => (row.type === "step-boundary" ? [row.messageID] : []))).toEqual(["step-1"])
  expect(visible.some((row) => row.type === "part" && row.ref.messageID !== "step-1")).toBe(false)
})

test("marks a running step without waiting for it to finish", () => {
  const running = assistant("step-2", [tool("edit")])
  const messages = [user("prompt", "Go"), assistant("step-1", [tool("read")]), running]
  expect(running.time.completed).toBeUndefined()
  expect(markers(messages, "auto").map((row) => row.messageID)).toEqual(["step-1", "step-2"])
})

test("every row kind keeps a distinct key, so a marker does not collide with its step's footer", () => {
  const messages = [user("prompt", "Go"), assistant("step-1", [text("One.")]), assistant("step-2", [text("Two.")])]
  const projected: SessionRow[] = rows(messages, "always")
  const keys = projected.map((row) =>
    row.type === "step-boundary" || row.type === "assistant-footer" || row.type === "message"
      ? `${row.type}:${row.messageID}`
      : row.type === "part"
        ? `part:${row.ref.messageID}:${row.ref.partID}`
        : row.type,
  )
  expect(new Set(keys).size).toBe(keys.length)
})

function user(id: string, text: string): SessionMessageInfo {
  return { type: "user", id, text, time: { created: 1 } }
}

function idle(id: string): SessionMessageInfo {
  return { type: "idle", id, outcome: "succeeded", time: { created: 1 } }
}

function assistant(id: string, content: SessionMessageAssistant["content"]): SessionMessageAssistant {
  return {
    type: "assistant",
    id,
    agent: "build",
    model: { id: "model", providerID: "provider" },
    content,
    time: { created: 1 },
  }
}

function text(value: string): SessionMessageAssistant["content"][number] {
  return { type: "text", text: value }
}

function tool(name: string): SessionMessageAssistant["content"][number] {
  return {
    type: "tool",
    id: `call-${name}-${Math.random().toString(36).slice(2, 8)}`,
    name,
    time: { created: 1 },
    state: { status: "completed", input: {}, content: [{ type: "text", text: "ok" }] },
  }
}
