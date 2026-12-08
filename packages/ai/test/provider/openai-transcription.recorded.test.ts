import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { Transcription, TranscriptionEvent } from "../../src/transcription.js"
import { OpenAI } from "../../src/providers/openai.js"
import { recordedTests } from "../recorded-test.js"
import { TRANSCRIPT, audio, audioRecording } from "./transcription-recording.js"

const openai = OpenAI.openai({ apiKey: process.env.OPENAI_API_KEY ?? "fixture" })

const recorded = recordedTests({
  prefix: "openai-transcription",
  provider: "openai",
  protocol: "openai-transcription",
  requires: ["OPENAI_API_KEY"],
  options: audioRecording,
})

describe("OpenAI Transcription recorded", () => {
  recorded.effect("transcribes with a language hint", () =>
    Effect.gen(function* () {
      const response = yield* Transcription.generate({
        model: openai.transcription("gpt-transcribe", { api: "openai-transcription" }),
        audio: yield* audio,
        language: "en",
      })

      expect(response.text).toMatch(TRANSCRIPT)
      expect(response.language).toBe("en")
      expect(response.usage).toBeDefined()
    }),
  )

  recorded.effect("streams text deltas", () =>
    Effect.gen(function* () {
      const events = Array.from(
        yield* Stream.runCollect(
          Transcription.stream({
            model: openai.transcription("gpt-4o-mini-transcribe", { api: "openai-transcription" }),
            audio: yield* audio,
          }),
        ),
      )
      const finish = events.at(-1)
      if (finish === undefined || finish.type !== "finish") throw new Error("Expected a finish event")

      const deltas = events.filter((event) => event.type === "text-delta").map((event) => event.text)
      expect(deltas.length).toBeGreaterThan(1)
      expect(deltas.join("")).toBe(finish.text)
      expect(finish.text).toMatch(TRANSCRIPT)
      expect(finish.usage).toMatchObject({
        inputTokens: expect.any(Number),
        outputTokens: expect.any(Number),
        audio: { input: { tokens: expect.any(Number) } },
        native: { openai: { input_token_details: { audio_tokens: expect.any(Number) } } },
      })
    }),
  )

  recorded.effect("diarizes speakers into segments", () =>
    Effect.gen(function* () {
      const response = yield* Transcription.generate({
        model: openai.transcription("gpt-4o-transcribe-diarize", { api: "openai-transcription" }),
        audio: yield* audio,
        diarize: true,
      })

      expect(response.text).toMatch(TRANSCRIPT)
      expect(response.segments).toEqual([
        {
          text: expect.stringMatching(TRANSCRIPT),
          startSeconds: expect.any(Number),
          endSeconds: expect.any(Number),
          speaker: "A",
        },
      ])
      expect(response.durationSeconds).toBeGreaterThan(1)
    }),
  )

  recorded.effect("returns whisper word timestamps", () =>
    Effect.gen(function* () {
      const response = yield* Transcription.generate({
        model: openai.transcription("whisper-1", { api: "openai-transcription" }),
        audio: yield* audio,
        timestamps: "word",
      })

      expect(response.words?.map((word) => word.text.toLowerCase())).toEqual(["hello", "from", "opencode"])
      expect(response.words?.every((word) => word.endSeconds > word.startSeconds)).toBe(true)
      expect(response.language).toBe("english")
      expect(response.usage).toMatchObject({ audio: { input: { seconds: expect.any(Number) } } })
    }),
  )
})
