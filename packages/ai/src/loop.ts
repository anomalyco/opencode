import { Effect, Stream } from "effect"
import {
  AIError,
  AssistantMessage,
  InvalidProviderOutputError,
  type LLMResponse,
  type TextResponse,
  ResponseFold,
  Message,
  Usage,
  LLMEvent,
  ToolCallPart,
  ToolChoice,
  type Finish,
  type FinishDetails,
  type LLMRequest,
  type ToolInputError,
  type ToolResult,
} from "./schema/index.js"
import type { DispatchResult, PendingCall } from "./tool-runtime.js"

/**
 * Client calls to answer before the next step. A call whose input was not valid JSON carries the error the model
 * gets back, so it can retry. A step is final when it calls `answerTool`, even alongside other tools, or when it hits
 * the output token limit, which may have cut its calls off.
 */
export const pendingCalls = (response: LLMResponse, answerTool?: string): ReadonlyArray<PendingCall> => {
  if (response.finish.reason === "length") return []
  if (answerTool !== undefined && response.toolCalls.some((call) => call.name === answerTool)) return []
  return [
    ...response.toolCalls.filter((call) => call.providerExecuted !== true).map((call) => ({ call })),
    ...response.events.filter(LLMEvent.is.toolInputError).map((event) => ({
      call: invalidCall(event),
      error: `Invalid tool arguments: the input is not valid JSON. Received: ${event.raw}`,
    })),
  ]
}

/** The call to replay for input that was not valid JSON. Providers require an object input, so it is empty. */
const invalidCall = (event: ToolInputError) =>
  ToolCallPart.make({ id: event.id, name: event.name, namespace: event.namespace, input: {} })

/** Add the replayed calls for invalid input to the assistant message, so each tool result has its call. */
const withInvalidCalls = (message: AssistantMessage, calls: ReadonlyArray<ToolCallPart>) =>
  calls.length === 0 ? message : new AssistantMessage({ ...message, content: [...message.content, ...calls] })

/** The step's assistant message followed by one tool message per call, in call order. */
export const stepMessages = (
  response: LLMResponse,
  calls: ReadonlyArray<PendingCall>,
  results: ReadonlyArray<DispatchResult>,
): ReadonlyArray<Message> => [
  withInvalidCalls(
    response.message,
    calls.flatMap((item) => (item.error === undefined ? [] : [item.call])),
  ),
  ...calls.map((item, i) =>
    Message.tool({
      id: item.call.id,
      name: item.call.name,
      namespace: item.call.namespace,
      result: results[i].result,
      providerMetadata: item.call.providerMetadata,
    }),
  ),
]

/**
 * The request for the step after `response`, with its messages and tool results appended. A caller's forced
 * `toolChoice` applies to the first step only; with `keepForcedChoice` (the answer tool's) it stays.
 */
export const nextRequest = (
  request: LLMRequest,
  response: LLMResponse,
  calls: ReadonlyArray<PendingCall>,
  results: ReadonlyArray<DispatchResult>,
  keepForcedChoice: boolean,
): LLMRequest => ({
  ...request,
  toolChoice:
    !keepForcedChoice && (request.toolChoice?.type === "required" || request.toolChoice?.type === "tool")
      ? new ToolChoice({ type: "auto", disableParallelToolUse: request.toolChoice.disableParallelToolUse })
      : request.toolChoice,
  messages: [...request.messages, ...stepMessages(response, calls, results)],
})

/** Sum usage across steps. */
export const addUsage = (total: Usage | undefined, step: Usage | undefined) => {
  if (total === undefined || step === undefined) return total ?? step
  const sum = (
    key:
      | "inputTokens"
      | "outputTokens"
      | "nonCachedInputTokens"
      | "cacheReadInputTokens"
      | "cacheWriteInputTokens"
      | "reasoningTokens"
      | "totalTokens"
      | "cost",
  ) => (total[key] === undefined && step[key] === undefined ? undefined : (total[key] ?? 0) + (step[key] ?? 0))
  return new Usage({
    // Context size describes the latest call, not a running total.
    contextTokens: step.contextTokens ?? total.contextTokens,
    inputTokens: sum("inputTokens"),
    outputTokens: sum("outputTokens"),
    nonCachedInputTokens: sum("nonCachedInputTokens"),
    cacheReadInputTokens: sum("cacheReadInputTokens"),
    cacheWriteInputTokens: sum("cacheWriteInputTokens"),
    reasoningTokens: sum("reasoningTokens"),
    totalTokens: sum("totalTokens"),
    cost: sum("cost"),
  })
}

/** The result of `collect`: every step of a stream from `stream` or `loop`, folded into one value. */
export interface Collected {
  /** The final step's assistant message, the same one the terminal `finish` carries. */
  readonly message: AssistantMessage
  /** One response per model call, in order. */
  readonly steps: ReadonlyArray<TextResponse>
  /** Each step's assistant message followed by its tool results, ready to append to the request's messages. */
  readonly messages: ReadonlyArray<Message>
  /** Usage from the terminal `finish`, summed across steps for a loop. */
  readonly usage?: Usage
  readonly finish: FinishDetails
}

type FinishOf<Event> = Extract<Event, { readonly type: "finish" }>

/** `Collected`, plus `object` when the stream was started with `schema`. */
export type CollectResult<Event> = "object" extends keyof FinishOf<Event>
  ? Collected & Pick<FinishOf<Event>, "object">
  : Collected

/** Run a stream from `stream` or `loop` to the end and fold its events into the final result. */
export function collect<Event extends LLMEvent, E, R>(
  events: Stream.Stream<Event, E, R>,
): Effect.Effect<CollectResult<Event>, E | AIError, R>
export function collect<E, R>(
  events: Stream.Stream<LLMEvent, E, R>,
): Effect.Effect<Collected & { readonly object?: unknown }, E | AIError, R> {
  return Effect.suspend(() => {
    const steps: TextResponse[] = []
    const messages: Message[] = []
    let step = ResponseFold.empty()
    // Only `loop` emits step events. Between a `step-finish` and the next `step-start`, tool results come from the
    // loop running tools, and the terminal `finish` follows a step that is already closed.
    let betweenSteps = false
    // The last step's assistant message, and its calls with invalid input that the loop may answer.
    let assistant = -1
    let invalid: ReadonlyArray<ToolCallPart> = []
    // Without step events, results for client calls (the not-run ones beside a `schema` answer) arrive before the
    // `finish` that closes the step, so they wait to follow its assistant message.
    let results: ReadonlyArray<Message> = []
    let finish: Finish | undefined
    const close = (finish: FinishDetails, usage: Usage | undefined) => {
      steps.push(ResponseFold.result(step.message, usage ?? step.usage, finish))
      assistant = messages.push(step.message, ...results) - 1 - results.length
      invalid = step.events.filter(LLMEvent.is.toolInputError).map(invalidCall)
      step = ResponseFold.empty()
      results = []
    }
    return Stream.runForEach(events, (event) =>
      Effect.sync(() => {
        if (event.type === "finish") {
          if (!betweenSteps) close(ResponseFold.finish(event), event.usage)
          finish = event
          return
        }
        if (
          event.type === "tool-result" &&
          !betweenSteps &&
          Message.toolCalls(step.message).some((call) => call.id === event.id && call.providerExecuted !== true)
        ) {
          results = [...results, toolMessage(event)]
          return
        }
        if (event.type === "tool-result" && betweenSteps) {
          const call = invalid.find((item) => item.id === event.id)
          const previous = messages[assistant]
          if (call && previous.role === "assistant") messages[assistant] = withInvalidCalls(previous, [call])
          messages.push(toolMessage(event))
          return
        }
        if (event.type === "step-start") betweenSteps = false
        step = ResponseFold.reduce(step, event)
        if (event.type !== "step-finish") return
        close(ResponseFold.finish(event), event.usage)
        betweenSteps = true
      }),
    ).pipe(
      Effect.flatMap(() => {
        if (finish === undefined)
          return Effect.fail(
            new AIError({
              reason: new InvalidProviderOutputError({
                message: "The stream ended without a finish event.",
                classification: "incomplete-stream",
              }),
            }),
          )
        // A `finish` always closes a step first. With `schema`, it carries the final message with the answer tool's
        // call turned into JSON text, so that one replaces the folded message; the not-run results stay after it.
        const last = steps.length - 1
        if ("object" in finish && finish.message !== undefined) {
          messages[assistant] = finish.message
          steps[last] = { ...steps[last], message: finish.message }
        }
        const result = {
          message: steps[last].message,
          steps,
          messages,
          usage: finish.usage,
          finish: ResponseFold.finish(finish),
          ...("object" in finish ? { object: finish.object } : {}),
        }
        return Effect.succeed(result)
      }),
    )
  })
}

const toolMessage = (event: ToolResult) =>
  Message.tool({
    id: event.id,
    name: event.name,
    namespace: event.namespace,
    result: event.result,
    providerMetadata: event.providerMetadata,
  })
