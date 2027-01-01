import { Effect, Schema } from "effect"
import { Base64 } from "effect/encoding"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import type { EndpointInput } from "../route/endpoint.js"
import { Protocol } from "../route/protocol.js"
import {
  AIError,
  StreamEvent,
  Usage,
  type CacheHint,
  type FinishReason,
  type FinishDetails,
  type TextRequest,
  type NativeMetadata,
  type NativeOptions,
  type ReasoningPart,
  type ToolCallEvent,
  type ToolCallPart,
  type ToolDefinition,
  type ToolResultPart,
} from "../schema/index.js"
import { BedrockEventStream } from "./bedrock-event-stream.js"
import { classifyProviderFailure } from "../provider-error.js"
import { JsonObject, ProviderShared } from "./shared.js"
import { BedrockCache } from "./utils/bedrock-cache.js"
import { warnDropped } from "./utils/cache.js"
import { BedrockMedia } from "./utils/bedrock-media.js"
import {
  claudeAtLeast,
  supportsThinkingBlockBinding,
  THINKING_BINDING_BETA,
  THINKING_TITLES_BETA,
  THINKING_UPDATES_BETA,
} from "./utils/claude-model.js"
import { Lifecycle } from "./utils/lifecycle.js"
import { MistralToolID } from "./utils/mistral-tool-id.js"
import { ToolStream } from "./utils/tool-stream.js"
import { concatBytes } from "../utils/bytes.js"

const ADAPTER = "bedrock-converse"

export type { Credentials as BedrockCredentials } from "./utils/bedrock-auth.js"

// =============================================================================
// Request Body
// =============================================================================
type BedrockTextBlock = { readonly text: string }

type BedrockToolUseBlock = {
  readonly toolUse: { readonly toolUseId: string; readonly name: string; readonly input: unknown }
}

type BedrockToolResultContentItem =
  | { readonly text: string }
  | { readonly json: unknown }
  | BedrockMedia.ImageBlock
  | BedrockMedia.DocumentBlock

type BedrockToolResultBlock = {
  readonly toolResult: {
    readonly toolUseId: string
    readonly content: ReadonlyArray<BedrockToolResultContentItem>
    readonly status?: "success" | "error"
  }
}

type BedrockUserBlock =
  | BedrockTextBlock
  | BedrockMedia.ImageBlock
  | BedrockMedia.AudioBlock
  | BedrockMedia.VideoBlock
  | BedrockMedia.DocumentBlock
  | BedrockToolResultBlock
  | BedrockCache.CachePointBlock

type BedrockAssistantBlock =
  | BedrockTextBlock
  | {
      readonly reasoningContent:
        | { readonly reasoningText: { readonly text: string; readonly signature?: string } }
        | { readonly redactedContent: string }
    }
  | BedrockToolUseBlock
  | BedrockCache.CachePointBlock

type BedrockMessage =
  | { readonly role: "user"; readonly content: ReadonlyArray<BedrockUserBlock> }
  | { readonly role: "assistant"; readonly content: ReadonlyArray<BedrockAssistantBlock> }

type BedrockToolSpec = {
  readonly toolSpec: {
    readonly name: string
    readonly description?: string
    readonly inputSchema: { readonly json: JsonObject }
  }
}

type BedrockTool = BedrockToolSpec | BedrockCache.CachePointBlock

// Value sets from the Converse API reference. Unknown values pass through for forward compatibility.
const ServiceTierType = ProviderShared.knownString<"priority" | "default" | "flex" | "reserved">()
const GuardrailTrace = ProviderShared.knownString<"enabled" | "disabled" | "enabled_full">()
const GuardrailStreamProcessingMode = ProviderShared.knownString<"sync" | "async">()
const TextFormatType = ProviderShared.knownString<"json_schema">()

export type BedrockConverseBody = {
  readonly modelId: string
  readonly messages: ReadonlyArray<BedrockMessage>
  readonly system?: ReadonlyArray<BedrockTextBlock | BedrockCache.CachePointBlock>
  readonly inferenceConfig?: {
    readonly maxTokens?: number
    readonly temperature?: number
    readonly topP?: number
    readonly stopSequences?: ReadonlyArray<string>
  }
  readonly toolConfig?: {
    readonly tools: ReadonlyArray<BedrockTool>
    readonly toolChoice?:
      | { readonly auto: Record<string, never> }
      | { readonly any: Record<string, never> }
      | { readonly tool: { readonly name: string } }
  }
  readonly additionalModelRequestFields?: JsonObject
  readonly serviceTier?: { readonly type: typeof ServiceTierType.Type }
  readonly guardrailConfig?: {
    readonly guardrailIdentifier: string
    readonly guardrailVersion: string
    readonly trace?: typeof GuardrailTrace.Type
    readonly streamProcessingMode?: typeof GuardrailStreamProcessingMode.Type
  }
  readonly outputConfig?: {
    readonly textFormat: {
      readonly type: typeof TextFormatType.Type
      readonly structure: {
        readonly jsonSchema: { readonly schema: string; readonly name?: string; readonly description?: string }
      }
    }
  }
  readonly requestMetadata?: Readonly<Record<string, string>>
}

const BedrockUsageSchema = Schema.StructWithRest(
  Schema.Struct({
    inputTokens: Schema.optional(Schema.Number),
    outputTokens: Schema.optional(Schema.Number),
    totalTokens: Schema.optional(Schema.Number),
    cacheReadInputTokens: Schema.optional(Schema.Number),
    cacheWriteInputTokens: Schema.optional(Schema.Number),
  }),
  [JsonObject],
)
type BedrockUsageSchema = Schema.Schema.Type<typeof BedrockUsageSchema>

const BedrockStreamException = Schema.Struct({
  message: Schema.optional(Schema.String),
  originalMessage: Schema.optional(Schema.String),
  originalStatusCode: Schema.optional(Schema.Number),
})

// Streaming event shape — the AWS event stream wraps each JSON payload by its
// `:event-type` header (e.g. `messageStart`, `contentBlockDelta`). We
// reconstruct that wrapping in `decodeFrames` below so the event schema can
// stay a plain discriminated record.
const BedrockEvent = Schema.Struct({
  messageStart: Schema.optional(Schema.Struct({ role: Schema.String })),
  contentBlockStart: Schema.optional(
    Schema.Struct({
      contentBlockIndex: Schema.Number,
      start: Schema.optional(
        Schema.Struct({
          toolUse: Schema.optional(Schema.Struct({ toolUseId: Schema.String, name: Schema.String })),
        }),
      ),
    }),
  ),
  contentBlockDelta: Schema.optional(
    Schema.Struct({
      contentBlockIndex: Schema.Number,
      delta: Schema.optional(
        Schema.Struct({
          text: Schema.optional(Schema.String),
          toolUse: Schema.optional(Schema.Struct({ input: Schema.String })),
          reasoningContent: Schema.optional(
            Schema.Struct({
              text: Schema.optional(Schema.String),
              signature: Schema.optional(Schema.String),
              // Blob fields in Bedrock's JSON event stream are base64 strings.
              redactedContent: Schema.optional(Schema.String),
              // Vercel's Bedrock provider exposes the same delta under
              // Anthropic's shorter `data` spelling.
              data: Schema.optional(Schema.String),
            }),
          ),
        }),
      ),
    }),
  ),
  contentBlockStop: Schema.optional(Schema.Struct({ contentBlockIndex: Schema.Number })),
  messageStop: Schema.optional(
    Schema.Struct({
      stopReason: Schema.String,
      additionalModelResponseFields: Schema.optional(Schema.Unknown),
    }),
  ),
  metadata: Schema.optional(
    Schema.Struct({
      usage: Schema.optional(BedrockUsageSchema),
      metrics: Schema.optional(Schema.Unknown),
    }),
  ),
  exception: Schema.optional(Schema.Struct({ type: Schema.String, details: BedrockStreamException })),
})
type BedrockEvent = Schema.Schema.Type<typeof BedrockEvent>

// =============================================================================
// Request Lowering
// =============================================================================
const lowerToolSpec = (tool: ToolDefinition): BedrockToolSpec => ({
  toolSpec: {
    name: tool.name,
    ...(tool.description.trim().length > 0 ? { description: tool.description } : {}),
    inputSchema: { json: tool.inputSchema },
  },
})

const lowerTools = (breakpoints: BedrockCache.Breakpoints, tools: ReadonlyArray<ToolDefinition>): BedrockTool[] => {
  const result: BedrockTool[] = []
  for (const tool of tools) {
    result.push(lowerToolSpec(tool))
    const cachePoint = BedrockCache.block(breakpoints, tool.cache)
    if (cachePoint) result.push(cachePoint)
  }
  return result
}

const textWithCache = (
  breakpoints: BedrockCache.Breakpoints,
  text: string,
  cache: CacheHint | undefined,
): Array<BedrockTextBlock | BedrockCache.CachePointBlock> => {
  if (text.trim().length === 0) return []
  const cachePoint = BedrockCache.block(breakpoints, cache)
  return cachePoint ? [{ text }, cachePoint] : [{ text }]
}

const lowerToolChoice = (toolChoice: NonNullable<TextRequest["toolChoice"]>) =>
  ProviderShared.matchToolChoice(toolChoice, {
    auto: () => ({ auto: {} }) as const,
    none: () => undefined,
    required: () => ({ any: {} }) as const,
    tool: (name) => ({ tool: { name } }) as const,
  })

const nativeMetadata = (key: string, metadata: Record<string, unknown>): NativeMetadata => ({ [key]: metadata })

const reasoningSignature = (part: ReasoningPart, metadataKey: string) => {
  const metadata = part.native?.[metadataKey]
  if (part.encrypted !== undefined) return part.encrypted
  if (typeof metadata?.signature === "string") return metadata.signature
}

const reasoningRedactedData = (part: ReasoningPart, metadataKey: string) => {
  const metadata = part.native?.[metadataKey]
  if (typeof metadata?.redactedData === "string") return metadata.redactedData
}

const removeEmptyToolInputKeys = (input: unknown): unknown => {
  if (Array.isArray(input)) return input.map(removeEmptyToolInputKeys)
  if (!ProviderShared.isRecord(input)) return input
  return Object.fromEntries(
    Object.entries(input).flatMap(([key, value]) => (key === "" ? [] : [[key, removeEmptyToolInputKeys(value)]])),
  )
}

const lowerToolCall = (part: ToolCallPart, normalizeID: (id: string) => string): BedrockToolUseBlock => ({
  toolUse: {
    toolUseId: normalizeID(part.id),
    // Converse rejects replayed names over 64 characters; flattenRequest already fixed invalid characters.
    name: part.name.slice(0, 64),
    input: part.input === undefined ? {} : removeEmptyToolInputKeys(part.input),
  },
})

const lowerToolResultContent = Effect.fnUntraced(function* (part: ToolResultPart, documentNames: Set<string>) {
  if (part.result.type === "text" || part.result.type === "error")
    return [{ text: ProviderShared.toolResultText(part) }]
  if (part.result.type === "json") return [{ json: part.result.value }]

  const content: Array<BedrockToolResultContentItem | BedrockMedia.AudioBlock | BedrockMedia.VideoBlock> = []
  for (const item of part.result.value) {
    if (item.type === "text") {
      content.push({ text: item.text })
      continue
    }
    const media = yield* BedrockMedia.lower(ProviderShared.toolFileMedia(item), documentNames)
    content.push(...media)
  }
  return content
})

// Keep Claude and Nova tool-result images inline; put other models' images beside the result.
const keepToolImagesInline = (id: string) => id.includes("anthropic.claude-") || id.includes("amazon.nova-")

const lowerMessages = Effect.fnUntraced(function* (request: TextRequest, breakpoints: BedrockCache.Breakpoints) {
  const messages: BedrockMessage[] = []
  const documentNames = new Set<string>()
  // Mistral can reject replay IDs even when they satisfy Converse's broader ID syntax.
  const normalizeID = request.model.id.includes("mistral.") ? MistralToolID.normalizer(request) : (id: string) => id
  const metadataKey = request.model.api.metadataKey ?? request.model.provider
  const hoistImages = !keepToolImagesInline(request.model.id)
  // toolResult has no audio block, and Nova and GLM reject nested video. Keep parallel results before their media.
  const pendingMedia: Array<BedrockMedia.ImageBlock | BedrockMedia.AudioBlock | BedrockMedia.VideoBlock> = []
  const flushMedia = () => {
    if (pendingMedia.length === 0) return
    const previous = messages.at(-1)
    if (previous?.role === "user")
      messages[messages.length - 1] = { role: "user", content: [...previous.content, ...pendingMedia] }
    pendingMedia.length = 0
  }

  for (const message of request.messages) {
    if (message.role !== "tool") flushMedia()
    if (message.role === "system") {
      const part = yield* ProviderShared.wrappedSystemUpdate("Bedrock Converse", message)
      const content = textWithCache(breakpoints, part.text, part.cache)
      if (content.length === 0) continue
      const previous = messages.at(-1)
      if (previous?.role === "user")
        messages[messages.length - 1] = { role: "user", content: [...previous.content, ...content] }
      else messages.push({ role: "user", content })
      continue
    }

    if (message.role === "user") {
      const content: BedrockUserBlock[] = []
      for (const part of message.content) {
        if (part.type === "text") {
          content.push(...textWithCache(breakpoints, part.text, part.cache))
          continue
        }
        if (part.type === "media") {
          content.push(...(yield* BedrockMedia.lower(part, documentNames)))
          const cachePoint = BedrockCache.block(breakpoints, part.cache)
          if (cachePoint) content.push(cachePoint)
          continue
        }
      }
      if (content.length === 0) continue
      const previous = messages.at(-1)
      if (previous?.role === "user")
        messages[messages.length - 1] = { role: "user", content: [...previous.content, ...content] }
      else messages.push({ role: "user", content })
      continue
    }

    if (message.role === "assistant") {
      const content: BedrockAssistantBlock[] = []
      for (const part of message.content) {
        if (!ProviderShared.supportsContent(part, ["text", "reasoning", "tool-call"]))
          return yield* ProviderShared.unsupportedContent("Bedrock Converse", "assistant", [
            "text",
            "reasoning",
            "tool-call",
          ])
        if (part.type === "text") {
          content.push(...textWithCache(breakpoints, part.text, part.cache))
          continue
        }
        if (part.type === "reasoning") {
          const signature = reasoningSignature(part, metadataKey)
          const redactedData = reasoningRedactedData(part, metadataKey)
          if (signature === undefined && redactedData !== undefined) {
            content.push({ reasoningContent: { redactedContent: redactedData } })
            continue
          }
          if (signature === undefined || signature.trim().length === 0) continue
          content.push({ reasoningContent: { reasoningText: { text: part.text, signature } } })
          continue
        }
        if (part.type === "tool-call") {
          content.push(lowerToolCall(part, normalizeID))
          const cachePoint = BedrockCache.block(breakpoints, part.cache)
          if (cachePoint) content.push(cachePoint)
          continue
        }
      }
      if (content.length > 0) messages.push({ role: "assistant", content })
      continue
    }

    const content: BedrockUserBlock[] = []
    for (const part of message.content) {
      const items = yield* lowerToolResultContent(part, documentNames)
      const kept: BedrockToolResultContentItem[] = []
      for (const item of items) {
        if ("audio" in item || "video" in item || (hoistImages && "image" in item)) {
          pendingMedia.push(item)
          continue
        }
        kept.push(item)
      }
      if (kept.length === 0 && items.length > 0) {
        const text = items.some((item) => "audio" in item)
          ? "Audio retrieved."
          : items.some((item) => "video" in item)
            ? "Video retrieved."
            : "See attached image."
        kept.push({ text })
      }
      content.push({
        toolResult: {
          toolUseId: normalizeID(part.id),
          content: kept,
          status: part.result.type === "error" ? "error" : "success",
        },
      })
      const cachePoint = BedrockCache.block(breakpoints, part.cache)
      if (cachePoint) content.push(cachePoint)
    }
    const previous = messages.at(-1)
    if (previous?.role === "user")
      messages[messages.length - 1] = { role: "user", content: [...previous.content, ...content] }
    else messages.push({ role: "user", content })
  }

  flushMedia()
  return messages
})

// System prompts share the cache-point convention: emit the text block, then
// optionally a positional `cachePoint` marker.
const lowerSystem = (breakpoints: BedrockCache.Breakpoints, system: ReadonlyArray<TextRequest["system"][number]>) => {
  const content = system.flatMap((part) => textWithCache(breakpoints, part.text, part.cache))
  return content.length === 0 ? undefined : content
}

// Nova 2 rejects `maxTokens` at high reasoning effort, where its output can exceed the field's maximum. Other models
// that take `reasoningConfig`, such as Grok on Bedrock, accept it.
const isNova2 = (model: Model) => /\bamazon\.nova-2-/.test(model.id)
const isHighReasoningEffort = Schema.is(
  Schema.Struct({
    additionalModelRequestFields: Schema.Struct({
      reasoningConfig: Schema.Struct({ maxReasoningEffort: Schema.Literal("high") }),
    }),
  }),
)

// Claude 4.6+ pairs effort with adaptive thinking; earlier Claude models take effort beside a manual budget.
const supportsAdaptiveThinking = (model: Model) => claudeAtLeast(model.id, 4, 6)

const effortFields = (model: Model, effort: string) => {
  if (model.id.includes("anthropic")) return { output_config: { effort } }
  if (model.id.includes("amazon.nova")) return { reasoningConfig: { type: "enabled", maxReasoningEffort: effort } }
  // Newer OpenAI (excluding gpt-oss), xAI, and Amazon Ergo take the Responses spelling; others take flat reasoning_effort.
  if (
    (model.id.includes("openai.") && !model.id.includes("openai.gpt-oss")) ||
    model.id.includes("xai.") ||
    model.id.includes("amazon.ergo")
  )
    return { reasoning: { effort } }
  return { reasoning_effort: effort }
}

const Options = Schema.Struct({
  /** Claude thinking. `adaptive` and `disabled` apply to Claude models only. */
  thinking: Schema.optional(
    Schema.Union([
      Schema.Struct({ type: Schema.Literal("enabled"), budgetTokens: Schema.Number }),
      Schema.Struct({
        type: Schema.Literal("adaptive"),
        display: Schema.optional(ProviderShared.knownString<"summarized" | "omitted" | "titles" | "updates">()),
      }),
      Schema.Struct({ type: Schema.Literal("disabled") }),
    ]),
  ),
  /** Reasoning effort, sent in the field each model family reads. */
  effort: Schema.optional(ProviderShared.knownString<"low" | "medium" | "high" | "xhigh" | "max">()),
  serviceTier: Schema.optional(ServiceTierType),
  /** Constrains the response text to a JSON schema. */
  outputFormat: Schema.optional(
    Schema.Struct({
      type: TextFormatType,
      schema: JsonObject,
      name: Schema.optional(Schema.String),
      description: Schema.optional(Schema.String),
    }),
  ),
  guardrail: Schema.optional(
    Schema.Struct({
      identifier: Schema.String,
      version: Schema.String,
      trace: Schema.optional(GuardrailTrace),
      streamProcessingMode: Schema.optional(GuardrailStreamProcessingMode),
    }),
  ),
  /** Key-value pairs for filtering invocation logs. */
  requestMetadata: Schema.optional(Schema.Record(Schema.String, Schema.String)),
})
/** Caller-facing provider options; unknown keys are accepted and ignored. */
export type OptionsInput = NativeOptions & typeof Options.Encoded
const decodeOptions = ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))
// Claude on Bedrock requires the thinking budget below `maxTokens`, with a minimum of 1,024.
const MIN_THINKING_BUDGET = 1_024

const isThinkingDisabled = Schema.is(
  Schema.Struct({
    additionalModelRequestFields: Schema.Struct({
      thinking: Schema.Struct({ type: Schema.Literals(["disabled", "between_tools"]) }),
    }),
  }),
)

// Claude 5.1+ binds each thinking signature to the prefix above it. Ask Bedrock to drop the affected blocks instead of
// failing when that prefix changes. `http.body` overlays this field by field, so callers can still override it.
const applyThinkingBindingDefault = (request: TextRequest, thinking: Readonly<Record<string, unknown>> | undefined) => {
  if (thinking?.type === "disabled" || isThinkingDisabled(request.http?.body)) return thinking
  if (!supportsThinkingBlockBinding(request.model)) return thinking
  return {
    ...(thinking ?? { type: "adaptive" as const }),
    block_binding: { prefix_mismatch_behavior: "drop_block" },
  }
}

const fromRequest = Effect.fn("BedrockConverse.fromRequest")(function* (
  request: TextRequest,
): Effect.fn.Return<BedrockConverseBody, AIError> {
  const toolChoice = request.toolChoice ? lowerToolChoice(request.toolChoice) : undefined
  const definitions = ProviderShared.flattenTools(request.tools)
  const options = yield* decodeOptions(request.native ?? {})
  const maxTokens =
    isNova2(request.model) && (options.effort === "high" || isHighReasoningEffort(request.http?.body))
      ? undefined
      : request.maxTokens
  const thinking = applyThinkingBindingDefault(
    request,
    (() => {
      if (options.thinking?.type === "enabled")
        return {
          type: "enabled",
          budget_tokens: ProviderShared.fitThinkingBudget(
            options.thinking.budgetTokens,
            maxTokens,
            MIN_THINKING_BUDGET,
          ),
        }
      if (options.thinking !== undefined) return options.thinking
      if (options.effort !== undefined && supportsAdaptiveThinking(request.model)) return { type: "adaptive" }
    })(),
  )
  // Converse takes Anthropic betas in the body; emit display betas only when requested (HIPAA orgs reject titles).
  const betas = [
    ...(thinking?.block_binding === undefined ? [] : [THINKING_BINDING_BETA]),
    ...(thinking?.display === "titles" ? [THINKING_TITLES_BETA] : []),
    ...(thinking?.display === "updates" ? [THINKING_UPDATES_BETA] : []),
  ]
  const additionalModelRequestFields = {
    ...(request.topK === undefined ? {} : { top_k: request.topK }),
    ...(thinking === undefined ? {} : { thinking }),
    ...(options.effort === undefined ? {} : effortFields(request.model, options.effort)),
    ...(betas.length === 0 ? {} : { anthropic_beta: betas }),
  }
  // Bedrock-Claude shares Anthropic's 4-breakpoint cap. Spend the budget in
  // tools → system → messages order to favour the highest-impact prefixes.
  const breakpoints = BedrockCache.breakpoints(request.model)
  const toolConfig = (() => {
    if (definitions.length === 0) return undefined
    return {
      tools: lowerTools(breakpoints, definitions),
      // Converse has no native "none". Keep definitions stable for prompt
      // caching and omit only the unsupported choice.
      toolChoice,
    }
  })()
  const system = lowerSystem(breakpoints, request.system)
  const messages = yield* lowerMessages(request, breakpoints)
  yield* warnDropped(breakpoints, "Bedrock Converse", BedrockCache.BEDROCK_BREAKPOINT_CAP)
  const inferenceConfig = (() => {
    if (
      maxTokens === undefined &&
      request.temperature === undefined &&
      request.topP === undefined &&
      (request.stop === undefined || request.stop.length === 0)
    )
      return undefined
    return {
      maxTokens,
      temperature: request.temperature,
      topP: request.topP,
      stopSequences: request.stop,
    }
  })()
  return {
    modelId: request.model.id,
    messages,
    system,
    inferenceConfig,
    toolConfig,
    // Converse's base inferenceConfig has no topK, thinking or effort; models accept them
    // as model-specific fields, so they go through additionalModelRequestFields.
    additionalModelRequestFields:
      Object.keys(additionalModelRequestFields).length === 0 ? undefined : additionalModelRequestFields,
    serviceTier: options.serviceTier === undefined ? undefined : { type: options.serviceTier },
    guardrailConfig:
      options.guardrail === undefined
        ? undefined
        : {
            guardrailIdentifier: options.guardrail.identifier,
            guardrailVersion: options.guardrail.version,
            trace: options.guardrail.trace,
            streamProcessingMode: options.guardrail.streamProcessingMode,
          },
    outputConfig:
      options.outputFormat === undefined
        ? undefined
        : {
            textFormat: {
              type: options.outputFormat.type,
              structure: {
                jsonSchema: {
                  schema: ProviderShared.encodeJson(options.outputFormat.schema),
                  name: options.outputFormat.name,
                  description: options.outputFormat.description,
                },
              },
            },
          },
    requestMetadata: options.requestMetadata,
  }
})

// =============================================================================
// Stream Parsing
// =============================================================================
const mapFinishReason = (reason: string): FinishReason => {
  if (reason === "end_turn" || reason === "stop_sequence") return "stop"
  if (reason === "max_tokens" || reason === "model_context_window_exceeded") return "length"
  if (reason === "tool_use") return "tool-calls"
  if (reason === "content_filtered" || reason === "guardrail_intervened") return "content-filter"
  return "unknown"
}

// AWS reports inputTokens separately from cache reads and writes.
// Bedrock does not break reasoning out of outputTokens for current models.
const mapUsage = (usage: BedrockUsageSchema | undefined, metadataKey: string): Usage | undefined => {
  if (!usage) return undefined
  const inputTokens = ProviderShared.sumTokens(
    usage.inputTokens,
    usage.cacheReadInputTokens,
    usage.cacheWriteInputTokens,
  )
  return new Usage({
    inputTokens,
    outputTokens: usage.outputTokens,
    nonCachedInputTokens: usage.inputTokens,
    cacheReadInputTokens: usage.cacheReadInputTokens,
    cacheWriteInputTokens: usage.cacheWriteInputTokens,
    totalTokens: ProviderShared.totalTokens(inputTokens, usage.outputTokens, usage.totalTokens),
    native: { [metadataKey]: usage },
  })
}

interface ParserState {
  readonly metadataKey: string
  readonly tools: ToolStream.State<number>
  // Bedrock splits the finish into `messageStop` (carries `stopReason`) and
  // `metadata` (carries usage). Hold both in state so `onHalt` can emit exactly
  // one finish after both chunks have had a chance to arrive.
  readonly finish: FinishDetails | undefined
  readonly usage: Usage | undefined
  readonly hasToolCalls: boolean
  // Hold the last completed tool-call until another block starts or a safe
  // terminal stopReason arrives, so content_filtered / guardrail_intervened /
  // max_tokens replies never dispatch a truncated tool call.
  readonly pendingToolCall: ToolCallEvent | undefined
  readonly lifecycle: Lifecycle.State
  readonly reasoningSignatures: Readonly<Record<number, string>>
  readonly reasoningRedactedContent: Readonly<Record<number, Uint8Array[]>>
}

const releasePendingToolCall = (state: ParserState, events: StreamEvent[]): ParserState => {
  if (!state.pendingToolCall) return state
  events.push(state.pendingToolCall)
  return {
    ...state,
    hasToolCalls: true,
    pendingToolCall: undefined,
  }
}

const encodeRedactedContent = (chunks: ReadonlyArray<Uint8Array>) => Base64.encode(concatBytes(chunks))

const step = (state: ParserState, event: BedrockEvent) =>
  Effect.gen(function* () {
    if (event.contentBlockStart) {
      const events: StreamEvent[] = []
      const nextState = releasePendingToolCall(state, events)
      if (!event.contentBlockStart.start?.toolUse) return [nextState, events] as const
      const index = event.contentBlockStart.contentBlockIndex
      const lifecycle = Lifecycle.start(nextState.lifecycle)
      return [
        {
          ...nextState,
          lifecycle,
          tools: ToolStream.start(nextState.tools, index, {
            id: event.contentBlockStart.start.toolUse.toolUseId,
            name: event.contentBlockStart.start.toolUse.name,
          }),
        },
        [
          ...events,
          StreamEvent.toolInputStart({
            id: event.contentBlockStart.start.toolUse.toolUseId,
            name: event.contentBlockStart.start.toolUse.name,
          }),
        ],
      ] as const
    }

    if (event.contentBlockDelta?.delta?.text) {
      const events: StreamEvent[] = []
      const nextState = releasePendingToolCall(state, events)
      return [
        {
          ...nextState,
          lifecycle: Lifecycle.textDelta(
            nextState.lifecycle,
            events,
            `text-${event.contentBlockDelta.contentBlockIndex}`,
            event.contentBlockDelta.delta.text,
          ),
        },
        events,
      ] as const
    }

    if (event.contentBlockDelta?.delta?.reasoningContent) {
      const index = event.contentBlockDelta.contentBlockIndex
      const reasoning = event.contentBlockDelta.delta.reasoningContent
      const events: StreamEvent[] = []
      const redactedChunk = yield* (() => {
        if (reasoning.redactedContent === undefined) return Effect.succeed(undefined)
        return Effect.fromResult(Base64.decode(reasoning.redactedContent)).pipe(
          Effect.mapError((cause) =>
            ProviderShared.eventError(
              ADAPTER,
              "Bedrock Converse reasoningContent.redactedContent contains invalid base64 data",
              undefined,
              cause,
            ),
          ),
        )
      })()
      const redactedChunks = state.reasoningRedactedContent[index] ?? []
      if (redactedChunk !== undefined) redactedChunks.push(redactedChunk)
      const metadata = (() => {
        if (reasoning.signature) return nativeMetadata(state.metadataKey, { signature: reasoning.signature })
        if (redactedChunk === undefined && reasoning.data !== undefined)
          return nativeMetadata(state.metadataKey, { redactedData: reasoning.data })
      })()
      const opensReasoning = reasoning.text !== undefined || metadata !== undefined || redactedChunk !== undefined
      const nextState = opensReasoning ? releasePendingToolCall(state, events) : state
      const lifecycle = (() => {
        if (reasoning.text !== undefined || metadata !== undefined)
          return Lifecycle.reasoningDelta(
            nextState.lifecycle,
            events,
            `reasoning-${index}`,
            reasoning.text ?? "",
            metadata,
          )
        if (redactedChunk !== undefined)
          return Lifecycle.reasoningStart(nextState.lifecycle, events, `reasoning-${index}`)
        return nextState.lifecycle
      })()
      const reasoningRedactedContent = (() => {
        if (redactedChunk !== undefined) return { ...nextState.reasoningRedactedContent, [index]: redactedChunks }
        if (reasoning.data === undefined) return nextState.reasoningRedactedContent
        return Object.fromEntries(
          Object.entries(nextState.reasoningRedactedContent).filter(([key]) => key !== String(index)),
        )
      })()
      const reasoningSignatures = (() => {
        if (!reasoning.signature) return nextState.reasoningSignatures
        return { ...nextState.reasoningSignatures, [index]: reasoning.signature }
      })()
      return [
        {
          ...nextState,
          lifecycle,
          reasoningSignatures,
          reasoningRedactedContent,
        },
        events,
      ] as const
    }

    if (event.contentBlockDelta?.delta?.toolUse) {
      // A delta for a block that is not open, whether it already stopped or never
      // started, has nothing to attach to and is dropped.
      const result = ToolStream.append(
        state.tools,
        event.contentBlockDelta.contentBlockIndex,
        event.contentBlockDelta.delta.toolUse.input,
      )
      if (!result) return [state, []] as const
      const events: StreamEvent[] = []
      const lifecycle = result.events.length ? Lifecycle.start(state.lifecycle) : state.lifecycle
      events.push(...result.events)
      return [{ ...state, lifecycle, tools: result.tools }, events] as const
    }

    if (event.contentBlockStop) {
      const index = event.contentBlockStop.contentBlockIndex
      const result = yield* ToolStream.finish(ADAPTER, state.tools, index)
      const events: StreamEvent[] = []
      const resultEvents = result.events ?? []
      const heldCall = resultEvents.find((item): item is ToolCallEvent => item.type === "tool-call")
      const emittedToolEvents = heldCall ? resultEvents.filter((item) => item.type !== "tool-call") : resultEvents
      const nextState = heldCall ? releasePendingToolCall(state, events) : state
      const lifecycle = (() => {
        if (resultEvents.length) return Lifecycle.start(nextState.lifecycle)
        const metadata = (() => {
          const signature = nextState.reasoningSignatures[index]
          if (signature) return nativeMetadata(nextState.metadataKey, { signature })
          const redactedContent = nextState.reasoningRedactedContent[index]
          if (redactedContent)
            return nativeMetadata(nextState.metadataKey, {
              redactedData: encodeRedactedContent(redactedContent),
            })
        })()
        return Lifecycle.reasoningEnd(
          Lifecycle.textEnd(nextState.lifecycle, events, `text-${index}`),
          events,
          `reasoning-${index}`,
          metadata,
        )
      })()
      events.push(...emittedToolEvents)
      return [
        {
          ...nextState,
          hasToolCalls: emittedToolEvents.some((item) => item.type === "tool-input-error") || nextState.hasToolCalls,
          pendingToolCall: heldCall ?? nextState.pendingToolCall,
          lifecycle,
          tools: result.tools,
          reasoningSignatures: Object.fromEntries(
            Object.entries(nextState.reasoningSignatures).filter(([key]) => key !== String(index)),
          ),
          reasoningRedactedContent: Object.fromEntries(
            Object.entries(nextState.reasoningRedactedContent).filter(([key]) => key !== String(index)),
          ),
        },
        events,
      ] as const
    }

    if (event.messageStop) {
      if (
        event.messageStop.stopReason === "malformed_model_output" ||
        event.messageStop.stopReason === "malformed_tool_use"
      )
        return yield* ProviderShared.eventError(
          ADAPTER,
          `Bedrock Converse stopped with ${event.messageStop.stopReason}`,
          ProviderShared.encodeJson(event),
        )
      const reason = mapFinishReason(event.messageStop.stopReason)
      const events: StreamEvent[] = []
      const nextState = ProviderShared.canFinalizeTools(reason)
        ? releasePendingToolCall(state, events)
        : { ...state, pendingToolCall: undefined }
      return [
        {
          ...nextState,
          finish: {
            reason,
            raw: event.messageStop.stopReason,
          },
        },
        events,
      ] as const
    }

    if (event.metadata) {
      const usage = mapUsage(event.metadata.usage, state.metadataKey) ?? state.usage
      return [
        {
          ...state,
          usage,
        },
        [],
      ] as const
    }

    if (event.exception) {
      const message =
        event.exception.details.message ?? event.exception.details.originalMessage ?? "Bedrock Converse stream error"
      const body = ProviderShared.encodeJson(event)
      return yield* new AIError({
        reason: classifyProviderFailure({
          message,
          status: event.exception.details.originalStatusCode,
          rawBody: body,
        }),
      })
    }

    return [state, []] as const
  })

const framing = BedrockEventStream.framing(ADAPTER)

const onHalt = (state: ParserState): ReadonlyArray<StreamEvent> => {
  if (!state.finish) return []
  const events: StreamEvent[] = []
  const nextState = ProviderShared.canFinalizeTools(state.finish.reason)
    ? releasePendingToolCall(state, events)
    : { ...state, pendingToolCall: undefined }
  const reason = state.finish.reason === "stop" && nextState.hasToolCalls ? "tool-calls" : state.finish.reason
  const lifecycle = Object.entries(nextState.reasoningRedactedContent).reduce((current, [index, chunks]) => {
    const signature = nextState.reasoningSignatures[Number(index)]
    return Lifecycle.reasoningEnd(
      current,
      events,
      `reasoning-${index}`,
      nativeMetadata(
        nextState.metadataKey,
        signature ? { signature } : { redactedData: encodeRedactedContent(chunks) },
      ),
    )
  }, nextState.lifecycle)
  Lifecycle.finish(lifecycle, events, {
    ...state.finish,
    reason,
    usage: nextState.usage,
  })
  return events
}

// =============================================================================
// Protocol And Bedrock Route
// =============================================================================
/**
 * The Bedrock Converse protocol — request body construction and
 * the streaming-event state machine.
 */
export const protocol = Protocol.make({
  id: ADAPTER,
  media: BedrockMedia.support,
  body: {
    from: fromRequest,
  },
  nativeKeys: Object.keys(Options.fields),
  nativeField: "additionalModelRequestFields",
  stream: {
    event: BedrockEventStream.Frame.pipe(Schema.decodeTo(BedrockEvent)),
    initial: (request) => ({
      metadataKey: request.model.api.metadataKey ?? request.model.provider,
      tools: ToolStream.empty<number>(),
      finish: undefined,
      usage: undefined,
      hasToolCalls: false,
      pendingToolCall: undefined,
      lifecycle: Lifecycle.initial(),
      reasoningSignatures: {},
      reasoningRedactedContent: {},
    }),
    step,
    onHalt: (state) => Effect.succeed(onHalt(state)),
  },
})

// Bedrock's URL embeds the region in the route endpoint host and the
// validated modelId in the path. We read the validated body so the URL
// matches the body that gets signed.
const path = ({ body }: EndpointInput<BedrockConverseBody>) =>
  `/model/${encodeURIComponent(body.modelId)}/converse-stream`

/** The Bedrock Converse API, which any host binds with its own regional base URL and auth. */
export const api = Api.http({
  name: "converse",
  kind: "language",
  protocol,
  path,
  framing,
  capabilities: (modelID) => (BedrockCache.supported(modelID) ? { cache: { explicit: true } } : {}),
})

export * as BedrockConverse from "./bedrock-converse.js"
