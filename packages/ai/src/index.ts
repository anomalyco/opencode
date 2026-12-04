import { Effect, ManagedRuntime, Schema, Stream } from "effect"
import { layerWith, type Services } from "./ai.js"
import { Decision, type DecisionModel, type DecisionQuestions, type DecisionRequestInput } from "./decision.js"
import { Embedding, type EmbeddingModel, type EmbeddingRequestInput } from "./embedding.js"
import { type FetchMiddleware, fromFetch } from "./fetch-middleware.js"
import type { Event, Generation, Snapshot } from "./generation.js"
import { Image, type ImageModel, type ImageRequest, type ImageRequestInput } from "./image.js"
import { Media } from "./promise-media.js"
import {
  type CheckpointRequest,
  type CompactionRequest,
  type EndpointCompactOptions,
  type StreamOptions,
  type TriggerCompactOptions,
} from "./route/client.js"
import { RequestExecutor } from "./route/executor.js"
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
  ExecutableTool,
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
}

export interface RunOptions {
  readonly signal?: AbortSignal
  /**
   * Runs on every provider request the call makes, like `RequestExecutor.withMiddleware`: submits, polls, results and
   * cancels included. A handle the call returns keeps it for its own calls.
   */
  readonly middleware?: FetchMiddleware
}

/** Options for reading or writing an asset. Downloads use the asset's own `middleware`, never a caller's. */
export type AssetRunOptions = Omit<RunOptions, "middleware">

/** Options of an Effect API call, without its Effect-typed `http` and `webSocket`, plus `RunOptions`. */
type PromiseOptions<Options> = Options extends unknown ? Omit<Options, "http" | "webSocket"> & RunOptions : never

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

/**
 * Promise view of a `Generation`. Its fields are a snapshot taken when the handle was created; `refresh()` resolves to a
 * new handle rather than updating this one.
 */
export type GenerationHandle<Response> = Snapshot & {
  readonly snapshot: Snapshot
  readonly terminal: boolean
  /** Serializable JSON; pass it back to `resume` from another process. */
  readonly token: unknown
  readonly await: (options?: GenerationAwaitOptions & RunOptions) => Promise<Response>
  /** Status observations until the first terminal one, polling like `await`; abort throws `signal.reason`. */
  readonly events: (options?: GenerationAwaitOptions & RunOptions) => AsyncIterable<Event>
  /** The result without polling; fails when the generation has not completed. */
  readonly result: (options?: RunOptions) => Promise<Response>
  readonly refresh: (options?: RunOptions) => Promise<GenerationHandle<Response>>
  readonly cancel: (options?: RunOptions) => Promise<void>
}

// Fails with `signal.reason` so aborted calls reject and aborted streams throw like `fetch`: an `AbortError` by default.
const abortEffect = (signal: AbortSignal | undefined) =>
  signal === undefined
    ? Effect.never
    : Effect.callback<never, unknown>((resume) => {
        if (signal.aborted) {
          resume(Effect.fail(signal.reason))
          return
        }
        const onAbort = () => resume(Effect.fail(signal.reason))
        signal.addEventListener("abort", onAbort, { once: true })
        return Effect.sync(() => signal.removeEventListener("abort", onAbort))
      })

const make = (options: ClientOptions = {}) => {
  const runtime = ManagedRuntime.make(layerWith(executor(options)))

  const run = <A, E>(effect: Effect.Effect<A, E, Services>, options?: RunOptions) =>
    runtime.runPromise(Effect.raceFirst(scoped(effect, options?.middleware), abortEffect(options?.signal)))

  const iterate = <A, E>(stream: Stream.Stream<A, E, Services>, options?: RunOptions): AsyncIterable<A> =>
    Stream.toAsyncIterable(
      Stream.unwrap(
        runtime.contextEffect.pipe(
          Effect.map(
            (context): Stream.Stream<A, unknown> =>
              scoped(stream, options?.middleware).pipe(
                Stream.interruptWhen(abortEffect(options?.signal)),
                Stream.provideContext(context),
              ),
          ),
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
    Tools extends ReadonlyArray<ExecutableTool> = ReadonlyArray<ExecutableTool>,
    const Choice extends ToolChoice.Input = ToolChoice.Input,
  >(
    input: LLMLoopInput<Model, Tools, Choice> & { readonly schema: S },
    options?: PromiseOptions<StreamOptions>,
  ): AsyncIterable<LoopObjectEvent<OutputType<S>>>
  function loop<
    const Model extends LanguageModel,
    Tools extends ReadonlyArray<ExecutableTool> = ReadonlyArray<ExecutableTool>,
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

  const handle =
    (middleware: FetchMiddleware | undefined) =>
    <Response>(generation: Generation<Response>): GenerationHandle<Response> => ({
      ...generation.snapshot,
      snapshot: generation.snapshot,
      terminal: generation.terminal,
      token: generation.token,
      await: (options) => run(generation.await(options), { middleware, ...options }),
      events: (options) => iterate(generation.events(options), { middleware, ...options }),
      result: (options) => run(generation.result(), { middleware, ...options }),
      refresh: (options) =>
        run(generation.refresh(), { middleware, ...options }).then(handle(options?.middleware ?? middleware)),
      cancel: (options) => run(generation.cancel(), { middleware, ...options }),
    })

  return {
    /** Decoded asset bytes, downloading `url` sources through the executor. */
    bytes: (asset: Media.Asset, options?: AssetRunOptions) => run(asset.bytes(), options),
    base64: (asset: Media.Asset, options?: AssetRunOptions) => run(asset.base64(), options),
    /** Pull a `url` asset into owned bytes before the provider URL expires. */
    materialize: (asset: Media.Asset, options?: AssetRunOptions) => run(asset.materialize(), options),
    /** Read a file into an asset like `Media.file`: sniffed media type, then the extension's. */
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
    /** Write an asset's bytes like `Media.write`: streamed through a temporary file that replaces `path` on success. */
    write: async (asset: Media.Asset, path: string, options?: AssetRunOptions) => {
      const { open, rename, rm } = await import("node:fs/promises")
      const temporary = `${path}.${crypto.randomUUID()}.tmp`
      try {
        const file = await open(temporary, "w")
        try {
          for await (const chunk of iterate(asset.stream(), options)) await file.write(chunk)
        } finally {
          await file.close()
        }
        await rename(temporary, path)
      } catch (cause) {
        await rm(temporary, { force: true })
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
      status: (model: ImageModel, id: string, options?: RunOptions) => run(Image.status(model, id), options),
      /** The finished images; fails while the job is still running. */
      result: (model: ImageModel, id: string, options?: RunOptions) => run(Image.result(model, id), options),
      cancel: (model: ImageModel, id: string, options?: RunOptions) => run(Image.cancel(model, id), options),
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
      /** Submit a generation and return its `{ id }` at once; nothing polls. */
      start: <const Model extends VideoModel>(input: VideoRequestInput<Model> | VideoRequest, options?: RunOptions) =>
        run(Video.start(input), options),
      /** One status read for a job ID. */
      status: (model: VideoModel, id: string, options?: RunOptions) => run(Video.status(model, id), options),
      /** The finished videos; fails while the job is still running. */
      result: (model: VideoModel, id: string, options?: RunOptions) => run(Video.result(model, id), options),
      cancel: (model: VideoModel, id: string, options?: RunOptions) => run(Video.cancel(model, id), options),
    },
    /** Experimental: may change without compatibility guarantees. */
    experimental: {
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
        start: <const Model extends TranscriptionModel>(
          input: TranscriptionRequestInput<Model> | TranscriptionRequest,
          options?: RunOptions,
        ) => run(Transcription.start(input), options).then(handle(options?.middleware)),
        resume: (model: TranscriptionModel, token: unknown, options?: RunOptions) =>
          run(Transcription.resume(model, token), options).then(handle(options?.middleware)),
      },
    },
    dispose: () => runtime.dispose(),
  }
}

export type Client = ReturnType<typeof make>

/** Builds a client with its own `fetch` and `middleware`. `dispose()` it when done. */
export const AI = { make }

const executor = (options: ClientOptions) => {
  const base = options.fetch === undefined ? RequestExecutor.fetchLayer : RequestExecutor.fetchLayerWith(options.fetch)
  return options.middleware === undefined ? base : RequestExecutor.middleware(fromFetch(options.middleware), base)
}

const scoped = <Self extends Effect.Effect<unknown, unknown, unknown> | Stream.Stream<unknown, unknown, unknown>>(
  self: Self,
  middleware: FetchMiddleware | undefined,
) => (middleware === undefined ? self : RequestExecutor.withMiddleware(fromFetch(middleware))(self))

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
    (input: ToolInputType<Input>, context: Partial<ToolExecuteContext> & { signal: AbortSignal }) => Result,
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

/** Default client over `RequestExecutor.fetchLayer`; the runtime builds its layer on first use and holds nothing to dispose. */
export const ai: Omit<Client, "dispose"> = make()

export type { FetchMiddleware } from "./fetch-middleware.js"
export { Media }
export { Api } from "./promise-api.js"
export { Provider } from "./provider.js"
export * from "./public.js"
