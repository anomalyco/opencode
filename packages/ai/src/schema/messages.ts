import { Schema, SchemaTransformation } from "effect"
import { withStatics } from "@opencode/schema/schema"
import {
  type BaseRequest,
  CacheHint,
  type CachePolicy,
  type LanguageModel,
  type NativeOptionsOf,
  NativeMetadata,
  ReasoningEffort,
  type GenerationOptionsFields,
} from "./options.js"
import { ProviderID } from "./ids.js"
import { Media } from "../media.js"
import { toEntry, type ToolChangesInput } from "../tool.js"
import { ToolEntry, ToolResultValue } from "./tools.js"

export * from "./tools.js"

/** `native` under its earlier name, which part and message constructors and decoding still accept. */
export interface DeprecatedNative {
  /** @deprecated Use `native`. */
  readonly providerMetadata?: NativeMetadata
}

// Moves the deprecated `providerMetadata` to `native`, which wins when both are given.
const withNative = <A extends object>(input: A): A => {
  if (!Object.hasOwn(input, "providerMetadata")) return input
  const { providerMetadata, ...rest } = input as A & DeprecatedNative & { readonly native?: NativeMetadata }
  return { ...rest, native: rest.native ?? providerMetadata } as A
}

// Decodes the deprecated `providerMetadata` key as `native`; encoding writes only `native`.
const decodesProviderMetadata = <S extends Schema.Top & { readonly fields: Schema.Struct.Fields }>(schema: S) =>
  Schema.Struct({
    ...Object.fromEntries(Object.entries(schema.fields).map(([key, field]) => [key, Schema.toEncoded(field)])),
    providerMetadata: Schema.optional(NativeMetadata),
  }).pipe(
    Schema.decodeTo(
      schema,
      SchemaTransformation.transform({
        decode: (value) => withNative(value) as S["Encoded"],
        encode: (value: S["Encoded"]) => value as DeprecatedNative,
      }),
    ),
  ) as unknown as Schema.Codec<S["Type"], S["Encoded"] & DeprecatedNative>

export const MessageRole = Schema.Literals(["system", "user", "assistant", "tool"])
export type MessageRole = Schema.Schema.Type<typeof MessageRole>

const systemPartSchema = Schema.Struct({
  type: Schema.Literal("text"),
  text: Schema.String,
  cache: Schema.optional(CacheHint),
  metadata: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
}).annotate({ identifier: "AI.SystemPart" })
export type SystemPart = Schema.Schema.Type<typeof systemPartSchema>

/**
 * The schema of a part that carries text. `make` takes the text first or the whole part without `type`, and
 * replaces the schema's own `make`, which would take any input.
 */
export interface TextPartCodec<A extends { readonly type: string; readonly text: string }, E, Input = {}>
  extends Schema.Codec<A, E> {
  make(text: string, options?: Omit<A, "type" | "text"> & Input): A
  make(input: Omit<A, "type"> & Input): A
}

const textPartMake =
  <A extends { readonly type: string; readonly text: string }>(type: A["type"]) =>
  (input: string | (Omit<A, "type"> & DeprecatedNative), options?: Omit<A, "type" | "text"> & DeprecatedNative) =>
    (typeof input === "string"
      ? { type, text: input, ...withNative(options ?? {}) }
      : { type, ...withNative(input) }) as A

export const SystemPart: TextPartCodec<SystemPart, typeof systemPartSchema.Encoded> = withStatics(systemPartSchema, {
  make: textPartMake<SystemPart>("text"),
})

const textPartSchema = Schema.Struct({
  type: Schema.Literal("text"),
  text: Schema.String,
  cache: Schema.optional(CacheHint),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Content.Text" })
export type TextPart = Schema.Schema.Type<typeof textPartSchema>

export const TextPart: TextPartCodec<TextPart, typeof textPartSchema.Encoded & DeprecatedNative, DeprecatedNative> =
  withStatics(decodesProviderMetadata(textPartSchema), { make: textPartMake<TextPart>("text") })

const mediaPartSchema = Schema.Struct({
  type: Schema.Literal("media"),
  media: Media.AssetSchema,
  filename: Schema.optional(Schema.String),
  cache: Schema.optional(CacheHint),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Content.Media" })
export type MediaPart = Schema.Schema.Type<typeof mediaPartSchema>

/** A media part as input: `media` may be plain data, with `mediaType` naming its type when the content can't. */
export type MediaPartInput = Omit<MediaPart, "media"> &
  DeprecatedNative & {
    readonly media: Media.Input
    readonly mediaType?: string
  }

const mediaPart = (input: MediaPartInput): MediaPart => {
  // Older plugins put the payload beside mediaType instead of under media.
  const legacy = input as MediaPartInput & { readonly data?: Media.Input }
  const { mediaType, media, data, providerMetadata: _, ...part } = withNative(legacy)
  return { ...part, media: Media.make(media ?? data, mediaType) }
}

export const MediaPart = withStatics(decodesProviderMetadata(mediaPartSchema), {
  // Typed through `MediaPartInput` so packages that infer types from `MediaPart` can still emit declarations.
  make: (media: MediaPartInput["media"], options?: Omit<MediaPartInput, "type" | "media">): MediaPart =>
    mediaPart({ type: "media", media, ...options }),
})

const toolCallPartSchema = Schema.Struct({
  type: Schema.Literal("tool-call"),
  id: Schema.String,
  name: Schema.String,
  namespace: Schema.optional(Schema.String),
  input: Schema.Unknown,
  providerExecuted: Schema.optional(Schema.Boolean),
  cache: Schema.optional(CacheHint),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Content.ToolCall" })
export type ToolCallPart = Schema.Schema.Type<typeof toolCallPartSchema>

export const ToolCallPart = withStatics(decodesProviderMetadata(toolCallPartSchema), {
  make: (input: Omit<ToolCallPart, "type"> & DeprecatedNative): ToolCallPart => ({
    type: "tool-call",
    ...withNative(input),
  }),
})

const toolResultPartSchema = Schema.Struct({
  type: Schema.Literal("tool-result"),
  id: Schema.String,
  name: Schema.String,
  namespace: Schema.optional(Schema.String),
  result: ToolResultValue,
  /** Not the final result: the call is still running, and a later tool message carries its final result. */
  running: Schema.optional(Schema.Literal(true)),
  providerExecuted: Schema.optional(Schema.Boolean),
  cache: Schema.optional(CacheHint),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Content.ToolResult" })
export type ToolResultPart = Schema.Schema.Type<typeof toolResultPartSchema>

export const ToolResultPart = withStatics(decodesProviderMetadata(toolResultPartSchema), {
  make: (
    input: Omit<ToolResultPart, "type" | "result"> &
      DeprecatedNative & {
        readonly result: unknown
        readonly resultType?: ToolResultValue["type"]
      },
  ): ToolResultPart => ({
    type: "tool-result",
    id: input.id,
    name: input.name,
    namespace: input.namespace,
    result: ToolResultValue.make(input.result, input.resultType),
    ...(input.running ? { running: true } : {}),
    providerExecuted: input.providerExecuted,
    cache: input.cache,
    native: input.native ?? input.providerMetadata,
  }),
})

const reasoningPartSchema = Schema.Struct({
  type: Schema.Literal("reasoning"),
  text: Schema.String,
  encrypted: Schema.optional(Schema.String),
  cache: Schema.optional(CacheHint),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Content.Reasoning" })
export type ReasoningPart = Schema.Schema.Type<typeof reasoningPartSchema>

export const ReasoningPart: TextPartCodec<
  ReasoningPart,
  typeof reasoningPartSchema.Encoded & DeprecatedNative,
  DeprecatedNative
> = withStatics(decodesProviderMetadata(reasoningPartSchema), { make: textPartMake<ReasoningPart>("reasoning") })

const compactionFields = {
  type: Schema.Literal("compaction"),
  provider: ProviderID,
  id: Schema.optional(Schema.String),
}

/** A provider's opaque context checkpoint. */
export const EncryptedCompactionPart = Schema.Struct({
  ...compactionFields,
  encrypted: Schema.String,
  text: Schema.optionalKey(Schema.Never),
})
export type EncryptedCompactionPart = typeof EncryptedCompactionPart.Type

const summaryCompactionPart = Schema.Struct({
  ...compactionFields,
  /** Null means the provider failed to produce a summary; prior history must be retained. */
  text: Schema.NullOr(Schema.String),
  encrypted: Schema.optionalKey(Schema.Never),
})

/** A provider-generated context checkpoint, distinct from visible assistant text. */
const compactionUnion = Schema.Union([EncryptedCompactionPart, summaryCompactionPart])
// Suspended so tagged unions of parts and events see one `compaction` case instead of two.
const compactionPartSchema = Schema.suspend(() => compactionUnion).annotate({ identifier: "AI.Content.Compaction" })
export type CompactionPart = typeof compactionPartSchema.Type
export type CompactionPartInput =
  | (Omit<EncryptedCompactionPart, "type" | "provider"> & { readonly provider: string | ProviderID })
  | (Omit<typeof summaryCompactionPart.Type, "type" | "provider"> & { readonly provider: string | ProviderID })

export const CompactionPart = withStatics(compactionPartSchema, {
  make: (input: CompactionPartInput): CompactionPart =>
    Schema.decodeUnknownSync(compactionPartSchema)({
      type: "compaction",
      ...input,
      provider: typeof input.provider === "string" ? ProviderID.make(input.provider) : input.provider,
    }),
})

/** Reasoning effort changed here, from `previous` to `effort`; `undefined` is the model default. */
const effortPartSchema = Schema.Struct({
  type: Schema.Literal("effort"),
  effort: Schema.optional(ReasoningEffort),
  previous: Schema.optional(ReasoningEffort),
}).annotate({ identifier: "AI.Content.Effort" })
export type EffortPart = Schema.Schema.Type<typeof effortPartSchema>

export const EffortPart: Schema.Codec<EffortPart, typeof effortPartSchema.Encoded> & {
  readonly make: (input?: Omit<EffortPart, "type">) => EffortPart
} = withStatics(effortPartSchema, {
  make: (input: Omit<EffortPart, "type"> = {}): EffortPart => ({ type: "effort", ...input }),
})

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
}).annotate({ identifier: "AI.ToolChanges" })
export type ToolChanges = Schema.Schema.Type<typeof ToolChanges>

type MakeIn<Fields extends Schema.Struct.Fields> = Schema.Struct<Fields>["Type"]

/** Constructor input whose parts may still use the deprecated `providerMetadata`. */
type WithDeprecatedParts<Props> = Props extends { readonly content: ReadonlyArray<infer Part> }
  ? Omit<Props, "content"> & { readonly content: ReadonlyArray<Part & DeprecatedNative> }
  : never

const withNativeParts = <Props extends { readonly content: ReadonlyArray<object> }>(input: Props) => ({
  ...input,
  content: input.content.map(withNative),
})

const systemMessageFields = {
  id: Schema.optional(Schema.String),
  role: Schema.Literal("system"),
  content: Schema.Array(Schema.Union([TextPart, EffortPart]).pipe(Schema.toTaggedUnion("type"))),
  tools: Schema.optional(ToolChanges),
}

export class SystemMessage extends Schema.Class<SystemMessage>("AI.SystemMessage")(systemMessageFields) {
  constructor(input: WithDeprecatedParts<MakeIn<typeof systemMessageFields>>, options?: Schema.MakeOptions) {
    super(withNativeParts(input), options)
  }
}

const userMessageFields = {
  id: Schema.optional(Schema.String),
  role: Schema.Literal("user"),
  content: Schema.Array(Schema.Union([TextPart, MediaPart]).pipe(Schema.toTaggedUnion("type"))),
  native: Schema.optional(NativeMetadata),
}

export class UserMessage extends Schema.Class<UserMessage>("AI.UserMessage")(userMessageFields) {
  constructor(
    input: WithDeprecatedParts<MakeIn<typeof userMessageFields>> & DeprecatedNative,
    options?: Schema.MakeOptions,
  ) {
    super(withNative(withNativeParts(input)), options)
  }
}

const assistantMessageFields = {
  id: Schema.optional(Schema.String),
  role: Schema.Literal("assistant"),
  content: Schema.Array(
    Schema.Union([TextPart, ReasoningPart, ToolCallPart, ToolResultPart, MediaPart, CompactionPart]).pipe(
      Schema.toTaggedUnion("type"),
    ),
  ),
  native: Schema.optional(NativeMetadata),
}

export class AssistantMessage extends Schema.Class<AssistantMessage>("AI.AssistantMessage")(assistantMessageFields) {
  constructor(
    input: WithDeprecatedParts<MakeIn<typeof assistantMessageFields>> & DeprecatedNative,
    options?: Schema.MakeOptions,
  ) {
    super(withNative(withNativeParts(input)), options)
  }
}

const toolMessageFields = {
  id: Schema.optional(Schema.String),
  role: Schema.Literal("tool"),
  content: Schema.Array(ToolResultPart),
}

export class ToolMessage extends Schema.Class<ToolMessage>("AI.ToolMessage")(toolMessageFields) {
  constructor(input: WithDeprecatedParts<MakeIn<typeof toolMessageFields>>, options?: Schema.MakeOptions) {
    super(withNativeParts(input), options)
  }
}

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
  export type ToolResultInput = ToolResultPart | Parameters<typeof ToolResultPart.make>[0]
  export type ToolInput = RoleInput<
    ConstructorParameters<typeof ToolMessage>[0],
    ToolResultPart | ReadonlyArray<ToolResultPart>
  >
  export type Input = SystemInput | UserInput | AssistantInput | ToolInput
}

const messageSchema = Schema.Union([
  SystemMessage,
  decodesProviderMetadata(UserMessage),
  decodesProviderMetadata(AssistantMessage),
  ToolMessage,
]).pipe(Schema.toTaggedUnion("role"), Schema.annotate({ identifier: "AI.Message" }))

const isParts = <Part extends { readonly type: string }>(
  input: Part | ReadonlyArray<Part>,
): input is ReadonlyArray<Part> => Array.isArray(input)

const isToolResults = (
  input: Message.ToolResultInput | ReadonlyArray<Message.ToolResultInput>,
): input is ReadonlyArray<Message.ToolResultInput> => Array.isArray(input)

const content = <Part extends { readonly type: string }>(
  input: string | Part | ReadonlyArray<Part>,
): Array<TextPart | Part> =>
  typeof input === "string" ? [TextPart.make(input)] : isParts(input) ? [...input] : [input]

function contentWithMedia(input: Message.UserContentInput): UserMessage["content"]
function contentWithMedia(input: Message.AssistantContentInput): AssistantMessage["content"]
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

const contentOf = (message: Message): ReadonlyArray<Message["content"][number]> => message.content

export const Message = withStatics(messageSchema, {
  /** Concatenated text of a message's text parts. */
  text: (message: Message) =>
    contentOf(message)
      .flatMap((part) => (part.type === "text" ? [part.text] : []))
      .join(""),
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
   * conversation. This is distinct from the initial `TextRequest.system`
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
  tool: (result: Message.ToolResultInput | ReadonlyArray<Message.ToolResultInput>) =>
    make({
      role: "tool",
      content: (isToolResults(result) ? result : [result]).map((item) =>
        "type" in item ? item : ToolResultPart.make(item),
      ),
    }),
})

const toolChanges = (input: ToolChangesInput): ToolChanges => ({
  add: (input.add ?? []).map(toEntry),
  remove: (input.remove ?? []).map((item) => (typeof item === "string" ? item : item.name)),
})

const disableParallelToolUse = Schema.optional(Schema.Boolean)

const toolChoiceSchema = Schema.Union([
  Schema.Struct({ type: Schema.Literal("auto"), disableParallelToolUse }),
  Schema.Struct({ type: Schema.Literal("none"), disableParallelToolUse }),
  Schema.Struct({ type: Schema.Literal("required"), disableParallelToolUse }),
  Schema.Struct({ type: Schema.Literal("tool"), name: Schema.String, disableParallelToolUse }),
]).pipe(Schema.toTaggedUnion("type"), Schema.annotate({ identifier: "AI.ToolChoice" }))

/** How the model may use tools: a mode (`auto`, `none`, `required`) or one tool forced by name. */
export type ToolChoice = typeof toolChoiceSchema.Type

export namespace ToolChoice {
  export type Mode = Exclude<ToolChoice["type"], "tool">
  /** What a request's `toolChoice` takes: a mode, or `{ type: "tool", name }` to force one of the request's tools. */
  export type Input = Mode | ToolChoice
}

export const ToolChoice: Schema.Codec<ToolChoice> = toolChoiceSchema

/**
 * A normalized text request, the plain object `ai.request(...)` returns. Edit it with a spread, such as
 * `{ ...request, messages: [...request.messages, next] }`, or pass the edited object back to `ai.request`.
 */
export interface TextRequest<Model extends LanguageModel = LanguageModel>
  extends BaseRequest<Model, NativeOptionsOf<Model>>,
    GenerationOptionsFields {
  readonly system: ReadonlyArray<SystemPart>
  readonly messages: ReadonlyArray<Message>
  readonly tools: ReadonlyArray<ToolEntry>
  readonly toolChoice?: ToolChoice
  /** Portable reasoning effort, clamped to the model's declared capabilities (unknown strings pass through) and lowered to its protocol's `native` field. */
  readonly reasoning?: ReasoningEffort
  readonly cache?: CachePolicy
  /** Stable cache affinity for protocols that support provider-managed prompt caching. */
  readonly affinity?: string
  /** Emit a `raw` event with each provider frame before the events parsed from it. */
  readonly includeRaw?: boolean
}
