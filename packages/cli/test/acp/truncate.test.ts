import { describe, expect, test } from "bun:test"
import { truncateUpdate } from "../../src/acp/truncate"

const toolCallUpdate = (text: string) => ({
  sessionId: "ses_root",
  update: {
    sessionUpdate: "tool_call_update",
    toolCallId: "call_1",
    status: "completed",
    content: [{ type: "content", content: { type: "text", text } }],
    rawOutput: { metadata: { shellID: "sh_1" } },
  },
})

const size = (value: unknown) => Buffer.byteLength(JSON.stringify(value), "utf8")

describe("truncateUpdate", () => {
  test("an update that fits passes through untouched", () => {
    const update = toolCallUpdate("read 3 lines\nof a small file")
    expect(truncateUpdate(update)).toBe(update)
  })

  test("a huge read output is truncated to fit, marked, and keeps the tool call identity", () => {
    const big = "x".repeat(200_000)
    const truncated = truncateUpdate(toolCallUpdate(big)) as ReturnType<typeof toolCallUpdate>
    expect(size(truncated)).toBeLessThanOrEqual(56 * 1024)
    const text = (truncated.update.content[0] as any).content.text as string
    expect(text.endsWith("…[truncated]")).toBeTrue()
    expect(text.length).toBeGreaterThan(1000)
    expect(truncated.update.toolCallId).toBe("call_1")
    expect((truncated.update.rawOutput as any).metadata.shellID).toBe("sh_1")
  })

  test("the largest field is cut first; small fields survive intact", () => {
    const update = {
      sessionId: "ses_root",
      update: {
        sessionUpdate: "agent_message_chunk",
        messageId: "msg_1",
        content: { type: "text", text: "keep me small" },
        long: "y".repeat(120 * 1024),
        medium: "z".repeat(2 * 1024),
      },
    }
    const truncated = truncateUpdate(update) as typeof update
    expect(size(truncated)).toBeLessThanOrEqual(56 * 1024)
    expect(truncated.update.content.text).toBe("keep me small")
    expect(truncated.update.long.endsWith("…[truncated]")).toBeTrue()
  })

  test("multi-byte characters are counted as bytes, so the result still fits", () => {
    const update = toolCallUpdate("ü".repeat(60_000)) // 120KB of UTF-8
    const truncated = truncateUpdate(update)
    expect(size(truncated)).toBeLessThanOrEqual(56 * 1024)
  })
})
