import { ConfigProvider, Context, Effect, Layer, ManagedRuntime, Stream, Struct } from "effect"
import { layerFetch, layerMiddleware, layerWith, withMiddleware, type Services } from "./ai.js"
import { CurrentRetry, type RetryEvent, type RetryOptions } from "./retry.js"
import { Decision, type DecisionRequest, type DecisionQuestions, type DecisionRequestInput } from "./decision.js"
import { Embedding, type EmbeddingRequest, type EmbeddingRequestInput } from "./embedding.js"
import { type HttpMiddleware, fromFetch } from "./fetch-middleware.js"
import type { AwaitOptions, JobOptions, Status } from "./generation.js"
import { Image, type ImageRequest, type ImageRequestInput } from "./image.js"
import { MediaIO } from "./media-io.js"
import type { Model } from "./model.js"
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
  type TextResponse,
  type BaseRequest,
  type CompactionCheckpointResponse,
  type CompactionResponse,
  type HttpOptionTypes,
  type TextRequest,
  type NativeOptions,
  type PromiseRequest,
  type StreamEvent,
  type ToolChoice,
} from "./schema/index.js"
import type {
  LoopInput,
  LoopResponse,
  TextRequestInput,
  PromiseLoopTools,
  PromiseRequestTools,
  TextInput,
} from "./text.js"
import { Text } from "./text.js"
import { Speech, type SpeechRequest, type SpeechRequestInput } from "./speech.js"
import { Transcription, type TranscriptionRequest, type TranscriptionRequestInput } from "./transcription.js"
import { build } from "./tool.js"
import { CallerSignal } from "./tool-runtime.js"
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
import { Video, type VideoRequest, type VideoRequestInput } from "./video.js"

/**
 * Promise-first entrypoint for scripts and non-Effect callers. One `ManagedRuntime` hosts the text, image, video, speech,
 * transcription, decision and embedding clients over a request executor; every method runs the corresponding Effect API
 * from `@opencode/ai/effect` and rethrows `AIError` unchanged. `media.file` and `media.write` load `node:fs/promises` on first use,
 * so importing this module does not.
 */
export interface ClientOptions {
  /** Sends every provider request and download; defaults to `globalThis.fetch`. */
  readonly fetch?: typeof globalThis.fetch
  /** Runs on every request the client makes, outside any per-call `middleware`. */
  readonly middleware?: HttpMiddleware
  /** Default retry policy for calls on this client. Enabled by default (`maxRetries: 2`); pass `false` to disable. */
  readonly retry?: boolean | PromiseRetryOptions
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
  readonly middleware?: HttpMiddleware
  /** Retry policy for this call, overriding the client's `retry` option. Pass `false` to disable. */
  readonly retry?: boolean | PromiseRetryOptions
}

/** Options of an Effect API call, without its Effect-typed `http` and with `webSocket` times in milliseconds, plus `RunOptions`. */
type PromiseOptions<Options> = Options extends unknown
  ? Omit<Options, "http" | "webSocket" | "retry"> &
      RunOptions &
      (Options extends { readonly webSocket?: never } ? unknown : { readonly webSocket?: WebSocket.Options })
  : never

type MillisecondHttp = HttpOptionTypes<number>
/** Per-phase time limits in milliseconds, each `false` to disable it. */
export type TimeoutOptions = MillisecondHttp["timeoutOptions"]
/** Milliseconds for the whole request, `false` to disable it, or per-phase limits. */
export type RequestTimeout = MillisecondHttp["timeout"]
/** HTTP settings shared by requests, models and routes, with time limits in milliseconds. */
export type HttpOptions = MillisecondHttp["options"]
/** HTTP settings for one request, with time limits in milliseconds. */
export type RequestHttpOptions = MillisecondHttp["request"]

// The Effect API's request types, as `@opencode/ai` exports them: with `http` time limits in milliseconds.
type PromiseBaseRequest<M, Options = NativeOptions> = PromiseRequest<BaseRequest<M, Options>>
type PromiseTextRequest<M extends Model = Model> = PromiseRequest<TextRequest<M>>
type PromiseTextInput<M extends Model = Model> = PromiseRequest<TextInput<M, PromiseMessageInput>>
type PromiseTextRequestInput<
  M extends Model = Model,
  Tools extends PromiseRequestTools = PromiseRequestTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
> = PromiseRequest<TextRequestInput<M, Tools, Choice, PromiseMessageInput>>
type PromiseLoopInput<
  M extends Model = Model,
  Tools extends PromiseLoopTools = PromiseLoopTools,
  Choice extends ToolChoice.Input = ToolChoice.Input,
> = PromiseRequest<LoopInput<M, Tools, Choice, PromiseMessageInput>>
type PromiseImageRequest<M extends Model<"image"> = Model<"image">> = PromiseRequest<ImageRequest<M>>
type PromiseImageRequestInput<M extends Model<"image"> = Model<"image">> = PromiseRequest<ImageRequestInput<M>>
type PromiseVideoRequest<M extends Model<"video"> = Model<"video">> = PromiseRequest<VideoRequest<M>>
type PromiseVideoRequestInput<M extends Model<"video"> = Model<"video">> = PromiseRequest<VideoRequestInput<M>>
type PromiseSpeechRequest<M extends Model<"speech"> = Model<"speech">> = PromiseRequest<SpeechRequest<M>>
type PromiseSpeechRequestInput<M extends Model<"speech"> = Model<"speech">> = PromiseRequest<SpeechRequestInput<M>>
type PromiseTranscriptionRequest<M extends Model<"transcription"> = Model<"transcription">> = PromiseRequest<
  TranscriptionRequest<M>
>
type PromiseTranscriptionRequestInput<M extends Model<"transcription"> = Model<"transcription">> = PromiseRequest<
  TranscriptionRequestInput<M>
>
type PromiseDecisionRequest<
  M extends Model<"decision"> = Model<"decision">,
  Questions extends DecisionQuestions = DecisionQuestions,
> = PromiseRequest<DecisionRequest<M, Questions>>
type PromiseDecisionRequestInput<
  M extends Model<"decision"> = Model<"decision">,
  Questions extends DecisionQuestions = DecisionQuestions,
> = PromiseRequest<DecisionRequestInput<M, Questions>>
type PromiseEmbeddingRequest<M extends Model<"embedding"> = Model<"embedding">> = PromiseRequest<EmbeddingRequest<M>>
type PromiseEmbeddingRequestInput<M extends Model<"embedding"> = Model<"embedding">> = PromiseRequest<
  EmbeddingRequestInput<M>
>
export type {
  PromiseBaseRequest as BaseRequest,
  PromiseTextInput as TextInput,
  PromiseTextRequest as TextRequest,
  PromiseTextRequestInput as TextRequestInput,
  PromiseLoopInput as LoopInput,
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
type PromiseAwaitOptions = AwaitOptions<number>
export type { PromiseAwaitOptions as AwaitOptions }
export type PollOptions = NonNullable<PromiseAwaitOptions["poll"]>
/** One status read of a submitted generation, with Promise-typed `AIError`. */
export type JobStatus = Status<PromiseAIError>
/** Details passed to `RetryOptions.onRetry` before each retry wait, with Promise-typed `AIError`. */
type PromiseRetryEvent = RetryEvent<PromiseAIError>
/** Retry policy options, with `maxDelay` in milliseconds and Promise-typed `AIError`. */
type PromiseRetryOptions = RetryOptions<number, PromiseAIError>
export type { PromiseRetryEvent as RetryEvent, PromiseRetryOptions as RetryOptions }

/** A stream of events from `ai.loop`, with `collect()` to fold it into a `LoopResponse`. */
export interface LoopStream extends AsyncIterable<StreamEvent> {
  /**
   * Read the loop to the end and fold its events into the final result. It makes no request of its own: the stream
   * already carries the `middleware` of the `ai.loop` call that made it.
   */
  readonly collect: (options?: Omit<RunOptions, "middleware" | "retry">) => Promise<LoopResponse>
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
  let disposed = false
  let disposing: Promise<void> | undefined
  const disposedError = () => new AIError({ reason: new AIError.InvalidRequest({ message: "client is disposed" }) })
  const runtime = () => (made ??= ManagedRuntime.make(clientLayer(options)))

  const dispose = () => {
    disposed = true
    if (disposing !== undefined) return disposing
    const target = made
    made = undefined
    disposing = target === undefined ? Promise.resolve() : target.dispose()
    return disposing
  }

  const clientRetry = options.retry

  const run = <A, E>(effect: Effect.Effect<A, E, Services>, options?: RunOptions) =>
    disposed
      ? Promise.reject(disposedError())
      : runtime().runPromise(
          abortable(scoped(effect, options?.middleware, options?.retry ?? clientRetry), options?.signal).pipe(
            Effect.provideService(ConfigProvider.ConfigProvider, ConfigProvider.fromEnv()),
          ),
        )

  const iterate = <A, E>(stream: Stream.Stream<A, E, Services>, options?: RunOptions): AsyncIterable<A> =>
    Stream.toAsyncIterable(
      Stream.unwrap(
        Effect.suspend(() => (disposed ? Effect.fail(disposedError()) : runtime().contextEffect)).pipe(
          Effect.map((context): Stream.Stream<A, unknown> => {
            const signal = options?.signal
            const events = scoped(stream, options?.middleware, options?.retry ?? clientRetry)
            const provided = Context.add(context, ConfigProvider.ConfigProvider, ConfigProvider.fromEnv())
            if (signal === undefined) return events.pipe(Stream.provideContext(provided))
            if (signal.aborted) return Stream.fail(signal.reason)
            return events.pipe(
              Stream.interruptWhen(abortEffect(signal)),
              Stream.provideContext(Context.add(provided, CallerSignal, signal)),
            )
          }),
        ),
      ),
    )

  // `run` and `iterate` apply `middleware` around the whole call, so the LLM call gets none of its own.
  const generate = <
    const M extends Model,
    Tools extends PromiseRequestTools = PromiseRequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseTextRequestInput<M, Tools, Choice>,
    options?: PromiseOptions<StreamOptions>,
  ): Promise<TextResponse> => run(Text.generate(input, { ...options, http: undefined }), options)

  const stream = <
    const M extends Model,
    Tools extends PromiseRequestTools = PromiseRequestTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseTextRequestInput<M, Tools, Choice>,
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<StreamEvent> => iterate(Text.stream(input, { ...options, http: undefined }), options)

  const loop = <
    const M extends Model,
    Tools extends PromiseLoopTools = PromiseLoopTools,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: PromiseLoopInput<M, Tools, Choice>,
    options?: PromiseOptions<StreamOptions>,
  ): LoopStream => {
    const events = iterate(Text.loop(input, { ...options, http: undefined }), options)
    return {
      [Symbol.asyncIterator]: () => events[Symbol.asyncIterator](),
      collect: (collectOptions) =>
        run(Text.collect(Stream.fromAsyncIterable(events, (error) => error)), collectOptions),
    }
  }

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
    // Downloads use the asset's own `middleware`, never a caller's.
    media: {
      /** Decoded asset bytes, downloading `url` sources through the executor. */
      bytes: (asset: Media.Asset, options?: Omit<RunOptions, "middleware">) => run(MediaIO.bytes(asset), options),
      base64: (asset: Media.Asset, options?: Omit<RunOptions, "middleware">) => run(MediaIO.base64(asset), options),
      /** The asset as a `data:<mediaType>;base64,` URL, downloading `url` sources like `bytes`. */
      dataUrl: (asset: Media.Asset, options?: Omit<RunOptions, "middleware">) => run(MediaIO.dataUrl(asset), options),
      /** Yields the asset's bytes as they download; inline sources yield their bytes at once. */
      chunks: (asset: Media.Asset, options?: Omit<RunOptions, "middleware">) => iterate(MediaIO.chunks(asset), options),
      /** Pull a `url` asset into owned bytes before the provider URL expires. */
      materialize: (asset: Media.Asset, options?: Omit<RunOptions, "middleware">) =>
        run(MediaIO.materialize(asset), options),
      /** Read a file into an asset: sniffed media type, then the extension's. */
      file: async (path: string, options?: Media.AssetOptions & Omit<RunOptions, "middleware">) => {
        if (disposed) throw disposedError()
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
      write: async (asset: Media.Asset, path: string, options?: Omit<RunOptions, "middleware">) => {
        if (disposed) throw disposedError()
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
    },
    /** `request` from `@opencode/ai/effect`, typed with the input's millisecond `http`. */
    request: <
      const M extends Model,
      Tools extends PromiseRequestTools = PromiseRequestTools,
      const Choice extends ToolChoice.Input = ToolChoice.Input,
    >(
      input: PromiseTextRequestInput<M, Tools, Choice>,
    ): PromiseRequest<TextRequest<M>> => ({ ...Text.request(input), http: input.http }),
    generate,
    /**
     * Run one model call from plain input (no `tools`, never a built `TextRequest`) and return the text of its answer,
     * which may be empty. Any stop but `"stop"` rejects with an `AIError` whose `partial` holds what arrived.
     */
    text: <const M extends Model>(input: PromiseTextInput<M>, options?: PromiseOptions<StreamOptions>) =>
      run(Text.text(input, { ...options, http: undefined }), options),

    stream,
    /** Stream model calls, running their tool calls, until the model stops calling tools or `until` is true. */
    loop,
    /** Compact a Responses request: a replacement window, or a checkpoint with `mechanism: "trigger"`. */
    compact,
    canCompact: Text.canCompact,
    image: {
      request: <const M extends Model<"image">>(
        input: PromiseRequest<ImageRequestInput<M>>,
      ): PromiseRequest<ImageRequest<M>> => ({ ...Image.request(input), http: input.http }),
      generate: <const M extends Model<"image">>(
        input: PromiseRequest<ImageRequestInput<M>>,
        options?: PromiseAwaitOptions & RunOptions,
      ) => run(Image.generate(input, options), options),
      stream: <const M extends Model<"image">>(
        input: PromiseRequest<ImageRequestInput<M>>,
        options?: PromiseAwaitOptions & RunOptions,
      ) => iterate(Image.stream(input, options), options),
      /** Submit a generation on a queued route and return its `{ id }` at once; nothing polls. */
      start: <const M extends Model<"image">>(input: PromiseRequest<ImageRequestInput<M>>, options?: RunOptions) =>
        run(Image.start(input), options),
      /** One status read for a job ID. */
      status: (model: Model<"image">, id: string, options?: RunOptions & JobOptions): Promise<JobStatus> =>
        run(Image.status(model, id, options), options) as Promise<JobStatus>,
      /** The finished images; fails while the job is still running. */
      result: (model: Model<"image">, id: string, options?: RunOptions & JobOptions) =>
        run(Image.result(model, id, options), options),
      cancel: (model: Model<"image">, id: string, options?: RunOptions & JobOptions) =>
        run(Image.cancel(model, id, options), options),
    },
    decide: <const M extends Model<"decision">, const Questions extends DecisionQuestions>(
      input: PromiseRequest<DecisionRequestInput<M, Questions>>,
      options?: RunOptions,
    ) => run(Decision.generate(input), options),
    embed: <const M extends Model<"embedding">>(
      input: PromiseRequest<EmbeddingRequestInput<M>>,
      options?: RunOptions,
    ) => run(Embedding.generate(input), options),
    video: {
      request: <const M extends Model<"video">>(
        input: PromiseRequest<VideoRequestInput<M>>,
      ): PromiseRequest<VideoRequest<M>> => ({ ...Video.request(input), http: input.http }),
      /** Submit a generation, poll it until it finishes, and return the videos. */
      generate: <const M extends Model<"video">>(
        input: PromiseRequest<VideoRequestInput<M>>,
        options?: PromiseAwaitOptions & RunOptions,
      ) => run(Video.generate(input, { poll: options?.poll }), options),
      /** Submit a generation and stream its progress, then each video and `finish`. */
      stream: <const M extends Model<"video">>(
        input: PromiseRequest<VideoRequestInput<M>>,
        options?: PromiseAwaitOptions & RunOptions,
      ) => iterate(Video.stream(input, { poll: options?.poll }), options),
      /** Submit a generation and return its `{ id }` at once; nothing polls. */
      start: <const M extends Model<"video">>(input: PromiseRequest<VideoRequestInput<M>>, options?: RunOptions) =>
        run(Video.start(input), options),
      /** One status read for a job ID. */
      status: (model: Model<"video">, id: string, options?: RunOptions & JobOptions): Promise<JobStatus> =>
        run(Video.status(model, id, options), options) as Promise<JobStatus>,
      /** The finished videos; fails while the job is still running. */
      result: (model: Model<"video">, id: string, options?: RunOptions & JobOptions) =>
        run(Video.result(model, id, options), options),
      cancel: (model: Model<"video">, id: string, options?: RunOptions & JobOptions) =>
        run(Video.cancel(model, id, options), options),
    },
    speech: {
      request: <const M extends Model<"speech">>(
        input: PromiseRequest<SpeechRequestInput<M>>,
      ): PromiseRequest<SpeechRequest<M>> => ({ ...Speech.request(input), http: input.http }),
      generate: <const M extends Model<"speech">>(input: PromiseRequest<SpeechRequestInput<M>>, options?: RunOptions) =>
        run(Speech.generate(input), options),
      stream: <const M extends Model<"speech">>(input: PromiseRequest<SpeechRequestInput<M>>, options?: RunOptions) =>
        iterate(Speech.stream(input), options),
    },
    transcription: {
      request: <const M extends Model<"transcription">>(
        input: PromiseRequest<TranscriptionRequestInput<M>>,
      ): PromiseRequest<TranscriptionRequest<M>> => ({ ...Transcription.request(input), http: input.http }),
      generate: <const M extends Model<"transcription">>(
        input: PromiseRequest<TranscriptionRequestInput<M>>,
        options?: PromiseAwaitOptions & RunOptions,
      ) => run(Transcription.generate(input, { poll: options?.poll }), options),
      stream: <const M extends Model<"transcription">>(
        input: PromiseRequest<TranscriptionRequestInput<M>>,
        options?: PromiseAwaitOptions & RunOptions,
      ) => iterate(Transcription.stream(input, { poll: options?.poll }), options),
      /** Submit a transcription on a queued route and return its `{ id }` at once; nothing polls. */
      start: <const M extends Model<"transcription">>(
        input: PromiseRequest<TranscriptionRequestInput<M>>,
        options?: RunOptions,
      ) => run(Transcription.start(input), options),
      /** One status read for a job ID. */
      status: (model: Model<"transcription">, id: string, options?: RunOptions & JobOptions): Promise<JobStatus> =>
        run(Transcription.status(model, id, options), options) as Promise<JobStatus>,
      /** The finished transcript; fails while the job is still running. */
      result: (model: Model<"transcription">, id: string, options?: RunOptions & JobOptions) =>
        run(Transcription.result(model, id, options), options),
      cancel: (model: Model<"transcription">, id: string, options?: RunOptions & JobOptions) =>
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
  middleware: HttpMiddleware | undefined,
  retry: boolean | PromiseRetryOptions | undefined,
): Self => {
  const withMw = middleware === undefined ? self : withMiddleware(fromFetch(middleware))(self)
  if (retry === undefined) return withMw
  return (
    Stream.isStream(withMw)
      ? Stream.provideService(withMw, CurrentRetry, retry)
      : Effect.provideService(withMw, CurrentRetry, retry)
  ) as Self
}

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
) => build<Input, Success, Result, Name, PromiseToolExecute<Input, Success>>(config)

/** Default client over `fetch`; its runtime is made on first use and holds nothing to dispose. */
export const ai: Omit<Client, "dispose" | typeof Symbol.asyncDispose> = /* @__PURE__ */ (() =>
  Struct.omit(make(), ["dispose", Symbol.asyncDispose]))()

export type { HttpMiddleware } from "./fetch-middleware.js"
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
