import type { Stream } from "effect"
import { Media } from "../src/effect.js"
import {
  Transcription,
  type TranscriptionModel,
  type TranscriptionEvent,
  type TranscriptionOptions,
} from "../src/transcription.js"
import { AssemblyAI } from "../src/providers/assemblyai.js"
import { Deepgram } from "../src/providers/deepgram.js"
import { OpenAI } from "../src/providers/openai.js"

type StreamItem<T> = T extends Stream.Stream<infer A, infer _E, infer _R> ? A : never
type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends true> = T

const audio = Media.url("https://example.com/call.mp3")
const deepgram = Deepgram.deepgram({ apiKey: "test" }).transcription("nova-3", { api: "deepgram-transcription" })
const widenTranscription = <Options extends TranscriptionOptions>(
  model: TranscriptionModel<Options>,
): TranscriptionModel => model
void widenTranscription

Transcription.generate({
  model: deepgram,
  audio,
  timestamps: "word",
  native: { keyterm: ["OpenCode"], diarize_model: "future-model", futureOption: true },
})
Transcription.start({
  model: AssemblyAI.assemblyai({ apiKey: "test" }).transcription("universal-3-5-pro", {
    api: "assemblyai-transcription",
  }),
  audio,
})

// @ts-expect-error Known provider options are inferred from the selected model.
Transcription.generate({ model: deepgram, audio, native: { keyterm: "OpenCode" } })
// @ts-expect-error Timestamp granularity is a closed set.
Transcription.generate({ model: deepgram, audio, timestamps: "character" })
// @ts-expect-error Audio is required.
Transcription.request({ model: deepgram })
Transcription.request({
  // @ts-expect-error Speech models cannot be used for transcription requests.
  model: OpenAI.openai({ apiKey: "test" }).speech("gpt-4o-mini-tts", { api: "openai-speech" }),
  audio,
})

const streamed = Transcription.stream({
  model: OpenAI.openai({ apiKey: "test" }).transcription("gpt-transcribe", { api: "openai-transcription" }),
  audio,
})
type StreamEvent = Assert<Equal<StreamItem<typeof streamed>, TranscriptionEvent>>
void (true satisfies StreamEvent)

// Audio takes plain data like every other media input.
Transcription.generate({ model: deepgram, audio: Uint8Array.from([1, 2, 3]) })
Transcription.generate({ model: deepgram, audio: new URL("https://example.com/call.mp3") })
Transcription.generate({ model: deepgram, audio: "data:audio/mpeg;base64,AQID" })
// @ts-expect-error audio is required.
Transcription.generate({ model: deepgram })
