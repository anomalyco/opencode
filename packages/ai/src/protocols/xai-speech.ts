import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import { Framing } from "../route/framing.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, type OpenString } from "../schema/index.js"
import { type SpeechEvent, type SpeechRequest } from "../speech.js"
import { SpeechStream } from "./utils/speech-stream.js"

const route = MediaProtocol.identity({ id: "xai-speech", name: "xAI Speech", provider: "xai" })
export const DEFAULT_BASE_URL = "https://api.x.ai/v1"
export const PATH = "/tts"
/** xAI's default sample rate, which its PCM and WAV use unless `native.sampleRate` names another. */
const DEFAULT_SAMPLE_RATE = 24000

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/** `voice` is xAI's `voice_id` (`eve` when absent) and `language` its language (`auto` when absent). */
export type XAISpeechOptions = {
  readonly sampleRate?: 8000 | 16000 | 22050 | 24000 | 44100 | 48000
  /** MP3 only. */
  readonly bitRate?: 32000 | 64000 | 96000 | 128000 | 192000
  readonly text_normalization?: boolean
  readonly optimize_streaming_latency?: 0 | 1 | 2
  /** Phrases to speak as written: respellings or IPA. */
  readonly replace?: Readonly<Record<string, string>>
} & Record<string, unknown>

export type Request = SpeechRequest<Model<"speech", XAISpeechOptions>>

export type XAISpeechCodec = OpenString<"mp3" | "wav" | "pcm" | "mulaw" | "alaw">

// ---------------------------------------------------------------------------
// 3. Response schema
// ---------------------------------------------------------------------------

/** With `with_timestamps`, the audio comes back inside a JSON document with each character's start and end. */
const TimestampedAudio = Schema.Struct({
  audio: Schema.Uint8ArrayFromBase64,
  audio_timestamps: Schema.optional(
    Schema.Struct({
      graph_chars: Schema.Array(Schema.String),
      graph_times: Schema.Array(Schema.Array(Schema.Number)),
    }),
  ),
})

const decodeDocument = route.decodeFrame(TimestampedAudio)

// ---------------------------------------------------------------------------
// 4. Parser state
// ---------------------------------------------------------------------------

type State = SpeechStream.Audio

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

const CODECS = new Set(["mp3", "wav", "pcm", "mulaw", "alaw"])

const codec = Effect.fnUntraced(function* (request: MediaProtocol.Addressed<Request>) {
  const format = request.format ?? "mp3"
  if (!CODECS.has(format))
    return yield* route.unsupported(
      "media.format",
      `${route.name} supports the mp3, wav, pcm, mulaw, and alaw formats, not "${format}"`,
    )
  return format
})

const fromRequest = Effect.fn("XAISpeech.fromRequest")(function* (request: MediaProtocol.Addressed<Request>) {
  const { sampleRate, bitRate, ...native } = request.native ?? {}
  const format = yield* codec(request)
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        text: request.text,
        voice_id: SpeechStream.voiceID(request.voice) ?? "eve",
        language: request.language ?? "auto",
        output_format: {
          codec: format,
          sample_rate: sampleRate ?? DEFAULT_SAMPLE_RATE,
          bit_rate: format === "mp3" ? bitRate : undefined,
        },
        speed: request.speed,
        with_timestamps: request.timestamps === true ? true : undefined,
      },
      native,
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 6. Response parsing
// ---------------------------------------------------------------------------

const onDocument = Effect.fnUntraced(function* (state: State, frame: string) {
  const document = yield* decodeDocument(frame)
  const [next, events] = SpeechStream.delta(state, document.audio)
  const times = document.audio_timestamps
  if (times === undefined) return [next, events] as const
  return [
    next,
    [
      ...events,
      ...SpeechStream.timestamps(
        times.graph_chars,
        times.graph_times.map((time) => time[0] ?? 0),
        times.graph_times.map((time) => time[1] ?? 0),
      ),
    ],
  ] as const
})

const PCM_ENCODINGS: Readonly<Record<string, SpeechStream.PcmEncoding>> = {
  pcm: "pcm_s16le",
  mulaw: "pcm_mulaw",
  alaw: "pcm_alaw",
}

const finish = Effect.fnUntraced(function* (state: State, context: MediaProtocol.ResponseContext<Request>) {
  const format = yield* codec(context.request)
  const rate = context.request.native?.sampleRate ?? DEFAULT_SAMPLE_RATE
  const encoding = PCM_ENCODINGS[format]
  return yield* SpeechStream.finish(
    route,
    state,
    encoding === undefined ? SpeechStream.container(format, rate) : SpeechStream.pcm(encoding, rate),
  )
})

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

export const protocol = MediaProtocol.stream<Request, SpeechEvent, string | Uint8Array, State>(route, {
  unsupported: ["instructions"],
  body: { from: fromRequest },
  frames: (bytes, context) => (context.request.timestamps === true ? Framing.document.frame(bytes) : bytes),
  initial: () => ({ chunks: [] }),
  step: SpeechStream.step(onDocument),
  finish,
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "xai-speech",
  kind: "speech",
  protocol,
  path: PATH,
})

export const XAISpeech = {
  protocol,
  api,
} as const
