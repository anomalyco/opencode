import { describe, expect } from "bun:test"
import { Effect, Layer, Stream } from "effect"
import { HttpClientRequest } from "effect/http"
import { AI, ai } from "../../src/effect.js"
import { XAI } from "../../src/providers/xai.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"

const model = XAI.xai({ apiKey: "test", baseURL: "https://api.xai.test/v1" }).speech("grok-tts", { api: "xai-speech" })

describe("xAI Speech", () => {
  it.effect("speaks through /tts with xAI's voice, language and codec, and reads the audio's bytes", () =>
    Effect.gen(function* () {
      const response = yield* ai.speech.generate({
        model,
        text: "So I walked in and [pause] there it was.",
        voice: "rex",
        format: "wav",
        speed: 1.2,
        native: { text_normalization: true, future_option: 1 },
      })

      expect(response.audio.mediaType).toBe("audio/wav")
      expect(response.audio.info).toMatchObject({ format: "wav", sampleRate: 24000 })
      expect(yield* ai.media.bytes(response.audio)).toEqual(Uint8Array.from([82, 73, 70, 70]))
    }).pipe(
      Effect.provide(
        AI.layer.pipe(
          Layer.provideMerge(
            dynamicResponse((input) =>
              Effect.gen(function* () {
                const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                expect(request.url).toBe("https://api.xai.test/v1/tts")
                expect(request.headers.get("authorization")).toBe("Bearer test")
                expect(JSON.parse(input.text)).toEqual({
                  text: "So I walked in and [pause] there it was.",
                  voice_id: "rex",
                  language: "auto",
                  output_format: { codec: "wav", sample_rate: 24000 },
                  speed: 1.2,
                  text_normalization: true,
                  future_option: 1,
                })
                return input.respond(Uint8Array.from([82, 73, 70, 70]), { headers: { "content-type": "audio/wav" } })
              }),
            ),
          ),
        ),
      ),
    ),
  )

  it.effect("streams headerless PCM chunk by chunk, defaulting the voice to eve", () =>
    Effect.gen(function* () {
      const events = Array.from(
        yield* Stream.runCollect(ai.speech.stream({ model, text: "Hello", format: "pcm", language: "en" })),
      )
      const finish = events.at(-1)

      expect(events.filter((event) => event.type === "audio-delta").length).toBeGreaterThan(0)
      expect(finish?.type === "finish" ? finish.audio.info : undefined).toMatchObject({
        encoding: "pcm_s16le",
        sampleRate: 24000,
        channels: 1,
      })
    }).pipe(
      Effect.provide(
        AI.layer.pipe(
          Layer.provideMerge(
            dynamicResponse((input) =>
              Effect.sync(() => {
                expect(JSON.parse(input.text)).toMatchObject({
                  voice_id: "eve",
                  language: "en",
                  output_format: { codec: "pcm", sample_rate: 24000 },
                })
                return input.respond(Uint8Array.from([0, 1, 2, 3]), { headers: { "content-type": "audio/pcm" } })
              }),
            ),
          ),
        ),
      ),
    ),
  )

  it.effect("reads character timestamps from xAI's JSON document", () =>
    Effect.gen(function* () {
      const response = yield* ai.speech.generate({ model, text: "Hi", timestamps: true })

      expect(yield* ai.media.bytes(response.audio)).toEqual(Uint8Array.from([1, 2, 3]))
      expect(response.timestamps).toEqual([
        { text: "H", startSeconds: 0, endSeconds: 0.1 },
        { text: "i", startSeconds: 0.1, endSeconds: 0.2 },
      ])
    }).pipe(
      Effect.provide(
        AI.layer.pipe(
          Layer.provideMerge(
            dynamicResponse((input) =>
              Effect.sync(() => {
                expect(JSON.parse(input.text)).toMatchObject({ with_timestamps: true })
                return input.respond(
                  JSON.stringify({
                    audio: "AQID",
                    content_type: "audio/mpeg",
                    duration: 0.2,
                    audio_timestamps: {
                      graph_chars: ["H", "i"],
                      graph_times: [
                        [0, 0.1],
                        [0.1, 0.2],
                      ],
                    },
                  }),
                  { headers: { "content-type": "application/json" } },
                )
              }),
            ),
          ),
        ),
      ),
    ),
  )
})
