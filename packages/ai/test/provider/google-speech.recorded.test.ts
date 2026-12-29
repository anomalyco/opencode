import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai } from "../../src/effect.js"
import { Speech } from "../../src/speech.js"
import { Google } from "../../src/providers/google.js"
import { recordedTests } from "../recorded-test.js"
import { TEXT, collectSpeech } from "./speech-recording.js"

const google = Google.google({ apiKey: process.env.GOOGLE_GENERATIVE_AI_API_KEY ?? "fixture" })

const recorded = recordedTests({
  prefix: "google-speech",
  provider: "google",
  protocol: "google-speech",
  requires: ["GOOGLE_GENERATIVE_AI_API_KEY"],
})

describe("Google Speech recorded", () => {
  recorded.effect("generates speech", () =>
    Effect.gen(function* () {
      const response = yield* Speech.generate({
        model: google.speech("gemini-2.5-flash-preview-tts", { api: "google-speech" }),
        text: `Say: ${TEXT}`,
        voice: "Kore",
      })

      expect(response.audio.mediaType).toMatch(/^audio\/l16/i)
      expect(response.audio.info).toMatchObject({ encoding: "pcm_s16le", sampleRate: 24000, channels: 1 })
      expect((yield* ai.media.bytes(response.audio)).length).toBeGreaterThan(0)
      expect(response.usage?.audio?.output?.tokens).toBeGreaterThan(0)
    }),
  )

  // Only Gemini 3.1 TTS and later support `streamGenerateContent`.
  recorded.effect("streams speech", () =>
    Effect.gen(function* () {
      const { finish } = yield* collectSpeech(
        Speech.stream({
          model: google.speech("gemini-3.1-flash-tts-preview", { api: "google-speech" }),
          text: `Say: ${TEXT}`,
          voice: "Kore",
        }),
      )

      expect(finish.audio.mediaType).toMatch(/^audio\/l16/i)
      expect(finish.audio.info).toMatchObject({ encoding: "pcm_s16le", sampleRate: 24000, channels: 1 })
      expect(finish.usage?.audio?.output?.tokens).toBeGreaterThan(0)
    }),
  )
})
