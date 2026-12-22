import type { LanguageModelV3StreamPart } from "@ai-sdk/provider"

/**
 * Experimental: attach a process-local withdrawal signal to an ordinary V3 tool call.
 * This property is not serialized and may change without compatibility guarantees.
 */
export function experimentalToolWithdrawal<T extends Extract<LanguageModelV3StreamPart, { type: "tool-call" }>>(
  part: T,
  signal: AbortSignal,
): T {
  return Object.defineProperty(part, Symbol.for("@opencode/plugin/tool-withdrawal"), { value: signal })
}
