import { expect, test } from "bun:test"
import { SessionMessage } from "@opencode/schema/session-message"
import { Schema } from "effect"
import { displayMessage } from "../src/message-display"

const assistant = (states: readonly unknown[]) =>
  Schema.decodeUnknownSync(SessionMessage.Assistant)({
    id: "msg_projection",
    type: "assistant",
    agent: "build",
    model: { providerID: "test", id: "test" },
    time: { created: 1 },
    content: states.map((state, index) => ({
      type: "tool",
      id: `call_${index}`,
      name: "test",
      state,
      time: { created: 1 },
      native: { signature: "opaque" },
    })),
  })
const wire = Schema.encodeSync(SessionMessage.Info)

test("display projection keeps every tool state schema-valid and strips durable runtime data", () => {
  const message = assistant([
    { status: "streaming", input: "x".repeat(100_000) },
    { status: "running", input: {}, metadata: {}, data: { runtime: "x".repeat(100_000) } },
    {
      status: "completed",
      input: {},
      content: [{ type: "file", uri: "data:image/png;base64,eA==", mime: "image/png" }],
    },
    {
      status: "error",
      input: {},
      error: { type: "test", message: "Failed" },
      content: [{ type: "text", text: "Failure details" }],
    },
  ])
  const before = wire(message)
  const projected = displayMessage(message)
  const encoded = wire(projected)
  expect(Schema.decodeUnknownSync(SessionMessage.Info)(encoded)).toEqual(projected)
  expect(wire(message)).toEqual(before)
  expect(projected.content.map((part) => part.type === "tool" && part.state.status)).toEqual([
    "streaming",
    "running",
    "completed",
    "error",
  ])
  expect(JSON.stringify(encoded)).not.toContain("opaque")
  expect(JSON.stringify(encoded)).not.toContain("runtime")
  expect(JSON.stringify(encoded)).not.toContain("data:image")
  expect(JSON.stringify(encoded)).toContain("File omitted from display view")
  expect(projected.metadata?.displayTruncated).toBe(true)
})

test("display bounds total output, item count, nested records and multibyte strings", () => {
  const message = assistant([
    {
      status: "completed",
      input: { list: Array.from({ length: 1000 }, () => "x"), nested: { a: { b: { c: { d: { e: "deep" } } } } } },
      content: Array.from({ length: 50 }, () => ({ type: "text", text: "😀".repeat(1000) })),
      metadata: { answers: "x".repeat(100_000), jobID: "job_visible", ["x".repeat(40_000)]: "value" },
    },
  ])
  const projected = displayMessage(message)
  const tool = projected.content[0]
  if (tool?.type !== "tool" || tool.state.status !== "completed") throw new Error("Expected tool")
  expect(tool.state.metadata?.jobID).toBe("job_visible")
  expect(Buffer.byteLength(JSON.stringify(tool.state.metadata))).toBeLessThan(33_000)
  expect(tool.state.input.list).toHaveLength(100)
  expect(JSON.stringify(tool.state.input)).not.toContain("deep")
  expect(tool.state.content.length).toBeLessThanOrEqual(32)
  expect(
    tool.state.content.reduce((total, item) => total + (item.type === "text" ? Buffer.byteLength(item.text) : 0), 0),
  ).toBeLessThanOrEqual(20_000)
  expect(JSON.stringify(projected)).not.toContain("�")
  expect(projected.metadata?.displayTruncated).toBe(true)
  wire(projected)
})

test("small tool results stay intact and completed compactions lose only native data", () => {
  const message = assistant([
    { status: "completed", input: { path: "file.txt" }, content: [{ type: "text", text: "Result" }] },
  ])
  const projected = displayMessage(message)
  expect(projected.metadata?.displayTruncated).toBeUndefined()
  const originalTool = message.content[0]
  const displayTool = projected.content[0]
  expect(originalTool?.type === "tool" && originalTool.state).toEqual(displayTool?.type === "tool" && displayTool.state)
  const compaction = Schema.decodeUnknownSync(SessionMessage.CompactionCompleted)({
    id: "msg_compaction",
    type: "compaction",
    status: "completed",
    reason: "manual",
    summary: "Readable summary",
    native: { messages: ["opaque"] },
    time: { created: 1 },
  })
  expect(wire(displayMessage(compaction))).toEqual({
    id: "msg_compaction",
    type: "compaction",
    status: "completed",
    reason: "manual",
    summary: "Readable summary",
    time: { created: 1 },
  })
})

test("small input and metadata records preserve identity and exact key order", () => {
  const message = assistant([
    {
      status: "running",
      input: { z: ["last", { z: 2, a: 1 }], title: "Title", a: "first" },
      metadata: { z: { z: true, a: null }, jobID: "job_visible", a: 1 },
    },
  ])
  const original = message.content[0]
  const projected = displayMessage(message).content[0]
  if (
    original?.type !== "tool" ||
    original.state.status !== "running" ||
    projected?.type !== "tool" ||
    projected.state.status !== "running"
  )
    throw new Error("Expected running tools")
  expect(projected.state.input).toBe(original.state.input)
  expect(projected.state.metadata).toBe(original.state.metadata)
  expect(Object.keys(projected.state.input)).toEqual(["z", "title", "a"])
  expect(Object.keys(projected.state.metadata)).toEqual(["z", "jobID", "a"])
  expect(JSON.stringify(projected.state.input)).toBe(JSON.stringify(original.state.input))
  expect(JSON.stringify(projected.state.metadata)).toBe(JSON.stringify(original.state.metadata))
})

test.each([
  ["nested string", { nested: { text: "x".repeat(20_001) } }],
  ["nested array", { nested: Array.from({ length: 101 }, () => 1) }],
  ["nested record", { nested: Object.fromEntries(Array.from({ length: 101 }, (_, index) => [`key${index}`, 1])) }],
  ["depth", { a: { b: { c: { d: { e: { f: "deep" } } } } } }],
  ["shared bytes", { a: "x".repeat(20_000), b: "x".repeat(20_000) }],
  ["key bytes", { ["x".repeat(32_768)]: "value" }],
])("record fast path still bounds %s", (_, input) => {
  const message = assistant([{ status: "running", input, metadata: {} }])
  const original = message.content[0]
  const projected = displayMessage(message)
  const tool = projected.content[0]
  if (
    original?.type !== "tool" ||
    original.state.status !== "running" ||
    tool?.type !== "tool" ||
    tool.state.status !== "running"
  )
    throw new Error("Expected running tools")
  expect(tool.state.input).not.toBe(original.state.input)
  expect(projected.metadata?.displayTruncated).toBe(true)
  wire(projected)
})
