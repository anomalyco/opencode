import { httpApi, internal, isCustom } from "../api-internal.js"
import { Cause, Effect, Exit, Option, Pull, Schema, Stream } from "effect"
import type { NonEmptyReadonlyArray } from "effect/Array"
import { asNonEmpty, compileSchemaFast, isNonEmpty } from "./fast-stream.js"
import { Api } from "../api.js"
import { resolve } from "./credential.js"
import { Endpoint } from "./endpoint.js"
import { RequestExecutor } from "./executor.js"
import { Protocol } from "./protocol.js"
import type { HttpMiddleware, TransportRuntime, WebSocketChannelExecutor } from "./transport/index.js"
import { WebSocketPool } from "./transport/websocket-pool.js"
import { applyCachePolicy } from "../cache-policy.js"
import { costFacts, estimateCost } from "../cost.js"
import { applyAsyncTools } from "../async-tools.js"
import { applyEffortUpdates } from "../effort-updates.js"
import { mapToolUpdates, planToolUpdates } from "../tool-updates.js"
import { normalizeToolHistory } from "../tool-history.js"
import { sanitizeSurrogates } from "../utils/sanitize.js"
import * as ProviderShared from "../protocols/shared.js"
import { ToolSchemaProjection } from "../protocols/utils/tool-schema.js"
import type { NativeOptions } from "../schema/index.js"
import type { LLMRequestInput } from "../text.js"
import {
  AIError,
  CompactionResponse,
  CompactionCheckpointResponse,
  type TextResponse,
  ResponseFold,
  type LanguageModel,
  Message,
  StreamEvent,
  type Cost,
  Usage,
  ToolEntry,
  type LLMRequest,
  mergeGeneration,
  mergeNativeOptions,
  mergeTransport,
  withContext,
  withPartial,
} from "../schema/index.js"

/** Text operations over a request executor; the `AI` service exposes them beside its media groups. */
export interface TextOperations {
  readonly compact: CompactMethod
  readonly stream: StreamMethod
  readonly generate: GenerateMethod
}

/**
 * Options of a text call. `webSocket: { session }` sends the call over that session's socket, from the
 * `WebSocket.Service` in context, for APIs that offer WebSocket; others use HTTP.
 */
export interface StreamOptions {
  readonly http?: HttpMiddleware
  readonly webSocket?: WebSocketPool.Options
}

/** `StreamOptions` with `webSocket` resolved to the executor that carries the call. */
export interface ExecuteOptions {
  readonly http?: HttpMiddleware
  readonly webSocket?: WebSocketChannelExecutor
}

const executeOptions = (options: StreamOptions | undefined): Effect.Effect<ExecuteOptions, AIError> => {
  const webSocket = options?.webSocket
  if (webSocket === undefined) return Effect.succeed({ http: options?.http })
  return Effect.serviceOption(WebSocketPool.Service).pipe(
    Effect.flatMap((source) =>
      Option.isNone(source)
        ? ProviderShared.invalidRequest(
            "webSocket: { session } needs a WebSocket pool: AI.make({ webSocket: true }), or WebSocket.layer() in Effect",
          )
        : Effect.succeed({ http: options?.http, webSocket: WebSocketPool.executor(source.value, webSocket) }),
    ),
  )
}

export interface StreamMethod {
  (request: LLMRequest, options?: StreamOptions): Stream.Stream<StreamEvent, AIError>
}

export interface GenerateMethod {
  (request: LLMRequest, options?: StreamOptions): Effect.Effect<TextResponse, AIError>
}

/** Compaction through `api`, the model's own API. */
export type CompactOperation = (
  request: LLMRequest,
  api: Api.Http,
  executor: RequestExecutor.Interface,
  options?: Pick<StreamOptions, "http">,
) => Effect.Effect<CompactionResponse, AIError>

export type TriggerCompactOperation = (
  request: LLMRequest,
  api: Api.Http,
  executor: RequestExecutor.Interface,
  options: ExecuteOptions,
) => Effect.Effect<CompactionCheckpointResponse, AIError>

/** Protocol capabilities, not deployment/model eligibility. */
export interface CompactionOperations {
  readonly endpoint?: CompactOperation
  readonly trigger?: TriggerCompactOperation
}

export interface EndpointCompactOptions extends Pick<StreamOptions, "http"> {
  readonly mechanism?: "endpoint"
  readonly webSocket?: never
}

export interface TriggerCompactOptions extends StreamOptions {
  readonly mechanism: "trigger"
}

type EndpointModel = LanguageModel<NativeOptions, { readonly endpoint: true }>
type TriggerModel = LanguageModel<NativeOptions, { readonly trigger: true }>

/** A text request whose model supports explicit compaction. */
export type CompactionRequest = LLMRequestInput & { readonly model: EndpointModel }
/** A text request whose model supports trigger compaction checkpoints. */
export type CheckpointRequest = LLMRequestInput & { readonly model: TriggerModel }

export interface CompactMethod<R = never> {
  (
    request: LLMRequest & { readonly model: TriggerModel },
    options: TriggerCompactOptions,
  ): Effect.Effect<CompactionCheckpointResponse, AIError, R>
  (
    request: LLMRequest & { readonly model: EndpointModel },
    options?: EndpointCompactOptions,
  ): Effect.Effect<CompactionResponse, AIError, R>
}

/** Whether a model, or a text request's model, supports compaction through the given mechanism. */
export function canCompact<Model extends LanguageModel>(
  model: Model,
  options: { readonly mechanism: "trigger" },
): model is Model & TriggerModel
export function canCompact<Request extends { readonly model: LanguageModel }>(
  request: Request,
  options: { readonly mechanism: "trigger" },
): request is Request & { readonly model: TriggerModel }
export function canCompact<Model extends LanguageModel>(
  model: Model,
  options?: { readonly mechanism?: "endpoint" },
): model is Model & EndpointModel
export function canCompact<Request extends { readonly model: LanguageModel }>(
  request: Request,
  options?: { readonly mechanism?: "endpoint" },
): request is Request & { readonly model: EndpointModel }
export function canCompact(
  target: LanguageModel | { readonly model: LanguageModel },
  options?: { readonly mechanism?: string },
) {
  const model = "kind" in target ? target : target.model
  if (options?.mechanism === "trigger") return internal(model.api).compact?.trigger !== undefined
  if (options?.mechanism !== undefined && options.mechanism !== "endpoint") return false
  return internal(model.api).compact?.endpoint !== undefined
}

export const unsupportedCompaction = (model: LanguageModel, mechanism: string | undefined) => {
  if (mechanism !== undefined && mechanism !== "endpoint" && mechanism !== "trigger")
    return ProviderShared.invalidRequest(`Unknown compaction mechanism: ${mechanism}`)
  return ProviderShared.unsupportedOperation({
    operation: mechanism === "trigger" ? "compact.trigger" : "compact",
    provider: model.provider,
    route: model.api.name,
    message: `${label(model)} does not support ${mechanism === "trigger" ? "trigger" : "explicit"} compaction`,
  })
}

const resolveRequestOptions = (request: LLMRequest): LLMRequest => {
  const folded = applyAsyncTools(request)
  const messages = normalizeToolHistory(folded.messages)
  const normalized = messages === folded.messages ? folded : { ...folded, messages }
  const options = normalized.model.options
  const http = mergeTransport(options, normalized).http
  const capabilities = normalized.model.capabilities
  const generation = mergeGeneration(options, normalized)
  return {
    ...normalized,
    ...generation,
    // Models that reject a sampling knob fail the whole request, so drop the ones the catalog marks unsupported.
    temperature: capabilities?.temperature === false ? undefined : generation.temperature,
    topP: capabilities?.topP === false ? undefined : generation.topP,
    topK: capabilities?.topK === false ? undefined : generation.topK,
    native: mergeNativeOptions(options?.native, normalized.native),
    // Only a request carries `fetch`; the merge keeps the settings models and routes share.
    http: normalized.http?.fetch === undefined ? http : { ...http, fetch: normalized.http.fetch },
  }
}

const incompleteStreamError = (route: string) =>
  new AIError({
    reason: new AIError.Provider({
      message: "The provider response ended unexpectedly.",
      problem: "incomplete-stream",
    }),
  })

const requireTerminalEvent = (route: string) => (events: Stream.Stream<StreamEvent, AIError>) =>
  Stream.suspend(() => {
    let terminal = false
    return events.pipe(
      Stream.mapEffect((event) => {
        // Raw events carry provider frames that may trail the terminal event.
        if (terminal && event.type !== "raw")
          return Effect.fail(
            ProviderShared.eventError(route, `Provider emitted ${event.type} after the terminal event`),
          )
        if (event.type === "finish") terminal = true
        return Effect.succeed(event)
      }),
      Stream.onEnd(Effect.suspend(() => (terminal ? Effect.void : Effect.fail(incompleteStreamError(route))))),
    )
  })

const decodeJsonOption = Schema.decodeUnknownOption(ProviderShared.Json)

// JSON text frames are parsed; non-JSON sentinels such as `[DONE]` stay strings.
const rawFrame = (frame: unknown) =>
  typeof frame === "string" ? Option.getOrElse(decodeJsonOption(frame), () => frame) : frame

// Transports may interleave their own marker objects with provider frames, e.g. Gemini's continuation boundary.
const isProviderFrame = (frame: unknown) =>
  typeof frame !== "object" ||
  frame === null ||
  Array.isArray(frame) ||
  Object.getPrototypeOf(frame) === Object.prototype

/** `provider/api`, the name errors give a model's API. */
export const label = (model: LanguageModel) => `${model.provider}/${model.api.name}`

/** A model with no base URL fails here, before any I/O. */
const requireBaseURL = (request: LLMRequest): Effect.Effect<LLMRequest, AIError> =>
  request.model.api.baseURL !== undefined
    ? Effect.succeed(request)
    : Effect.fail(
        new AIError({ reason: new AIError.InvalidRequest({ message: `${label(request.model)} needs a baseURL` }) }),
      )

/** Where a model whose base URL is read sends its requests. */
export const endpoint = <Body>(
  api: Api.Http<string, CompactionOperations | undefined, Body>,
): Endpoint.Resolved<Body> =>
  Endpoint.path(api.path, { baseURL: typeof api.baseURL === "string" ? api.baseURL : undefined, query: api.query })

/** Prepares `body` for `api`'s transport with the API's endpoint and auth. */
export const prepareTransport = <Body>(
  api: Api.Http<string, CompactionOperations | undefined, Body>,
  body: Body,
  request: LLMRequest,
  options?: ExecuteOptions,
) =>
  api.transport.prepare({
    body,
    request,
    endpoint: endpoint(api),
    auth: resolve(api.auth, request.model.auth, request.apiKey),
    encodeBody: ProviderShared.encodeJson,
    middleware: RequestExecutor.withFetch(request.http?.fetch, options?.http),
    webSocket: options?.webSocket,
  })

/** Runs a prepared request through `api`'s transport and decodes its stream with the API's protocol. */
export const streamPrepared = (
  api: Api.Http,
  prepared: unknown,
  request: LLMRequest,
  runtime: TransportRuntime,
  options?: ExecuteOptions,
): Stream.Stream<StreamEvent, AIError> => {
  const protocol = api.protocol
  const route = label(request.model)
  const fastDecode = compileSchemaFast(protocol.stream.event)
  const decodeEvent = Schema.decodeUnknownEffect(protocol.stream.event)
  return Stream.unwrap(
    api.transport.execute(prepared, request, runtime, options).pipe(
      Effect.map((execution) => {
        const terminal = protocol.stream.terminal
        const onHalt = protocol.stream.onHalt
        const includeRaw = request.includeRaw === true
        const attachHttp = (error: AIError): AIError =>
          error.reason.http !== undefined || execution.http === undefined
            ? error
            : new AIError({
                reason: withContext(error.reason, { http: execution.http }),
              })
        // Preserve assembled inputs; replace only serialized event fallbacks with their original wire data.
        const frameError = (frame: unknown, event: unknown, error: AIError): AIError =>
          attachHttp(
            new AIError({
              reason: withContext(error.reason, {
                body:
                  error.reason.body !== undefined && error.reason.body !== ProviderShared.encodeJson(event)
                    ? error.reason.body
                    : (execution.body?.(frame) ??
                      (typeof frame === "string" ? frame : ProviderShared.encodeJson(frame))),
              }),
            }),
          )
        const decodeFailure = (frame: unknown, cause: unknown): AIError =>
          frameError(
            frame,
            frame,
            ProviderShared.eventError(
              api.name,
              `Invalid ${route} stream event`,
              typeof frame === "string" ? frame : ProviderShared.encodeJson(frame),
              cause,
            ),
          )
        const stream = Stream.transformPull(execution.frames, (pull) =>
            Effect.sync(() => {
              let state = protocol.stream.initial(request)
              let sawFinish = false
              let upstreamDone = false
              let halted = false
              let pendingError: AIError | undefined

              const pushChecked = (out: StreamEvent[], event: StreamEvent): AIError | undefined => {
                // Raw events carry provider frames that may trail the terminal event.
                if (sawFinish && event.type !== "raw")
                  return attachHttp(
                    ProviderShared.eventError(route, `Provider emitted ${event.type} after the terminal event`),
                  )
                if (event.type === "finish") sawFinish = true
                out.push(event)
                return undefined
              }

              const appendOutput = (
                out: StreamEvent[],
                frame: unknown,
                output: ReadonlyArray<StreamEvent>,
              ): AIError | undefined => {
                if (includeRaw && isProviderFrame(frame)) {
                  const err = pushChecked(out, { type: "raw", data: execution.raw?.(frame) ?? rawFrame(frame) })
                  if (err !== undefined) return err
                }
                for (let j = 0; j < output.length; j++) {
                  const err = pushChecked(out, output[j]!)
                  if (err !== undefined) return err
                }
                return undefined
              }

              type EventPull = Pull.Pull<NonEmptyReadonlyArray<StreamEvent>, AIError, void>
              type StepTuple = readonly [unknown, ReadonlyArray<StreamEvent>]

              const finishStream = (): EventPull => {
                if (halted) return Cause.done()
                halted = true
                if (!onHalt) {
                  if (!sawFinish) return Effect.fail(attachHttp(incompleteStreamError(route)))
                  return Cause.done()
                }
                return onHalt(state).pipe(
                  Effect.mapError(attachHttp),
                  Effect.flatMap((haltEvents): EventPull => {
                    const out: StreamEvent[] = []
                    for (let i = 0; i < haltEvents.length; i++) {
                      const err = pushChecked(out, haltEvents[i]!)
                      if (err !== undefined) {
                        if (isNonEmpty(out)) {
                          pendingError = err
                          return Effect.succeed(out)
                        }
                        return Effect.fail(err)
                      }
                    }
                    if (!sawFinish) {
                      const err = attachHttp(incompleteStreamError(route))
                      if (isNonEmpty(out)) {
                        pendingError = err
                        return Effect.succeed(out)
                      }
                      return Effect.fail(err)
                    }
                    return isNonEmpty(out) ? Effect.succeed(out) : Cause.done()
                  }),
                )
              }

              interface PendingStep {
                readonly frame: unknown
                readonly event: unknown
                readonly isTerminal: boolean
                readonly effect: Effect.Effect<StepTuple, AIError>
              }

              const processAsync = (
                frames: NonEmptyReadonlyArray<unknown>,
                startIndex: number,
                out: StreamEvent[],
                pending?: PendingStep,
              ): EventPull =>
                Effect.gen(function* () {
                  if (pending !== undefined) {
                    const exit = yield* Effect.exit(pending.effect)
                    if (Exit.isFailure(exit)) {
                      const squashed = Cause.squash(exit.cause)
                      if (squashed instanceof AIError) {
                        const err = frameError(pending.frame, pending.event, squashed)
                        if (isNonEmpty(out)) {
                          pendingError = err
                          return out
                        }
                        return yield* Effect.fail(err)
                      }
                      return yield* Effect.failCause(exit.cause)
                    }
                    state = exit.value[0]
                    const err = appendOutput(out, pending.frame, exit.value[1])
                    if (err !== undefined) {
                      if (isNonEmpty(out)) {
                        pendingError = err
                        return out
                      }
                      return yield* Effect.fail(err)
                    }
                    if (pending.isTerminal) {
                      upstreamDone = true
                      if (isNonEmpty(out)) return out
                      return yield* next
                    }
                  }
                  for (let i = startIndex; i < frames.length; i++) {
                    const frame = frames[i]
                    const fastDecoded = fastDecode ? fastDecode(frame) : undefined
                    let event: unknown
                    if (fastDecoded !== undefined) {
                      event = fastDecoded.value
                    } else {
                      const exit = yield* Effect.exit(decodeEvent(frame))
                      if (Exit.isFailure(exit)) {
                        const err = decodeFailure(frame, Cause.squash(exit.cause))
                        if (isNonEmpty(out)) {
                          pendingError = err
                          return out
                        }
                        return yield* Effect.fail(err)
                      }
                      event = exit.value
                    }
                    const isTerminal = terminal !== undefined && terminal(event)
                    const stepEffect = protocol.stream.step(state, event) as Effect.Effect<StepTuple, AIError>
                    const exit: Exit.Exit<StepTuple, AIError> = Exit.isExit(stepEffect)
                      ? (stepEffect as Exit.Exit<StepTuple, AIError>)
                      : yield* Effect.exit(stepEffect)
                    if (Exit.isFailure(exit)) {
                      const squashed = Cause.squash(exit.cause)
                      if (squashed instanceof AIError) {
                        const err = frameError(frame, event, squashed)
                        if (isNonEmpty(out)) {
                          pendingError = err
                          return out
                        }
                        return yield* Effect.fail(err)
                      }
                      return yield* Effect.failCause(exit.cause)
                    }
                    const nextState = exit.value[0]
                    const stepEvents = exit.value[1]
                    state = nextState
                    const err = appendOutput(out, frame, stepEvents)
                    if (err !== undefined) {
                      if (isNonEmpty(out)) {
                        pendingError = err
                        return out
                      }
                      return yield* Effect.fail(err)
                    }
                    if (isTerminal) {
                      upstreamDone = true
                      break
                    }
                  }
                  if (isNonEmpty(out)) return out
                  return yield* next
                })

              const pullStep: EventPull = Pull.matchEffect(pull, {
                onSuccess: (frames): EventPull => {
                  const out: StreamEvent[] = []
                  for (let i = 0; i < frames.length; i++) {
                    const frame = frames[i]
                    const fastDecoded = fastDecode ? fastDecode(frame) : undefined
                    if (fastDecoded === undefined) {
                      return processAsync(frames, i, out)
                    }
                    const event = fastDecoded.value
                    const isTerminal = terminal !== undefined && terminal(event)
                    const rawStep = protocol.stream.step(state, event) as Effect.Effect<StepTuple, AIError>
                    if (!Exit.isExit(rawStep)) {
                      // Asynchronous/generator step: await this already-started step, then continue at i + 1.
                      return processAsync(frames, i + 1, out, { frame, event, isTerminal, effect: rawStep })
                    }
                    const exit = rawStep as Exit.Exit<StepTuple, AIError>
                    if (Exit.isFailure(exit)) {
                      const squashed = Cause.squash(exit.cause)
                      if (squashed instanceof AIError) {
                        const err = frameError(frame, event, squashed)
                        if (isNonEmpty(out)) {
                          pendingError = err
                          return Effect.succeed(out)
                        }
                        return Effect.fail(err)
                      }
                      return Effect.failCause(exit.cause)
                    }
                    const nextState = exit.value[0]
                    const stepEvents = exit.value[1]
                    state = nextState
                    const err = appendOutput(out, frame, stepEvents)
                    if (err !== undefined) {
                      if (isNonEmpty(out)) {
                        pendingError = err
                        return Effect.succeed(out)
                      }
                      return Effect.fail(err)
                    }
                    if (isTerminal) {
                      upstreamDone = true
                      break
                    }
                  }
                  if (isNonEmpty(out)) return Effect.succeed(out)
                  return next
                },
                onFailure: (cause): EventPull => {
                  const squashed = Cause.squash(cause)
                  return squashed instanceof AIError ? Effect.fail(attachHttp(squashed)) : Effect.failCause(cause)
                },
                onDone: (): EventPull => {
                  upstreamDone = true
                  return finishStream()
                },
              })

              const next: EventPull = Effect.suspend(() => {
                if (pendingError !== undefined) {
                  const err = pendingError
                  pendingError = undefined
                  return Effect.fail(err)
                }
                if (upstreamDone) return finishStream()
                return pullStep
              })
              return next
            }),
        )
        return execution.complete ? stream.pipe(Stream.onEnd(execution.complete)) : stream
      }),
    ),
  )
}

const prepareRequest = (request: LLMRequest): LLMRequest => {
  const original = resolveRequestOptions(request)
  const sanitized = restoreClasses({ ...sanitizeSurrogates({ ...original, model: undefined }), model: original.model })
  // Deduplicate per sibling level; a tool and a namespace may share a name.
  const dedupe = (tools: LLMRequest["tools"]): LLMRequest["tools"] =>
    [...new Map(tools.map((tool) => [`${tool.type}:${tool.name}`, tool])).values()].map((tool) =>
      tool.type === "tool" ? tool : { ...tool, tools: dedupe(tool.tools) },
    )
  const project = (tools: LLMRequest["tools"]) => ToolSchemaProjection.tools(dedupe(tools), sanitized.model)
  const updated = planToolUpdates(sanitized)
  const resolved = applyCachePolicy(
    applyEffortUpdates(mapToolUpdates({ ...updated, tools: project(updated.tools) }, project)),
  )
  const headers = httpApi(resolved.model)?.headers?.({ request: resolved })
  return headers === undefined
    ? resolved
    : { ...resolved, http: { ...resolved.http, headers: { ...headers, ...resolved.http?.headers } } }
}

// Sanitizing copies changed class instances into plain records; rebuild them so protocols see the canonical classes.
const restoreClasses = (request: LLMRequest): LLMRequest => ({
  ...request,
  messages: request.messages.map(Message.make),
  tools: request.tools.map(ToolEntry.make),
})

/** Prepares a request for its model's transport: options merged, policies applied, body built. */
export const compile = Effect.fn("LLM.compile")(function* (request: LLMRequest, options?: ExecuteOptions) {
  const references = request.messages.flatMap((message) =>
    message.content.flatMap((part) => {
      if (part.type === "media") {
        const source = part.media.source
        return source.type === "url" ? [source.url] : source.type === "ref" ? [source.id] : []
      }
      if (part.type !== "tool-result" || part.result.type !== "content") return []
      return part.result.value.flatMap((item) => (item.type === "file" ? [item.uri] : []))
    }),
  )
  if (references.some((reference) => /^\s*file:/i.test(reference)))
    return yield* ProviderShared.invalidRequest("Local file references must be read with ai.file(path) before sending")
  const forced = request.toolChoice?.type === "tool" ? request.toolChoice.name : undefined
  if (forced !== undefined && !forceableNames(request).has(forced))
    return yield* ProviderShared.invalidRequest(
      `Tool choice names "${forced}", which is not one of the request's tools`,
    )
  const api = internal(request.model.api)
  if (isCustom(api)) return { request: prepareRequest(request), api, body: undefined, prepared: undefined }
  const resolved = prepareRequest(yield* requireBaseURL(request))
  const body = Protocol.withNative(api.protocol, resolved, yield* api.protocol.body.from(resolved))
  const prepared = yield* prepareTransport(api, body, resolved, options)
  return { request: resolved, api, body, prepared }
})

// A forced choice may name a top-level tool, a tool a system message adds, or a namespaced tool by its path
// (`crm.lookup`) or flattened name (`crm_lookup`).
const forceableNames = (request: LLMRequest) => {
  const names = (tools: ReadonlyArray<ToolEntry>, path: ReadonlyArray<string>): ReadonlyArray<string> =>
    tools.flatMap((tool) =>
      tool.type === "namespace"
        ? names(tool.tools, [...path, tool.name])
        : [[...path, tool.name].join("."), [...path, tool.name].join("_")],
    )
  const added = request.messages.flatMap((message) =>
    message.role === "system" && message.tools !== undefined ? message.tools.add : [],
  )
  return new Set(names([...request.tools, ...added], []))
}

/** Test-only projection of the execution compiler; exported from `@opencode/ai/testing`. */
export const compileRequest = Effect.fn("LLM.compileRequest")(function* (request: LLMRequest) {
  const compiled = yield* compile(request)
  return {
    api: compiled.api.name,
    protocol: isCustom(compiled.api) ? compiled.api.name : compiled.api.protocol.id,
    model: compiled.request.model,
    body: isCustom(compiled.api) ? compiled.request : compiled.body,
    metadata: { transport: isCustom(compiled.api) ? compiled.api.name : compiled.api.transport.id },
  }
})

const streamRequestWith = (runtime: TransportRuntime) => (request: LLMRequest, options?: StreamOptions) =>
  Stream.unwrap(
    Effect.gen(function* () {
      const resolved = yield* executeOptions(options)
      const compiled = yield* compile(request, resolved)
      const route = label(compiled.request.model)
      const stream = isCustom(compiled.api)
        ? compiled.api.run(compiled.request, runtime, resolved).pipe(requireTerminalEvent(route))
        : streamPrepared(compiled.api, compiled.prepared, compiled.request, runtime, resolved)
      const cost = compiled.request.model.cost
      return cost === undefined
        ? stream
        : stream.pipe(
            Stream.mapArray((events) => asNonEmpty(events.map((event) => priced(event, cost, compiled.body)))),
          )
    }),
  )

// A host's reported charge wins; without one, a model with prices gets its estimate when its usage arrives.
const priced = (event: StreamEvent, cost: Cost, body: unknown): StreamEvent => {
  if ((event.type !== "step-finish" && event.type !== "finish") || event.usage === undefined) return event
  if (event.usage.cost !== undefined) return event
  const usd = estimateCost(cost, event.usage, costFacts(event.usage, body))
  return { ...event, usage: new Usage({ ...event.usage, cost: { usd, source: "estimate" } }) }
}

export const generateWith = (stream: TextOperations["stream"]) =>
  Effect.fn("LLM.generate")(function* (request: LLMRequest, options?: StreamOptions) {
    let state = ResponseFold.empty()
    yield* stream(request, options).pipe(
      Stream.runForEachArray((events) =>
        Effect.sync(() => {
          for (let i = 0; i < events.length; i++) state = ResponseFold.reduce(state, events[i]!)
        }),
      ),
      Effect.mapError((error) => withPartial(error, ResponseFold.partial(state))),
    )
    if (state.finish) return ResponseFold.result(state.message, state.usage, state.finish)
    return yield* withPartial(incompleteStreamError(label(request.model)), ResponseFold.partial(state))
  })

export const textOperations = (executor: RequestExecutor.Interface): TextOperations => {
  const stream = streamRequestWith({ http: executor })
  function compact(
    request: LLMRequest & { readonly model: TriggerModel },
    options: TriggerCompactOptions,
  ): Effect.Effect<CompactionCheckpointResponse, AIError>
  function compact(
    request: LLMRequest & { readonly model: EndpointModel },
    options?: EndpointCompactOptions,
  ): Effect.Effect<CompactionResponse, AIError>
  function compact(request: LLMRequest, options?: EndpointCompactOptions | TriggerCompactOptions) {
    return Effect.suspend((): Effect.Effect<CompactionResponse | CompactionCheckpointResponse, AIError> => {
      const api = internal(request.model.api)
      if (isCustom(api)) return unsupportedCompaction(request.model, options?.mechanism)
      const trigger = api.compact?.trigger
      if (options?.mechanism === "trigger" && trigger)
        return requireBaseURL(request).pipe(
          Effect.flatMap((resolved) =>
            executeOptions(options).pipe(
              Effect.flatMap((resolvedOptions) => trigger(prepareRequest(resolved), api, executor, resolvedOptions)),
            ),
          ),
        )
      const endpoint = api.compact?.endpoint
      if ((options?.mechanism === undefined || options.mechanism === "endpoint") && endpoint)
        return requireBaseURL(request).pipe(
          Effect.flatMap((resolved) => endpoint(prepareRequest(resolved), api, executor, options)),
        )
      return unsupportedCompaction(request.model, options?.mechanism)
    })
  }
  return {
    stream,
    generate: generateWith(stream),
    compact,
  }
}
