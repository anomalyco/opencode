import { Effect, Layer, ManagedRuntime, Schema, Stream, Struct } from "effect"
import { fetchLayer, layerWith, middleware, withMiddleware, type Services } from "./ai.js"
import { Decision, type DecisionModel, type DecisionQuestions, type DecisionRequestInput } from "./decision.js"
import { Embedding, type EmbeddingModel, type EmbeddingRequestInput } from "./embedding.js"
import { type FetchMiddleware, fromFetch } from "./fetch-middleware.js"
import type { JobOptions } from "./generation.js"
import { Image, type ImageModel, type ImageRequest, type ImageRequestInput } from "./image.js"
import { MediaIO } from "./media-io.js"
import { Media } from "./promise-media.js"
import { WebSocket } from "./promise-websocket.js"
import { WebSocketSource } from "./promise-websocket-source.js"
import {
  type CheckpointRequest,
  type CompactionRequest,
  type EndpointCompactOptions,
  type StreamOptions,
  type TriggerCompactOptions,
} from "./route/client.js"
import { RequestExecutor } from "./route/executor.js"
import { WebSocketPool } from "./route/transport/websocket-pool.js"
import {
  AIError,
  InvalidRequestError,
  LanguageModel,
  type TextResponse,
  type CompactionCheckpointResponse,
  type CompactionResponse,
  type StreamEvent,
  type ToolChoice,
} from "./schema/index.js"
import type {
  LoopObjectEvent,
  ObjectEvent,
  ObjectResponse,
  OutputSchema,
  OutputType,
  LLMLoopInput,
  LLMRequestInput,
  LoopTools,
  RequestTools,
} from "./text.js"
import { Text } from "./text.js"
import { Speech, type SpeechModel, type SpeechRequest, type SpeechRequestInput } from "./speech.js"
import {
  Transcription,
  type TranscriptionModel,
  type TranscriptionRequest,
  type TranscriptionRequestInput,
} from "./transcription.js"
import { ToolFailure, build } from "./tool.js"
import type {
  NoExecute,
  ToolExecuteContext,
  ToolInput,
  ToolInputType,
  ToolOptions,
  ToolOutputSchema,
  ToolOutputValue,
} from "./tool.js"
import { fileMediaType } from "./utils/media-type.js"
import { Video, type VideoModel, type VideoRequest, type VideoRequestInput } from "./video.js"

/**
 * Promise-first entrypoint for scripts and non-Effect callers. One `ManagedRuntime` hosts the text, image, video, speech,
 * transcription, decision and embedding clients over a request executor; every method runs the corresponding Effect API
 * from `@opencode/ai/effect` and rethrows `AIError` unchanged. `file` and `write` load `node:fs/promises` on first use,
 * so importing this module does not.
 */
export interface ClientOptions {
  /** Sends every provider request and download; defaults to `globalThis.fetch`. */
  readonly fetch?: typeof globalThis.fetch
  /** Runs on every request the client makes, outside any per-call `middleware`. */
  readonly middleware?: FetchMiddleware
  /**
   * Where calls with `webSocket: { session }` connect. `true` gives the client its own pool, whose sockets stay open
   * until `dispose()`; a `WebSocket.pool(...)` is shared and lets you close a session; a connector opens one socket per
   * request.
   */
  readonly webSocket?: true | WebSocket.Pool | WebSocket.Connector
}

export interface RunOptions {
  readonly signal?: AbortSignal
  /**
   * Runs on every provider request the call makes, like `AI.withMiddleware`: submits, polls, results and
   * cancels included.
   */
  readonly middleware?: FetchMiddleware
}

/** Options for reading or writing an asset. Downloads use the asset's own `middleware`, never a caller's. */
export type AssetRunOptions = Omit<RunOptions, "middleware">

/** Options of an Effect API call, without its Effect-typed `http`, plus `RunOptions`. */
type PromiseOptions<Options> = Options extends unknown ? Omit<Options, "http"> & RunOptions : never

/** How a queued generation is polled, in milliseconds. */
export interface Poll {
  /** Between status reads; 5000 by default. */
  readonly interval?: number
  /** For the whole wait; 600000 (10 minutes) by default. */
  readonly timeout?: number
}

export interface GenerationAwaitOptions {
  readonly poll?: Poll
}

// Fails with `signal.reason` so aborted calls reject and aborted streams throw like `fetch`: an `AbortError` by default.
const abortEffect = (signal: AbortSignal) =>
  Effect.callback<never, unknown>((resume) => {
    if (signal.aborted) {
      resume(Effect.fail(signal.reason))
      return
    }
    const onAbort = () => resume(Effect.fail(signal.reason))
    signal.addEventListener("abort", onAbort, { once: true })
    return Effect.sync(() => signal.removeEventListener("abort", onAbort))
  })

// A signal already aborted when the call starts fails it before `effect` runs, so it makes no request and writes nothing.
const abortable = <A, E, R>(effect: Effect.Effect<A, E, R>, signal: AbortSignal | undefined) =>
  signal === undefined
    ? effect
    : Effect.suspend(() =>
        signal.aborted ? Effect.fail(signal.reason) : Effect.raceFirst(effect, abortEffect(signal)),
      )

const make = (options: ClientOptions = {}) => {
  // Made on first use, so importing the default client makes no runtime.
  let made: ManagedRuntime.ManagedRuntime<Services, never> | undefined
  const runtime = () => (made ??= ManagedRuntime.make(clientLayer(options)))

  const run = <A, E>(effect: Effect.Effect<A, E, Services>, options?: RunOptions) =>
    runtime().runPromise(abortable(scoped(effect, options?.middleware), options?.signal))

  const iterate = <A, E>(stream: Stream.Stream<A, E, Services>, options?: RunOptions): AsyncIterable<A> =>
    Stream.toAsyncIterable(
      Stream.unwrap(
        runtime().contextEffect.pipe(
          Effect.map((context): Stream.Stream<A, unknown> => {
            const signal = options?.signal
            const events = scoped(stream, options?.middleware)
            if (signal === undefined) return events.pipe(Stream.provideContext(context))
            if (signal.aborted) return Stream.fail(signal.reason)
            return events.pipe(Stream.interruptWhen(abortEffect(signal)), Stream.provideContext(context))
          }),
        ),
      ),
    )

  function generate<
    const Model extends LanguageModel,
    S extends OutputSchema,
    Tools extends RequestTools = RequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: LLMRequestInput<Model, Tools, Choice> & { readonly schema: S },
    options?: PromiseOptions<StreamOptions>,
  ): Promise<ObjectResponse<OutputType<S>>>
  function generate<
    const Model extends LanguageModel,
    Tools extends RequestTools = RequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(input: LLMRequestInput<Model, Tools, Choice>, options?: PromiseOptions<StreamOptions>): Promise<TextResponse>
  // `run` and `iterate` apply `middleware` around the whole call, so the LLM call gets none of its own.
  function generate(
    input: LLMRequestInput & { readonly schema?: OutputSchema },
    options?: PromiseOptions<StreamOptions>,
  ) {
    return run(Text.generate(input, { ...options, http: undefined }), options)
  }

  function stream<
    const Model extends LanguageModel,
    S extends OutputSchema,
    Tools extends RequestTools = RequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: LLMRequestInput<Model, Tools, Choice> & { readonly schema: S },
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<ObjectEvent<OutputType<S>>>
  function stream<
    const Model extends LanguageModel,
    Tools extends RequestTools = RequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(input: LLMRequestInput<Model, Tools, Choice>, options?: PromiseOptions<StreamOptions>): AsyncIterable<StreamEvent>
  function stream(
    input: LLMRequestInput & { readonly schema?: OutputSchema },
    options?: PromiseOptions<StreamOptions>,
  ) {
    return iterate(Text.stream(input, { ...options, http: undefined }), options)
  }

  function loop<
    const Model extends LanguageModel,
    S extends OutputSchema,
    Tools extends LoopTools = LoopTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: LLMLoopInput<Model, Tools, Choice> & { readonly schema: S; readonly until?: undefined },
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<ObjectEvent<OutputType<S>>>
  function loop<
    const Model extends LanguageModel,
    S extends OutputSchema,
    Tools extends LoopTools = LoopTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: LLMLoopInput<Model, Tools, Choice> & { readonly schema: S; readonly until?: LLMLoopInput["until"] },
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<LoopObjectEvent<OutputType<S>>>
  function loop<
    const Model extends LanguageModel,
    Tools extends LoopTools = LoopTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(input: LLMLoopInput<Model, Tools, Choice>, options?: PromiseOptions<StreamOptions>): AsyncIterable<StreamEvent>
  function loop(input: LLMLoopInput & { readonly schema?: OutputSchema }, options?: PromiseOptions<StreamOptions>) {
    return iterate(Text.loop(input, { ...options, http: undefined }), options)
  }

  /** Read `events` from `stream` or `loop` to the end and fold them into the final result. */
  const collect = <Event extends StreamEvent>(events: AsyncIterable<Event>, options?: RunOptions) =>
    run(Text.collect(Stream.fromAsyncIterable(events, (error) => error)), options)

  function compact(
    request: CheckpointRequest,
    options: PromiseOptions<TriggerCompactOptions>,
  ): Promise<CompactionCheckpointResponse>
  function compact(
    request: CompactionRequest,
    options?: PromiseOptions<EndpointCompactOptions>,
  ): Promise<CompactionResponse>
  // The overloads pair each request type with its mechanism; `Text.compact` checks the route's capability at runtime.
  function compact(
    request: CheckpointRequest | CompactionRequest,
    options?: PromiseOptions<TriggerCompactOptions | EndpointCompactOptions>,
  ) {
    return options?.mechanism === "trigger"
      ? run(Text.compact(request as CheckpointRequest, { ...options, http: undefined }), options)
      : run(Text.compact(request as CompactionRequest, { ...options, http: undefined }), options)
  }

  return {
    /** Decoded asset bytes, downloading `url` sources through the executor. */
    bytes: (asset: Media.Asset, options?: AssetRunOptions) => run(MediaIO.bytes(asset), options),
    base64: (asset: Media.Asset, options?: AssetRunOptions) => run(MediaIO.base64(asset), options),
    /** The asset as a `data:<mediaType>;base64,` URL, downloading `url` sources like `bytes`. */
    dataUrl: (asset: Media.Asset, options?: AssetRunOptions) => run(MediaIO.dataUrl(asset), options),
    /** Yields the asset's bytes as they download; inline sources yield their bytes at once. */
    chunks: (asset: Media.Asset, options?: AssetRunOptions) => iterate(MediaIO.chunks(asset), options),
    /** Pull a `url` asset into owned bytes before the provider URL expires. */
    materialize: (asset: Media.Asset, options?: AssetRunOptions) => run(MediaIO.materialize(asset), options),
    /** Read a file into an asset: sniffed media type, then the extension's. */
    file: async (path: string, options?: Media.AssetOptions & AssetRunOptions) => {
      const { readFile } = await import("node:fs/promises")
      return run(
        Effect.tryPromise({
          try: (signal) => readFile(path, { signal }),
          catch: (cause) => fileError(`Failed to read media file ${path}`, cause),
        }).pipe(
          Effect.map((buffer) => {
            const data = new Uint8Array(buffer)
            return Media.bytes(data, fileMediaType(data, path), options)
          }),
        ),
        { signal: options?.signal },
      )
    },
    /** Write an asset's bytes, streamed through a temporary file that replaces `path` on success. */
    write: async (asset: Media.Asset, path: string, options?: AssetRunOptions) => {
      const { open, rename, rm } = await import("node:fs/promises")
      options?.signal?.throwIfAborted()
      const temporary = `${path}.${crypto.randomUUID()}.tmp`
      try {
        const file = await open(temporary, "w")
        try {
          for await (const chunk of iterate(MediaIO.chunks(asset), options)) await file.write(chunk)
        } finally {
          await file.close()
        }
        // An abort after the last chunk still leaves `path` as it was.
        options?.signal?.throwIfAborted()
        await rename(temporary, path)
      } catch (cause) {
        // A failed cleanup must not replace the failure that caused it.
        await rm(temporary, { force: true }).catch(() => undefined)
        if (cause instanceof AIError || cause === options?.signal?.reason) throw cause
        throw fileError(`Failed to write media file ${path}`, cause)
      }
    },
    request: Text.request,
    generate,
    /** Run one model call and return the text of its answer. */
    text: <
      const Model extends LanguageModel,
      Tools extends RequestTools = RequestTools,
      const Choice extends ToolChoice.Input = ToolChoice.Input,
    >(
      input: LLMRequestInput<Model, Tools, Choice>,
      options?: PromiseOptions<StreamOptions>,
    ) => run(Text.text(input, { ...options, http: undefined }), options),
    /** Run one model call that must answer with `schema`, and return the decoded value. */
    object: <
      const Model extends LanguageModel,
      S extends OutputSchema,
      Tools extends RequestTools = RequestTools,
      const Choice extends ToolChoice.Input = ToolChoice.Input,
    >(
      input: LLMRequestInput<Model, Tools, Choice> & { readonly schema: S },
      options?: PromiseOptions<StreamOptions>,
    ): Promise<OutputType<S>> => run(Text.object(input, { ...options, http: undefined }), options),
    stream,
    /** Stream model calls, running their tool calls, until the model stops calling tools or `until` is true. */
    loop,
    collect,
    /** Compact a Responses request: a replacement window, or a checkpoint with `mechanism: "trigger"`. */
    compact,
    canCompact: Text.canCompact,
    image: {
      request: Image.request,
      generate: <const Model extends ImageModel>(
        input: ImageRequestInput<Model> | ImageRequest,
        options?: GenerationAwaitOptions & RunOptions,
      ) => run(Image.generate(input, options), options),
      stream: <const Model extends ImageModel>(
        input: ImageRequestInput<Model> | ImageRequest,
        options?: GenerationAwaitOptions & RunOptions,
      ) => iterate(Image.stream(input, options), options),
      /** Submit a generation on a queued route and return its `{ id }` at once; nothing polls. */
      start: <const Model extends ImageModel>(input: ImageRequestInput<Model> | ImageRequest, options?: RunOptions) =>
        run(Image.start(input), options),
      /** One status read for a job ID. */
      status: (model: ImageModel, id: string, options?: RunOptions & JobOptions) =>
        run(Image.status(model, id, options), options),
      /** The finished images; fails while the job is still running. */
      result: (model: ImageModel, id: string, options?: RunOptions & JobOptions) =>
        run(Image.result(model, id, options), options),
      cancel: (model: ImageModel, id: string, options?: RunOptions & JobOptions) =>
        run(Image.cancel(model, id, options), options),
    },
    decision: {
      request: Decision.request,
      generate: <const Model extends DecisionModel, const Questions extends DecisionQuestions>(
        input: DecisionRequestInput<Model, Questions>,
        options?: RunOptions,
      ) => run(Decision.generate(input), options),
    },
    embedding: {
      request: Embedding.request,
      generate: <const Model extends EmbeddingModel>(input: EmbeddingRequestInput<Model>, options?: RunOptions) =>
        run(Embedding.generate(input), options),
    },
    video: {
      request: Video.request,
      /** Submit a generation, poll it until it finishes, and return the videos. */
      generate: <const Model extends VideoModel>(
        input: VideoRequestInput<Model> | VideoRequest,
        options?: GenerationAwaitOptions & RunOptions,
      ) => run(Video.generate(input, { poll: options?.poll }), options),
      /** Submit a generation and stream its progress, then each video and `finish`. */
      stream: <const Model extends VideoModel>(
        input: VideoRequestInput<Model> | VideoRequest,
        options?: GenerationAwaitOptions & RunOptions,
      ) => iterate(Video.stream(input, { poll: options?.poll }), options),
      /** Submit a generation and return its `{ id }` at once; nothing polls. */
      start: <const Model extends VideoModel>(input: VideoRequestInput<Model> | VideoRequest, options?: RunOptions) =>
        run(Video.start(input), options),
      /** One status read for a job ID. */
      status: (model: VideoModel, id: string, options?: RunOptions & JobOptions) =>
        run(Video.status(model, id, options), options),
      /** The finished videos; fails while the job is still running. */
      result: (model: VideoModel, id: string, options?: RunOptions & JobOptions) =>
        run(Video.result(model, id, options), options),
      cancel: (model: VideoModel, id: string, options?: RunOptions & JobOptions) =>
        run(Video.cancel(model, id, options), options),
    },
    speech: {
      request: Speech.request,
      generate: <const Model extends SpeechModel>(
        input: SpeechRequestInput<Model> | SpeechRequest,
        options?: RunOptions,
      ) => run(Speech.generate(input), options),
      stream: <const Model extends SpeechModel>(
        input: SpeechRequestInput<Model> | SpeechRequest,
        options?: RunOptions,
      ) => iterate(Speech.stream(input), options),
    },
    transcription: {
      request: Transcription.request,
      generate: <const Model extends TranscriptionModel>(
        input: TranscriptionRequestInput<Model> | TranscriptionRequest,
        options?: GenerationAwaitOptions & RunOptions,
      ) => run(Transcription.generate(input, { poll: options?.poll }), options),
      stream: <const Model extends TranscriptionModel>(
        input: TranscriptionRequestInput<Model> | TranscriptionRequest,
        options?: GenerationAwaitOptions & RunOptions,
      ) => iterate(Transcription.stream(input, { poll: options?.poll }), options),
      /** Submit a transcription on a queued route and return its `{ id }` at once; nothing polls. */
      start: <const Model extends TranscriptionModel>(
        input: TranscriptionRequestInput<Model> | TranscriptionRequest,
        options?: RunOptions,
      ) => run(Transcription.start(input), options),
      /** One status read for a job ID. */
      status: (model: TranscriptionModel, id: string, options?: RunOptions & JobOptions) =>
        run(Transcription.status(model, id, options), options),
      /** The finished transcript; fails while the job is still running. */
      result: (model: TranscriptionModel, id: string, options?: RunOptions & JobOptions) =>
        run(Transcription.result(model, id, options), options),
      cancel: (model: TranscriptionModel, id: string, options?: RunOptions & JobOptions) =>
        run(Transcription.cancel(model, id, options), options),
    },
    dispose: async () => made?.dispose(),
  }
}

export type Client = ReturnType<typeof make>

/** Builds a client with its own `fetch` and `middleware`. `dispose()` it when done. */
export const AI = { make }

const clientLayer = (options: ClientOptions) => {
  const http = options.fetch === undefined ? fetchLayer : layerWith(RequestExecutor.fetchHttpWith(options.fetch))
  const base =
    options.webSocket === undefined
      ? http
      : http.pipe(
          Layer.provideMerge(
            options.webSocket === true
              ? Layer.effect(WebSocketPool.Service, WebSocketPool.make())
              : Layer.succeed(WebSocketPool.Service, WebSocketSource.source(options.webSocket)),
          ),
        )
  return options.middleware === undefined ? base : middleware(fromFetch(options.middleware), base)
}

const scoped = <Self extends Effect.Effect<unknown, unknown, unknown> | Stream.Stream<unknown, unknown, unknown>>(
  self: Self,
  middleware: FetchMiddleware | undefined,
) => (middleware === undefined ? self : withMiddleware(fromFetch(middleware))(self))

const fileError = (message: string, cause: unknown) =>
  new AIError({ reason: new InvalidRequestError({ message, cause }) })

/** `tool` from `@opencode/ai/effect`, with an `execute` that returns a value or a Promise and throws to fail. */
export const tool = <
  Input extends ToolInput = typeof Schema.Unknown,
  Success extends ToolOutputSchema = typeof Schema.Unknown,
  Result extends ToolOutputValue<Success> | PromiseLike<ToolOutputValue<Success>> | NoExecute = NoExecute,
  const Name extends string = string,
>(
  config: ToolOptions<
    Input,
    Success,
    (input: ToolInputType<Input>, context: ToolExecuteContext & { readonly signal: AbortSignal }) => Result,
    Name
  >,
) => {
  const execute = config.execute
  return build(
    config,
    execute &&
      ((input, context) =>
        Effect.tryPromise({
          try: async (signal) => execute(input, { ...context, signal }),
          catch: (error) => new ToolFailure({ message: error instanceof Error ? error.message : String(error), error }),
        })),
  )
}

/** Default client over `fetch`; its runtime is made on first use and holds nothing to dispose. */
export const ai: Omit<Client, "dispose"> = /* @__PURE__ */ (() => Struct.omit(make(), ["dispose"]))()

export type { FetchMiddleware } from "./fetch-middleware.js"
export { Media, WebSocket }
export { Api } from "./promise-api.js"
export { Provider } from "./provider.js"
export * from "./public.js"
