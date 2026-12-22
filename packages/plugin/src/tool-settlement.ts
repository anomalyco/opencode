import type { LanguageModelV3CallOptions, LanguageModelV3StreamPart } from "@ai-sdk/provider"
import type { Tool } from "@opencode/schema/tool"

export type ToolSettlement =
  | { status: "completed"; content: readonly Tool.Content[]; metadata?: Tool.Metadata }
  | { status: "error"; message: string }
  | { status: "interrupted" }

/** Check the current doStream invocation before waiting for native results. */
export function experimentalSupportsToolSettlement(options: LanguageModelV3CallOptions) {
  return Object.getOwnPropertyDescriptor(options, Symbol.for("@opencode/plugin/tool-settlement"))?.value === true
}

/** Consume this local result in the current stream instead of requesting a follow-up model step. */
export function experimentalToolSettlement<T extends Extract<LanguageModelV3StreamPart, { type: "tool-call" }>>(
  part: T,
  callback: (result: ToolSettlement) => void,
): T {
  return Object.defineProperty(part, Symbol.for("@opencode/plugin/tool-settlement"), { value: callback })
}
