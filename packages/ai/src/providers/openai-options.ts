import { mergeNativeOptions, type Capabilities, type NativeOptions } from "../schema/index.js"
import type { Options, ResponseIncludable, ServiceTier } from "../protocols/utils/open-responses-options.js"
import type { ContextManagement, Experimental, ReasoningContext, ReasoningMode } from "../protocols/openai-responses.js"

// Mirrors OpenAI's `ResponseIncludable` union from the official SDK. Keep this
// in lockstep with `openai-node/src/resources/responses/responses.ts`.
export type OpenAIResponseIncludable = ResponseIncludable
// Mirrors OpenAI's `ServiceTier` union from the official SDK.
export type OpenAIServiceTier = ServiceTier | "scale" | "fast" | "ultrafast"

export type OpenAIOptionsInput = Omit<Options, "serviceTier"> & {
  /** Advanced in-band compaction. The caller owns checkpoint persistence and recovery. */
  readonly contextManagement?: ContextManagement
  readonly reasoningMode?: ReasoningMode
  readonly reasoningContext?: ReasoningContext
  readonly serviceTier?: OpenAIServiceTier
  /**
   * Experimental, Responses only: may change without compatibility guarantees. `persistentReasoning` turns on OpenAI's
   * persistent reasoning (beta): the request sends no effort and adds the hosted clock tool.
   */
  readonly experimental?: Experimental
  readonly [key: string]: unknown
}

export type OpenAINativeOptionsInput = OpenAIOptionsInput

const definedEntries = (input: Record<string, unknown>) =>
  Object.entries(input).filter((entry) => entry[1] !== undefined)

const openAINativeOptions = (options: OpenAIOptionsInput | undefined): NativeOptions | undefined => {
  const result = Object.fromEntries(
    definedEntries({
      store: options?.store,
      reasoningEffort: options?.reasoningEffort,
      reasoningSummary: options?.reasoningSummary,
      include: options?.include,
      textVerbosity: options?.textVerbosity,
      serviceTier: options?.serviceTier,
    }),
  )
  if (Object.keys(result).length === 0) return undefined
  return result
}

export const gpt5DefaultOptions = (modelID: string, capabilities?: Capabilities): NativeOptions | undefined => {
  if (capabilities?.reasoning?.supported === false) return undefined
  const id = modelID.toLowerCase()
  if (!id.includes("gpt-5") || id.includes("gpt-5-chat") || id.includes("gpt-5-pro")) return undefined
  return openAINativeOptions({
    reasoningEffort: "medium",
    reasoningSummary: "auto",
  })
}

export const openAIDefaultOptions = (modelID: string, capabilities?: Capabilities): NativeOptions | undefined =>
  mergeNativeOptions(openAINativeOptions({ store: false }), gpt5DefaultOptions(modelID, capabilities))
