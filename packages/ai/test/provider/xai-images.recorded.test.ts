import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, Media } from "../../src/effect.js"
import { XAI } from "../../src/providers/xai.js"
import { dimensions } from "../lib/image.js"
import { recordedTests } from "../recorded-test.js"

const model = XAI.xai({
  apiKey: process.env.XAI_API_KEY ?? "fixture",
}).image("grok-imagine-image", { api: "xai-images" })

const recorded = recordedTests({
  prefix: "xai-images",
  provider: "xai",
  protocol: "xai-images",
  requires: ["XAI_API_KEY"],
})

describe("xAI Images recorded", () => {
  recorded.effect("generates an image", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.generate({
        model,
        prompt: "A simple flat black diamond centered on a plain white background.",
        aspect: "1:1",
        resolution: "1K",
      })

      expect(response.images).toHaveLength(1)
      expect(response.images[0].mediaType.startsWith("image/")).toBe(true)
      expect(response.usage).toEqual({ cost: { usd: 0.02, source: "provider" } })
      expect((yield* ai.media.bytes(response.images[0])).length).toBeGreaterThan(0)
    }),
  )

  recorded.effect("edits an image", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.generate({
        model,
        prompt: "Keep the simple shape and change it from black to bright purple.",
        images: [
          Media.bytes(
            yield* Effect.promise(() => Bun.file("test/fixtures/images/edit-source.jpg").bytes()),
            "image/jpeg",
          ),
        ],
        aspect: "1:1",
        resolution: "1K",
      })

      expect(response.images[0].mediaType).toMatch(/^image\/(jpeg|png)$/)
      expect(response.usage).toEqual({ cost: { usd: 0.022, source: "provider" } })
      expect(dimensions(yield* ai.media.bytes(response.images[0]))).toEqual({ width: 1024, height: 1024 })
    }),
  )
})
