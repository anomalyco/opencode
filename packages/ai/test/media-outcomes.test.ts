import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AI, AIError, Media } from "../src/effect.js"
import { collectImageResponse } from "../src/image.js"
import { Google } from "../src/providers/google.js"
import { collectSpeechResponse, Speech } from "../src/speech.js"
import { collectTranscriptionResponse, Transcription } from "../src/transcription.js"
import { it } from "./lib/effect.js"
import { dynamicResponse } from "./lib/http.js"

const google = Google.google({ apiKey: "test", baseURL: "https://google.test/v1beta" })
const speech = google.speech("gemini-2.5-flash-preview-tts", { api: "google-speech" })
const transcription = google.transcription("gemini-3.5-transcribe", { api: "google-transcription" })
const audio = Media.bytes(Uint8Array.from([0x49, 0x44, 0x33, 4, 0, 0]), "audio/mpeg")

const reply = (body: string) =>
  AI.layer.pipe(
    Layer.provideMerge(
      dynamicResponse((input) =>
        Effect.succeed(input.respond(body, { headers: { "content-type": "application/json" } })),
      ),
    ),
  )

const document = (part: Record<string, unknown> | undefined, finishReason?: string) =>
  JSON.stringify({ candidates: [{ content: { parts: part === undefined ? [] : [part] }, finishReason }] })

const spoken = { inlineData: { mimeType: "audio/L16;codec=pcm;rate=24000", data: "AQI=" } }
const heard = { audioTranscription: { text: "Hello" } }

const generate = {
  speech: (body: string) => Speech.generate({ model: speech, text: "Hi" }).pipe(Effect.provide(reply(body))),
  transcription: (body: string) =>
    Transcription.generate({ model: transcription, audio }).pipe(Effect.provide(reply(body))),
}

/** How a call failed: its reason, and the kind and cut-off text callers branch on. */
const outcome = (effect: Effect.Effect<unknown, AIError>) =>
  effect.pipe(
    Effect.flip,
    Effect.map((error) => ({
      reason: error.reason._tag,
      kind: error.details.kind,
      partial: "partial" in error.details ? error.details.partial : undefined,
    })),
  )

const incomplete = { reason: "InvalidProviderOutput", kind: "provider", partial: undefined }

describe("media calls fail on a cut-off or incomplete answer", () => {
  for (const row of [
    { modality: "speech", body: document(spoken), expected: incomplete },
    {
      modality: "speech",
      body: document(spoken, "MAX_TOKENS"),
      expected: { reason: "AnswerCutOff", kind: "output-limit", partial: "" },
    },
    {
      modality: "speech",
      body: document(spoken, "SAFETY"),
      expected: { reason: "ContentPolicy", kind: "content-filter", partial: undefined },
    },
    {
      modality: "speech",
      body: document(undefined, "SAFETY"),
      expected: { reason: "ContentPolicy", kind: "content-filter", partial: undefined },
    },
    { modality: "transcription", body: document(heard), expected: incomplete },
    {
      modality: "transcription",
      body: document(heard, "MAX_TOKENS"),
      expected: { reason: "AnswerCutOff", kind: "output-limit", partial: "Hello" },
    },
    {
      modality: "transcription",
      body: document(heard, "PROHIBITED_CONTENT"),
      expected: { reason: "ContentPolicy", kind: "content-filter", partial: undefined },
    },
    {
      modality: "transcription",
      body: document(undefined, "SAFETY"),
      expected: { reason: "ContentPolicy", kind: "content-filter", partial: undefined },
    },
  ] as const)
    it.effect(`Google ${row.modality} ${row.body}`, () =>
      Effect.gen(function* () {
        expect(yield* outcome(generate[row.modality](row.body))).toEqual(row.expected)
      }),
    )

  // A stream that ends without its finish event is a typed incomplete stream, not a defect.
  for (const [name, collect] of [
    ["image", () => collectImageResponse([])],
    ["speech", () => collectSpeechResponse([])],
    ["transcription", () => collectTranscriptionResponse([])],
  ] as const)
    it.effect(`collecting a ${name} stream without a finish event`, () =>
      Effect.gen(function* () {
        const error = yield* collect().pipe(Effect.flip)
        expect(error.reason).toMatchObject({ _tag: "InvalidProviderOutput", classification: "incomplete-stream" })
        expect(error.isRetryable).toBe(true)
      }),
    )
})
