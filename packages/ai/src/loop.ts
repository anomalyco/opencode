import { canFinalizeTools } from "./protocols/shared.js"
import { incompleteStreamError } from "./route/executor-service.js"
import { Effect, Stream } from "effect"
import {
  AIError,
  AssistantMessage,
  type TextResponse,
  ResponseFold,
  Message,
  Usage,
  StreamEvent,
  ToolCallPart,
  type FinishEvent,
  type FinishDetails,
  type TextRequest,
  type ToolInputErrorEvent,
} from "./schema/index.js"
import { replaceUnsupported } from "./effect-media.js"
import type { DispatchResult, PendingCall } from "./tool-runtime.js"

/**
 * Client calls to answer after a step. A call whose input was not valid JSON carries the error the model gets back,
 * so it can retry. Only normal stop / tool-calls finishes confirm calls for dispatch.
 */
export const pendingCalls = (
  response: TextResponse,
  invalid: ReadonlyArray<ToolInputErrorEvent>,
): ReadonlyArray<PendingCall> => {
  if (!canFinalizeTools(response.finish.reason)) return []
  const calls = Message.toolCalls(response.message).filter((call) => call.providerExecuted !== true)
  return [
    ...calls.map((call) => ({ call })),
    ...invalid.map((event) => ({
      call: invalidCall(event),
      error: `Invalid tool arguments: the input is not valid JSON. Received: ${event.raw}`,
    })),
  ]
}

/** The call to replay for input that was not valid JSON. Providers require an object input, so it is empty. */
const invalidCall = (event: ToolInputErrorEvent) =>
  ToolCallPart.make({ id: event.id, name: event.name, namespace: event.namespace, input: {} })

/** Add the replayed calls for invalid input to the assistant message, so each tool result has its call. */
const withInvalidCalls = (message: AssistantMessage, calls: ReadonlyArray<ToolCallPart>) =>
  calls.length === 0 ? message : new AssistantMessage({ ...message, content: [...message.content, ...calls] })

/** The step's assistant message, with the replayed calls for invalid input. */
export const stepAssistant = (response: TextResponse, calls: ReadonlyArray<PendingCall>) =>
  withInvalidCalls(
    response.message,
    calls.flatMap((item) => (item.error === undefined ? [] : [item.call])),
  )

/** The step's assistant message followed by one tool message per call, in call order. */
export const stepMessages = (
  response: TextResponse,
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
      native: item.call.native,
    }),
  ),
]

/**
 * The request for the step after `response`, with its messages and tool results appended. A caller's forced
 * `toolChoice` applies to the first step only.
 */
export const nextRequest = (
  request: TextRequest,
  response: TextResponse,
  calls: ReadonlyArray<PendingCall>,
  results: ReadonlyArray<DispatchResult>,
): TextRequest => {
  const [assistant, ...tools] = stepMessages(response, calls, results)
  return {
    ...request,
    toolChoice:
      request.toolChoice?.type === "required" || request.toolChoice?.type === "tool"
        ? { type: "auto" as const, disableParallelToolUse: request.toolChoice.disableParallelToolUse }
        : request.toolChoice,
    messages: [...request.messages, assistant, ...replaceUnsupported(tools, request.model)],
  }
}

type UsageCombine = {
  readonly [K in keyof typeof Usage.fields]: (total: Usage[K], step: Usage[K]) => Usage[K]
}

const COMBINE_USAGE: UsageCombine = {
  // Context size describes the latest call, not a running total.
  contextTokens: (total, step) => step ?? total,
  inputTokens: (total, step) => addCount(total, step),
  outputTokens: (total, step) => addCount(total, step),
  nonCachedInputTokens: (total, step) => addCount(total, step),
  cacheReadInputTokens: (total, step) => addCount(total, step),
  cacheWriteInputTokens: (total, step) => addCount(total, step),
  reasoningTokens: (total, step) => addCount(total, step),
  totalTokens: (total, step) => addCount(total, step),
  webSearches: (total, step) => addCount(total, step),
  image: (total, step) => addFlow(total, step),
  audio: (total, step) => addFlow(total, step),
  video: (total, step) => addFlow(total, step),
  experimental: (total, step) => addCounts(total, step),
  cost: (total, step) => addCost(total, step),
  // Provider-native payloads are per-step, not additive across steps.
  native: () => undefined,
}

/** Sum usage across steps. */
export const addUsage = (total: Usage | undefined, step: Usage | undefined) => {
  if (total === undefined || step === undefined) return total ?? step
  return new Usage(
    Object.fromEntries(
      (Object.keys(COMBINE_USAGE) as Array<keyof UsageCombine>).map((key) => [
        key,
        COMBINE_USAGE[key](total[key] as never, step[key] as never),
      ]),
    ),
  )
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
export interface LoopResponse {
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

/** Run a stream from `stream` or `loop` to the end and fold its events into the final result. */
export const collect = <E, R>(
  events: Stream.Stream<StreamEvent, E, R>,
): Effect.Effect<LoopResponse, E | AIError, R> => {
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
    let finish: FinishEvent | undefined
    const close = (finish: FinishDetails, usage: Usage | undefined) => {
      steps.push(ResponseFold.result(step.message, usage ?? step.usage, finish))
      assistant = messages.push(step.message) - 1
      invalid = step.invalid.map(invalidCall)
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
              native: event.native,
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
        if (finish === undefined) return Effect.fail(incompleteStreamError("The stream ended without a finish event."))
        const last = steps.length - 1
        return Effect.succeed({
          message: steps[last].message,
          steps,
          messages,
          usage: finish.usage,
          finish: ResponseFold.finish(finish),
        })
      }),
    )
  })
}
