import { Effect, Option, Schema, Stream } from "effect"
import { Tool } from "@opencode/schema/tool"
import { Api } from "../api.js"
import type { EndpointInput } from "../route/endpoint.js"
import { Protocol } from "../route/protocol.js"
import { HttpTransport } from "../route/transport/http.js"
import type { Transport, TransportExecution, TransportPrepareInput } from "../route/transport/index.js"
import {
  AIError,
  StreamEvent,
  Usage,
  type FinishReason,
  type LLMRequest,
  type MediaPart,
  type NativeMetadata,
  type NativeOptions,
  type TextPart,
  type ToolCallPart,
  type ToolDefinition,
} from "../schema/index.js"
import { reportedCode } from "../utils/provider-codes.js"
import { classifyProviderFailure } from "../provider-error.js"
import { Media } from "../media.js"
import { JsonObject, knownString, lenient, optionalNull, ProviderShared } from "./shared.js"
import { GeminiGenerateContent } from "./utils/gemini-generate-content.js"
import { Lifecycle } from "./utils/lifecycle.js"

const ADAPTER = "gemini"
const CONTINUATION = "CONTINUATION"
// Matches Google's GenAI SDKs (Python, JS, and Go).
const MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS = 3
// Google documents this sentinel for replaying function calls after their original signature was lost.
const SKIP_THOUGHT_SIGNATURE_VALIDATOR = "skip_thought_signature_validator"
// Gemini 2.5 rejects a budget under the model's minimum: 512 on Flash-Lite, the highest, and 128 on Pro.
const MIN_THINKING_BUDGET = 512
export const DEFAULT_BASE_URL = "https://generativelanguage.googleapis.com/v1beta"

// Gemini 3 accepts media nested inside function responses; matched Gemini 2.5 variants reject it,
// so their tool-result attachments lower as a separate user turn instead.
const routesLegacyToolMedia = (modelID: string) => /gemini-2[.-]5(?:[.-]|$)/i.test(modelID)

// Blacklist: Gemini 1.x/2.x ignore or reject explicit function call ids.
// Every other model id (Gemini 3+, gemma, anything unrecognized) gets them.
const omitsFunctionCallIds = (modelID: string) => {
  const match = /^gemini(?:-live)?-(\d+)/i.exec(modelID)
  return match !== null && Number(match[1]) < 3
}

/** Caller-facing provider options; unknown keys are accepted and ignored. */
export type OptionsInput = NativeOptions & typeof Options.Encoded
export type NativeOptionsInput = OptionsInput

// =============================================================================
// Request Body
// =============================================================================
// Gemini is known to send explicit `null` for optional streaming fields
// (usage counts, flags, whole subtrees), so every response-side optional uses
// `optionalNull` instead of bare `Schema.optional`. The same part types
// shape the outbound request body.
const GeminiTextPart = Schema.Struct({
  text: Schema.String,
  thought: optionalNull(Schema.Boolean),
  thoughtSignature: optionalNull(Schema.String),
})

const GeminiInlineDataPart = Schema.Struct({
  inlineData: Schema.Struct({
    mimeType: Schema.String,
    data: Schema.String,
  }),
  thoughtSignature: optionalNull(Schema.String),
})
type GeminiInlineDataPart = Schema.Schema.Type<typeof GeminiInlineDataPart>

const GeminiFileDataPart = Schema.Struct({
  fileData: Schema.Struct({
    mimeType: Schema.String,
    fileUri: Schema.String,
  }),
})

const GeminiFunctionCallPart = Schema.Struct({
  functionCall: Schema.Struct({
    id: optionalNull(Schema.String),
    name: Schema.String,
    args: Schema.optional(Schema.Unknown),
  }),
  thoughtSignature: optionalNull(Schema.String),
})

const GeminiFunctionResponsePart = Schema.Struct({
  functionResponse: Schema.Struct({
    id: Schema.optional(Schema.String),
    name: Schema.String,
    response: Schema.Unknown,
    parts: Schema.optional(Schema.Array(GeminiInlineDataPart)),
  }),
})

const GeminiExecutableCode = Schema.Struct({
  id: optionalNull(Schema.String),
  language: Schema.String,
  code: Schema.String,
})
const decodeExecutableCode = Schema.decodeUnknownOption(GeminiExecutableCode)

const GeminiExecutableCodePart = Schema.Struct({
  executableCode: GeminiExecutableCode,
  thoughtSignature: optionalNull(Schema.String),
})

const GeminiCodeExecutionResult = Schema.Struct({
  id: optionalNull(Schema.String),
  outcome: Schema.String,
  output: optionalNull(Schema.String),
})
const decodeCodeExecutionResult = Schema.decodeUnknownOption(GeminiCodeExecutionResult)

const GeminiCodeExecutionResultPart = Schema.Struct({
  codeExecutionResult: GeminiCodeExecutionResult,
  thoughtSignature: optionalNull(Schema.String),
})

const GeminiContentPart = Schema.Union([
  GeminiTextPart,
  GeminiInlineDataPart,
  GeminiFileDataPart,
  GeminiFunctionCallPart,
  GeminiFunctionResponsePart,
  GeminiExecutableCodePart,
  GeminiCodeExecutionResultPart,
])
const decodeGeminiContentPart = Schema.decodeUnknownOption(GeminiContentPart)

type GeminiContentPart = typeof GeminiContentPart.Type
type GeminiContent = {
  readonly role?: "user" | "model" | null
  readonly parts?: ReadonlyArray<GeminiContentPart> | null
}

const GeminiResponseContent = Schema.Struct({
  // Intentionally strict: do not loosen without asking the owner.
  role: optionalNull(Schema.Literals(["user", "model"])),
  parts: optionalNull(Schema.Array(Schema.Unknown)),
})

const GeminiThinkingLevel = knownString<"minimal" | "low" | "medium" | "high">()
// =============================================================================
// Provider Options
// =============================================================================
// Malformed fields are dropped rather than failing the request; a `thinkingConfig`
// object that omits `includeThoughts` asks for thoughts.
const GeminiThinkingConfigInput = Schema.Struct({
  thinkingBudget: lenient(Schema.Number),
  includeThoughts: lenient(Schema.Boolean),
  thinkingLevel: lenient(GeminiThinkingLevel),
})
const Options = Schema.Struct({
  cachedContent: lenient(Schema.String),
  safetySettings: lenient(Schema.Array(GeminiGenerateContent.SafetySetting)),
  serviceTier: lenient(knownString<"standard" | "flex" | "priority">()),
  thinkingConfig: lenient(GeminiThinkingConfigInput),
})
const decodeOptions = ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))

type GeminiTool =
  | {
      readonly functionDeclarations: ReadonlyArray<{
        readonly name: string
        readonly description: string
        readonly parametersJsonSchema: JsonObject
      }>
    }
  | {
      readonly googleSearch: {
        readonly searchTypes?: {
          readonly webSearch?: Record<string, never>
          readonly imageSearch?: Record<string, never>
        }
      }
    }
  | { readonly urlContext: Record<string, never> }
  | { readonly codeExecution: Record<string, never> }

export type GeminiBody = {
  readonly cachedContent?: string
  readonly contents: ReadonlyArray<GeminiContent>
  readonly labels?: Readonly<Record<string, string>>
  readonly safetySettings?: ReadonlyArray<typeof GeminiGenerateContent.SafetySetting.Type>
  readonly serviceTier?: string
  readonly systemInstruction?: { readonly parts: ReadonlyArray<{ readonly text: string }> }
  readonly tools?: ReadonlyArray<GeminiTool>
  readonly toolConfig?: {
    readonly functionCallingConfig: {
      readonly mode: "AUTO" | "NONE" | "ANY"
      readonly allowedFunctionNames?: ReadonlyArray<string>
    }
  }
  readonly generationConfig?: {
    readonly maxOutputTokens?: number
    readonly temperature?: number
    readonly topP?: number
    readonly topK?: number
    readonly frequencyPenalty?: number
    readonly presencePenalty?: number
    readonly seed?: number
    readonly stopSequences?: ReadonlyArray<string>
    readonly thinkingConfig?: {
      readonly thinkingBudget?: number
      readonly includeThoughts?: boolean
      readonly thinkingLevel?: typeof GeminiThinkingLevel.Type
    }
  }
  readonly continuationToken?: string
}

const GeminiUsage = Schema.StructWithRest(
  Schema.Struct({
    cachedContentTokenCount: optionalNull(Schema.Number),
    thoughtsTokenCount: optionalNull(Schema.Number),
    promptTokenCount: optionalNull(Schema.Number),
    toolUsePromptTokenCount: optionalNull(Schema.Number),
    candidatesTokenCount: optionalNull(Schema.Number),
    totalTokenCount: optionalNull(Schema.Number),
    ...ProviderShared.ReportedBilling.fields,
  }),
  [JsonObject],
)
type GeminiUsage = Schema.Schema.Type<typeof GeminiUsage>

const GeminiCandidate = Schema.Struct({
  content: optionalNull(GeminiResponseContent),
  finishReason: optionalNull(Schema.String),
})

const GeminiPromptFeedback = Schema.StructWithRest(
  Schema.Struct({
    blockReason: optionalNull(Schema.String),
    blockReasonMessage: optionalNull(Schema.String),
    safetyRatings: optionalNull(Schema.Unknown),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)
type GeminiPromptFeedback = Schema.Schema.Type<typeof GeminiPromptFeedback>

const GeminiError = Schema.StructWithRest(
  Schema.Struct({
    code: lenient(Schema.Number),
    message: lenient(Schema.String),
    status: lenient(Schema.String),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)

const GeminiEvent = Schema.Struct({
  error: Schema.optional(GeminiError),
  candidates: optionalNull(Schema.Array(GeminiCandidate)),
  promptFeedback: optionalNull(GeminiPromptFeedback),
  usageMetadata: optionalNull(GeminiUsage),
})
type GeminiEvent = Schema.Schema.Type<typeof GeminiEvent>

interface ParserState {
  readonly route: string
  readonly metadataKey: string
  readonly finishReason?: string
  readonly hasToolCalls: boolean
  readonly promptFeedback?: GeminiPromptFeedback
  readonly usage?: GeminiUsage
  /** Usage of the earlier requests of a response Gemini continued across requests. */
  readonly continuedUsage?: ReadonlyArray<GeminiUsage>
  readonly lifecycle: Lifecycle.State
  readonly reasoningSignature?: string
  readonly textSignature?: string
  readonly reasoningId?: string
  readonly textId?: string
  readonly nextReasoningId: number
  readonly nextTextId: number
  readonly seenCallIds?: ReadonlySet<string>
  readonly lastCodeExecutionId?: string
}

// =============================================================================
// Request Lowering
// =============================================================================
// Tool schemas go in `parametersJsonSchema`, which accepts standard JSON Schema.
const lowerTool = (tool: ToolDefinition) => ({
  name: tool.name,
  description: tool.description,
  parametersJsonSchema: tool.inputSchema,
})

const lowerHostedTool = Effect.fnUntraced(function* (tool: ToolDefinition, native: Readonly<Record<string, unknown>>) {
  const hosted = yield* GeminiGenerateContent.nativeTool("Gemini", tool.name, native)
  if (hosted.type === "url_context") return { urlContext: {} } satisfies GeminiTool
  if (hosted.type === "code_execution") return { codeExecution: {} } satisfies GeminiTool
  if (hosted.search_types === undefined) return { googleSearch: {} } satisfies GeminiTool
  let webSearch: Record<string, never> | undefined
  let imageSearch: Record<string, never> | undefined
  for (const entry of hosted.search_types) {
    if (entry === "web_search") webSearch = {}
    else if (entry === "image_search") imageSearch = {}
    else return yield* ProviderShared.invalidRequest(`Gemini google_search does not support searchType "${entry}"`)
  }
  return {
    googleSearch: {
      searchTypes: {
        ...(webSearch ? { webSearch } : {}),
        ...(imageSearch ? { imageSearch } : {}),
      },
    },
  } satisfies GeminiTool
})

const lowerToolConfig = (toolChoice: NonNullable<LLMRequest["toolChoice"]>) =>
  ProviderShared.matchToolChoice(toolChoice, {
    auto: () => ({ functionCallingConfig: { mode: "AUTO" as const } }),
    none: () => ({ functionCallingConfig: { mode: "NONE" as const } }),
    required: () => ({ functionCallingConfig: { mode: "ANY" as const } }),
    tool: (name) => ({ functionCallingConfig: { mode: "ANY" as const, allowedFunctionNames: [name] } }),
  })

const lowerContentPart = Effect.fnUntraced(function* (part: TextPart | MediaPart) {
  if (part.type === "text") return { text: part.text }
  return yield* GeminiGenerateContent.mediaPart("Gemini", part.media)
})

const nativeMetadata = (key: string, metadata: Record<string, unknown>): NativeMetadata => ({ [key]: metadata })

const signatureMetadata = (key: string, signature: string | undefined) =>
  signature ? nativeMetadata(key, { thoughtSignature: signature }) : undefined

const thoughtSignature = (metadata: NativeMetadata | undefined, key: string) => {
  const value = metadata?.[key]
  return typeof value?.thoughtSignature === "string" ? value.thoughtSignature : undefined
}

const lowerToolCall = (part: ToolCallPart, omitIds: boolean, metadataKey: string) => ({
  functionCall: { ...(omitIds ? {} : { id: part.id }), name: part.name, args: part.input },
  thoughtSignature: thoughtSignature(part.native, metadataKey),
})

const lowerMessages = Effect.fnUntraced(function* (request: LLMRequest) {
  const contents: GeminiContent[] = []
  const metadataKey = request.model.api.metadataKey ?? request.model.provider
  const omitCallIds = omitsFunctionCallIds(request.model.id)
  const legacyToolMedia = routesLegacyToolMedia(request.model.id)
  let pendingMedia: Array<GeminiInlineDataPart | typeof GeminiFileDataPart.Type> | undefined
  const flushMedia = () => {
    if (!pendingMedia) return
    contents.push({ role: "user", parts: [{ text: "Attached media from tool result:" }, ...pendingMedia] })
    pendingMedia = undefined
  }

  for (const message of request.messages) {
    if (message.role !== "tool") flushMedia()
    if (message.role === "system") {
      const part = yield* ProviderShared.wrappedSystemUpdate("Gemini", message)
      const previous = contents.at(-1)
      // Gemini rejects a continuation whose function-response turn carries extra
      // parts, so an update after a tool result starts its own user turn.
      if (previous?.role === "user" && !(previous.parts ?? []).some((item) => "functionResponse" in item))
        contents[contents.length - 1] = { role: "user", parts: [...(previous.parts ?? []), { text: part.text }] }
      else contents.push({ role: "user", parts: [{ text: part.text }] })
      continue
    }

    if (message.role === "user") {
      const parts: Array<GeminiContentPart> = []
      for (const part of message.content) {
        parts.push(yield* lowerContentPart(part))
      }
      contents.push({ role: "user", parts })
      continue
    }

    if (message.role === "assistant") {
      const parts: Array<GeminiContentPart> = []
      // Parallel Gemini 3 calls may carry one signature on the first call; unsigned sibling calls are valid.
      let hasSignedToolCall = false
      for (const part of message.content) {
        if (part.type === "tool-result" && part.providerExecuted === true) {
          const decoded =
            part.name === "code_execution" && part.result.type === "json"
              ? decodeCodeExecutionResult(part.result.value)
              : Option.none()
          if (Option.isNone(decoded))
            return yield* ProviderShared.invalidRequest(
              `Gemini does not support replaying provider-executed tool result "${part.name}"`,
            )
          parts.push({
            codeExecutionResult: {
              outcome: decoded.value.outcome,
              ...(decoded.value.output == null ? {} : { output: decoded.value.output }),
            },
            thoughtSignature: thoughtSignature(part.native, metadataKey),
          })
          continue
        }
        if (!ProviderShared.supportsContent(part, ["text", "reasoning", "tool-call", "media"]))
          return yield* ProviderShared.unsupportedContent("Gemini", "assistant", [
            "text",
            "reasoning",
            "tool-call",
            "media",
          ])
        if (part.type === "text") {
          parts.push({ text: part.text, thoughtSignature: thoughtSignature(part.native, metadataKey) })
          continue
        }
        // Generated images replay as model-role inline data so multi-turn image editing keeps the prior output.
        if (part.type === "media") {
          const lowered = yield* lowerContentPart(part)
          parts.push({ ...lowered, thoughtSignature: thoughtSignature(part.native, metadataKey) })
          continue
        }
        if (part.type === "reasoning") {
          parts.push({
            text: part.text,
            thought: true,
            thoughtSignature: thoughtSignature(part.native, metadataKey),
          })
          continue
        }
        if (part.type === "tool-call") {
          if (part.providerExecuted === true) {
            const decoded = part.name === "code_execution" ? decodeExecutableCode(part.input) : Option.none()
            if (Option.isNone(decoded))
              return yield* ProviderShared.invalidRequest(
                `Gemini does not support replaying provider-executed tool call "${part.name}"`,
              )
            parts.push({
              executableCode: { language: decoded.value.language, code: decoded.value.code },
              thoughtSignature: thoughtSignature(part.native, metadataKey),
            })
            continue
          }
          const lowered = lowerToolCall(part, omitCallIds, metadataKey)
          const signature = lowered.thoughtSignature
          parts.push({
            ...lowered,
            thoughtSignature: signature ?? (!hasSignedToolCall ? SKIP_THOUGHT_SIGNATURE_VALIDATOR : undefined),
          })
          if (signature !== undefined) hasSignedToolCall = true
          continue
        }
      }
      contents.push({ role: "model", parts })
      continue
    }

    const parts: Array<GeminiContentPart> = []
    for (const part of message.content) {
      if (part.result.type !== "content") {
        parts.push({
          functionResponse: {
            ...(omitCallIds ? {} : { id: part.id }),
            name: part.name,
            response: {
              name: part.name,
              content: ProviderShared.toolResultText(part),
            },
          },
        })
        continue
      }
      const content: ReadonlyArray<Tool.Content> = part.result.value
      const text = content.filter((item) => item.type === "text").map((item) => item.text)
      const media: GeminiInlineDataPart[] = []
      for (const item of content) {
        if (item.type === "text") continue
        const value = yield* GeminiGenerateContent.mediaPart("Gemini", GeminiGenerateContent.toolMedia(item))
        // Nested fileData can be accepted without the model seeing the video, even on newer Gemini models.
        if (legacyToolMedia || "fileData" in value) (pendingMedia ??= []).push(value)
        else media.push(value)
      }
      parts.push({
        functionResponse: {
          ...(omitCallIds ? {} : { id: part.id }),
          name: part.name,
          response: {
            name: part.name,
            content: text.join("\n"),
          },
          parts: media.length === 0 ? undefined : media,
        },
      })
    }
    // Gemini requires every response to a parallel call batch in one user turn,
    // so consecutive tool results join the open function-response turn.
    const previous = contents.at(-1)
    if (previous?.role === "user" && (previous.parts ?? []).some((item) => "functionResponse" in item))
      contents[contents.length - 1] = { role: "user", parts: [...(previous.parts ?? []), ...parts] }
    else contents.push({ role: "user", parts })
  }

  flushMedia()
  return contents
})

const fromRequest = Effect.fn("Gemini.fromRequest")(function* (
  request: LLMRequest,
): Effect.fn.Return<GeminiBody, AIError> {
  const definitions = ProviderShared.flattenTools(request.tools)
  const functionDeclarations: Array<ReturnType<typeof lowerTool>> = []
  const hostedTools: GeminiTool[] = []
  for (const tool of definitions) {
    if (tool.native === undefined) functionDeclarations.push(lowerTool(tool))
    else hostedTools.push(yield* lowerHostedTool(tool, tool.native))
  }
  const tools: GeminiTool[] = [...(functionDeclarations.length > 0 ? [{ functionDeclarations }] : []), ...hostedTools]
  const options = yield* decodeOptions(request.native ?? {})
  const generationConfig = {
    maxOutputTokens: request.maxTokens,
    temperature: request.temperature,
    topP: request.topP,
    topK: request.topK,
    frequencyPenalty: request.frequencyPenalty,
    presencePenalty: request.presencePenalty,
    seed: request.seed,
    stopSequences: request.stop,
    // Gemini accepts a budget above `maxOutputTokens`, but thinking then leaves the answer empty.
    thinkingConfig:
      options.thinkingConfig === undefined
        ? undefined
        : {
            ...options.thinkingConfig,
            includeThoughts: options.thinkingConfig.includeThoughts ?? true,
            thinkingBudget:
              options.thinkingConfig.thinkingBudget === undefined
                ? undefined
                : ProviderShared.fitThinkingBudget(
                    options.thinkingConfig.thinkingBudget,
                    request.maxTokens,
                    MIN_THINKING_BUDGET,
                  ),
          },
  }

  return {
    cachedContent: options.cachedContent,
    contents: yield* lowerMessages(request),
    safetySettings: options.safetySettings,
    serviceTier: options.serviceTier,
    systemInstruction:
      request.system.length === 0 ? undefined : { parts: request.system.map((part) => ({ text: part.text })) },
    tools: tools.length > 0 ? tools : undefined,
    toolConfig: functionDeclarations.length > 0 && request.toolChoice ? lowerToolConfig(request.toolChoice) : undefined,
    generationConfig: Object.values(generationConfig).some((value) => value !== undefined)
      ? generationConfig
      : undefined,
  }
})

// =============================================================================
// Stream Parsing
// =============================================================================
// Gemini reports `promptTokenCount` with a `cachedContentTokenCount` subset;
// `toolUsePromptTokenCount` is additional billed input. `candidatesTokenCount` is *exclusive*
// of `thoughtsTokenCount` — visible-only, not a total — so we sum the two
// to produce the inclusive `outputTokens` the rest of the contract expects.
const mapUsage = (
  usage: GeminiUsage | undefined,
  metadataKey: string,
  metadata: Record<string, unknown> = usage ?? {},
) => {
  if (!usage) return undefined
  // Explicit provider nulls decode as `null`; normalize to `undefined` so the
  // token arithmetic below treats them like absent counts.
  const promptTokens = ProviderShared.sumTokens(
    usage.promptTokenCount ?? undefined,
    usage.toolUsePromptTokenCount ?? undefined,
  )
  const cached = usage.cachedContentTokenCount ?? undefined
  const thoughts = usage.thoughtsTokenCount ?? undefined
  const visible = usage.candidatesTokenCount ?? undefined
  const nonCached = ProviderShared.subtractTokens(promptTokens, cached)
  // `candidatesTokenCount` is visible-only; sum with thoughts to produce the
  // inclusive `outputTokens` the contract expects. Only compute the total
  // when the visible component is reported — otherwise we'd fabricate an
  // inclusive number from a partial breakdown.
  const outputTokens = visible !== undefined ? visible + (thoughts ?? 0) : undefined
  return new Usage({
    inputTokens: promptTokens,
    outputTokens,
    nonCachedInputTokens: nonCached,
    cacheReadInputTokens: cached,
    reasoningTokens: thoughts,
    totalTokens: ProviderShared.totalTokens(promptTokens, outputTokens, usage.totalTokenCount ?? undefined),
    cost: usage.cost == null ? undefined : ProviderShared.charged(usage.cost),
    native: nativeMetadata(metadataKey, metadata),
  })
}

// Continued requests retain the first request's input instead of summing re-billed prompts.
// Complete billed counts, including tool-use prompts from later requests, remain in provider metadata.
const mapContinuedUsage = (requests: ReadonlyArray<GeminiUsage>, metadataKey: string) => {
  const sum = (field: keyof typeof GeminiUsage.schema.fields) =>
    ProviderShared.sumTokens(...requests.map((usage) => usage[field] ?? undefined))
  return mapUsage(
    {
      promptTokenCount: requests[0].promptTokenCount,
      toolUsePromptTokenCount: requests[0].toolUsePromptTokenCount,
      cachedContentTokenCount: requests[0].cachedContentTokenCount,
      candidatesTokenCount: sum("candidatesTokenCount"),
      thoughtsTokenCount: sum("thoughtsTokenCount"),
      // Every continued request is billed on its own.
      cost: sum("cost"),
    },
    metadataKey,
    {
      promptTokenCount: sum("promptTokenCount"),
      toolUsePromptTokenCount: sum("toolUsePromptTokenCount"),
      cachedContentTokenCount: sum("cachedContentTokenCount"),
      candidatesTokenCount: sum("candidatesTokenCount"),
      thoughtsTokenCount: sum("thoughtsTokenCount"),
      totalTokenCount: sum("totalTokenCount"),
      requests: requests.length,
    },
  )
}

const terminalFinishReason = (finishReason: string | null | undefined) =>
  finishReason && finishReason !== "FINISH_REASON_UNSPECIFIED" ? finishReason : undefined

const RECOVERABLE_FINISH_REASONS = new Set(["MALFORMED_RESPONSE", "MALFORMED_FUNCTION_CALL", "UNEXPECTED_TOOL_CALL"])

const mapFinishReason = (finishReason: string | undefined, hasToolCalls: boolean): FinishReason => {
  if (finishReason === undefined) return hasToolCalls ? "tool-calls" : "unknown"
  if (finishReason === "STOP") return hasToolCalls ? "tool-calls" : "stop"
  if (finishReason === "MAX_TOKENS") return "length"
  if (GeminiGenerateContent.contentFiltered(finishReason)) return "content-filter"
  if (
    finishReason === "MALFORMED_FUNCTION_CALL" ||
    finishReason === "UNEXPECTED_TOOL_CALL" ||
    finishReason === "NO_IMAGE" ||
    finishReason === "TOO_MANY_TOOL_CALLS" ||
    finishReason === "MISSING_THOUGHT_SIGNATURE" ||
    finishReason === "MALFORMED_RESPONSE"
  )
    return "error"
  return "unknown"
}

const finish = (state: ParserState): ReadonlyArray<StreamEvent> => {
  // `?? undefined` normalizes an explicit `null` blockReason back to absent so
  // the "nothing to finish" check below keeps its meaning.
  const promptBlockReason =
    state.finishReason === undefined ? (state.promptFeedback?.blockReason ?? undefined) : undefined
  const finishReason = state.finishReason ?? promptBlockReason
  if (finishReason === undefined && state.usage === undefined && state.continuedUsage === undefined) return []

  const events: StreamEvent[] = []
  let lifecycle = state.lifecycle
  if (state.reasoningId !== undefined)
    lifecycle = Lifecycle.reasoningEnd(
      lifecycle,
      events,
      state.reasoningId,
      signatureMetadata(state.metadataKey, state.reasoningSignature),
    )
  if (state.textId !== undefined)
    lifecycle = Lifecycle.textEnd(
      lifecycle,
      events,
      state.textId,
      signatureMetadata(state.metadataKey, state.textSignature),
    )
  Lifecycle.finish(lifecycle, events, {
    reason: promptBlockReason === undefined ? mapFinishReason(finishReason, state.hasToolCalls) : "content-filter",
    raw: finishReason,
    usage:
      state.continuedUsage === undefined
        ? mapUsage(state.usage, state.metadataKey)
        : mapContinuedUsage([...state.continuedUsage, state.usage ?? {}], state.metadataKey),
    native:
      state.promptFeedback === undefined
        ? undefined
        : nativeMetadata(state.metadataKey, { promptFeedback: state.promptFeedback }),
  })
  return events
}

const step = (state: ParserState, event: GeminiEvent | NextRequest) => {
  // Usage is cumulative within one request, so the next request of the same response counts from zero.
  if (event instanceof NextRequest)
    return Effect.succeed([
      {
        ...state,
        finishReason: undefined,
        promptFeedback: undefined,
        usage: undefined,
        continuedUsage: [...(state.continuedUsage ?? []), state.usage ?? {}],
      },
      [],
    ] as const)
  if (event.error) {
    const body = ProviderShared.encodeJson(event)
    return Effect.fail(
      new AIError({
        reason: classifyProviderFailure({
          message: event.error.message || event.error.status || "Gemini provider error",
          status: event.error.code,
          rawBody: body,
        }),
      }),
    )
  }
  const candidate = event.candidates?.[0]
  const finishReason = terminalFinishReason(candidate?.finishReason)
  const nextState = {
    ...state,
    promptFeedback: event.promptFeedback ?? state.promptFeedback,
    usage: event.usageMetadata ?? state.usage,
    finishReason: finishReason ?? state.finishReason,
  }
  if (finishReason && mapFinishReason(finishReason, state.hasToolCalls) === "error") {
    const details = {
      message: `Gemini stopped with ${finishReason}`,
      body: ProviderShared.encodeJson(event),
      code: reportedCode(ProviderShared.encodeJson(event), undefined),
    }
    return Effect.fail(
      new AIError({
        reason: RECOVERABLE_FINISH_REASONS.has(finishReason)
          ? new AIError.Provider({ ...details, problem: "incomplete-stream" })
          : new AIError.InvalidOutput({ ...details, route: state.route }),
      }),
    )
  }
  if (!candidate?.content) return Effect.succeed([nextState, []] as const)

  const events: StreamEvent[] = []
  let hasToolCalls = nextState.hasToolCalls
  let lifecycle = nextState.lifecycle
  let reasoningSignature = nextState.reasoningSignature
  let textSignature = nextState.textSignature
  let reasoningId = nextState.reasoningId
  let textId = nextState.textId
  let nextReasoningId = nextState.nextReasoningId
  let nextTextId = nextState.nextTextId
  // Supplier ids must be tracked across chunks of the same response, not just within one event's parts.
  const seenCallIds = new Set(nextState.seenCallIds)
  let lastCodeExecutionId = nextState.lastCodeExecutionId
  const signed = (signature: string | undefined) => signatureMetadata(state.metadataKey, signature)
  const endReasoning = () => {
    if (reasoningId === undefined) return
    lifecycle = Lifecycle.reasoningEnd(lifecycle, events, reasoningId, signed(reasoningSignature))
    reasoningId = undefined
    reasoningSignature = undefined
  }
  const endText = () => {
    if (textId === undefined) return
    lifecycle = Lifecycle.textEnd(lifecycle, events, textId, signed(textSignature))
    textId = undefined
    textSignature = undefined
  }

  for (const input of candidate.content.parts ?? []) {
    if (
      ProviderShared.isRecord(input) &&
      !("text" in input) &&
      !("inlineData" in input) &&
      !("functionCall" in input) &&
      !("functionResponse" in input) &&
      !("executableCode" in input) &&
      !("codeExecutionResult" in input)
    )
      continue
    const decoded = decodeGeminiContentPart(input)
    if (Option.isNone(decoded))
      return Effect.fail(
        ProviderShared.eventError(ADAPTER, `Invalid ${state.route} stream event`, ProviderShared.encodeJson(event)),
      )
    const part = decoded.value
    const signature = "thoughtSignature" in part && part.thoughtSignature ? part.thoughtSignature : undefined
    // Gemini attaches replay signatures to thought parts, visible text, or function calls;
    // each block kind must retain the signature attached to its own parts.
    if (signature !== undefined && "thought" in part && part.thought) reasoningSignature = signature
    else if (signature !== undefined && "text" in part) textSignature = signature
    // Image-capable Gemini models return generated images as inline data parts; surface them as first-class output.
    if ("inlineData" in part) {
      lifecycle = Lifecycle.start(lifecycle)
      events.push(
        StreamEvent.media({
          media: Media.base64(part.inlineData.data, part.inlineData.mimeType),
          native: signed(signature),
        }),
      )
      continue
    }
    if ("text" in part && part.text.length > 0) {
      if (part.thought) {
        endText()
        if (reasoningId === undefined) {
          reasoningId = `reasoning-${nextReasoningId}`
          nextReasoningId += 1
        }
        lifecycle = Lifecycle.reasoningDelta(lifecycle, events, reasoningId, part.text, signed(signature))
        continue
      }
      endReasoning()
      if (textId === undefined) {
        textId = `text-${nextTextId}`
        nextTextId += 1
      }
      lifecycle = Lifecycle.textDelta(lifecycle, events, textId, part.text, signed(textSignature))
      textSignature = undefined
      continue
    }

    if ("executableCode" in part) {
      const supplied = part.executableCode.id ?? undefined
      const duplicate = supplied !== undefined && seenCallIds.has(supplied)
      if (supplied !== undefined) seenCallIds.add(supplied)
      const id = supplied !== undefined && !duplicate ? supplied : `tool_${crypto.randomUUID().replaceAll("-", "")}`
      lastCodeExecutionId = id
      endReasoning()
      endText()
      lifecycle = Lifecycle.start(lifecycle)
      events.push(
        StreamEvent.toolCall({
          id,
          name: "code_execution",
          input: { language: part.executableCode.language, code: part.executableCode.code },
          providerExecuted: true,
          native: signed(signature),
        }),
      )
      continue
    }

    if ("codeExecutionResult" in part) {
      const id = part.codeExecutionResult.id ?? lastCodeExecutionId ?? `tool_${crypto.randomUUID().replaceAll("-", "")}`
      lastCodeExecutionId = undefined
      endReasoning()
      endText()
      lifecycle = Lifecycle.start(lifecycle)
      events.push(
        StreamEvent.toolResult({
          id,
          name: "code_execution",
          result: {
            type: "json",
            value: {
              outcome: part.codeExecutionResult.outcome,
              ...(part.codeExecutionResult.output == null ? {} : { output: part.codeExecutionResult.output }),
            },
          },
          providerExecuted: true,
          native: signed(signature),
        }),
      )
      continue
    }

    if ("functionCall" in part) {
      const input = part.functionCall.args === undefined ? {} : part.functionCall.args
      // Gemini 2.0+ supplies a unique function call ID on the part; when omitted (e.g. Gemini 1.5),
      // generate a globally unique ID rather than a per-request counter to prevent cross-request collisions in downstream registries.
      // A repeated supplier id would replay as two identical calls, so only the first occurrence keeps it.
      // A `null` supplier id normalizes to absent so the generated-id fallback applies.
      const supplied = part.functionCall.id ?? undefined
      const duplicate = supplied !== undefined && seenCallIds.has(supplied)
      if (supplied !== undefined) seenCallIds.add(supplied)
      const id = supplied !== undefined && !duplicate ? supplied : `tool_${crypto.randomUUID().replaceAll("-", "")}`
      endReasoning()
      endText()
      lifecycle = Lifecycle.start(lifecycle)
      events.push(
        StreamEvent.toolCall({
          id,
          name: part.functionCall.name,
          input,
          native: signed(signature),
        }),
      )
      hasToolCalls = true
    }
  }

  return Effect.succeed([
    {
      ...nextState,
      hasToolCalls,
      lifecycle,
      reasoningSignature,
      textSignature,
      reasoningId,
      textId,
      nextReasoningId,
      nextTextId,
      seenCallIds,
      lastCodeExecutionId,
    },
    events,
  ] as const)
}

// =============================================================================
// Transport
// =============================================================================
const GeminiCheckpoint = Schema.Struct({
  candidates: optionalNull(
    Schema.Array(
      Schema.Struct({
        finishReason: optionalNull(Schema.String),
        continuationToken: optionalNull(Schema.String),
      }),
    ),
  ),
})
const decodeCheckpoint = Schema.decodeUnknownOption(GeminiCheckpoint)
/** Marks where the transport starts another request for the same response; provider JSON can never match it. */
class NextRequest {}

export interface Prepared {
  readonly http: HttpTransport.HttpPrepared<string>
  readonly input: TransportPrepareInput<GeminiBody>
}

interface Resume {
  readonly token: string
  readonly reconnectsWithoutProgress: number
  readonly lastError?: AIError
}

const sse = HttpTransport.sseJson.with<GeminiBody>()

/**
 * SSE transport that continues responses Gemini splits across requests. Chunks carry `continuationToken` checkpoints,
 * and a request that reaches its output cap finishes with `CONTINUATION`. The transport resends the original body with
 * the latest token, which also resumes a request that ended or dropped before finishing.
 */
export const transport: Transport<GeminiBody, Prepared, unknown> = {
  id: sse.id,
  prepare: (input) => sse.prepare(input).pipe(Effect.map((http) => ({ http, input }))),
  execute: (prepared, request, runtime) =>
    Effect.gen(function* () {
      const route = request.model.api.name
      const label = `${request.model.provider}/${route}`
      // Frames are parsed once here, so errors recover each frame's raw text for their body.
      const raw = new WeakMap<object, string>()
      const respond = (execution: TransportExecution<string>, resume?: Resume): Stream.Stream<unknown, AIError> =>
        Stream.suspend(() => {
          let token: string | undefined
          let finishReason: string | undefined
          let dropped: AIError | undefined
          return execution.frames.pipe(
            Stream.mapEffect((frame) =>
              ProviderShared.parseJson(route, frame, `Invalid ${label} stream event`).pipe(
                Effect.map((event) => {
                  if (typeof event === "object" && event !== null) raw.set(event, frame)
                  const candidate = Option.getOrUndefined(decodeCheckpoint(event))?.candidates?.[0]
                  const candidateFinishReason = terminalFinishReason(candidate?.finishReason)
                  const candidateToken = candidate?.continuationToken || undefined
                  token = candidateToken ?? (candidateFinishReason ? undefined : token)
                  finishReason = candidateFinishReason ?? finishReason
                  return event
                }),
              ),
            ),
            Stream.catchIf(
              // A connection failure may resume; a timeout keeps its meaning and ends the response.
              (error) => error.reason._tag === "Network",
              (error) => {
                dropped = error
                return Stream.empty
              },
            ),
            Stream.concat(
              Stream.suspend(() => {
                const needsContinuation = finishReason === CONTINUATION
                const resumable = finishReason === undefined || needsContinuation
                const newToken = token !== resume?.token
                if (token !== undefined && resumable && (!needsContinuation || newToken)) {
                  const reconnectsWithoutProgress = newToken ? 0 : (resume?.reconnectsWithoutProgress ?? 0) + 1
                  const lastError = dropped ?? (newToken ? undefined : resume?.lastError)
                  if (reconnectsWithoutProgress > MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS) {
                    const http = lastError ? lastError.reason.http : execution.http
                    return Stream.fail(
                      new AIError({
                        reason: new AIError.Provider({
                          message:
                            lastError?.reason.message ?? "Gemini stream ended without advancing its continuation token",
                          problem: "incomplete-stream",
                          ...(lastError ? { cause: lastError } : {}),
                          http,
                          code: reportedCode(undefined, http),
                        }),
                      }),
                    )
                  }
                  return Stream.concat(
                    Stream.succeed(new NextRequest()),
                    next({ token, reconnectsWithoutProgress, ...(lastError ? { lastError } : {}) }),
                  )
                }
                if (dropped) return Stream.fail(dropped)
                if (needsContinuation) {
                  if (token === undefined)
                    return Stream.fail(
                      ProviderShared.eventError(label, "Gemini continued the response without a token"),
                    )
                  // Fail explicitly because `finish()` emits a terminal event once `finishReason` or `continuedUsage` is set.
                  return Stream.fail(
                    new AIError({
                      reason: new AIError.Provider({
                        message: "Gemini continued the response with a repeated token",
                        problem: "incomplete-stream",
                        http: execution.http,
                        code: reportedCode(undefined, execution.http),
                      }),
                    }),
                  )
                }
                return Stream.empty
              }),
            ),
          )
        })
      const next = (resume: Resume) =>
        Stream.unwrap(
          sse.prepare({ ...prepared.input, body: { ...prepared.input.body, continuationToken: resume.token } }).pipe(
            Effect.flatMap((continued) => sse.execute(continued, request, runtime)),
            Effect.map((execution) => respond(execution, resume)),
          ),
        )
      const first = yield* sse.execute(prepared.http, request, runtime)
      return {
        frames: respond(first),
        http: first.http,
        body: (frame) => (typeof frame === "object" && frame !== null ? raw.get(frame) : undefined),
      }
    }),
}

// =============================================================================
// Protocol And Gemini Route
// =============================================================================
/**
 * The Gemini protocol — request body construction and the
 * streaming-event state machine shared by Google AI Studio and Vertex Gemini.
 */
export const nativeKeys = Object.keys(Options.fields)

export const protocol = Protocol.make({
  id: ADAPTER,
  body: {
    from: fromRequest,
  },
  nativeKeys,
  // Gemini's top-level fields are a closed set this API already types; new knobs are generation settings.
  nativeField: "generationConfig",
  // Gemini's schema rules are this API's default, including for tuned endpoints whose IDs do not name Gemini.
  sanitizer: "gemini",
  stream: {
    event: Schema.Union([Schema.instanceOf(NextRequest), GeminiEvent]),
    initial: (request): ParserState => ({
      route: `${request.model.provider}/${request.model.api.name}`,
      metadataKey: request.model.api.metadataKey ?? request.model.provider,
      hasToolCalls: false,
      lifecycle: Lifecycle.initial(),
      nextReasoningId: 0,
      nextTextId: 0,
    }),
    step,
    onHalt: (state) => Effect.succeed(finish(state)),
  },
})

// Gemini's path embeds the model id and pins SSE framing at the URL level.
const path = ({ request }: EndpointInput<GeminiBody>) => `/models/${request.model.id}:streamGenerateContent?alt=sse`

/** The Gemini API, which any host binds with its own base URL and auth. */
export const api = Api.http({ name: "generate-content", kind: "language", protocol, path, transport })

export * as Gemini from "./gemini.js"
