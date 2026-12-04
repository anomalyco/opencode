import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { ai, ImageEvent, Media } from "../../src/effect.js"
import { OpenAI } from "../../src/providers/openai.js"
import { dimensions } from "../lib/image.js"
import { recordedTests } from "../recorded-test.js"

const model = OpenAI.openai({
  apiKey: process.env.OPENAI_API_KEY ?? "fixture",
}).model("gpt-image-1-mini", { api: "openai-images" })

const recorded = recordedTests({
  prefix: "openai-images",
  provider: "openai",
  protocol: "openai-images",
  requires: ["OPENAI_API_KEY"],
})

describe("OpenAI Images recorded", () => {
  recorded.effect("generates an image", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.generate({
        model,
        prompt: "A simple flat black circle centered on a plain white background.",
        aspect: "1:1",
        providerOptions: { outputFormat: "jpeg", quality: "low", outputCompression: 10 },
      })

      expect(response.images).toHaveLength(1)
      expect(response.images[0].mediaType).toBe("image/jpeg")
      expect(response.images[0].info).toEqual({ format: "jpeg", width: 1024, height: 1024 })
      expect((yield* response.images[0].bytes()).length).toBeGreaterThan(0)
      expect(response.providerMetadata).toEqual({
        openai: { outputFormat: "jpeg", size: "1024x1024", quality: "low", background: "opaque" },
      })
    }),
  )

  recorded.effect.with(
    "edits an image",
    {
      options: {
        match: (incoming, recorded) => incoming.method === recorded.method && incoming.url === recorded.url,
      },
    },
    () =>
      Effect.gen(function* () {
        const response = yield* ai.image.generate({
          model,
          prompt: "Keep the simple shape and change it from black to bright green.",
          images: [
            Media.bytes(
              yield* Effect.promise(() => Bun.file("test/fixtures/images/edit-source.jpg").bytes()),
              "image/jpeg",
            ),
          ],
          providerOptions: { size: "1024x1024", outputFormat: "jpeg", quality: "low", outputCompression: 10 },
        })

        expect(response.images[0].mediaType).toBe("image/jpeg")
        expect(dimensions(yield* response.images[0].bytes())).toEqual({ width: 1024, height: 1024 })
      }),
  )

  recorded.effect("streams a partial image before the final image", () =>
    Effect.gen(function* () {
      const events = Array.from(
        yield* ai.image
          .stream({
            model,
            prompt: "A simple flat black circle centered on a plain white background.",
            aspect: "1:1",
            resolution: "1K",
            providerOptions: { outputFormat: "jpeg", quality: "low", outputCompression: 10, partialImages: 1 },
          })
          .pipe(Stream.runCollect),
      )

      expect(events.map((event) => event.type)).toEqual(["image-partial", "image", "finish"])
      const image = events.find((event) => event.type === "image")
      expect(image?.image.mediaType).toBe("image/jpeg")
      expect(image?.image.info).toEqual({ format: "jpeg", width: 1024, height: 1024 })
      expect(dimensions(yield* image!.image.bytes())).toEqual({ width: 1024, height: 1024 })
      const finish = events.find((event) => event.type === "finish")
      expect(finish?.usage).toMatchObject({
        inputTokens: expect.any(Number),
        outputTokens: expect.any(Number),
        image: { output: { tokens: expect.any(Number) } },
      })
      expect(finish?.providerMetadata).toEqual({
        openai: { outputFormat: "jpeg", size: "1024x1024", quality: "low", background: "opaque" },
      })
    }),
  )
})
