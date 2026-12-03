export * as AcpConvert from "./convert.js"

import type { LanguageModelV3FinishReason, LanguageModelV3StreamPart, LanguageModelV3Usage } from "@ai-sdk/provider"
import path from "path"
import type { SessionUpdate, StopReason, Usage } from "@agentclientprotocol/sdk"

const FINISH: Record<StopReason, LanguageModelV3FinishReason["unified"]> = {
  end_turn: "stop",
  max_tokens: "length",
  max_turn_requests: "other",
  refusal: "content-filter",
  cancelled: "other",
}

/** Tool kinds that touch files. */
const TOUCH = new Set(["read", "edit", "delete", "move"])

/** Turns one prompt turn's `session/update` notifications into AI SDK stream parts. */
export function make() {
  const open = { kind: undefined as "text" | "reasoning" | undefined, id: "", count: 0 }
  const titles = new Map<string, string>()
  const kinds = new Map<string, string>()
  const context = { used: undefined as number | undefined }

  const close = (): LanguageModelV3StreamPart[] => {
    if (open.kind === undefined) return []
    const part: LanguageModelV3StreamPart = { type: `${open.kind}-end`, id: open.id }
    open.kind = undefined
    return [part]
  }

  const write = (kind: "text" | "reasoning", delta: string): LanguageModelV3StreamPart[] => {
    if (delta === "") return []
    if (open.kind === kind) return [{ type: `${kind}-delta`, id: open.id, delta }]
    const closed = close()
    open.kind = kind
    open.id = `acp-${open.count++}`
    return [...closed, { type: `${kind}-start`, id: open.id }, { type: `${kind}-delta`, id: open.id, delta }]
  }

  return {
    update(update: SessionUpdate): LanguageModelV3StreamPart[] {
      switch (update.sessionUpdate) {
        case "agent_message_chunk":
          return update.content.type === "text" ? write("text", update.content.text) : []
        case "agent_thought_chunk":
          return update.content.type === "text" ? write("reasoning", update.content.text) : []
        case "tool_call":
        case "tool_call_update": {
          // Shown as reasoning only: opencode must never execute the harness's tools.
          const title = update.title ?? titles.get(update.toolCallId)
          if (update.title) titles.set(update.toolCallId, update.title)
          if (!title || !update.status) return []
          return write("reasoning", `⇄ ${title} (${update.status})\n`)
        }
        case "usage_update":
          context.used = update.used
          return []
        default:
          return []
      }
    },
    /**
     * Absolute paths a tool call reads or changes, from its `locations`. A call announces its kind and a later update
     * may add locations without repeating it, so kinds are remembered by call. Relative paths are not guessable here
     * and the protocol requires absolute ones, so they are dropped.
     */
    touched(update: SessionUpdate): string[] {
      if (update.sessionUpdate !== "tool_call" && update.sessionUpdate !== "tool_call_update") return []
      if (update.kind) kinds.set(update.toolCallId, update.kind)
      if (!TOUCH.has(kinds.get(update.toolCallId) ?? "")) return []
      return (update.locations ?? []).map((location) => location.path).filter((file) => path.isAbsolute(file))
    },
    finish(stopReason: StopReason, usage?: Usage | null): LanguageModelV3StreamPart[] {
      return [
        ...close(),
        {
          type: "finish",
          finishReason: { unified: FINISH[stopReason], raw: stopReason },
          usage: toUsage(usage, context.used),
        },
      ]
    },
  }
}

function toUsage(usage: Usage | null | undefined, used: number | undefined): LanguageModelV3Usage {
  if (!usage) {
    return {
      inputTokens: { total: used, noCache: undefined, cacheRead: undefined, cacheWrite: undefined },
      outputTokens: { total: undefined, text: undefined, reasoning: undefined },
    }
  }
  const read = usage.cachedReadTokens ?? 0
  const write = usage.cachedWriteTokens ?? 0
  const reasoning = usage.thoughtTokens ?? 0
  return {
    inputTokens: {
      total: usage.inputTokens,
      noCache: Math.max(0, usage.inputTokens - read - write),
      cacheRead: usage.cachedReadTokens ?? undefined,
      cacheWrite: usage.cachedWriteTokens ?? undefined,
    },
    outputTokens: { total: usage.outputTokens, text: Math.max(0, usage.outputTokens - reasoning), reasoning },
  }
}
