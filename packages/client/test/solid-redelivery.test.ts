import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createData, type CreateDataInput } from "../src/solid"
import { OpenCode, type OpenCodeEvent } from "../src/promise"

// Events can be delivered more than once; folding one again must leave the transcript unchanged.

test("ignores re-delivered part-started events", () => {
  using fixture = setup()
  fixture.start()
  const text = fixture.emit({
    ...fixture.envelope(),
    type: "session.text.started",
    data: { sessionID, assistantMessageID, ordinal: 0 },
  })
  fixture.emit({
    ...fixture.envelope(),
    type: "session.text.delta",
    data: { sessionID, assistantMessageID, ordinal: 0, delta: "abc" },
  })
  fixture.emit(text)
  fixture.emit({
    ...fixture.envelope(),
    type: "session.text.delta",
    data: { sessionID, assistantMessageID, ordinal: 0, delta: "def" },
  })
  const reasoning = fixture.emit({
    ...fixture.envelope(),
    type: "session.reasoning.started",
    data: { sessionID, assistantMessageID, ordinal: 0 },
  })
  fixture.emit({
    ...fixture.envelope(),
    type: "session.reasoning.delta",
    data: { sessionID, assistantMessageID, ordinal: 0, delta: "thinking" },
  })
  fixture.emit(reasoning)
  const tool = fixture.emit({
    ...fixture.envelope(),
    type: "session.tool.input.started",
    data: { sessionID, assistantMessageID, id: "call_read", name: "read" },
  })
  fixture.emit({
    ...fixture.envelope(),
    type: "session.tool.input.delta",
    data: { sessionID, assistantMessageID, id: "call_read", delta: "{}" },
  })
  fixture.emit(tool)
  fixture.emit({
    ...fixture.envelope(),
    type: "session.text.started",
    data: { sessionID, assistantMessageID, ordinal: 1 },
  })

  expect(fixture.content()).toMatchObject([
    { type: "text", text: "abcdef" },
    { type: "reasoning", text: "thinking" },
    { type: "tool", id: "call_read", state: { status: "streaming", input: "{}" } },
    { type: "text", text: "" },
  ])
  expect(fixture.content()).toHaveLength(4)
})

test.each(["ended", "failed"] as const)("a re-delivered step.started keeps a step that %s settled", (outcome) => {
  using fixture = setup()
  const started = fixture.start()
  fixture.emit(
    outcome === "ended"
      ? {
          ...fixture.envelope(),
          type: "session.step.ended",
          data: { sessionID, assistantMessageID, finish: "stop", cost: 0, tokens },
        }
      : {
          ...fixture.envelope(),
          type: "session.step.failed",
          data: { sessionID, assistantMessageID, error: { type: "aborted", message: "Cancelled" } },
        },
  )
  const settled = structuredClone(fixture.data.session.message.get(sessionID, assistantMessageID))
  expect(settled).toMatchObject({ time: { completed: expect.any(Number) } })

  fixture.emit(started)

  expect(fixture.data.session.message.get(sessionID, assistantMessageID)).toEqual(settled)
})

test.each(["success", "failed"] as const)("a re-delivered tool.called keeps a tool's %s result", (outcome) => {
  using fixture = setup()
  fixture.start()
  fixture.emit({
    ...fixture.envelope(),
    type: "session.tool.input.started",
    data: { sessionID, assistantMessageID, id: "call_read", name: "read" },
  })
  const called = fixture.emit({
    ...fixture.envelope(),
    type: "session.tool.called",
    data: { sessionID, assistantMessageID, id: "call_read", input: { path: "shot.png" }, executed: true },
  })
  fixture.emit(
    outcome === "success"
      ? {
          ...fixture.envelope(),
          type: "session.tool.success",
          data: {
            sessionID,
            assistantMessageID,
            id: "call_read",
            executed: true,
            content: [{ type: "file", uri: "data:image/png;base64,AAAA", mime: "image/png" }],
          },
        }
      : {
          ...fixture.envelope(),
          type: "session.tool.failed",
          data: {
            sessionID,
            assistantMessageID,
            id: "call_read",
            executed: true,
            error: { type: "unknown", message: "Read failed" },
          },
        },
  )
  const settled = structuredClone(fixture.content()[0])
  expect(settled).toMatchObject({ state: { status: outcome === "success" ? "completed" : "error" } })

  fixture.emit(called)

  expect(fixture.content()).toEqual([settled])
})

test("a re-delivered tool.called keeps a running tool's progress", () => {
  using fixture = setup()
  fixture.start()
  fixture.emit({
    ...fixture.envelope(),
    type: "session.tool.input.started",
    data: { sessionID, assistantMessageID, id: "call_shell", name: "shell" },
  })
  const called = fixture.emit({
    ...fixture.envelope(),
    type: "session.tool.called",
    data: { sessionID, assistantMessageID, id: "call_shell", input: { command: "ls" }, executed: true },
  })
  fixture.emit({
    ...fixture.envelope(),
    type: "session.tool.progress",
    data: { sessionID, assistantMessageID, id: "call_shell", metadata: { output: "a.txt" } },
  })

  fixture.emit(called)

  expect(fixture.content()).toMatchObject([
    { state: { status: "running", input: { command: "ls" }, metadata: { output: "a.txt" } } },
  ])
})

test.each(["ended", "failed"] as const)("a re-delivered compaction.%s adds no row", (outcome) => {
  using fixture = setup()
  fixture.emit({
    ...fixture.envelope(),
    type: "session.compaction.started",
    data: { sessionID, reason: "manual" },
  })
  const settled = fixture.emit(
    outcome === "ended"
      ? {
          ...fixture.envelope(),
          type: "session.compaction.ended",
          data: {
            sessionID,
            reason: "manual",
            model: { providerID: "demo", id: "model" },
            native: { messages: [] },
            text: "Summary",
            cost: 0.01,
            tokens,
          },
        }
      : {
          ...fixture.envelope(),
          type: "session.compaction.failed",
          data: { sessionID, reason: "manual", error: { type: "aborted", message: "Cancelled" } },
        },
  )
  const rows = structuredClone(fixture.data.session.message.list(sessionID))
  expect(rows).toMatchObject([{ type: "compaction", status: outcome === "ended" ? "completed" : "failed" }])

  fixture.emit(settled)
  expect(fixture.data.session.message.list(sessionID)).toEqual(rows)

  // Nor does it settle a later compaction that is still running.
  fixture.emit({
    ...fixture.envelope(),
    type: "session.compaction.started",
    data: { sessionID, reason: "auto" },
  })
  fixture.emit(settled)
  expect(fixture.data.session.message.list(sessionID).map((row) => row.type === "compaction" && row.status)).toEqual([
    outcome === "ended" ? "completed" : "failed",
    "running",
  ])
})

const sessionID = "ses_redelivery"
const assistantMessageID = "msg_assistant"
const tokens = { input: 10, output: 4, reasoning: 0, cache: { read: 3, write: 0 } }

function setup() {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () => Response.json({ data: [], cursor: {} }),
  })
  const root = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  const counter = { seq: 0 }
  const emit = <Event extends OpenCodeEvent>(details: Event) => {
    listeners.forEach((listener) => listener({ name: details.type, details }))
    return details
  }
  const envelope = () => {
    counter.seq++
    return {
      id: "evt_" + counter.seq,
      created: counter.seq,
      durable: { aggregateID: sessionID, seq: counter.seq, version: 1 },
    }
  }
  return {
    data: root.data,
    [Symbol.dispose]: root.dispose,
    emit,
    envelope,
    start: () =>
      emit({
        ...envelope(),
        type: "session.step.started",
        data: { sessionID, assistantMessageID, agent: "build", model: { providerID: "demo", id: "model" }, started: 0 },
      }),
    content() {
      const assistant = root.data.session.message.get(sessionID, assistantMessageID)
      return assistant?.type === "assistant" ? assistant.content : []
    },
  }
}
