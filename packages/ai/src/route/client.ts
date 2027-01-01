import { incompleteStreamError } from "./executor-service.js"
import { httpApi, internal, isCustom } from "../api-internal.js"
import { Effect, Option, Schema, Stream } from "effect"
import { Api } from "../api.js"
import { resolve } from "./credential.js"
import { Endpoint } from "./endpoint.js"
import { RequestExecutor } from "./executor.js"
import { Protocol } from "./protocol.js"
import type { HttpMiddleware, TransportRuntime, WebSocketChannelExecutor } from "./transport/index.js"
import { WebSocketPool } from "./transport/websocket-pool.js"
import { applyCachePolicy, requestTTL } from "../cache-policy.js"
import { costFacts, estimateCost } from "../cost.js"
import { applyAsyncTools } from "../async-tools.js"
import { applyEffortUpdates } from "../effort-updates.js"
import { lowerReasoning } from "../reasoning.js"
import { retryEffect, retryStream, type RetryOptions } from "../retry.js"
import { mapToolUpdates, planToolUpdates } from "../tool-updates.js"
import { normalizeToolHistory } from "../tool-history.js"
import { sanitizeSurrogates } from "../utils/sanitize.js"
import * as ProviderShared from "../protocols/shared.js"
import { ToolSchemaProjection } from "../protocols/utils/tool-schema.js"
import type { Model } from "../model.js"
import type { NativeOptions } from "../schema/index.js"
import type { TextRequestInput } from "../text.js"
import {
  AIError,
  CompactionResponse,
  CompactionCheckpointResponse,
  type TextResponse,
  ResponseFold,
  Message,
  StreamEvent,
  type Cost,
  Usage,
  ToolEntry,
  type TextRequest,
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
  /** Retry policy for this call. Enabled by default (`maxRetries: 2`); pass `false` to disable. */
  readonly retry?: boolean | RetryOptions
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
  (request: TextRequest, options?: StreamOptions): Stream.Stream<StreamEvent, AIError>
}

export interface GenerateMethod {
  (request: TextRequest, options?: StreamOptions): Effect.Effect<TextResponse, AIError>
}

/** Compaction through `api`, the model's own API. */
export type CompactOperation = (
  request: TextRequest,
  api: Api.Http,
  executor: RequestExecutor.Interface,
  options?: Pick<StreamOptions, "http">,
) => Effect.Effect<CompactionResponse, AIError>

export type TriggerCompactOperation = (
  request: TextRequest,
  api: Api.Http,
  executor: RequestExecutor.Interface,
  options: ExecuteOptions,
) => Effect.Effect<CompactionCheckpointResponse, AIError>

/** Protocol capabilities, not deployment/model eligibility. */
export interface CompactionOperations {
  readonly endpoint?: CompactOperation
  readonly trigger?: TriggerCompactOperation
}

export interface EndpointCompactOptions extends Pick<StreamOptions, "http" | "retry"> {
  readonly mechanism?: "endpoint"
  readonly webSocket?: never
}

export interface TriggerCompactOptions extends StreamOptions {
  readonly mechanism: "trigger"
}

type EndpointModel = Model<"language", NativeOptions, { readonly endpoint: true }>
type TriggerModel = Model<"language", NativeOptions, { readonly trigger: true }>

/** A text request whose model supports explicit compaction. */
export type CompactionRequest = TextRequestInput & { readonly model: EndpointModel }
/** A text request whose model supports trigger compaction checkpoints. */
export type CheckpointRequest = TextRequestInput & { readonly model: TriggerModel }

export interface CompactMethod<R = never> {
  (
    request: TextRequest & { readonly model: TriggerModel },
    options: TriggerCompactOptions,
  ): Effect.Effect<CompactionCheckpointResponse, AIError, R>
  (
    request: TextRequest & { readonly model: EndpointModel },
    options?: EndpointCompactOptions,
  ): Effect.Effect<CompactionResponse, AIError, R>
}

/** Whether a model, or a text request's model, supports compaction through the given mechanism. */
export function canCompact<M extends Model>(
  model: M,
  options: { readonly mechanism: "trigger" },
): model is M & TriggerModel
export function canCompact<Request extends { readonly model: Model }>(
  request: Request,
  options: { readonly mechanism: "trigger" },
): request is Request & { readonly model: TriggerModel }
export function canCompact<M extends Model>(
  model: M,
  options?: { readonly mechanism?: "endpoint" },
): model is M & EndpointModel
export function canCompact<Request extends { readonly model: Model }>(
  request: Request,
  options?: { readonly mechanism?: "endpoint" },
): request is Request & { readonly model: EndpointModel }
export function canCompact(target: Model | { readonly model: Model }, options?: { readonly mechanism?: string }) {
  const model = "kind" in target ? target : target.model
  if (options?.mechanism === "trigger") return internal(model.api).compact?.trigger !== undefined
  if (options?.mechanism !== undefined && options.mechanism !== "endpoint") return false
  return internal(model.api).compact?.endpoint !== undefined
}

export const unsupportedCompaction = (model: Model, mechanism: string | undefined) => {
  if (mechanism !== undefined && mechanism !== "endpoint" && mechanism !== "trigger")
    return ProviderShared.invalidRequest(`Unknown compaction mechanism: ${mechanism}`)
  return ProviderShared.unsupportedOperation({
    operation: mechanism === "trigger" ? "compact.trigger" : "compact",
    provider: model.provider,
    route: model.api.name,
    message: `${label(model)} does not support ${mechanism === "trigger" ? "trigger" : "explicit"} compaction`,
  })
}

const resolveRequestOptions = (request: TextRequest): TextRequest => {
  const folded = applyAsyncTools(request)
  const messages = normalizeToolHistory(folded.messages)
  const normalized = messages === folded.messages ? folded : { ...folded, messages }
  const options = normalized.model.options
  const http = mergeTransport(options, normalized).http
  const capabilities = normalized.model.capabilities
  const generation = mergeGeneration(options, normalized)
  const protocol = httpApi(normalized.model)?.protocol
  const lowered =
    normalized.reasoning !== undefined && protocol !== undefined
      ? lowerReasoning(normalized.reasoning, capabilities?.reasoning, protocol.id, normalized.model.id)
      : undefined
  const modelInclude = options?.native?.include
  const reasoningNative =
    Array.isArray(modelInclude) && Array.isArray(lowered?.include)
      ? { ...lowered, include: [...modelInclude, ...lowered.include.filter((item) => !modelInclude.includes(item))] }
      : lowered
  return {
    ...normalized,
    ...generation,
    // Models that reject a sampling knob fail the whole request, so drop the ones the catalog marks unsupported.
    temperature: capabilities?.temperature === false ? undefined : generation.temperature,
    topP: capabilities?.topP === false ? undefined : generation.topP,
    topK: capabilities?.topK === false ? undefined : generation.topK,
    native: mergeNativeOptions(options?.native, reasoningNative, normalized.native),
    // Only a request carries `fetch`; the merge keeps the settings models and routes share.
    http: normalized.http?.fetch === undefined ? http : { ...http, fetch: normalized.http.fetch },
  }
}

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
      Stream.onEnd(Effect.suspend(() => (terminal ? Effect.void : Effect.fail(incompleteStreamError())))),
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
export const label = (model: Model) => `${model.provider}/${model.api.name}`

/** A model with no base URL fails here, before any I/O. */
const requireBaseURL = (request: TextRequest): Effect.Effect<TextRequest, AIError> =>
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
  request: TextRequest,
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
  request: TextRequest,
  runtime: TransportRuntime,
  options?: ExecuteOptions,
): Stream.Stream<StreamEvent, AIError> => {
  const protocol = api.protocol
  const route = label(request.model)
  const decodeEvent = Schema.decodeUnknownEffect(protocol.stream.event)
  return Stream.unwrap(
    api.transport.execute(prepared, request, runtime, options).pipe(
      Effect.map((execution) => {
        const terminal = protocol.stream.terminal
        // Preserve assembled inputs; replace only serialized event fallbacks with their original wire data.
        const frameError =
          (frame: unknown, event: unknown = frame) =>
          (error: AIError) =>
            new AIError({
              reason: withContext(error.reason, {
                body:
                  error.reason.body !== undefined && error.reason.body !== ProviderShared.encodeJson(event)
                    ? error.reason.body
                    : (execution.body?.(frame) ??
                      (typeof frame === "string" ? frame : ProviderShared.encodeJson(frame))),
              }),
            })
        const events = execution.frames.pipe(
          Stream.mapEffect((frame) =>
            decodeEvent(frame).pipe(
              Effect.mapError((cause) =>
                ProviderShared.eventError(
                  api.name,
                  `Invalid ${route} stream event`,
                  typeof frame === "string" ? frame : ProviderShared.encodeJson(frame),
                  cause,
                ),
              ),
              Effect.map((event) => ({ event, frame })),
              Effect.mapError(frameError(frame)),
            ),
          ),
          terminal
            ? Stream.takeUntil(({ event }) => {
                if (!terminal(event)) return false
                execution.terminal?.()
                return true
              })
            : (stream) => stream,
        )
        const stream = Stream.suspend(() => {
          let state = protocol.stream.initial(request)
          const parsed = events.pipe(
            Stream.mapAccumEffect(
              () => state,
              (current, { event, frame }) =>
                protocol.stream.step(current, event).pipe(
                  Effect.map(([next, output]) => {
                    state = next
                    const emitted =
                      request.includeRaw && isProviderFrame(frame)
                        ? [StreamEvent.raw({ data: execution.raw?.(frame) ?? rawFrame(frame) }), ...output]
                        : output
                    return [next, emitted] as const
                  }),
                  Effect.mapError(frameError(frame, event)),
                ),
            ),
          )
          const onHalt = protocol.stream.onHalt
          return onHalt
            ? parsed.pipe(
                Stream.concat(Stream.suspend(() => Stream.unwrap(onHalt(state).pipe(Effect.map(Stream.fromIterable))))),
              )
            : parsed
        }).pipe(
          requireTerminalEvent(route),
          Stream.mapError((error) =>
            error.reason.http !== undefined || execution.http === undefined
              ? error
              : new AIError({
                  reason: withContext(error.reason, { http: execution.http }),
                }),
          ),
        )
        return execution.complete ? stream.pipe(Stream.onEnd(execution.complete)) : stream
      }),
    ),
  )
}

const prepareRequest = (request: TextRequest): TextRequest => {
  const original = resolveRequestOptions(request)
  const sanitized = restoreClasses({ ...sanitizeSurrogates({ ...original, model: undefined }), model: original.model })
  // Deduplicate per sibling level; a tool and a namespace may share a name.
  const dedupe = (tools: TextRequest["tools"]): TextRequest["tools"] =>
    [...new Map(tools.map((tool) => [`${tool.type}:${tool.name}`, tool])).values()].map((tool) =>
      tool.type === "tool" ? tool : { ...tool, tools: dedupe(tool.tools) },
    )
  const project = (tools: TextRequest["tools"]) => ToolSchemaProjection.tools(dedupe(tools), sanitized.model)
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
const restoreClasses = (request: TextRequest): TextRequest => ({
  ...request,
  messages: request.messages.map(Message.make),
  tools: request.tools.map(ToolEntry.make),
})

/** Prepares a request for its model's transport: options merged, policies applied, body built. */
export const compile = Effect.fn("LLM.compile")(function* (request: TextRequest, options?: ExecuteOptions) {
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
    return yield* ProviderShared.invalidRequest(
      "Local file references must be read with ai.media.file(path) before sending",
    )
  const forced = request.toolChoice?.type === "tool" ? request.toolChoice.name : undefined
  if (forced !== undefined && !forceableNames(request).has(forced))
    return yield* ProviderShared.invalidRequest(
      `Tool choice names "${forced}", which is not one of the request's tools`,
    )
  const api = internal(request.model.api)
  // Lowering or JSON encoding may throw on a value it cannot serialize (for example a BigInt or cycle in a
  // replayed tool result or native option). Left as a defect, that escapes the typed channel and kills the
  // caller's session drain, so it fails this request with a typed InvalidRequest instead.
  return yield* Effect.gen(function* () {
    if (isCustom(api)) return { request: prepareRequest(request), api, body: undefined, prepared: undefined }
    const resolved = prepareRequest(yield* requireBaseURL(request))
    const body = Protocol.withNative(api.protocol, resolved, yield* api.protocol.body.from(resolved))
    const prepared = yield* prepareTransport(api, body, resolved, options)
    return { request: resolved, api, body, prepared }
  }).pipe(
    Effect.catchDefect((defect) =>
      Effect.fail(
        ProviderShared.invalidRequest(
          `Could not build the request body: ${ProviderShared.errorText(defect)}`,
          defect,
        ),
      ),
    ),
  )
})

// A forced choice may name a top-level tool, a tool a system message adds, or a namespaced tool by its path
// (`crm.lookup`) or flattened name (`crm_lookup`).
const forceableNames = (request: TextRequest) => {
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

/** Test-only projection of the execution compiler; re-exported from `test/lib/testing.ts`. */
export const compileRequest = Effect.fn("LLM.compileRequest")(function* (request: TextRequest) {
  const compiled = yield* compile(request)
  return {
    api: compiled.api.name,
    protocol: isCustom(compiled.api) ? compiled.api.name : compiled.api.protocol.id,
    model: compiled.request.model,
    body: isCustom(compiled.api) ? compiled.request : compiled.body,
    metadata: { transport: isCustom(compiled.api) ? compiled.api.name : compiled.api.transport.id },
  }
})

const streamRequestWith = (runtime: TransportRuntime) => (request: TextRequest, options?: StreamOptions) =>
  Stream.unwrap(
    Effect.gen(function* () {
      const resolved = yield* executeOptions(options)
      const compiled = yield* compile(request, resolved)
      const route = label(compiled.request.model)
      const stream = isCustom(compiled.api)
        ? compiled.api.run(compiled.request, runtime, resolved).pipe(requireTerminalEvent(route))
        : streamPrepared(compiled.api, compiled.prepared, compiled.request, runtime, resolved)
      const cost = compiled.request.model.cost
      if (cost === undefined) return stream
      const cacheTTL = requestTTL(compiled.request)
      const overlay = compiled.request.http?.body
      return stream.pipe(Stream.map((event) => priced(event, cost, compiled.body, cacheTTL, overlay)))
    }),
  )

// A host's reported charge wins; without one, a model with prices gets its estimate when its usage arrives.
const priced = (
  event: StreamEvent,
  cost: Cost,
  body: unknown,
  cacheTTL?: string,
  overlay?: Readonly<Record<string, unknown>>,
): StreamEvent => {
  if ((event.type !== "step-finish" && event.type !== "finish") || event.usage === undefined) return event
  if (event.usage.cost !== undefined) return event
  const usd = estimateCost(cost, event.usage, costFacts(event.usage, body, undefined, cacheTTL, overlay))
  return { ...event, usage: new Usage({ ...event.usage, cost: { usd, source: "estimate" } }) }
}

export const generateWith = (stream: TextOperations["stream"]) =>
  Effect.fn("LLM.generate")(function* (request: TextRequest, options?: StreamOptions) {
    let state = ResponseFold.empty()
    yield* stream(request, options).pipe(
      Stream.runForEachArray((events) =>
        Effect.sync(() => {
          for (const event of events) state = ResponseFold.reduce(state, event)
        }),
      ),
      Effect.mapError((error) => withPartial(error, ResponseFold.partial(state))),
    )
    if (state.finish) return ResponseFold.result(state.message, state.usage, state.finish)
    return yield* withPartial(incompleteStreamError(), ResponseFold.partial(state))
  })

export const textOperations = (executor: RequestExecutor.Interface): TextOperations => {
  const rawStream = streamRequestWith({ http: executor })
  const rawGenerate = generateWith(rawStream)
  function compact(
    request: TextRequest & { readonly model: TriggerModel },
    options: TriggerCompactOptions,
  ): Effect.Effect<CompactionCheckpointResponse, AIError>
  function compact(
    request: TextRequest & { readonly model: EndpointModel },
    options?: EndpointCompactOptions,
  ): Effect.Effect<CompactionResponse, AIError>
  function compact(request: TextRequest, options?: EndpointCompactOptions | TriggerCompactOptions) {
    return retryEffect(
      Effect.suspend((): Effect.Effect<CompactionResponse | CompactionCheckpointResponse, AIError> => {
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
      }),
      options?.retry,
    )
  }
  return {
    stream: (request, options) => retryStream(rawStream(request, options), options?.retry),
    generate: (request, options) => retryEffect(rawGenerate(request, options), options?.retry),
    compact,
  }
}
