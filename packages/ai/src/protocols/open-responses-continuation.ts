import { AIError } from "../schema/index.js"
import type {
  ChannelCheckpoint,
  ChannelCreate,
  ChannelObservation,
  WebSocketChannelDriver,
} from "../route/transport/index.js"
import { Effect, Option, Schema } from "effect"
import * as ProviderShared from "./shared.js"
import { OpenResponses } from "./open-responses.js"

const PROTOCOL = "open-responses.websocket.v1"
const VERSION = 1

const CheckpointValue = Schema.Struct({
  version: Schema.Literal(VERSION),
  responseID: Schema.String.check(Schema.makeFilter((id) => id.trim().length > 0)),
  request: Schema.Record(Schema.String, Schema.Unknown),
  output: Schema.Array(Schema.Unknown),
})
type CheckpointValue = typeof CheckpointValue.Type
const decodeCheckpointValue = Schema.decodeUnknownOption(CheckpointValue)

/**
 * Fields to send next to `previous_response_id` on an incremental step, or undefined to send the step in full.
 * Whether omitted fields carry over from the continued response is provider behavior the route must know.
 */
export type Shape = (request: Readonly<Record<string, unknown>>) => Readonly<Record<string, unknown>> | undefined

export interface DriverInput {
  readonly id: string
  readonly name: string
  readonly request: Readonly<Record<string, unknown>>
  readonly base: (
    create: ChannelCreate,
    frame: string,
    event: OpenResponses.Event,
  ) => Effect.Effect<ChannelObservation, AIError>
  readonly continuation?: Shape
}

const checkpointValue = (checkpoint: ChannelCheckpoint | undefined) =>
  checkpoint?.protocol === PROTOCOL ? Option.getOrUndefined(decodeCheckpointValue(checkpoint.value)) : undefined

// Matches canonical JSON string equality without allocating strings: records compare independent of key order
// and ignore own keys valued `undefined`, -0 equals 0, and non-finite numbers (NaN, +/-Infinity -> "null") or
// exotic primitives fall back to encodeJson.
const equal = (a: unknown, b: unknown): boolean => {
  if (a === b) return true
  if (a === undefined || b === undefined) return false
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false
    for (let i = 0; i < a.length; i++) {
      if (!equal(a[i], b[i])) return false
    }
    return true
  }
  if (ProviderShared.isRecord(a) || ProviderShared.isRecord(b)) {
    if (!ProviderShared.isRecord(a) || !ProviderShared.isRecord(b)) return false
    let countA = 0
    for (const key in a) {
      if (!Object.hasOwn(a, key)) continue
      const value = a[key]
      if (value === undefined) continue
      if (!Object.hasOwn(b, key) || !equal(value, b[key])) return false
      countA++
    }
    let countB = 0
    for (const key in b) {
      if (Object.hasOwn(b, key) && b[key] !== undefined) countB++
    }
    return countA === countB
  }
  if (typeof a === "string" || typeof b === "string" || typeof a === "boolean" || typeof b === "boolean") return false
  if ((typeof a === "number" && Number.isFinite(a)) || (typeof b === "number" && Number.isFinite(b))) return false
  return ProviderShared.encodeJson(a) === ProviderShared.encodeJson(b)
}

const json = (value: unknown): unknown => {
  if (typeof value !== "string") return value
  try {
    return JSON.parse(value)
  } catch {
    return value
  }
}

const comparable = (value: Record<string, unknown>) => {
  if (value.type === "message" && value.role === "assistant")
    return {
      role: "assistant",
      // Annotations and logprobs describe the response, not the text replayed in model input.
      content: Array.isArray(value.content)
        ? value.content.map((part) =>
            ProviderShared.isRecord(part) && part.type === "output_text" ? { type: part.type, text: part.text } : part,
          )
        : value.content,
      ...(value.phase === undefined ? {} : { phase: value.phase }),
    }
  return value
}

const equalAssistantContent = (a: unknown, b: unknown): boolean => {
  if (a === b) return true
  if (!Array.isArray(a) || !Array.isArray(b)) return equal(a, b)
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    const partA = a[i]
    const partB = b[i]
    if (partA === partB) continue
    const textA = ProviderShared.isRecord(partA) && partA.type === "output_text"
    const textB = ProviderShared.isRecord(partB) && partB.type === "output_text"
    if (textA && textB) {
      if (!equal(partA.text, partB.text)) return false
      continue
    }
    if (textA || textB || !equal(partA, partB)) return false
  }
  return true
}

const equalItem = (a: unknown, b: unknown): boolean => {
  if (a === b) return true
  if (!ProviderShared.isRecord(a) || !ProviderShared.isRecord(b)) return equal(a, b)
  if (a.type === "function_call" || b.type === "function_call") {
    if (a.type !== "function_call" || b.type !== "function_call") return false
    return (
      equal(a.call_id, b.call_id) &&
      equal(a.name, b.name) &&
      (a.arguments === b.arguments || equal(json(a.arguments), json(b.arguments)))
    )
  }
  if (a.type === "custom_tool_call" || b.type === "custom_tool_call") {
    if (a.type !== "custom_tool_call" || b.type !== "custom_tool_call") return false
    return equal(a.call_id, b.call_id) && equal(a.name, b.name) && equal(a.input, b.input)
  }
  if (a.type === "reasoning" || b.type === "reasoning") {
    if (a.type !== "reasoning" || b.type !== "reasoning") return false
    return equal(a.summary, b.summary) && equal(a.encrypted_content, b.encrypted_content)
  }
  if (a.type === "message" && a.role === "assistant" && b.type === "message" && b.role === "assistant")
    return equal(a.phase, b.phase) && equalAssistantContent(a.content, b.content)
  return equal(comparable(a), comparable(b))
}

const invariant = (request: Readonly<Record<string, unknown>>) => {
  const {
    type: _type,
    input: _input,
    previous_response_id: _previousResponseID,
    max_output_tokens: maxOutputTokens,
    ...rest
  } = request
  // The budget bounds this response, not the chain, so its value may change. Its presence is chain state:
  // a delta that omits it inherits the checkpoint value, so removing it needs a full request.
  return maxOutputTokens === undefined ? rest : { ...rest, max_output_tokens: true }
}

const incremental = (
  request: Readonly<Record<string, unknown>>,
  checkpoint: CheckpointValue,
): ReadonlyArray<unknown> | undefined => {
  const input = request.input
  const previousInput = checkpoint.request.input
  if (!Array.isArray(input) || !Array.isArray(previousInput)) return undefined
  const baselineLength = previousInput.length + checkpoint.output.length
  if (input.length <= baselineLength) return undefined
  if (!equal(invariant(request), invariant(checkpoint.request))) return undefined
  for (let i = 0; i < previousInput.length; i++) {
    if (!equalItem(previousInput[i], input[i])) return undefined
  }
  for (let i = 0; i < checkpoint.output.length; i++) {
    if (!equalItem(checkpoint.output[i], input[previousInput.length + i])) return undefined
  }
  return input.slice(baselineLength)
}

const code = (event: OpenResponses.Event) => OpenResponses.errorDetail(event).code

const rejected = (
  observation: Extract<ChannelObservation, { readonly type: "provider-failure" }>,
  recovery: "retry-full" | "rotate-and-retry-full",
): ChannelObservation => ({
  type: "rejected",
  recovery,
  error: new AIError({
    reason: new AIError.Network({
      message: observation.error.message,
      body: observation.error.reason.body,
      http: observation.error.reason.http,
      cause: observation.error.reason.cause,
      transport: "websocket",
      operation: "read",
      phase: "receive",
      delivery: "rejected",
      recovery,
    }),
  }),
})

export const driver = (input: DriverInput): WebSocketChannelDriver => {
  const { previous_response_id: rawPrevious, ...rest } = input.request
  const callerPrevious = typeof rawPrevious === "string" && rawPrevious.trim().length > 0
  const request = callerPrevious ? input.request : rest
  const shape = input.continuation ?? ((fields: Readonly<Record<string, unknown>>) => fields)
  let output: OpenResponses.StreamItem[] = []
  return {
    create: (checkpoint) =>
      Effect.try({
        try: () => {
          output = []
          const previous = callerPrevious ? undefined : checkpointValue(checkpoint)
          // Ask the route first: diffing the whole history is wasted when it declines the continuation.
          const fields = previous ? shape(request) : undefined
          const delta = previous && fields ? incremental(request, previous) : undefined
          if (!previous || !fields || !delta)
            return { message: ProviderShared.encodeJson(request), mode: "full" as const }
          return {
            message: ProviderShared.encodeJson({ ...fields, input: delta, previous_response_id: previous.responseID }),
            mode: "incremental" as const,
          }
        },
        catch: (cause) =>
          ProviderShared.invalidRequest(
            `Could not build the request body: ${ProviderShared.errorText(cause)}`,
            cause,
          ),
      }),
    observe: (create, frame) =>
      Effect.gen(function* () {
        const event = yield* OpenResponses.decodeChannelEvent(frame).pipe(
          Effect.mapError((cause) =>
            ProviderShared.eventError(input.id, `Invalid ${input.name} WebSocket event`, frame, cause),
          ),
        )
        const observation = yield* input.base(create, frame, event)
        if (event.type === "response.output_item.done" && event.item) output.push(event.item)
        if (observation.type === "provider-failure") {
          const rejection = code(event)
          if (!callerPrevious && rejection === "previous_response_not_found") return rejected(observation, "retry-full")
          if (rejection === "websocket_connection_limit_reached") return rejected(observation, "rotate-and-retry-full")
          // Only the continuation distinguishes an incremental send from a full one, so an unclassified
          // invalid request there is retried full; Codex reports a stale previous_response_id that way, with
          // no code. Classified failures such as context overflow keep their runner-owned recovery.
          if (create.mode === "incremental" && observation.error.reason._tag === "InvalidRequest")
            return rejected(observation, "retry-full")
        }
        if (observation.type !== "completed") return observation
        // A caller-supplied continuation lacks full history, and a trigger installs a different context window.
        // Clear the append baseline, retaining the socket.
        if (
          callerPrevious ||
          (Array.isArray(request.input) &&
            request.input.some((item) => ProviderShared.isRecord(item) && item.type === "compaction_trigger"))
        )
          return observation
        const responseID = event.response?.id
        if (!responseID || responseID.trim().length === 0) return observation
        return {
          ...observation,
          checkpoint: {
            protocol: PROTOCOL,
            value: {
              version: VERSION,
              responseID,
              request,
              // Completion can re-encrypt reasoning. Callers replay the item already emitted by output_item.done.
              output: event.response?.output?.length
                ? event.response.output.map((item) =>
                    item.type === "reasoning" && item.id !== undefined
                      ? (output.find((done) => done.type === item.type && done.id === item.id) ?? item)
                      : item,
                  )
                : output.slice(),
            } satisfies CheckpointValue,
          },
        }
      }),
  }
}

export * as OpenResponsesContinuation from "./open-responses-continuation.js"
