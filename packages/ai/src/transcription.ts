import { Effect, Schema, Stream } from "effect"
import { ProgressEvent, type AwaitOptions, type Job, type JobOptions, type Status } from "./generation.js"
import { Media } from "./media.js"
import { requestParser } from "./media-model.js"
import { isModel, type Model } from "./model.js"
import {
  AIError,
  InvalidProviderOutputError,
  NativeMetadata,
  NativeOptions,
  Usage,
  type BaseRequest,
} from "./schema/index.js"
import { AIService } from "./ai-service.js"

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

export type TranscriptionOptions = NativeOptions

/** A model on a transcription API: the plain `Model` record of kind `transcription`. */
export type TranscriptionModel<Options extends TranscriptionOptions = TranscriptionOptions> = Model<
  "transcription",
  Options
>

export const TranscriptionModelSchema = Schema.declare(
  (value): value is TranscriptionModel => isModel(value, "transcription"),
  {
    expected: "Transcription.Model",
  },
)

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

export const TranscriptionTimestamps = Schema.Literals(["none", "segment", "word"])
export type TranscriptionTimestamps = Schema.Schema.Type<typeof TranscriptionTimestamps>

const TranscriptionRequestSchema = Schema.Struct({
  model: TranscriptionModelSchema,
  audio: Media.AssetSchema,
  language: Schema.optional(Schema.String),
  prompt: Schema.optional(Schema.String),
  /** Routes that cannot produce the requested granularity fail typed; routes may return more than asked. */
  timestamps: Schema.optional(TranscriptionTimestamps),
  diarize: Schema.optional(Schema.Boolean),
  speakers: Schema.optional(Schema.Int),
  native: Schema.optional(NativeOptions),
})

/** A normalized transcription request, the plain object `Transcription.request(...)` returns. */
export type TranscriptionRequest<Model extends TranscriptionModel = TranscriptionModel> = Omit<
  typeof TranscriptionRequestSchema.Type,
  "model" | "native"
> &
  BaseRequest<Model, TranscriptionModelOptions<Model>>

export type TranscriptionModelOptions<Model> = Model extends TranscriptionModel<infer Options> ? Options : never

/** Input accepted by `Transcription.request` and the calls; a `TranscriptionRequest` is also a valid input. */
export type TranscriptionRequestInput<Model extends TranscriptionModel = TranscriptionModel> = Omit<
  TranscriptionRequest<Model>,
  "audio" | "native"
> & {
  /** An asset or plain data with a detectable type: bytes, an `ArrayBuffer`, a `URL`, or a data, http(s) or base64 string. */
  readonly audio: Media.Input
  readonly native?: NoInfer<TranscriptionModelOptions<Model>>
}

// ---------------------------------------------------------------------------
// Job, status, response and events
// ---------------------------------------------------------------------------

/** A submitted transcription on a queued route. Store `id` with the model to read the job later, from any process. */
export type TranscriptionJob = Job

export type TranscriptionStatus = Status

/** Speaker labels are provider-native (`A`, `0`, `spk:0`, `speaker_0`, or a known speaker name). */
export const TranscriptionSegment = Schema.Struct({
  text: Schema.String,
  startSeconds: Schema.Number,
  endSeconds: Schema.Number,
  speaker: Schema.optional(Schema.String),
}).annotate({ identifier: "Transcription.Segment" })
export type TranscriptionSegment = Schema.Schema.Type<typeof TranscriptionSegment>

export const TranscriptionWord = Schema.Struct({
  text: Schema.String,
  startSeconds: Schema.Number,
  endSeconds: Schema.Number,
  speaker: Schema.optional(Schema.String),
  confidence: Schema.optional(Schema.Number),
}).annotate({ identifier: "Transcription.Word" })
export type TranscriptionWord = Schema.Schema.Type<typeof TranscriptionWord>

const transcriptFields = {
  text: Schema.String,
  segments: Schema.optional(Schema.Array(TranscriptionSegment)),
  words: Schema.optional(Schema.Array(TranscriptionWord)),
  /** Provider-native language as detected or echoed (`en`, `english`, `en_us`), lowercased but not normalized. */
  language: Schema.optional(Schema.String),
  durationSeconds: Schema.optional(Schema.Number),
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
}

export class TranscriptionResponse extends Schema.Class<TranscriptionResponse>("Transcription.Response")(
  transcriptFields,
) {}

export const TranscriptionTextDeltaEvent = Schema.Struct({
  type: Schema.tag("text-delta"),
  /** Transcript text since the previous delta, like text streaming's `TextDelta`. */
  text: Schema.String,
}).annotate({ identifier: "Transcription.Event.TextDelta" })

export const TranscriptionSegmentEvent = Schema.Struct({
  type: Schema.tag("segment"),
  segment: TranscriptionSegment,
}).annotate({ identifier: "Transcription.Event.Segment" })

export const TranscriptionFinishEvent = Schema.Struct({
  type: Schema.tag("finish"),
  ...transcriptFields,
}).annotate({ identifier: "Transcription.Event.Finish" })

export const TranscriptionEvent = Schema.Union([
  ProgressEvent,
  TranscriptionTextDeltaEvent,
  TranscriptionSegmentEvent,
  TranscriptionFinishEvent,
]).pipe(Schema.toTaggedUnion("type"))
export type TranscriptionEvent = Schema.Schema.Type<typeof TranscriptionEvent>

/** Folds a finished transcription stream into its response. */
export const collectTranscriptionResponse = (
  events: ReadonlyArray<TranscriptionEvent>,
): Effect.Effect<TranscriptionResponse, AIError> => {
  const finish = events.find((event) => event.type === "finish")
  if (finish === undefined)
    return Effect.fail(
      new AIError({
        reason: new InvalidProviderOutputError({
          message: "The transcription stream completed without a finish event",
          classification: "incomplete-stream",
        }),
      }),
    )
  const { type: _type, ...transcript } = finish
  return Effect.succeed(new TranscriptionResponse(transcript))
}

// ---------------------------------------------------------------------------
// Request-shaped call API
// ---------------------------------------------------------------------------

/** Normalize transcription request input into a plain `TranscriptionRequest`. */
export const request = <const Model extends TranscriptionModel>(
  input: TranscriptionRequestInput<Model>,
): TranscriptionRequest<Model> => ({
  ...input,
  audio: Media.make(input.audio),
})

const parseRequest = requestParser(TranscriptionRequestSchema)

const requestEffect = (input: TranscriptionRequestInput) => parseRequest(() => request(input))

export function generate<const Model extends TranscriptionModel>(
  input: TranscriptionRequestInput<Model>,
  options?: AwaitOptions,
): Effect.Effect<TranscriptionResponse, AIError, AIService>
export function generate(input: TranscriptionRequestInput, options?: AwaitOptions) {
  return requestEffect(input).pipe(
    Effect.flatMap((request) => AIService.use((ai) => ai.transcription.generate(request, options))),
  )
}

export function stream<const Model extends TranscriptionModel>(
  input: TranscriptionRequestInput<Model>,
  options?: AwaitOptions,
): Stream.Stream<TranscriptionEvent, AIError, AIService>
export function stream(input: TranscriptionRequestInput, options?: AwaitOptions) {
  return Stream.unwrap(
    requestEffect(input).pipe(
      Effect.flatMap((request) => AIService.useSync((ai) => ai.transcription.stream(request, options))),
    ),
  )
}

/** Submit a transcription and return at once; nothing polls. Inline and stream routes fail with `UnsupportedOperation`. */
export function start<const Model extends TranscriptionModel>(
  input: TranscriptionRequestInput<Model>,
): Effect.Effect<TranscriptionJob, AIError, AIService>
export function start(input: TranscriptionRequestInput) {
  return requestEffect(input).pipe(Effect.flatMap((request) => AIService.use((ai) => ai.transcription.start(request))))
}

/** One status read for a job ID. */
export const status = (
  model: TranscriptionModel,
  id: string,
  options?: JobOptions,
): Effect.Effect<TranscriptionStatus, AIError, AIService> =>
  AIService.use((ai) => ai.transcription.status(model, id, options))

/** The finished result; fails while the job is still running, or with the provider's reason when it failed. */
export const result = (
  model: TranscriptionModel,
  id: string,
  options?: JobOptions,
): Effect.Effect<TranscriptionResponse, AIError, AIService> =>
  AIService.use((ai) => ai.transcription.result(model, id, options))

/** Ask the provider to stop the job; fails with `UnsupportedOperation` when the provider has no cancel call. */
export const cancel = (
  model: TranscriptionModel,
  id: string,
  options?: JobOptions,
): Effect.Effect<void, AIError, AIService> => AIService.use((ai) => ai.transcription.cancel(model, id, options))

export const Transcription = {
  request,
  generate,
  stream,
  start,
  status,
  result,
  cancel,
} as const
