import {
  CompactionPart,
  EffortPart,
  MediaPart,
  Message,
  ModelID,
  ProviderID,
  ReasoningPart,
  StreamEvent,
  SystemPart,
  TextPart,
  ToolCallPart,
  ToolDefinition,
  ToolEntry,
  ToolNamespace,
  ToolResultPart,
  ToolResultValue,
  type AssistantMessage,
  type CompactionPartInput,
  type DeprecatedNative,
  type JsonSchema,
  type MediaPartInput,
  type ReasoningEffort,
  type SystemMessage,
  type ToolDefinitionInput,
  type ToolEntryInput,
  type ToolMessage,
  type ToolNamespaceInput,
  type UserMessage,
} from "./schema/index.js"
import type { PromiseToolChangesInput } from "./tool.js"

// Typed views of the schema-backed constructors for the Promise entry point: same runtime values, without Effect's
// `Schema` methods (`.ast`, `.pipe`, `.annotate`, `.makeEffect`, etc.) on the Promise type surface.

export interface TextPartConstructor<A extends { readonly type: string; readonly text: string }, Input = {}> {
  make(text: string, options?: Omit<A, "type" | "text"> & Input): A
  make(input: Omit<A, "type"> & Input): A
}

export const PromiseModelID: { readonly make: (value: string) => ModelID } = ModelID
export const PromiseProviderID: { readonly make: (value: string) => ProviderID } = ProviderID

export const PromiseSystemPart: TextPartConstructor<SystemPart> = SystemPart
export const PromiseTextPart: TextPartConstructor<TextPart, DeprecatedNative> = TextPart
export const PromiseReasoningPart: TextPartConstructor<ReasoningPart, DeprecatedNative> = ReasoningPart

export const PromiseMediaPart: {
  readonly make: (media: MediaPartInput["media"], options?: Omit<MediaPartInput, "type" | "media">) => MediaPart
} = MediaPart

export const PromiseToolCallPart: {
  readonly make: (input: Omit<ToolCallPart, "type"> & DeprecatedNative) => ToolCallPart
} = ToolCallPart

export const PromiseToolResultPart: {
  readonly make: (
    input: Omit<ToolResultPart, "type" | "result"> &
      DeprecatedNative & {
        readonly result: unknown
        readonly resultType?: ToolResultValue["type"]
      },
  ) => ToolResultPart
} = ToolResultPart

export const PromiseToolResultValue: {
  readonly make: (value: unknown, type?: ToolResultValue["type"]) => ToolResultValue
} = ToolResultValue

export const PromiseCompactionPart: {
  readonly make: (input: CompactionPartInput) => CompactionPart
} = CompactionPart

export const PromiseEffortPart: {
  readonly make: (input?: Omit<EffortPart, "type">) => EffortPart
} = EffortPart

export interface ToolDefinitionConstructor {
  new (input: ToolDefinitionInput): ToolDefinition
  readonly prototype: ToolDefinition
  readonly make: (input: ToolDefinition.Input) => ToolDefinition
  readonly freeformField: (schema: JsonSchema, freeform?: ToolDefinition["freeform"]) => string | undefined
}
export const PromiseToolDefinition: ToolDefinitionConstructor = ToolDefinition as unknown as ToolDefinitionConstructor

export const PromiseToolNamespace: {
  readonly make: (input: ToolNamespace | ToolNamespaceInput) => ToolNamespace
} = ToolNamespace

export const PromiseToolEntry: {
  readonly make: (input: ToolEntryInput) => ToolEntry
} = ToolEntry

export type PromiseSystemInput = Omit<Message.SystemInput, "tools"> & {
  readonly tools?: PromiseToolChangesInput
}
export type PromiseMessageInput = PromiseSystemInput | Message.UserInput | Message.AssistantInput | Message.ToolInput

export interface MessageConstructors {
  readonly text: (message: Message) => string
  readonly reasoning: (message: AssistantMessage) => string
  readonly toolCalls: (message: AssistantMessage) => Array<ToolCallPart>
  make(input: SystemMessage | PromiseSystemInput): SystemMessage
  make(input: UserMessage | Message.UserInput): UserMessage
  make(input: AssistantMessage | Message.AssistantInput): AssistantMessage
  make(input: ToolMessage | Message.ToolInput): ToolMessage
  make(input: Message | PromiseMessageInput): Message
  readonly user: (input: Message.UserContentInput) => UserMessage
  readonly assistant: (input: Message.AssistantContentInput) => AssistantMessage
  readonly system: (input: Message.SystemContentInput) => SystemMessage
  readonly effort: (input: { readonly effort?: ReasoningEffort; readonly previous?: ReasoningEffort }) => SystemMessage
  readonly tools: (input: PromiseToolChangesInput) => {
    readonly role: "system"
    readonly content: never[]
    readonly tools: PromiseToolChangesInput
  }
  readonly tool: (result: ToolResultPart | Parameters<typeof ToolResultPart.make>[0]) => ToolMessage
}
export const PromiseMessage: MessageConstructors = Message as unknown as MessageConstructors

export interface StreamEventConstructors {
  readonly compaction: (input: CompactionPartInput) => CompactionPart
  readonly stepStart: (
    input: Omit<Extract<StreamEvent, { readonly type: "step-start" }>, "type">,
  ) => Extract<StreamEvent, { readonly type: "step-start" }>
  readonly textStart: typeof StreamEvent.textStart
  readonly textDelta: typeof StreamEvent.textDelta
  readonly textEnd: typeof StreamEvent.textEnd
  readonly reasoningStart: typeof StreamEvent.reasoningStart
  readonly reasoningDelta: typeof StreamEvent.reasoningDelta
  readonly reasoningEnd: typeof StreamEvent.reasoningEnd
  readonly toolInputStart: typeof StreamEvent.toolInputStart
  readonly toolInputDelta: typeof StreamEvent.toolInputDelta
  readonly toolInputEnd: typeof StreamEvent.toolInputEnd
  readonly toolInputError: typeof StreamEvent.toolInputError
  readonly toolCall: typeof StreamEvent.toolCall
  readonly toolCallText: typeof StreamEvent.toolCallText
  readonly toolResult: typeof StreamEvent.toolResult
  readonly media: (
    input: Omit<Extract<StreamEvent, { readonly type: "media" }>, "type">,
  ) => Extract<StreamEvent, { readonly type: "media" }>
  readonly stepFinish: typeof StreamEvent.stepFinish
  readonly finish: typeof StreamEvent.finish
  readonly raw: (
    input: Omit<Extract<StreamEvent, { readonly type: "raw" }>, "type">,
  ) => Extract<StreamEvent, { readonly type: "raw" }>
}
export const PromiseStreamEvent: StreamEventConstructors = StreamEvent as unknown as StreamEventConstructors
