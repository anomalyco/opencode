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
  StreamEvent,
  ToolCallPart,
  type Finish,
  type FinishDetails,
  type LLMRequest,
  type ToolInputError,
} from "./schema/index.js"
import type { DispatchResult, PendingCall } from "./tool-runtime.js"

/**
 * Client calls to answer after a step. A call whose input was not valid JSON carries the error the model gets back,
 * so it can retry. None are left when the step hits the output token limit, which may have cut its calls off, or
 * when `answerTool` is its only client call. Called alongside other tools, `answerTool` gets a success result, so
 * every call in the history has one.
 */
export const pendingCalls = (response: LLMResponse, answerTool?: string): ReadonlyArray<PendingCall> => {
  if (response.finish.reason === "length") return []
  const calls = response.toolCalls.filter((call) => call.providerExecuted !== true)
  const invalid = response.events.filter((event) => event.type === "tool-input-error")
  if (
    answerTool !== undefined &&
    invalid.length === 0 &&
    calls.length > 0 &&
    calls.every((call) => call.name === answerTool)
  )
    return []
  return [
    ...calls.map((call) =>
      call.name === answerTool ? { call, result: { type: "text" as const, value: "Received." } } : { call },
    ),
    ...invalid.map((event) => ({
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

/** The step's assistant message, with the replayed calls for invalid input. */
export const stepAssistant = (response: LLMResponse, calls: ReadonlyArray<PendingCall>) =>
  withInvalidCalls(
    response.message,
    calls.flatMap((item) => (item.error === undefined ? [] : [item.call])),
  )

/** The step's assistant message followed by one tool message per call, in call order. */
export const stepMessages = (
  response: LLMResponse,
  calls: ReadonlyArray<PendingCall>,
  results: ReadonlyArray<DispatchResult>,
): ReadonlyArray<Message> => [
  stepAssistant(response, calls),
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
      ? { type: "auto" as const, disableParallelToolUse: request.toolChoice.disableParallelToolUse }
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
      | "webSearches",
  ) => addCount(total[key], step[key])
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
    webSearches: sum("webSearches"),
    image: addFlow(total.image, step.image),
    audio: addFlow(total.audio, step.audio),
    video: addFlow(total.video, step.video),
    experimental: addCounts(total.experimental, step.experimental),
    cost: addCost(total.cost, step.cost),
  })
}

// A total is the host's charge only when every step's is.
const addCost = (left: Usage["cost"], right: Usage["cost"]): Usage["cost"] =>
  left === undefined || right === undefined
    ? (left ?? right)
    : {
        usd: left.usd + right.usd,
        source: left.source === "provider" && right.source === "provider" ? "provider" : "estimate",
      }

const addCount = (left: number | undefined, right: number | undefined) =>
  left === undefined && right === undefined ? undefined : (left ?? 0) + (right ?? 0)

const addCounts = <Counts extends Readonly<Record<string, number | undefined>>>(
  left: Counts | undefined,
  right: Counts | undefined,
): Counts | undefined => {
  if (left === undefined || right === undefined) return left ?? right
  // Every key of a usage meter holds a count, so summing key by key keeps the meter's shape.
  return Object.fromEntries(
    [...new Set([...Object.keys(left), ...Object.keys(right)])].map((key) => [key, addCount(left[key], right[key])]),
  ) as Counts
}

const addFlow = <Meter extends Readonly<Record<string, number | undefined>>>(
  left: { readonly input?: Meter; readonly output?: Meter } | undefined,
  right: { readonly input?: Meter; readonly output?: Meter } | undefined,
) =>
  left === undefined || right === undefined
    ? (left ?? right)
    : { input: addCounts(left.input, right.input), output: addCounts(left.output, right.output) }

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
export function collect<Event extends StreamEvent, E, R>(
  events: Stream.Stream<Event, E, R>,
): Effect.Effect<CollectResult<Event>, E | AIError, R>
export function collect<E, R>(
  events: Stream.Stream<StreamEvent, E, R>,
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
    let finish: Finish | undefined
    const close = (finish: FinishDetails, usage: Usage | undefined) => {
      steps.push(ResponseFold.result(step.message, usage ?? step.usage, finish))
      assistant = messages.push(step.message) - 1
      invalid = step.events.filter((event) => event.type === "tool-input-error").map(invalidCall)
      step = ResponseFold.empty()
    }
    return Stream.runForEach(events, (event) =>
      Effect.sync(() => {
        if (event.type === "finish") {
          if (!betweenSteps) close(ResponseFold.finish(event), event.usage)
          finish = event
          return
        }
        if (event.type === "tool-result" && betweenSteps) {
          const call = invalid.find((item) => item.id === event.id)
          const previous = messages[assistant]
          if (call && previous.role === "assistant") messages[assistant] = withInvalidCalls(previous, [call])
          messages.push(
            Message.tool({
              id: event.id,
              name: event.name,
              namespace: event.namespace,
              result: event.result,
              providerMetadata: event.providerMetadata,
            }),
          )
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
        // call turned into JSON text, so that one replaces the folded message.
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
