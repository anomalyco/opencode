import { Cause, Context, Effect, Exit, Layer, ManagedRuntime, Option, Result, Schema, Stream } from "effect"
import { HttpBody, HttpClientRequest, HttpClientResponse } from "effect/http"
import { AI } from "./ai.js"
import { Decision, type DecisionModel, type DecisionQuestions, type DecisionRequestInput } from "./decision.js"
import { Embedding, type EmbeddingModel, type EmbeddingRequestInput } from "./embedding.js"
import type { AwaitOptions, Event, Generation, Snapshot } from "./generation.js"
import { Image, type ImageModel, type ImageRequest, type ImageRequestInput } from "./image.js"
import { LLM } from "./llm.js"
import { Media } from "./media.js"
import {
  type CheckpointRequest,
  type CompactionRequest,
  type EndpointCompactOptions,
  type StreamOptions,
  type TriggerCompactOptions,
} from "./route/client.js"
import { RequestExecutor, type HttpMiddleware } from "./route/executor.js"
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
} from "./llm.js"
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
 * Promise-first entrypoint for scripts and non-Effect callers. One `ManagedRuntime` hosts the LLM, image, video, speech,
 * transcription, decision and embedding clients over a request executor; every method runs the corresponding Effect API
 * and rethrows `AIError` unchanged. `file` and `write` load `node:fs/promises` on first use, so importing this module does not.
 */
export interface Options {
  /** Executor layer; defaults to `RequestExecutor.fetchLayer`. Inject a recorder or `RequestExecutor.middleware(fn)` here. */
  readonly layer?: Layer.Layer<RequestExecutor.Service>
}

/**
 * Wraps a provider request with standard fetch types: change the `Request`, inspect or replace the `Response`, or answer
 * without calling `next`. Response bodies stream through unread, and `request.signal` aborts when the call does.
 */
export type FetchMiddleware = (request: Request, next: (request: Request) => Promise<Response>) => Promise<Response>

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

/** Options of an Effect API call, with its Effect-typed `http` middleware replaced by `RunOptions.middleware`. */
type PromiseOptions<Options> = Options extends unknown ? Omit<Options, "http"> & RunOptions : never

export type Services = AI.Services

/**
 * Promise view of a `Generation`. Its fields are a snapshot taken when the handle was created; `refresh()` resolves to a
 * new handle rather than updating this one.
 */
export type GenerationHandle<Response> = Snapshot & {
  readonly snapshot: Snapshot
  readonly terminal: boolean
  /** Serializable JSON; pass it back to `resume` from another process. */
  readonly token: unknown
  readonly await: (options?: AwaitOptions & RunOptions) => Promise<Response>
  /** Status observations until the first terminal one, polling like `await`; abort throws `signal.reason`. */
  readonly events: (options?: AwaitOptions & RunOptions) => AsyncIterable<Event>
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

export const make = (options: Options = {}) => {
  const runtime = ManagedRuntime.make(AI.layerWith(options.layer ?? RequestExecutor.fetchLayer))

  /** Run any package Effect (for example `ai.compact(...)` from `@opencode/ai/effect`) inside this runtime. */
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
    return run(LLM.generate(input, { ...options, http: undefined }), options)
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
    return iterate(LLM.stream(input, { ...options, http: undefined }), options)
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
    return iterate(LLM.loop(input, { ...options, http: undefined }), options)
  }

  /** Read `events` from `stream` or `loop` to the end and fold them into the final result. */
  const collect = <Event extends StreamEvent>(events: AsyncIterable<Event>, options?: RunOptions) =>
    run(LLM.collect(Stream.fromAsyncIterable(events, (error) => error)), options)

  function compact(
    request: CheckpointRequest,
    options: PromiseOptions<TriggerCompactOptions>,
  ): Promise<CompactionCheckpointResponse>
  function compact(
    request: CompactionRequest,
    options?: PromiseOptions<EndpointCompactOptions>,
  ): Promise<CompactionResponse>
  // The overloads pair each request type with its mechanism; `LLM.compact` checks the route's capability at runtime.
  function compact(
    request: CheckpointRequest | CompactionRequest,
    options?: PromiseOptions<TriggerCompactOptions | EndpointCompactOptions>,
  ) {
    return options?.mechanism === "trigger"
      ? run(LLM.compact(request as CheckpointRequest, { ...options, http: undefined }), options)
      : run(LLM.compact(request as CompactionRequest, { ...options, http: undefined }), options)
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
    run,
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
    request: LLM.request,
    generate,
    /** Run one model call and return the text of its answer. */
    text: <
      const Model extends LanguageModel,
      Tools extends RequestTools = RequestTools,
      const Choice extends ToolChoice.Input = ToolChoice.Input,
    >(
      input: LLMRequestInput<Model, Tools, Choice>,
      options?: PromiseOptions<StreamOptions>,
    ) => run(LLM.text(input, { ...options, http: undefined }), options),
    /** Run one model call that must answer with `schema`, and return the decoded value. */
    object: <
      const Model extends LanguageModel,
      S extends OutputSchema,
      Tools extends RequestTools = RequestTools,
      const Choice extends ToolChoice.Input = ToolChoice.Input,
    >(
      input: LLMRequestInput<Model, Tools, Choice> & { readonly schema: S },
      options?: PromiseOptions<StreamOptions>,
    ): Promise<OutputType<S>> => run(LLM.object(input, { ...options, http: undefined }), options),
    stream,
    /** Stream model calls, running their tool calls, until the model stops calling tools or `until` is true. */
    loop,
    collect,
    /** Compact a Responses request: a replacement window, or a checkpoint with `mechanism: "trigger"`. */
    compact,
    canCompact: LLM.canCompact,
    image: {
      request: Image.request,
      generate: <const Model extends ImageModel>(
        input: ImageRequestInput<Model> | ImageRequest,
        options?: AwaitOptions & RunOptions,
      ) => run(Image.generate(input, options), options),
      stream: <const Model extends ImageModel>(
        input: ImageRequestInput<Model> | ImageRequest,
        options?: AwaitOptions & RunOptions,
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
          options?: AwaitOptions & RunOptions,
        ) => run(Transcription.generate(input, { poll: options?.poll }), options),
        stream: <const Model extends TranscriptionModel>(
          input: TranscriptionRequestInput<Model> | TranscriptionRequest,
          options?: AwaitOptions & RunOptions,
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

const scoped = <Self extends Effect.Effect<unknown, unknown, unknown> | Stream.Stream<unknown, unknown, unknown>>(
  self: Self,
  middleware: FetchMiddleware | undefined,
) => (middleware === undefined ? self : RequestExecutor.withMiddleware(fromFetch(middleware))(self))

// Hands `middleware` a web `Request` that aborts with the call, and maps each `Request` it forwards and the `Response`
// it returns back to the executor's types. Response bodies are converted as streams, never buffered.
const fromFetch =
  (middleware: FetchMiddleware): HttpMiddleware =>
  (request, handler) =>
    Effect.contextWith((context) => {
      const sent = new WeakMap<Response, HttpClientRequest.HttpClientRequest>()
      return Effect.tryPromise({
        try: async (signal) => {
          const web = Result.getOrThrow(HttpClientRequest.toWebResult(request, { signal, context }))
          const response = await middleware(web, async (forwarded) => {
            const next = await fromWebRequest(forwarded, web.body === forwarded.body ? request.body : undefined)
            const exit = await Effect.runPromiseExitWith(context)(handler(next), {
              signal: AbortSignal.any([signal, forwarded.signal]),
            })
            if (Exit.isFailure(exit)) throw Cause.squash(exit.cause)
            const result = toWebResponse(exit.value, context)
            sent.set(result, next)
            return result
          })
          return HttpClientResponse.fromWeb(sent.get(response) ?? request, response)
        },
        catch: (cause) => (cause instanceof Error ? cause : new Error(String(cause))),
      })
    })

// A forwarded request whose body is still the one it was handed keeps the original body; a replaced body is read into
// bytes so the executor can send it more than once.
const fromWebRequest = async (request: Request, body: HttpBody.HttpBody | undefined) => {
  const converted = HttpClientRequest.fromWeb(request)
  if (body !== undefined) return HttpClientRequest.setBody(converted, body)
  if (converted.body._tag === "Empty") return converted
  return HttpClientRequest.bodyUint8Array(
    converted,
    new Uint8Array(await request.arrayBuffer()),
    request.headers.get("content-type") ?? undefined,
  )
}

// A null-body status can't be given a body, even an empty one.
const NULL_BODY = new Set([204, 205, 304])

const toWebResponse = (response: HttpClientResponse.HttpClientResponse, context: Context.Context<never>) =>
  Option.getOrElse(
    HttpClientResponse.toWeb(response),
    () =>
      new Response(NULL_BODY.has(response.status) ? null : Stream.toReadableStreamWith(response.stream, context), {
        status: response.status,
        headers: response.headers,
      }),
  )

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

export * as AI from "./index.js"
export * from "./public.js"
