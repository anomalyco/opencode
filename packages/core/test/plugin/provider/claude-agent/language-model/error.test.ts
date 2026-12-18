import { describe, expect, test } from "bun:test"
import type { LanguageModelV3StreamPart } from "@ai-sdk/provider"
import type { SDKAssistantMessage, SDKMessage, SDKRateLimitEvent } from "@anthropic-ai/claude-agent-sdk"
import { AIError } from "@opencode/ai/effect"
import { ConvertClaudeStream } from "@opencode/core/plugin/provider/claude-agent/language-model/convert-claude-stream"
import { toSessionError } from "@opencode/core/session/to-session-error"
import { Recorder } from "../lib/recorder"

function assistant() {
  const line = Recorder.load("api-error").find(
    (line) => line.from === "claude" && line.message.type === "assistant" && line.message.error,
  )!
  if (line.from !== "claude") throw new Error("Expected a recorded assistant error")
  return line.message as SDKAssistantMessage
}

describe("terminal errors", () => {
  test("a recorded failed turn ends in an error after its text, without a finish", () => {
    const convert = ConvertClaudeStream.make([])
    const parts: LanguageModelV3StreamPart[] = []
    for (const line of Recorder.load("text-cancel")) {
      if (line.from !== "claude" || line.message.type === "control_response") continue
      parts.push(...convert(line.message as SDKMessage))
      if (line.message.type === "result") break
    }
    expect(parts.some((part) => part.type === "text-delta")).toBe(true)
    expect(parts.at(-1)?.type).toBe("error")
    expect(parts.some((part) => part.type === "finish")).toBe(false)
  })

  test("a recorded API error is an error, not answer text", () => {
    const convert = ConvertClaudeStream.make([])
    expect(convert(assistant())).toEqual([])
    const parts = convert(Recorder.result("api-error"))
    expect(parts).toEqual([{ type: "error", error: expect.any(Error) }])
    if (parts[0]?.type === "error") expect(String(parts[0].error)).toContain("claude-does-not-exist")
  })

  test("a rejected weekly window gives its reset date, while allowed windows do not fail", () => {
    const info = {
      type: "rate_limit_event",
      uuid: crypto.randomUUID(),
      session_id: crypto.randomUUID(),
      rate_limit_info: { status: "rejected", rateLimitType: "seven_day_sonnet", resetsAt: 1792800000 },
    } satisfies SDKRateLimitEvent
    const convert = ConvertClaudeStream.make([])
    expect(convert(info)).toEqual([])
    expect(convert({ ...assistant(), error: "rate_limit" } as const)).toEqual([])
    const failed = {
      ...Recorder.result("text"),
      subtype: "success",
      is_error: true,
      result: "Weekly limit reached.",
    } as const
    const parts = convert(failed)
    if (parts[0]?.type !== "error") throw new Error("Expected a limit error")
    expect(String(parts[0].error)).toContain(new Date(info.rate_limit_info.resetsAt * 1000).toLocaleTimeString())
    for (const status of ["allowed", "allowed_warning", "rejected"] as const) {
      const successful = ConvertClaudeStream.make([])
      successful({ ...info, rate_limit_info: { ...info.rate_limit_info, status, overageStatus: "allowed" } } as const)
      expect(successful(Recorder.result("text")).at(-1)?.type).toBe("finish")
    }
    const recovered = ConvertClaudeStream.make([])
    recovered(info)
    recovered({ ...info, rate_limit_info: { status: "allowed", overageStatus: "rejected" } } as const)
    const later = recovered({ ...failed, api_error_status: 429 })
    if (later[0]?.type !== "error") throw new Error("Expected a terminal error")
    expect(String(later[0].error)).not.toContain("Resets at")
    // Without a rejected window or Claude's own limit error, a 429 is not known to be the plan's limit.
    expect(later[0].error).not.toBeInstanceOf(AIError)
  })

  test("a spent plan is a quota error that carries the wait until its window resets", () => {
    const spent = (input: { resetsAt?: number; assistantError: boolean; result: string }) => {
      const convert = ConvertClaudeStream.make([])
      if (input.resetsAt !== undefined)
        convert({
          type: "rate_limit_event",
          uuid: crypto.randomUUID(),
          session_id: crypto.randomUUID(),
          rate_limit_info: { status: "rejected", rateLimitType: "five_hour", resetsAt: input.resetsAt },
        })
      if (input.assistantError) convert({ ...assistant(), error: "rate_limit" } as const)
      const parts = convert({
        ...Recorder.result("text"),
        subtype: "success",
        is_error: true,
        result: input.result,
        api_error_status: input.assistantError ? null : 429,
      } as const)
      expect(parts).toHaveLength(1)
      const error = parts[0]?.type === "error" ? parts[0].error : undefined
      if (!(error instanceof AIError)) throw new Error("Expected a typed limit error")
      expect(error.reason._tag).toBe("QuotaExceeded")
      return error
    }
    const hour = 3_600
    const now = Math.floor(Date.now() / 1000)

    // The reset is an hour away; the bounds only allow for the time this test takes to run.
    const waiting = spent({ resetsAt: now + hour, assistantError: false, result: "" })
    expect(waiting.message).toStartWith("Claude Code subscription limit reached (five hour). Resets at ")
    expect(waiting.retryAfterMs).toBeGreaterThan((hour - 60) * 1000)
    expect(waiting.retryAfterMs).toBeLessThanOrEqual(hour * 1000)
    // Plugins read the refused window and its reset from the session error instead of the message text.
    const body = toSessionError(waiting).response?.body
    expect(JSON.parse(body ?? "")).toEqual({ status: "rejected", rateLimitType: "five_hour", resetsAt: now + hour })

    // A window that has already reset leaves nothing to wait for.
    expect(spent({ resetsAt: now - hour, assistantError: true, result: "Weekly limit reached." }).retryAfterMs).toBe(0)

    // Claude Code names the limit without reporting its window, so there is no reset to carry.
    const unknown = spent({ assistantError: true, result: "Weekly limit reached." })
    expect(unknown.message).toBe("Weekly limit reached.")
    expect(unknown.retryAfterMs).toBeUndefined()
    expect(toSessionError(unknown).response).toBeUndefined()
  })
  test("empty successes after API retries report the terminal HTTP status", () => {
    for (const status of [500, 529]) {
      const convert = ConvertClaudeStream.make([])
      const result = {
        ...Recorder.result("text"),
        subtype: "success",
        is_error: false,
        result: "",
        api_error_status: status,
      } as const
      const parts = convert(result)
      if (parts[0]?.type !== "error") throw new Error("Expected an API error")
      expect(String(parts[0].error)).toContain(String(status))
      expect(String(parts[0].error)).toContain("retries")
      expect(parts.some((part) => part.type === "finish")).toBe(false)
    }
    const empty = {
      ...Recorder.result("text"),
      subtype: "success",
      result: "",
      is_error: false,
      api_error_status: null,
    } as const
    expect(ConvertClaudeStream.make([])(empty).at(-1)?.type).toBe("finish")
  })
})
