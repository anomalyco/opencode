import { incompleteStreamError } from "./route/executor-service.js"
import { Effect, Schema, Stream } from "effect"
import { ProgressEvent } from "./generation.js"
import { Media } from "./media.js"
import { requestParser } from "./media-model.js"
import { isModel, type Model } from "./model.js"
import {
  AIError,
  NativeMetadata,
  NativeOptions,
  Usage,
  type OpenString,
  type BaseRequest,
  type NativeOptionsOf,
} from "./schema/index.js"
import { AIService } from "./ai-service.js"
import type { RetryOptions } from "./retry.js"

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

export type SpeechOptions = NativeOptions

export const SpeechModelSchema = Schema.declare((value): value is Model<"speech"> => isModel(value, "speech"), {
  expected: "Speech.Model",
})

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/** Provider-native: a name on OpenAI and Gemini, a voice id on ElevenLabs and Cartesia; `{ id }` is an OpenAI custom voice. */
export const SpeechVoice = Schema.Union([Schema.String, Schema.Struct({ id: Schema.String })]).annotate({
  identifier: "Speech.Voice",
})
export type SpeechVoice = Schema.Schema.Type<typeof SpeechVoice>

export type SpeechFormat = OpenString<"mp3" | "wav" | "pcm" | "opus" | "aac" | "flac">

/** Granularity is provider-native: characters on ElevenLabs, words on Cartesia. */
export const SpeechTimestamp = Schema.Struct({
  text: Schema.String,
  startSeconds: Schema.Number,
  endSeconds: Schema.Number,
}).annotate({ identifier: "Speech.Timestamp" })
export type SpeechTimestamp = Schema.Schema.Type<typeof SpeechTimestamp>

const SpeechRequestSchema = Schema.Struct({
  model: SpeechModelSchema,
  text: Schema.String,
  voice: Schema.optional(SpeechVoice),
  format: Schema.optional(Schema.String),
  speed: Schema.optional(Schema.Finite.check(Schema.isGreaterThan(0))),
  language: Schema.optional(Schema.String),
  instructions: Schema.optional(Schema.String),
  timestamps: Schema.optional(Schema.Boolean),
  native: Schema.optional(NativeOptions),
})

/** A normalized speech request, the plain object `Speech.request(...)` returns. */
export type SpeechRequest<M extends Model<"speech"> = Model<"speech">> = Omit<
  typeof SpeechRequestSchema.Type,
  "model" | "native" | "format"
> &
  BaseRequest<M, NativeOptionsOf<M>> & { readonly format?: SpeechFormat }

/** Input accepted by `Speech.request` and the calls; a `SpeechRequest` is also a valid input. */
export type SpeechRequestInput<M extends Model<"speech"> = Model<"speech">> = Omit<SpeechRequest<M>, "native"> & {
  /** Provider options. Keys the API types map to its own fields; any other key is sent as written. */
  readonly native?: NoInfer<NativeOptionsOf<M>>
}

// ---------------------------------------------------------------------------
// Response and events
// ---------------------------------------------------------------------------

export class SpeechResponse extends Schema.Class<SpeechResponse>("Speech.Response")({
  /** The complete audio. Headerless PCM carries `info.encoding`, `info.sampleRate`, and `info.channels`. */
  audio: Media.AssetSchema,
  timestamps: Schema.optional(Schema.Array(SpeechTimestamp)),
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
}) {}

export const SpeechAudioDeltaEvent = Schema.Struct({
  type: Schema.tag("audio-delta"),
  chunk: Schema.Uint8Array,
}).annotate({ identifier: "Speech.Event.AudioDelta" })

export const SpeechTimestampsEvent = Schema.Struct({
  type: Schema.tag("timestamps"),
  items: Schema.Array(SpeechTimestamp),
}).annotate({ identifier: "Speech.Event.Timestamps" })

/** `audio` is every `audio-delta` chunk concatenated, so the route holds the whole clip in memory until `finish`. */
export const SpeechFinishEvent = Schema.Struct({
  type: Schema.tag("finish"),
  audio: Media.AssetSchema,
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "Speech.Event.Finish" })

export const SpeechEvent = Schema.Union([
  ProgressEvent,
  SpeechAudioDeltaEvent,
  SpeechTimestampsEvent,
  SpeechFinishEvent,
]).pipe(Schema.toTaggedUnion("type"))
export type SpeechEvent = Schema.Schema.Type<typeof SpeechEvent>

/** Folds a finished speech stream into its response. */
export const collectSpeechResponse = (events: ReadonlyArray<SpeechEvent>): Effect.Effect<SpeechResponse, AIError> => {
  const finish = events.find((event) => event.type === "finish")
  if (finish === undefined)
    return Effect.fail(incompleteStreamError("The speech stream completed without a finish event"))
  const timestamps = events.filter((event) => event.type === "timestamps").flatMap((event) => event.items)
  return Effect.succeed(
    new SpeechResponse({
      audio: finish.audio,
      timestamps: timestamps.length === 0 ? undefined : timestamps,
      usage: finish.usage,
      native: finish.native,
    }),
  )
}

// ---------------------------------------------------------------------------
// Request-shaped call API
// ---------------------------------------------------------------------------

/** Normalize speech request input into a plain `SpeechRequest`. */
export const request = <const M extends Model<"speech">>(input: SpeechRequestInput<M>): SpeechRequest<M> => ({
  ...input,
})

const parseRequest = requestParser(SpeechRequestSchema)

const requestEffect = (input: SpeechRequestInput) => parseRequest(() => request(input))

export function generate<const M extends Model<"speech">>(
  input: SpeechRequestInput<M>,
  options?: { readonly retry?: boolean | RetryOptions },
): Effect.Effect<SpeechResponse, AIError, AIService>
export function generate(input: SpeechRequestInput, options?: { readonly retry?: boolean | RetryOptions }) {
  return requestEffect(input).pipe(
    Effect.flatMap((request) => AIService.use((ai) => ai.speech.generate(request, options))),
  )
}

export function stream<const M extends Model<"speech">>(
  input: SpeechRequestInput<M>,
  options?: { readonly retry?: boolean | RetryOptions },
): Stream.Stream<SpeechEvent, AIError, AIService>
export function stream(input: SpeechRequestInput, options?: { readonly retry?: boolean | RetryOptions }) {
  return Stream.unwrap(
    requestEffect(input).pipe(
      Effect.flatMap((request) => AIService.useSync((ai) => ai.speech.stream(request, options))),
    ),
  )
}

export const Speech = {
  request,
  generate,
  stream,
} as const
