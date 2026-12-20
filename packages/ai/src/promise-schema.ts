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
  type ContentPartInput,
  type SystemMessage,
  type ToolMessage,
  type UserMessage,
} from "./schema/index.js"
import type { PromiseToolChangesInput } from "./tool.js"

// Typed views of the schema-backed constructors for the Promise entry point: same runtime values, without Effect's
// `Schema` methods (`.ast`, `.pipe`, `.annotate`, `.makeEffect`, etc.) on the Promise type surface. Each value is
// paired with its type alias so re-exporting from `src/index.ts` preserves both value and type imports.

type WithoutType<T> = T extends unknown ? { readonly [K in keyof T as K extends "type" ? never : K]: T[K] } : never

type PlainMake<F> = F extends (input: infer Input) => infer Output
  ? (input: Input) => Output
  : F extends (input: infer Input, ...rest: never[]) => infer Output
    ? (input: WithoutType<Input>) => Output
    : F

export type PromiseModelID = ModelID
export const PromiseModelID: Pick<typeof ModelID, "make"> = ModelID

export type PromiseProviderID = ProviderID
export const PromiseProviderID: Pick<typeof ProviderID, "make"> = ProviderID

export type PromiseSystemPart = SystemPart
export const PromiseSystemPart: Pick<typeof SystemPart, "make"> = SystemPart

export type PromiseTextPart = TextPart
export const PromiseTextPart: Pick<typeof TextPart, "make"> = TextPart

export type PromiseReasoningPart = ReasoningPart
export const PromiseReasoningPart: Pick<typeof ReasoningPart, "make"> = ReasoningPart

export type PromiseMediaPart = MediaPart
export const PromiseMediaPart: Pick<typeof MediaPart, "make"> = MediaPart

export type PromiseToolCallPart = ToolCallPart
export const PromiseToolCallPart: Pick<typeof ToolCallPart, "make"> = ToolCallPart

export type PromiseToolResultPart = ToolResultPart
export const PromiseToolResultPart: Pick<typeof ToolResultPart, "make"> = ToolResultPart

export type PromiseToolResultValue = ToolResultValue
export const PromiseToolResultValue: Pick<typeof ToolResultValue, "make"> = ToolResultValue

export type PromiseCompactionPart = CompactionPart
export const PromiseCompactionPart: Pick<typeof CompactionPart, "make"> = CompactionPart

export type PromiseEffortPart = EffortPart
export const PromiseEffortPart: Pick<typeof EffortPart, "make"> = EffortPart

export type PromiseToolNamespace = ToolNamespace
export const PromiseToolNamespace: Pick<typeof ToolNamespace, "make"> = ToolNamespace

export type PromiseToolEntry = ToolEntry
export const PromiseToolEntry: Pick<typeof ToolEntry, "make"> = ToolEntry

export interface ToolDefinitionConstructor extends Pick<typeof ToolDefinition, "make" | "freeformField"> {
  new (...args: ConstructorParameters<typeof ToolDefinition>): ToolDefinition
  readonly prototype: ToolDefinition
}
export type PromiseToolDefinition = ToolDefinition
export const PromiseToolDefinition: ToolDefinitionConstructor = ToolDefinition
export declare namespace PromiseToolDefinition {
  export type Input = ToolDefinition.Input
}

export type PromiseSystemInput = Omit<Message.SystemInput, "tools"> & {
  readonly tools?: PromiseToolChangesInput
}
export type PromiseMessageInput = PromiseSystemInput | Message.UserInput | Message.AssistantInput | Message.ToolInput

export interface MessageConstructors
  extends Pick<
    typeof Message,
    "text" | "reasoning" | "toolCalls" | "user" | "assistant" | "system" | "effort" | "tool"
  > {
  make(input: SystemMessage | PromiseSystemInput): SystemMessage
  make(input: UserMessage | Message.UserInput): UserMessage
  make(input: AssistantMessage | Message.AssistantInput): AssistantMessage
  make(input: ToolMessage | Message.ToolInput): ToolMessage
  make(input: Message | PromiseMessageInput): Message
  readonly tools: (input: PromiseToolChangesInput) => Omit<ReturnType<typeof Message.tools>, "tools"> & {
    readonly tools: PromiseToolChangesInput
  }
}
export type PromiseMessage = Message
export const PromiseMessage: MessageConstructors = Message
export declare namespace PromiseMessage {
  export type ContentInput<Part extends { readonly type: string } = ContentPartInput> = Message.ContentInput<Part>
  export type SystemContentInput = Message.SystemContentInput
  export type UserContentInput = Message.UserContentInput
  export type AssistantContentInput = Message.AssistantContentInput
  export type SystemInput = PromiseSystemInput
  export type UserInput = Message.UserInput
  export type AssistantInput = Message.AssistantInput
  export type ToolInput = Message.ToolInput
  export type Input = PromiseMessageInput
}

type StreamEventFactoryKey =
  | "compaction"
  | "stepStart"
  | "textStart"
  | "textDelta"
  | "textEnd"
  | "reasoningStart"
  | "reasoningDelta"
  | "reasoningEnd"
  | "toolInputStart"
  | "toolInputDelta"
  | "toolInputEnd"
  | "toolInputError"
  | "toolCall"
  | "toolCallText"
  | "toolResult"
  | "media"
  | "stepFinish"
  | "finish"
  | "raw"

export type StreamEventConstructors = {
  readonly [K in StreamEventFactoryKey]: PlainMake<(typeof StreamEvent)[K]>
}
export type PromiseStreamEvent = StreamEvent
export const PromiseStreamEvent: StreamEventConstructors = StreamEvent
