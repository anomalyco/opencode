import { expect, test } from "bun:test"
import { Schema } from "effect"
import { Agent } from "@opencode/core/agent"
import { SessionRecentText } from "@opencode/core/session/recent-text"
import { SessionMessage } from "@opencode/core/session/message"

const toolMessage = (state: Record<string, unknown>) =>
  Schema.decodeUnknownSync(SessionMessage.Assistant)({
    id: SessionMessage.ID.create(),
    type: "assistant",
    agent: Agent.defaultID,
    model: { id: "test-model", providerID: "test" },
    content: [{ type: "tool", id: "call_1", name: "write", state, time: { created: 0 } }],
    time: { created: 0 },
  })

const completed = (input: Record<string, unknown>) =>
  toolMessage({ status: "completed", input, content: [{ type: "text", text: "ok" }] })

test("truncates long tool call inputs in the recent text", () => {
  const input = JSON.stringify({ path: "big.txt", content: "a".repeat(5_000) })
  const text = SessionRecentText.messageToText(completed({ path: "big.txt", content: "a".repeat(5_000) }))

  expect(text).toBe(`[Assistant tool call]: write(${input.slice(0, 1_250)}\n[truncated])\n[Tool result]: ok`)
  expect(text).not.toContain("a".repeat(1_251))
})

test("leaves short tool call inputs unchanged", () => {
  const text = SessionRecentText.messageToText(completed({ path: "small.txt" }))

  expect(text).toBe(`[Assistant tool call]: write({"path":"small.txt"})\n[Tool result]: ok`)
})

test("does not split a surrogate pair when truncating a tool call input", () => {
  const input = `${"a".repeat(1_249)}😀suffix`
  const text = SessionRecentText.messageToText(toolMessage({ status: "streaming", input }))

  expect(text).toBe(`[Assistant tool call]: write(${"a".repeat(1_249)}😀\n[truncated])`)
})
