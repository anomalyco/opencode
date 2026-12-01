import { Option, Schema } from "effect"
import { LLM } from "@opencode/schema/llm"
import { withStatics } from "@opencode/schema/schema"
import { Tool } from "@opencode/schema/tool"
import {
  type BaseRequest,
  CacheHint,
  type CachePolicy,
  JsonSchema,
  type LanguageModel,
  type LanguageModelProviderOptions,
  ProviderMetadata,
  ReasoningEffort,
  type GenerationOptionsFields,
} from "./options.js"
import { ProviderID } from "./ids.js"
import { Media } from "../media.js"
import { Json } from "../utils/json.js"
import { toEntry, type ToolChangesInput } from "../tool.js"

export const MessageRole = Schema.Literals(["system", "user", "assistant", "tool"])
export type MessageRole = Schema.Schema.Type<typeof MessageRole>

const systemPartSchema = Schema.Struct({
  type: Schema.Literal("text"),
  text: Schema.String,
  cache: Schema.optional(CacheHint),
  metadata: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
}).annotate({ identifier: "LLM.SystemPart" })
export type SystemPart = Schema.Schema.Type<typeof systemPartSchema>

const makeSystemPart = (text: string): SystemPart => ({ type: "text", text })

export const SystemPart = withStatics(systemPartSchema, {
  make: makeSystemPart,
  content: (input?: string | SystemPart | ReadonlyArray<SystemPart>) => {
    if (input === undefined) return []
    return typeof input === "string" ? [makeSystemPart(input)] : Array.isArray(input) ? [...input] : [input]
  },
})

export const TextPart = Schema.Struct({
  type: Schema.Literal("text"),
  text: Schema.String,
  cache: Schema.optional(CacheHint),
  providerMetadata: Schema.optional(ProviderMetadata),
}).annotate({ identifier: "LLM.Content.Text" })
export type TextPart = Schema.Schema.Type<typeof TextPart>

export const MediaPart = Schema.Struct({
  type: Schema.Literal("media"),
  media: Media.AssetSchema,
  filename: Schema.optional(Schema.String),
  cache: Schema.optional(CacheHint),
  providerMetadata: Schema.optional(ProviderMetadata),
}).annotate({ identifier: "LLM.Content.Media" })
export type MediaPart = Schema.Schema.Type<typeof MediaPart>

/** A media part as input: `media` may be plain data, with `mediaType` naming its type when the content can't. */
export type MediaPartInput = Omit<MediaPart, "media"> & {
  readonly media: Media.Input
  readonly mediaType?: string
}

const mediaPart = (input: MediaPartInput): MediaPart => {
  const { mediaType, ...part } = input
  return { ...part, media: Media.make(input.media, mediaType) }
}

const toolResultValueSchema = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("json"),
    value: Schema.Unknown,
  }),
  Schema.Struct({
    type: Schema.Literal("text"),
    value: Schema.Unknown,
  }),
  Schema.Struct({
    type: Schema.Literal("error"),
    value: Schema.Unknown,
  }),
  Schema.Struct({
    type: Schema.Literal("content"),
    value: Schema.Array(Tool.Content),
  }),
]).annotate({ identifier: "LLM.ToolResult" })
export type ToolResultValue = Schema.Schema.Type<typeof toolResultValueSchema>
const isToolResultValue = Schema.is(toolResultValueSchema)

export const ToolResultValue = withStatics(toolResultValueSchema, {
  is: isToolResultValue,
  make: (value: unknown, type: ToolResultValue["type"] = "json"): ToolResultValue => {
    if (isToolResultValue(value)) return value
    if (type === "content") return { type, value: Array.isArray(value) ? value : [] }
    return { type, value }
  },
})

export interface ToolOutput {
  readonly structured: unknown
  readonly content: ReadonlyArray<Tool.Content>
}

export const ToolOutput = withStatics(
  Schema.Struct({
    structured: Schema.Unknown,
    content: Schema.Array(Tool.Content),
  }).annotate({ identifier: "LLM.ToolOutput" }),
  {
    make: (structured: unknown, content: ReadonlyArray<Tool.Content> = []): ToolOutput => ({ structured, content }),
    fromResultValue: (result: ToolResultValue): ToolOutput | undefined => {
      switch (result.type) {
        case "json":
          return { structured: result.value, content: [] }
        case "text":
          return { structured: {}, content: [{ type: "text", text: toolResultText(result.value) }] }
        case "content":
          return { structured: {}, content: result.value }
        case "error":
          return undefined
      }
    },
    toResultValue: (output: ToolOutput): ToolResultValue => {
      if (output.content.length === 0) return { type: "json", value: output.structured }
      if (output.content.length === 1 && output.content[0]?.type === "text")
        return { type: "text", value: output.content[0].text }
      return { type: "content", value: output.content }
    },
  },
)

const encodeJsonOption = Schema.encodeUnknownOption(Json)

const toolResultText = (value: unknown) => {
  if (typeof value === "string") return value
  return Option.getOrElse(encodeJsonOption(value), () => String(value))
}

export const ToolCallPart = withStatics(
  Schema.Struct({
    type: Schema.Literal("tool-call"),
    id: Schema.String,
    name: Schema.String,
    namespace: Schema.optional(Schema.String),
    input: Schema.Unknown,
    providerExecuted: Schema.optional(Schema.Boolean),
    cache: Schema.optional(CacheHint),
    providerMetadata: Schema.optional(ProviderMetadata),
  }).annotate({ identifier: "LLM.Content.ToolCall" }),
  {
    make: (input: Omit<ToolCallPart, "type">): ToolCallPart => ({ type: "tool-call", ...input }),
  },
)
export type ToolCallPart = Schema.Schema.Type<typeof ToolCallPart>

export const ToolResultPart = withStatics(
  Schema.Struct({
    type: Schema.Literal("tool-result"),
    id: Schema.String,
    name: Schema.String,
    namespace: Schema.optional(Schema.String),
    result: ToolResultValue,
    providerExecuted: Schema.optional(Schema.Boolean),
    cache: Schema.optional(CacheHint),
    providerMetadata: Schema.optional(ProviderMetadata),
  }).annotate({ identifier: "LLM.Content.ToolResult" }),
  {
    make: (
      input: Omit<ToolResultPart, "type" | "result"> & {
        readonly result: unknown
        readonly resultType?: ToolResultValue["type"]
      },
    ): ToolResultPart => ({
      type: "tool-result",
      id: input.id,
      name: input.name,
      namespace: input.namespace,
      result: ToolResultValue.make(input.result, input.resultType),
      providerExecuted: input.providerExecuted,
      cache: input.cache,
      providerMetadata: input.providerMetadata,
    }),
  },
)
export type ToolResultPart = Schema.Schema.Type<typeof ToolResultPart>

export const ReasoningPart = Schema.Struct({
  type: Schema.Literal("reasoning"),
  text: Schema.String,
  encrypted: Schema.optional(Schema.String),
  cache: Schema.optional(CacheHint),
  providerMetadata: Schema.optional(ProviderMetadata),
}).annotate({ identifier: "LLM.Content.Reasoning" })
export type ReasoningPart = Schema.Schema.Type<typeof ReasoningPart>

/** A provider-generated context checkpoint, distinct from visible assistant text. */
type CompactionContent =
  | { readonly encrypted: string; readonly text?: never }
  | { readonly text: string | null; readonly encrypted?: never }

const compactionPartSchema = Schema.Struct({
  type: Schema.Literal("compaction"),
  provider: ProviderID,
  id: Schema.optional(Schema.String),
  encrypted: Schema.optional(Schema.String),
  /** Null means the provider failed to produce a summary; prior history must be retained. */
  text: Schema.optional(Schema.NullOr(Schema.String)),
})
  .pipe(
    Schema.refine(
      (part): part is typeof part & CompactionContent => (part.encrypted !== undefined) !== (part.text !== undefined),
      { message: "Compaction requires either encrypted content or a summary" },
    ),
  )
  .annotate({ identifier: "LLM.Content.Compaction" })
export type CompactionPart = typeof compactionPartSchema.Type
export const CompactionPart = withStatics(compactionPartSchema, {
  make: (input: Omit<CompactionPart, "type" | "encrypted" | "text"> & CompactionContent): CompactionPart =>
    Schema.decodeUnknownSync(compactionPartSchema)({ type: "compaction", ...input }),
})

/** Reasoning effort changed here, from `previous` to `effort`; `undefined` is the model default. */
export const EffortPart = Schema.Struct({
  type: Schema.Literal("effort"),
  effort: Schema.optional(ReasoningEffort),
  previous: Schema.optional(ReasoningEffort),
}).annotate({ identifier: "LLM.Content.Effort" })
export type EffortPart = Schema.Schema.Type<typeof EffortPart>

export const ContentPart = Schema.Union([
  TextPart,
  MediaPart,
  ToolCallPart,
  ToolResultPart,
  ReasoningPart,
  CompactionPart,
  EffortPart,
]).pipe(Schema.toTaggedUnion("type"))
export type ContentPart = Schema.Schema.Type<typeof ContentPart>

/** Tools changed here: `add` appends or redefines tools by name, `remove` drops them by name. */
export const ToolChanges = Schema.Struct({
  add: Schema.Array(Schema.suspend((): Schema.Codec<ToolEntry> => ToolEntry)),
  remove: Schema.Array(Schema.String),
}).annotate({ identifier: "LLM.ToolChanges" })
export type ToolChanges = Schema.Schema.Type<typeof ToolChanges>

export class SystemMessage extends Schema.Class<SystemMessage>("LLM.SystemMessage")({
  id: Schema.optional(Schema.String),
  role: Schema.Literal("system"),
  content: Schema.Array(Schema.Union([TextPart, EffortPart]).pipe(Schema.toTaggedUnion("type"))),
  tools: Schema.optional(ToolChanges),
}) {}

export class UserMessage extends Schema.Class<UserMessage>("LLM.UserMessage")({
  id: Schema.optional(Schema.String),
  role: Schema.Literal("user"),
  content: Schema.Array(Schema.Union([TextPart, MediaPart]).pipe(Schema.toTaggedUnion("type"))),
  providerMetadata: Schema.optional(ProviderMetadata),
}) {}

export const FinishReason = LLM.FinishReason
export type FinishReason = Schema.Schema.Type<typeof FinishReason>

/**
 * Token usage reported by an LLM provider.
 *
 * **Inclusive totals** (match AI SDK / OpenAI / LangChain convention — a
 * reader from any of those ecosystems sees the number they expect):
 *
 * - `inputTokens` — total prompt tokens, *including* cached reads/writes.
 * - `outputTokens` — total output tokens, *including* reasoning.
 * - `totalTokens` — provider-supplied total, or `inputTokens + outputTokens`.
 *
 * **Non-overlapping breakdown** (every field is independently meaningful;
 * consumers never have to subtract):
 *
 * - `nonCachedInputTokens` — the "fresh" portion of the prompt.
 * - `cacheReadInputTokens` — input tokens served from cache.
 * - `cacheWriteInputTokens` — input tokens written to cache.
 * - `reasoningTokens` — subset of `outputTokens` spent on hidden reasoning.
 *
 * **Invariant**: `nonCachedInputTokens + cacheReadInputTokens +
 * cacheWriteInputTokens = inputTokens`, and `reasoningTokens ≤ outputTokens`.
 * Each protocol mapper computes whichever side it doesn't get natively,
 * with `Math.max(0, …)` clamping for defense against provider bugs. Because
 * every breakdown field is stored independently, downstream consumers can
 * read whatever they need (cost-by-category, context-pressure, AI-SDK-style
 * inclusive total) without ever subtracting — eliminating the underflow
 * class of bug where a clamped difference would silently store the wrong
 * value.
 *
 * **Semantics by provider**:
 *
 * - OpenAI Chat / Responses / Gemini: provider reports inclusive
 *   `inputTokens` and an inclusive `outputTokens`; mapper subtracts to
 *   derive the breakdown.
 * - Anthropic and Bedrock report the input breakdown natively: Anthropic's
 *   `input_tokens` and Bedrock's `inputTokens` are non-cached only. Their
 *   mappers sum the breakdown to derive the inclusive `inputTokens`.
 *   Anthropic's `outputTokens` includes extended thinking. Newer responses
 *   expose that subset as `output_tokens_details.thinking_tokens`, which maps
 *   to `reasoningTokens`; older responses leave it undefined.
 *
 * `providerMetadata` always carries the provider's raw usage payload —
 * keyed by provider name (`{ openai: ... }`, `{ anthropic: ... }`, etc.)
 * — for fields we don't normalize and for billing-level audit trails.
 * Matches the same escape-hatch field on `LLMEvent`.
 */
export class Usage extends Schema.Class<Usage>("AI.Usage")({
  /** Effective input size of the final message iteration, when reported; not billed totals. */
  contextTokens: Schema.optional(Schema.Number),
  inputTokens: Schema.optional(Schema.Number),
  outputTokens: Schema.optional(Schema.Number),
  nonCachedInputTokens: Schema.optional(Schema.Number),
  cacheReadInputTokens: Schema.optional(Schema.Number),
  cacheWriteInputTokens: Schema.optional(Schema.Number),
  reasoningTokens: Schema.optional(Schema.Number),
  totalTokens: Schema.optional(Schema.Number),
  /**
   * USD the endpoint says it charged for this request, as OpenRouter, LiteLLM and OpenCode Zen report it in
   * `usage.cost`. `0` is authoritative: the request was free or a subscription covered it. Absent, callers price the
   * tokens themselves.
   */
  cost: Schema.optional(Schema.Number),
  providerMetadata: Schema.optional(ProviderMetadata),
}) {
  /**
   * Non-reasoning output tokens (including compaction summaries) — `outputTokens` minus `reasoningTokens`, clamped
   * to zero. The one place subtraction happens in this contract; the clamp
   * means a provider reporting `reasoningTokens > outputTokens` produces a
   * harmless zero rather than a negative that crashes downstream schemas.
   */
  get visibleOutputTokens() {
    return Math.max(0, (this.outputTokens ?? 0) - (this.reasoningTokens ?? 0))
  }

  static from(input: UsageInput) {
    return input instanceof Usage ? input : new Usage(input)
  }
}

export type UsageInput = Usage | ConstructorParameters<typeof Usage>[0]

/** Why a model call stopped: the normalized `reason`, a human-readable `detail`, and the provider's `raw` finish reason. */
export const FinishDetails = Schema.Struct({
  reason: FinishReason,
  /** The provider's human-readable explanation, such as why a content filter stopped the response. */
  detail: Schema.optional(Schema.String),
  raw: Schema.optional(Schema.String),
}).annotate({ identifier: "LLM.FinishDetails" })
export type FinishDetails = Schema.Schema.Type<typeof FinishDetails>

export class AssistantMessage extends Schema.Class<AssistantMessage>("LLM.AssistantMessage")({
  id: Schema.optional(Schema.String),
  role: Schema.Literal("assistant"),
  content: Schema.Array(
    Schema.Union([TextPart, ReasoningPart, ToolCallPart, ToolResultPart, MediaPart, CompactionPart]).pipe(
      Schema.toTaggedUnion("type"),
    ),
  ),
  providerMetadata: Schema.optional(ProviderMetadata),
  /** Token usage of the call that produced this message, set by `generate`. */
  usage: Schema.optional(Usage),
  /** Why the call that produced this message stopped, set by `generate`. */
  finish: Schema.optional(FinishDetails),
}) {}

export class ToolMessage extends Schema.Class<ToolMessage>("LLM.ToolMessage")({
  id: Schema.optional(Schema.String),
  role: Schema.Literal("tool"),
  content: Schema.Array(ToolResultPart),
}) {}

export type Message = SystemMessage | UserMessage | AssistantMessage | ToolMessage

export type ContentPartInput = Exclude<ContentPart, MediaPart> | MediaPartInput

export namespace Message {
  export type ContentInput<Part extends { readonly type: string } = ContentPartInput> =
    | string
    | Part
    | ReadonlyArray<Part>
  export type SystemContentInput = ContentInput<TextPart>
  export type UserContentInput = ContentInput<TextPart | MediaPartInput>
  export type AssistantContentInput = ContentInput<
    Exclude<AssistantMessage["content"][number], MediaPart> | MediaPartInput
  >
  type RoleInput<Props, Content> = Omit<Props, "content"> & { readonly content: Content }
  export type SystemInput = RoleInput<
    Omit<ConstructorParameters<typeof SystemMessage>[0], "tools">,
    ContentInput<SystemMessage["content"][number]>
  > & { readonly tools?: ToolChangesInput }
  export type UserInput = RoleInput<ConstructorParameters<typeof UserMessage>[0], UserContentInput>
  export type AssistantInput = RoleInput<ConstructorParameters<typeof AssistantMessage>[0], AssistantContentInput>
  export type ToolInput = RoleInput<
    ConstructorParameters<typeof ToolMessage>[0],
    ToolResultPart | ReadonlyArray<ToolResultPart>
  >
  export type Input = SystemInput | UserInput | AssistantInput | ToolInput
}

const messageSchema = Schema.Union([SystemMessage, UserMessage, AssistantMessage, ToolMessage]).pipe(
  Schema.toTaggedUnion("role"),
  Schema.annotate({ identifier: "LLM.Message" }),
)

/** A text part. */
function text(value: string): TextPart
/** Concatenated text of an assistant message's text parts. */
function text(message: AssistantMessage): string
function text(value: string | AssistantMessage): TextPart | string {
  if (typeof value === "string") return { type: "text", text: value }
  return value.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("")
}

const isParts = <Part extends { readonly type: string }>(
  input: Part | ReadonlyArray<Part>,
): input is ReadonlyArray<Part> => Array.isArray(input)

const content = <Part extends { readonly type: string }>(
  input: string | Part | ReadonlyArray<Part>,
): Array<TextPart | Part> => (typeof input === "string" ? [text(input)] : isParts(input) ? [...input] : [input])

function contentWithMedia(input: Message.UserContentInput): UserMessage["content"]
function contentWithMedia(input: Message.AssistantContentInput): AssistantMessage["content"]
function contentWithMedia(input: Message.ContentInput): ReadonlyArray<ContentPart>
function contentWithMedia(input: Message.ContentInput): ReadonlyArray<ContentPart> {
  return content(input).map((part) => (part.type === "media" ? mediaPart(part) : part))
}

function make(input: SystemMessage | Message.SystemInput): SystemMessage
function make(input: UserMessage | Message.UserInput): UserMessage
function make(input: AssistantMessage | Message.AssistantInput): AssistantMessage
function make(input: ToolMessage | Message.ToolInput): ToolMessage
function make(input: Message | Message.Input): Message
function make(input: Message | Message.Input): Message {
  switch (input.role) {
    case "system": {
      if (input instanceof SystemMessage) return input
      const { tools, ...rest } = input
      return new SystemMessage({
        ...rest,
        content: content(input.content),
        ...(tools === undefined ? {} : { tools: toolChanges(tools) }),
      })
    }
    case "user":
      return input instanceof UserMessage
        ? input
        : new UserMessage({ ...input, content: contentWithMedia(input.content) })
    case "assistant":
      return input instanceof AssistantMessage
        ? input
        : new AssistantMessage({ ...input, content: contentWithMedia(input.content) })
    case "tool":
      return input instanceof ToolMessage
        ? input
        : new ToolMessage({ ...input, content: isParts(input.content) ? [...input.content] : [input.content] })
  }
  // Untyped callers can still pass an unknown role; reject it the way the schema does.
  return Schema.decodeUnknownSync(messageSchema)(input)
}

export const Message = withStatics(messageSchema, {
  text,
  // Typed through `MediaPartInput` so packages that infer types from `Message` can still emit declarations.
  media: (media: MediaPartInput["media"], options?: Omit<MediaPartInput, "type" | "media">): MediaPart =>
    mediaPart({ type: "media", media, ...options }),
  content: contentWithMedia,
  /** Concatenated text of an assistant message's reasoning parts. */
  reasoning: (message: AssistantMessage) =>
    message.content.flatMap((part) => (part.type === "reasoning" ? [part.text] : [])).join(""),
  /** The tool calls in an assistant message, provider-executed ones included. */
  toolCalls: (message: AssistantMessage) =>
    message.content.filter((part): part is ToolCallPart => part.type === "tool-call"),
  make,
  user: (input: Message.UserContentInput) => make({ role: "user", content: input }),
  assistant: (input: Message.AssistantContentInput) => make({ role: "assistant", content: input }),
  /**
   * Add an operator-authored instruction at this chronological point in the
   * conversation. This is distinct from the initial `LLMRequest.system`
   * prompt. Keep raw retrieved, tool, and web content out of privileged system
   * updates; pass that untrusted content through ordinary user/tool channels.
   */
  system: (input: Message.SystemContentInput) => make({ role: "system", content: input }),
  effort: (input: { readonly effort?: ReasoningEffort; readonly previous?: ReasoningEffort }) =>
    make({ role: "system", content: [{ type: "effort", effort: input.effort, previous: input.previous }] }),
  /**
   * Change the available tools at this point. A route sends the change in place when the model's `tools.updates`
   * allows it, and otherwise folds it into the top-level `tools`. Returns message input that keeps the tool objects,
   * so `ai.loop` can run an executable tool added here.
   */
  tools: (input: ToolChangesInput) => ({ role: "system" as const, content: [], tools: input }),
  tool: (result: ToolResultPart | Parameters<typeof ToolResultPart.make>[0]) =>
    make({ role: "tool", content: ["type" in result ? result : ToolResultPart.make(result)] }),
})

const toolChanges = (input: ToolChangesInput): ToolChanges => ({
  add: (input.add ?? []).map(toEntry),
  remove: (input.remove ?? []).map((item) => (typeof item === "string" ? item : item.name)),
})

/**
 * Raw-text wire encoding for a tool with exactly one required string parameter, or the one its `field` names among
 * others. Models that accept the format write that parameter's value directly instead of JSON arguments, after a
 * first line holding the others; calls still decode to the normal object input.
 */
export const Freeform = Tool.Freeform
export type Freeform = Tool.Freeform

const toolDefinitionFields = {
  name: Schema.String,
  description: Schema.String,
  inputSchema: JsonSchema,
  outputSchema: Schema.optional(JsonSchema),
  freeform: Schema.optional(Freeform),
  cache: Schema.optional(CacheHint),
  native: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
}

export type ToolDefinitionInput = Schema.Struct.Type<typeof toolDefinitionFields>

export class ToolDefinition extends Schema.Class<ToolDefinition>("LLM.ToolDefinition")({
  type: Schema.Literal("tool"),
  ...toolDefinitionFields,
}) {
  constructor(input: ToolDefinitionInput) {
    super({ ...input, type: "tool" })
  }
}

export namespace ToolDefinition {
  export type Input = ToolDefinition | ToolDefinitionInput

  /** Normalize tool definition input into the canonical `ToolDefinition` class. */
  export const make = (input: Input) => (input instanceof ToolDefinition ? input : new ToolDefinition(input))

  /**
   * The parameter a freeform call fills, when it is a required string: the one the format's `field` names, otherwise
   * the input schema's only property.
   */
  export const freeformField = (schema: JsonSchema, freeform?: Freeform) => {
    const properties = Object.entries(Schema.is(JsonSchema)(schema.properties) ? schema.properties : {})
    if (freeform?.field === undefined && properties.length !== 1) return undefined
    const [name, property] = properties.find(([name]) => (freeform?.field ?? name) === name) ?? []
    if (name === undefined || !Schema.is(JsonSchema)(property) || property.type !== "string") return undefined
    return Array.isArray(schema.required) && schema.required.includes(name) ? name : undefined
  }
}

export type ToolNamespace = {
  readonly type: "namespace"
  readonly name: string
  readonly description?: string
  readonly tools: ReadonlyArray<ToolEntry>
}

export type ToolNamespaceInput = Omit<ToolNamespace, "type" | "tools"> & {
  readonly tools: ReadonlyArray<ToolEntryInput>
}
export type ToolNamespaceEntryInput = ToolNamespaceInput & { readonly type: "namespace" }

export const ToolNamespace: Schema.Codec<ToolNamespace> & {
  readonly make: (input: ToolNamespace | ToolNamespaceInput) => ToolNamespace
} = withStatics(
  Schema.Struct({
    type: Schema.Literal("namespace"),
    name: Schema.String,
    description: Schema.optional(Schema.UndefinedOr(Schema.String)),
    tools: Schema.Array(Schema.suspend((): Schema.Codec<ToolEntry> => ToolEntry)),
  }).annotate({ identifier: "LLM.ToolNamespace" }),
  {
    make: (input: ToolNamespace | ToolNamespaceInput): ToolNamespace => ({
      ...input,
      type: "namespace",
      tools: input.tools.map(ToolEntry.make),
    }),
  },
)

export type ToolEntry = ToolDefinition | ToolNamespace
export type ToolEntryInput = ToolDefinition.Input | ToolNamespaceEntryInput
export const ToolEntry: Schema.Codec<ToolEntry> & {
  readonly make: (input: ToolEntryInput) => ToolEntry
} = withStatics(
  Schema.Union([ToolDefinition, ToolNamespace]).pipe(
    Schema.toTaggedUnion("type"),
    Schema.annotate({ identifier: "LLM.ToolEntry" }),
  ),
  {
    make: (input: ToolEntryInput): ToolEntry =>
      "type" in input && input.type === "namespace" ? ToolNamespace.make(input) : ToolDefinition.make(input),
  },
)

export class ToolChoice extends Schema.Class<ToolChoice>("LLM.ToolChoice")({
  type: Schema.Literals(["auto", "none", "required", "tool"]),
  name: Schema.optional(Schema.String),
  disableParallelToolUse: Schema.optional(Schema.Boolean),
}) {}

export namespace ToolChoice {
  export type Mode = Exclude<ToolChoice["type"], "tool">
  export type Input = ToolChoice | ConstructorParameters<typeof ToolChoice>[0] | ToolDefinition | string

  const isMode = (value: string): value is Mode => value === "auto" || value === "none" || value === "required"

  /** Select a specific named tool. */
  export const named = (value: string) => new ToolChoice({ type: "tool", name: value })

  /** Normalize ergonomic tool-choice inputs into the canonical `ToolChoice` class. */
  export const make = (input: Input) => {
    if (input instanceof ToolChoice) return input
    if (input instanceof ToolDefinition) return named(input.name)
    if (typeof input === "string") return isMode(input) ? new ToolChoice({ type: input }) : named(input)
    return new ToolChoice(input)
  }
}

/**
 * A normalized text request, the plain object `ai.request(...)` returns. Edit it with a spread, such as
 * `{ ...request, messages: [...request.messages, next] }`, or pass the edited object back to `ai.request`.
 */
export interface LLMRequest<Model extends LanguageModel = LanguageModel>
  extends BaseRequest<Model, LanguageModelProviderOptions<Model>>,
    GenerationOptionsFields {
  readonly system: ReadonlyArray<SystemPart>
  readonly messages: ReadonlyArray<Message>
  readonly tools: ReadonlyArray<ToolEntry>
  readonly toolChoice?: ToolChoice
  readonly cache?: CachePolicy
  /** Stable cache affinity for protocols that support provider-managed prompt caching. */
  readonly affinity?: string
  /** Emit a `raw` event with each provider frame before the events parsed from it. */
  readonly includeRaw?: boolean
}
