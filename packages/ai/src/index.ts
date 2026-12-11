import { ConfigProvider, Context, Effect, Layer, ManagedRuntime, Stream, Struct } from "effect"
import { layerFetch, layerMiddleware, layerWith, withMiddleware, type Services } from "./ai.js"
import {
  Decision,
  type DecisionModel,
  type DecisionRequest,
  type DecisionQuestions,
  type DecisionRequestInput,
} from "./decision.js"
import { Embedding, type EmbeddingModel, type EmbeddingRequest, type EmbeddingRequestInput } from "./embedding.js"
import { type FetchMiddleware, fromFetch } from "./fetch-middleware.js"
import type { AwaitOptions, JobOptions, Status } from "./generation.js"
import { Image, type ImageModel, type ImageRequest, type ImageRequestInput } from "./image.js"
import { MediaIO } from "./media-io.js"
import { PromiseAIError, type PromiseAIErrorReason } from "./promise-error.js"
import { Media } from "./promise-media.js"
import type { PromiseMessageInput } from "./promise-schema.js"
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
  type LanguageModel,
  type TextResponse,
  type BaseRequest,
  type CompactionCheckpointResponse,
  type CompactionResponse,
  type HttpOptionTypes,
  type LLMRequest,
  type NativeOptions,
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
  PromiseLoopTools,
  PromiseRequestTools,
  TextInput,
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
  PromiseToolExecute,
  ToolExecuteContext,
  ToolInput,
  ToolInputType,
  ToolOptions,
  ToolOutputSchema,
  ToolOutputValue,
  ToolSchema,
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
   * until `dispose()` (or `await using`); a `WebSocket.pool(...)` is shared and lets you close a session; a connector
   * opens one socket per request.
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

/** Options of an Effect API call, without its Effect-typed `http` and with `webSocket` times in milliseconds, plus `RunOptions`. */
type PromiseOptions<Options> = Options extends unknown
  ? Omit<Options, "http" | "webSocket"> &
      RunOptions &
      (Options extends { readonly webSocket?: never } ? unknown : { readonly webSocket?: WebSocket.Options })
  : never

type MillisecondHttp = HttpOptionTypes<number>
/** Per-phase time limits in milliseconds, each `false` to disable it. */
export type TimeoutConfig = MillisecondHttp["timeoutConfig"]
/** Milliseconds for the whole request, `false` to disable it, or per-phase limits. */
export type RequestTimeout = MillisecondHttp["timeout"]
/** HTTP settings shared by requests, models and routes, with time limits in milliseconds. */
export type HttpOptions = MillisecondHttp["options"]
/** HTTP settings for one request, with time limits in milliseconds. */
export type RequestHttpOptions = MillisecondHttp["request"]

/** A request, or request input, of the Effect API with its `http` time limits in milliseconds. */
export type PromiseRequest<Request> = Request extends unknown
  ? Omit<Request, "http"> & { readonly http?: RequestHttpOptions }
  : never

// The Effect API's request types, as `@opencode/ai` exports them: with `http` time limits in milliseconds.
type PromiseBaseRequest<Model, Options = NativeOptions> = PromiseRequest<BaseRequest<Model, Options>>
type PromiseLLMRequest<Model extends LanguageModel = LanguageModel> = PromiseRequest<LLMRequest<Model>>
type PromiseTextInput<Model extends LanguageModel = LanguageModel> = PromiseRequest<
  TextInput<Model, PromiseMessageInput>
>
type PromiseLLMRequestInput<
  Model extends LanguageModel = LanguageModel,
  Tools extends PromiseRequestTools = PromiseRequestTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
> = PromiseRequest<LLMRequestInput<Model, Tools, Choice, PromiseMessageInput>>
type PromiseLLMLoopInput<
  Model extends LanguageModel = LanguageModel,
  Tools extends PromiseLoopTools = PromiseLoopTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
> = PromiseRequest<LLMLoopInput<Model, Tools, Choice, PromiseMessageInput>>
type PromiseImageRequest<Model extends ImageModel = ImageModel> = PromiseRequest<ImageRequest<Model>>
type PromiseImageRequestInput<Model extends ImageModel = ImageModel> = PromiseRequest<ImageRequestInput<Model>>
type PromiseVideoRequest<Model extends VideoModel = VideoModel> = PromiseRequest<VideoRequest<Model>>
type PromiseVideoRequestInput<Model extends VideoModel = VideoModel> = PromiseRequest<VideoRequestInput<Model>>
type PromiseSpeechRequest<Model extends SpeechModel = SpeechModel> = PromiseRequest<SpeechRequest<Model>>
type PromiseSpeechRequestInput<Model extends SpeechModel = SpeechModel> = PromiseRequest<SpeechRequestInput<Model>>
type PromiseTranscriptionRequest<Model extends TranscriptionModel = TranscriptionModel> = PromiseRequest<
  TranscriptionRequest<Model>
>
type PromiseTranscriptionRequestInput<Model extends TranscriptionModel = TranscriptionModel> = PromiseRequest<
  TranscriptionRequestInput<Model>
>
type PromiseDecisionRequest<
  Model extends DecisionModel = DecisionModel,
  Questions extends DecisionQuestions = DecisionQuestions,
> = PromiseRequest<DecisionRequest<Model, Questions>>
type PromiseDecisionRequestInput<
  Model extends DecisionModel = DecisionModel,
  Questions extends DecisionQuestions = DecisionQuestions,
> = PromiseRequest<DecisionRequestInput<Model, Questions>>
type PromiseEmbeddingRequest<Model extends EmbeddingModel = EmbeddingModel> = PromiseRequest<EmbeddingRequest<Model>>
type PromiseEmbeddingRequestInput<Model extends EmbeddingModel = EmbeddingModel> = PromiseRequest<
  EmbeddingRequestInput<Model>
>
export type {
  PromiseBaseRequest as BaseRequest,
  PromiseTextInput as TextInput,
  PromiseLLMRequest as LLMRequest,
  PromiseLLMRequestInput as LLMRequestInput,
  PromiseLLMLoopInput as LLMLoopInput,
  PromiseImageRequest as ImageRequest,
  PromiseImageRequestInput as ImageRequestInput,
  PromiseVideoRequest as VideoRequest,
  PromiseVideoRequestInput as VideoRequestInput,
  PromiseSpeechRequest as SpeechRequest,
  PromiseSpeechRequestInput as SpeechRequestInput,
  PromiseTranscriptionRequest as TranscriptionRequest,
  PromiseTranscriptionRequestInput as TranscriptionRequestInput,
  PromiseDecisionRequest as DecisionRequest,
  PromiseDecisionRequestInput as DecisionRequestInput,
  PromiseEmbeddingRequest as EmbeddingRequest,
  PromiseEmbeddingRequestInput as EmbeddingRequestInput,
}

/** How a queued generation is polled, in milliseconds. */
export type GenerationAwaitOptions = AwaitOptions<number>
export type Poll = NonNullable<GenerationAwaitOptions["poll"]>
/** One status read of a submitted generation, with Promise-typed `AIError`. */
export type GenerationStatus = Status<PromiseAIError>
export type ImageStatus = GenerationStatus
export type VideoStatus = GenerationStatus
export type TranscriptionStatus = GenerationStatus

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

  const dispose = async () => {
    await made?.dispose()
  }

  const run = <A, E>(effect: Effect.Effect<A, E, Services>, options?: RunOptions) =>
    runtime().runPromise(
      abortable(scoped(effect, options?.middleware), options?.signal).pipe(
        Effect.provideService(ConfigProvider.ConfigProvider, ConfigProvider.fromEnv()),
      ),
    )

  const iterate = <A, E>(stream: Stream.Stream<A, E, Services>, options?: RunOptions): AsyncIterable<A> =>
    Stream.toAsyncIterable(
      Stream.unwrap(
        runtime().contextEffect.pipe(
          Effect.map((context): Stream.Stream<A, unknown> => {
            const signal = options?.signal
            const events = scoped(stream, options?.middleware)
            const provided = Context.add(context, ConfigProvider.ConfigProvider, ConfigProvider.fromEnv())
            if (signal === undefined) return events.pipe(Stream.provideContext(provided))
            if (signal.aborted) return Stream.fail(signal.reason)
            return events.pipe(Stream.interruptWhen(abortEffect(signal)), Stream.provideContext(provided))
          }),
        ),
      ),
    )

  function generate<
    const Model extends LanguageModel,
    S extends OutputSchema,
    Tools extends PromiseRequestTools = PromiseRequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseLLMRequestInput<Model, Tools, Choice> & { readonly schema: S },
    options?: PromiseOptions<StreamOptions>,
  ): Promise<ObjectResponse<OutputType<S>>>
  function generate<
    const Model extends LanguageModel,
    Tools extends PromiseRequestTools = PromiseRequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(input: PromiseLLMRequestInput<Model, Tools, Choice>, options?: PromiseOptions<StreamOptions>): Promise<TextResponse>
  // `run` and `iterate` apply `middleware` around the whole call, so the LLM call gets none of its own.
  function generate(
    input: PromiseLLMRequestInput & { readonly schema?: OutputSchema },
    options?: PromiseOptions<StreamOptions>,
  ) {
    return run(Text.generate(input, { ...options, http: undefined }), options)
  }

  function stream<
    const Model extends LanguageModel,
    S extends OutputSchema,
    Tools extends PromiseRequestTools = PromiseRequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseLLMRequestInput<Model, Tools, Choice> & { readonly schema: S },
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<ObjectEvent<OutputType<S>>>
  function stream<
    const Model extends LanguageModel,
    Tools extends PromiseRequestTools = PromiseRequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseLLMRequestInput<Model, Tools, Choice>,
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<StreamEvent>
  function stream(
    input: PromiseLLMRequestInput & { readonly schema?: OutputSchema },
    options?: PromiseOptions<StreamOptions>,
  ) {
    return iterate(Text.stream(input, { ...options, http: undefined }), options)
  }

  function loop<
    const Model extends LanguageModel,
    S extends OutputSchema,
    Tools extends PromiseLoopTools = PromiseLoopTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseLLMLoopInput<Model, Tools, Choice> & { readonly schema: S; readonly until?: undefined },
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<ObjectEvent<OutputType<S>>>
  function loop<
    const Model extends LanguageModel,
    S extends OutputSchema,
    Tools extends PromiseLoopTools = PromiseLoopTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseLLMLoopInput<Model, Tools, Choice> & {
      readonly schema: S
      readonly until?: LLMLoopInput["until"]
    },
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<LoopObjectEvent<OutputType<S>>>
  function loop<
    const Model extends LanguageModel,
    Tools extends PromiseLoopTools = PromiseLoopTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseLLMLoopInput<Model, Tools, Choice>,
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<StreamEvent>
  function loop(
    input: PromiseLLMLoopInput & { readonly schema?: OutputSchema },
    options?: PromiseOptions<StreamOptions>,
  ) {
    return iterate(Text.loop(input, { ...options, http: undefined }), options)
  }

  /**
   * Read `events` from `stream` or `loop` to the end and fold them into the final result. It makes no request of its
   * own: `events` already carries the middleware of the call that made it.
   */
  const collect = <Event extends StreamEvent>(events: AsyncIterable<Event>, options?: Omit<RunOptions, "middleware">) =>
    run(Text.collect(Stream.fromAsyncIterable(events, (error) => error)), options)

  function compact(
    request: PromiseRequest<CheckpointRequest>,
    options: PromiseOptions<TriggerCompactOptions>,
  ): Promise<CompactionCheckpointResponse>
  function compact(
    request: PromiseRequest<CompactionRequest>,
    options?: PromiseOptions<EndpointCompactOptions>,
  ): Promise<CompactionResponse>
  // The overloads pair each request type with its mechanism; `Text.compact` checks the route's capability at runtime.
  function compact(
    request: PromiseRequest<CheckpointRequest> | PromiseRequest<CompactionRequest>,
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
    /** `request` from `@opencode/ai/effect`, typed with the input's millisecond `http`. */
    request: <
      const Model extends LanguageModel,
      Tools extends PromiseRequestTools = PromiseRequestTools,
      const Choice extends ToolChoice.Input = ToolChoice.Input,
    >(
      input: PromiseLLMRequestInput<Model, Tools, Choice>,
    ): PromiseRequest<LLMRequest<Model>> => ({ ...Text.request(input), http: input.http }),
    generate,
    /**
     * Run one model call from plain input (no `tools`, never a built `LLMRequest`) and return the text of its answer,
     * which may be empty. Any stop but `"stop"` rejects with an `AIError` whose `partial` holds what arrived.
     */
    text: <const Model extends LanguageModel>(
      input: PromiseTextInput<Model>,
      options?: PromiseOptions<StreamOptions>,
    ) => run(Text.text(input, { ...options, http: undefined }), options),
    /** Run one model call from plain input (no `tools`, never a built `LLMRequest`) that must answer with `schema`, and return the decoded value. */
    object: <const Model extends LanguageModel, S extends OutputSchema>(
      input: PromiseTextInput<Model> & { readonly schema: S },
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
      request: <const Model extends ImageModel>(
        input: PromiseRequest<ImageRequestInput<Model>>,
      ): PromiseRequest<ImageRequest<Model>> => ({ ...Image.request(input), http: input.http }),
      generate: <const Model extends ImageModel>(
        input: PromiseRequest<ImageRequestInput<Model>> | PromiseRequest<ImageRequest>,
        options?: GenerationAwaitOptions & RunOptions,
      ) => run(Image.generate(input, options), options),
      stream: <const Model extends ImageModel>(
        input: PromiseRequest<ImageRequestInput<Model>> | PromiseRequest<ImageRequest>,
        options?: GenerationAwaitOptions & RunOptions,
      ) => iterate(Image.stream(input, options), options),
      /** Submit a generation on a queued route and return its `{ id }` at once; nothing polls. */
      start: <const Model extends ImageModel>(
        input: PromiseRequest<ImageRequestInput<Model>> | PromiseRequest<ImageRequest>,
        options?: RunOptions,
      ) => run(Image.start(input), options),
      /** One status read for a job ID. */
      status: (model: ImageModel, id: string, options?: RunOptions & JobOptions): Promise<ImageStatus> =>
        run(Image.status(model, id, options), options) as Promise<ImageStatus>,
      /** The finished images; fails while the job is still running. */
      result: (model: ImageModel, id: string, options?: RunOptions & JobOptions) =>
        run(Image.result(model, id, options), options),
      cancel: (model: ImageModel, id: string, options?: RunOptions & JobOptions) =>
        run(Image.cancel(model, id, options), options),
    },
    decision: {
      request: <const Model extends DecisionModel, const Questions extends DecisionQuestions>(
        input: PromiseRequest<DecisionRequestInput<Model, Questions>>,
      ): PromiseRequest<DecisionRequest<Model, Questions>> => ({ ...Decision.request(input), http: input.http }),
      generate: <const Model extends DecisionModel, const Questions extends DecisionQuestions>(
        input: PromiseRequest<DecisionRequestInput<Model, Questions>>,
        options?: RunOptions,
      ) => run(Decision.generate(input), options),
    },
    embedding: {
      request: <const Model extends EmbeddingModel>(
        input: PromiseRequest<EmbeddingRequestInput<Model>>,
      ): PromiseRequest<EmbeddingRequest<Model>> => ({ ...Embedding.request(input), http: input.http }),
      generate: <const Model extends EmbeddingModel>(
        input: PromiseRequest<EmbeddingRequestInput<Model>>,
        options?: RunOptions,
      ) => run(Embedding.generate(input), options),
    },
    video: {
      request: <const Model extends VideoModel>(
        input: PromiseRequest<VideoRequestInput<Model>>,
      ): PromiseRequest<VideoRequest<Model>> => ({ ...Video.request(input), http: input.http }),
      /** Submit a generation, poll it until it finishes, and return the videos. */
      generate: <const Model extends VideoModel>(
        input: PromiseRequest<VideoRequestInput<Model>> | PromiseRequest<VideoRequest>,
        options?: GenerationAwaitOptions & RunOptions,
      ) => run(Video.generate(input, { poll: options?.poll }), options),
      /** Submit a generation and stream its progress, then each video and `finish`. */
      stream: <const Model extends VideoModel>(
        input: PromiseRequest<VideoRequestInput<Model>> | PromiseRequest<VideoRequest>,
        options?: GenerationAwaitOptions & RunOptions,
      ) => iterate(Video.stream(input, { poll: options?.poll }), options),
      /** Submit a generation and return its `{ id }` at once; nothing polls. */
      start: <const Model extends VideoModel>(
        input: PromiseRequest<VideoRequestInput<Model>> | PromiseRequest<VideoRequest>,
        options?: RunOptions,
      ) => run(Video.start(input), options),
      /** One status read for a job ID. */
      status: (model: VideoModel, id: string, options?: RunOptions & JobOptions): Promise<VideoStatus> =>
        run(Video.status(model, id, options), options) as Promise<VideoStatus>,
      /** The finished videos; fails while the job is still running. */
      result: (model: VideoModel, id: string, options?: RunOptions & JobOptions) =>
        run(Video.result(model, id, options), options),
      cancel: (model: VideoModel, id: string, options?: RunOptions & JobOptions) =>
        run(Video.cancel(model, id, options), options),
    },
    speech: {
      request: <const Model extends SpeechModel>(
        input: PromiseRequest<SpeechRequestInput<Model>>,
      ): PromiseRequest<SpeechRequest<Model>> => ({ ...Speech.request(input), http: input.http }),
      generate: <const Model extends SpeechModel>(
        input: PromiseRequest<SpeechRequestInput<Model>> | PromiseRequest<SpeechRequest>,
        options?: RunOptions,
      ) => run(Speech.generate(input), options),
      stream: <const Model extends SpeechModel>(
        input: PromiseRequest<SpeechRequestInput<Model>> | PromiseRequest<SpeechRequest>,
        options?: RunOptions,
      ) => iterate(Speech.stream(input), options),
    },
    transcription: {
      request: <const Model extends TranscriptionModel>(
        input: PromiseRequest<TranscriptionRequestInput<Model>>,
      ): PromiseRequest<TranscriptionRequest<Model>> => ({ ...Transcription.request(input), http: input.http }),
      generate: <const Model extends TranscriptionModel>(
        input: PromiseRequest<TranscriptionRequestInput<Model>> | PromiseRequest<TranscriptionRequest>,
        options?: GenerationAwaitOptions & RunOptions,
      ) => run(Transcription.generate(input, { poll: options?.poll }), options),
      stream: <const Model extends TranscriptionModel>(
        input: PromiseRequest<TranscriptionRequestInput<Model>> | PromiseRequest<TranscriptionRequest>,
        options?: GenerationAwaitOptions & RunOptions,
      ) => iterate(Transcription.stream(input, { poll: options?.poll }), options),
      /** Submit a transcription on a queued route and return its `{ id }` at once; nothing polls. */
      start: <const Model extends TranscriptionModel>(
        input: PromiseRequest<TranscriptionRequestInput<Model>> | PromiseRequest<TranscriptionRequest>,
        options?: RunOptions,
      ) => run(Transcription.start(input), options),
      /** One status read for a job ID. */
      status: (
        model: TranscriptionModel,
        id: string,
        options?: RunOptions & JobOptions,
      ): Promise<TranscriptionStatus> =>
        run(Transcription.status(model, id, options), options) as Promise<TranscriptionStatus>,
      /** The finished transcript; fails while the job is still running. */
      result: (model: TranscriptionModel, id: string, options?: RunOptions & JobOptions) =>
        run(Transcription.result(model, id, options), options),
      cancel: (model: TranscriptionModel, id: string, options?: RunOptions & JobOptions) =>
        run(Transcription.cancel(model, id, options), options),
    },
    dispose,
    [Symbol.asyncDispose]: dispose,
  }
}

export type Client = ReturnType<typeof make>

/** Builds a client with its own `fetch`, `middleware`, or `webSocket`. Close it with `dispose()` or `await using` when `webSocket: true`. */
export const AI = { make }

const clientLayer = (options: ClientOptions) => {
  const http = options.fetch === undefined ? layerFetch : layerWith(RequestExecutor.fetchHttpWith(options.fetch))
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
  return options.middleware === undefined ? base : layerMiddleware(fromFetch(options.middleware), base)
}

const scoped = <Self extends Effect.Effect<unknown, unknown, unknown> | Stream.Stream<unknown, unknown, unknown>>(
  self: Self,
  middleware: FetchMiddleware | undefined,
) => (middleware === undefined ? self : withMiddleware(fromFetch(middleware))(self))

const fileError = (message: string, cause: unknown) =>
  new AIError({ reason: new AIError.InvalidRequest({ message, cause }) })

/**
 * `tool` from `@opencode/ai/effect`, with an `execute` that returns a value or a Promise and throws to fail. The tool
 * keeps that `execute`; the runtime calls it through an Effect.
 */
export const tool = <
  Input extends ToolInput = ToolSchema<unknown, unknown>,
  Success extends ToolOutputSchema = ToolSchema<unknown, unknown>,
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
  return build<Input, Success, Result, Name, PromiseToolExecute<Input, Success>>(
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
export const ai: Omit<Client, "dispose" | typeof Symbol.asyncDispose> = /* @__PURE__ */ (() =>
  Struct.omit(make(), ["dispose", Symbol.asyncDispose]))()

export type { FetchMiddleware } from "./fetch-middleware.js"
export type {
  PromiseExecutableTool as ExecutableTool,
  PromiseTool as Tool,
  PromiseToolChangesInput as ToolChangesInput,
  PromiseToolOptions as ToolOptions,
} from "./tool.js"
export { Media, WebSocket }
export { Api } from "./promise-api.js"
export { Provider } from "./promise-provider.js"
export { PromiseAIError as AIError }
export type { PromiseAIErrorReason as AIErrorReason }
export {
  PromiseCompactionPart as CompactionPart,
  PromiseEffortPart as EffortPart,
  PromiseMediaPart as MediaPart,
  PromiseMessage as Message,
  PromiseModelID as ModelID,
  PromiseProviderID as ProviderID,
  PromiseReasoningPart as ReasoningPart,
  PromiseStreamEvent as StreamEvent,
  PromiseSystemPart as SystemPart,
  PromiseTextPart as TextPart,
  PromiseToolCallPart as ToolCallPart,
  PromiseToolDefinition as ToolDefinition,
  PromiseToolEntry as ToolEntry,
  PromiseToolNamespace as ToolNamespace,
  PromiseToolResultPart as ToolResultPart,
  PromiseToolResultValue as ToolResultValue,
} from "./promise-schema.js"
// Schema values a Promise caller has no use for without Effect's `Schema` module are exported as types only.
export type * from "./public.js"
export { isContextOverflow, isRetryable, ReasoningEfforts, Secret } from "./public.js"
