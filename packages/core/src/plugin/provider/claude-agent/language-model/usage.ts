export * as ClaudeUsage from "./usage.js"

import type { LanguageModelV3Usage } from "@ai-sdk/provider"

interface Usage {
  readonly input_tokens?: number | null
  readonly cache_read_input_tokens?: number | null
  readonly cache_creation_input_tokens?: number | null
  readonly cache_creation?: {
    readonly ephemeral_1h_input_tokens: number
    readonly ephemeral_5m_input_tokens: number
  } | null
  readonly output_tokens?: number
  readonly output_tokens_details?: { readonly thinking_tokens?: number } | null
}

export function make() {
  const messages = new Map<string, { input: number; read: number; write: number; output: number; reasoning: number }>()
  let last: string | undefined
  let creation: Usage["cache_creation"]

  function update(id: string, usage: Usage) {
    const saved = messages.get(id)
    const counts = saved ?? { input: 0, read: 0, write: 0, output: 0, reasoning: 0 }
    if (!saved) {
      messages.set(id, counts)
      last = id
      creation = undefined
    }
    // The final delta often omits the breakdown sent with message_start.
    if (id === last && usage.cache_creation) creation = usage.cache_creation
    counts.input = Math.max(counts.input, usage.input_tokens ?? 0)
    counts.read = Math.max(counts.read, usage.cache_read_input_tokens ?? 0)
    counts.write = Math.max(counts.write, usage.cache_creation_input_tokens ?? 0)
    counts.output = Math.max(counts.output, usage.output_tokens ?? 0)
    counts.reasoning = Math.max(counts.reasoning, usage.output_tokens_details?.thinking_tokens ?? 0)
  }

  return {
    update,
    result(usage: Usage) {
      // Result usage sums the whole turn; only apply it when there was a single model call.
      if (messages.size <= 1) update(last ?? "result", usage)
    },
    snapshot(): LanguageModelV3Usage {
      let output = 0
      let reasoning = 0
      for (const counts of messages.values()) {
        output += counts.output
        reasoning += counts.reasoning
      }
      // Context occupancy is the last API call's input, not the sum of repeated contexts.
      const lastCall = last === undefined ? undefined : messages.get(last)
      const inputTotal = lastCall ? lastCall.input + lastCall.read + lastCall.write : undefined
      return {
        ...(creation && { raw: { cache_creation: creation } }),
        inputTokens: {
          total: inputTotal,
          noCache: lastCall?.input,
          cacheRead: lastCall?.read,
          cacheWrite: lastCall?.write,
        },
        outputTokens: { total: output, reasoning, text: output - reasoning },
      }
    },
  }
}
