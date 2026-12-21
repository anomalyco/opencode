import { Effect, Option, Schema, SchemaGetter, Stream } from "effect"
import { Api } from "../api.js"
import { classifyProviderFailure } from "../provider-error.js"
import { Framing } from "../route/framing.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { AIError, mergeJsonRecords, Usage } from "../schema/index.js"
import {
  TranscriptionFinishEvent,
  type TranscriptionModel,
  TranscriptionSegmentEvent,
  TranscriptionTextDeltaEvent,
  type TranscriptionEvent,
  type TranscriptionRequest,
  type TranscriptionSegment,
} from "../transcription.js"
import { mediaTypeExtension } from "../utils/media-type.js"
import { ProviderShared } from "./shared.js"
import { MediaInput } from "./utils/media-input.js"

const route = MediaProtocol.identity({ id: "openai-transcription", name: "OpenAI Transcription", provider: "openai" })
export const DEFAULT_BASE_URL = "https://api.openai.com/v1"
export const PATH = "/audio/transcriptions"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

export type OpenAITranscriptionOptions = {
  readonly chunking_strategy?:
    | "auto"
    | {
        readonly type: "server_vad"
        readonly prefix_padding_ms?: number
        readonly silence_duration_ms?: number
        readonly threshold?: number
      }
  readonly include?: ReadonlyArray<"logprobs">
  readonly keywords?: ReadonlyArray<string>
  readonly known_speaker_names?: ReadonlyArray<string>
  readonly known_speaker_references?: ReadonlyArray<string>
  readonly temperature?: number
} & Record<string, unknown>

export type Request = TranscriptionRequest<TranscriptionModel<OpenAITranscriptionOptions>>

// ---------------------------------------------------------------------------
// 3. Streaming event schema
// ---------------------------------------------------------------------------

const Segment = Schema.Struct({
  text: Schema.String,
  start: Schema.Number,
  end: Schema.Number,
  speaker: Schema.optional(Schema.String),
})

const NativeUsage = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("tokens"),
    input_tokens: Schema.optional(Schema.Number),
    output_tokens: Schema.optional(Schema.Number),
    total_tokens: Schema.optional(Schema.Number),
    input_token_details: Schema.optional(
      Schema.Struct({ audio_tokens: Schema.optional(Schema.Number), text_tokens: Schema.optional(Schema.Number) }),
    ),
  }),
  Schema.Struct({ type: Schema.Literal("duration"), seconds: Schema.Number }),
])

const transcriptFields = {
  text: Schema.String,
  language: Schema.optional(Schema.String),
  languages: Schema.optional(Schema.Array(Schema.Struct({ code: Schema.String }))),
  duration: Schema.optional(Schema.Number),
  segments: Schema.optional(Schema.Array(Segment)),
  words: Schema.optional(
    Schema.Array(Schema.Struct({ word: Schema.String, start: Schema.Number, end: Schema.Number })),
  ),
  // OpenAI-compatible hosts send their own usage shapes (OpenRouter: `{ seconds, cost }`); `usage` ignores them.
  usage: Schema.optional(Schema.Unknown),
}

const EVENT_TYPES = new Set(["transcript.text.delta", "transcript.text.segment", "transcript.text.done", "error"])
/** OpenAI may add stream event types; frames outside `EVENT_TYPES` are ignored, while a malformed known type still fails decoding. */
const UnknownEvent = Schema.Struct({
  type: Schema.String.check(Schema.makeFilter((type) => !EVENT_TYPES.has(type))),
}).pipe(
  Schema.decodeTo(Schema.Struct({ type: Schema.Literal("unknown"), rawType: Schema.String }), {
    decode: SchemaGetter.transform((event) => ({ type: "unknown" as const, rawType: event.type })),
    encode: SchemaGetter.forbidden(() => "Unknown OpenAI Transcription stream events are decode-only"),
  }),
)
const Event = Schema.Union([
  Schema.Struct({ type: Schema.Literal("transcript.text.delta"), delta: Schema.String }),
  Schema.Struct({ type: Schema.Literal("transcript.text.segment"), ...Segment.fields }),
  Schema.Struct({ type: Schema.Literal("transcript.text.done"), ...transcriptFields }),
  Schema.Struct({
    type: Schema.Literal("error"),
    message: Schema.optional(Schema.String),
    error: Schema.optional(Schema.Struct({ message: Schema.optional(Schema.String) })),
  }),
  UnknownEvent,
])
const Transcript = Schema.Struct(transcriptFields)
type Transcript = Schema.Schema.Type<typeof Transcript>

const decodeEvent = route.decodeFrame(Event)
const decodeTranscript = route.decodeFrame(Transcript)

type Frame = string | { readonly document: string }

// ---------------------------------------------------------------------------
// 4. Parser state
// ---------------------------------------------------------------------------

interface State {
  readonly segments: Array<TranscriptionSegment>
  readonly transcript?: Transcript
}

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

interface Capabilities {
  readonly stream: boolean
  readonly timestamps: ReadonlyArray<"segment" | "word">
  readonly diarize: boolean
  readonly languageField: "language" | "languages"
}

const TRANSCRIBE: Capabilities = { stream: true, timestamps: [], diarize: false, languageField: "language" }

const capabilities = (model: string): Capabilities => {
  if (model.startsWith("whisper")) return { ...TRANSCRIBE, stream: false, timestamps: ["segment", "word"] }
  // OpenCode's jeff-asr answers verbose_json with word and segment times.
  if (model === "jeff-asr") return { ...TRANSCRIBE, timestamps: ["segment", "word"] }
  if (model.includes("diarize")) return { ...TRANSCRIBE, timestamps: ["segment"], diarize: true }
  // `gpt-transcribe` replaces `language` with `languages[]` and rejects both together.
  if (model.startsWith("gpt-transcribe")) return { ...TRANSCRIBE, languageField: "languages" }
  return TRANSCRIBE
}

/** whisper-1 ignores `stream`, so its `stream` mode sends a plain request and emits only `finish`. */
const streamsEvents = (request: MediaProtocol.Addressed<Request>) =>
  request.mode === "stream" && capabilities(request.model.id).stream

const validate = (request: MediaProtocol.Addressed<Request>, model: Capabilities) => {
  const id = request.model.id
  if (request.diarize === true && !model.diarize)
    return Effect.fail(route.unsupported("media.diarize", `${id} does not diarize; use gpt-4o-transcribe-diarize`))
  if (request.prompt !== undefined && model.diarize)
    return Effect.fail(route.unsupported("media.prompt", `${id} does not accept a prompt`))
  if (
    request.timestamps === undefined ||
    request.timestamps === "none" ||
    model.timestamps.includes(request.timestamps)
  )
    return Effect.void
  return Effect.fail(route.unsupported("media.timestamps", `${id} does not return ${request.timestamps} timestamps`))
}

const RESERVED_FORM_FIELDS = new Set([
  "file",
  "model",
  "prompt",
  "language",
  "response_format",
  "timestamp_granularities",
  "stream",
])

const fromRequest = Effect.fn("OpenAITranscription.fromRequest")(function* (request: MediaProtocol.Addressed<Request>) {
  const model = capabilities(request.model.id)
  yield* validate(request, model)
  // The API detects the audio format from the upload's filename extension.
  const extension = mediaTypeExtension(request.audio.mediaType)
  if (extension === undefined)
    return yield* ProviderShared.invalidRequest(
      `${route.name} cannot name a ${request.audio.mediaType} upload; send mp3, mp4, m4a, wav, webm, ogg, or flac audio`,
    )
  const audio = yield* MediaInput.inlineBytes(route.id, request.audio)
  const responseFormat = model.diarize
    ? "diarized_json"
    : request.timestamps === undefined || request.timestamps === "none"
      ? undefined
      : "verbose_json"
  const form = new FormData()
  form.append("file", MediaInput.blob(audio, request.audio.mediaType), `audio.${extension}`)
  MediaInput.appendFields(
    form,
    {
      model: request.model.id,
      language: model.languageField === "language" ? request.language : undefined,
      languages: model.languageField === "languages" && request.language !== undefined ? [request.language] : undefined,
      prompt: request.prompt,
      response_format: responseFormat,
      timestamp_granularities: responseFormat === "verbose_json" ? [request.timestamps] : undefined,
      // Diarizing audio longer than 30 seconds requires a chunking strategy.
      chunking_strategy: model.diarize ? "auto" : undefined,
      stream: streamsEvents(request) ? true : undefined,
    },
    {
      overlay: mergeJsonRecords(request.native, request.http?.body),
      reserved: RESERVED_FORM_FIELDS,
      repeatArrays: "key[]",
    },
  )
  return MediaProtocol.multipart(form)
})

// ---------------------------------------------------------------------------
// 6. Stream parsing
// ---------------------------------------------------------------------------

const segment = (value: Schema.Schema.Type<typeof Segment>): TranscriptionSegment => ({
  text: value.text.trim(),
  startSeconds: value.start,
  endSeconds: value.end,
  speaker: value.speaker,
})

const onEvent = Effect.fnUntraced(function* (state: State, frame: string) {
  const event = yield* decodeEvent(frame)
  if (event.type === "unknown") return [state, []] as const
  if (event.type === "error")
    return yield* new AIError({
      reason: classifyProviderFailure({
        message: `${route.name} stream failed: ${event.message ?? event.error?.message ?? "unknown error"}`,
        rawBody: frame,
      }),
    })
  if (event.type === "transcript.text.done") return [{ ...state, transcript: event }, []] as const
  if (event.type === "transcript.text.delta")
    return [state, event.delta.length === 0 ? [] : [TranscriptionTextDeltaEvent.make({ text: event.delta })]] as const
  const next = segment(event)
  state.segments.push(next)
  return [state, [TranscriptionSegmentEvent.make({ segment: next })]] as const
})

const step = (state: State, frame: Frame) =>
  typeof frame === "string"
    ? onEvent(state, frame)
    : decodeTranscript(frame.document).pipe(Effect.map((transcript) => [{ ...state, transcript }, []] as const))

const decodeUsage = Schema.decodeUnknownOption(NativeUsage)

const usage = (raw: Transcript["usage"]) => {
  const value = Option.getOrUndefined(decodeUsage(raw))
  if (value === undefined) return undefined
  if (value.type === "duration")
    return new Usage({ audio: { input: { seconds: value.seconds } }, native: { openai: value } })
  return new Usage({
    inputTokens: value.input_tokens,
    outputTokens: value.output_tokens,
    totalTokens: value.total_tokens,
    audio: ProviderShared.tokenFlow(value.input_token_details?.audio_tokens, undefined),
    native: { openai: value },
  })
}

const finish = (state: State) => {
  const transcript = state.transcript
  if (transcript === undefined) return Effect.fail(route.incomplete())
  const segments = transcript.segments?.map(segment) ?? state.segments
  return Effect.succeed([
    TranscriptionFinishEvent.make({
      text: transcript.text,
      segments: segments.length === 0 ? undefined : segments,
      words: transcript.words?.map((word) => ({ text: word.word, startSeconds: word.start, endSeconds: word.end })),
      language: (transcript.language ?? transcript.languages?.[0]?.code)?.toLowerCase(),
      durationSeconds: transcript.duration,
      usage: usage(transcript.usage),
    }),
  ])
}

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

export const protocol = MediaProtocol.stream<Request, TranscriptionEvent, Frame, State>(route, {
  unsupported: ["speakers"],
  body: { from: fromRequest },
  frames: (bytes, context) =>
    streamsEvents(context.request)
      ? Framing.sse.frame(bytes)
      : Framing.document.frame(bytes).pipe(Stream.map((document) => ({ document }))),
  initial: () => ({ segments: [] }),
  step,
  finish,
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "openai-transcription",
  kind: "transcription",
  protocol,
  path: PATH,
})

export const OpenAITranscription = {
  protocol,
  api,
} as const
