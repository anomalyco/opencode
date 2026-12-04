import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, Media } from "../../src/effect.js"
import { Alibaba } from "../../src/providers/alibaba.js"
import { recordedTests } from "../recorded-test.js"

const alibaba = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: process.env.ALIBABA_API_KEY ?? "fixture" })

const recorded = recordedTests({
  prefix: "alibaba-images",
  provider: "alibaba",
  protocol: "alibaba-images",
  requires: ["ALIBABA_API_KEY"],
  tags: ["region:ap-southeast-1"],
})

describe("Alibaba Images recorded", () => {
  recorded.effect("generates Qwen-Image images", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.generate({
        model: alibaba.model("qwen-image-2.0", { api: "alibaba-images" }),
        prompt: "A simple flat red circle centered on a plain white background.",
        n: 2,
        aspect: "1:1",
        resolution: "0.5K",
        providerOptions: { seed: 7, promptExtend: false, watermark: false },
      })

      expect(response.images).toHaveLength(2)
      expect(response.images[0].source.type === "url" && response.images[0].source.url).toStartWith("https://")
      expect(response.usage).toEqual({ image: { output: { images: 2 } } })
      expect(response.providerMetadata?.alibaba).toMatchObject({ usage: { image_count: 2, width: 512, height: 512 } })
    }),
  )

  recorded.effect("generates Wan images", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.generate({
        model: alibaba.model("wan2.7-image", { api: "alibaba-images" }),
        prompt: "A simple flat blue square centered on a plain white background.",
        n: 2,
        resolution: "0.75K",
        providerOptions: { thinkingMode: false },
      })

      expect(response.images).toHaveLength(2)
      expect(response.usage).toEqual({ image: { output: { images: 2 } } })
      expect(response.providerMetadata?.alibaba).toMatchObject({ usage: { image_count: 2, size: "768*768" } })
    }),
  )

  recorded.effect(
    "edits an image",
    () =>
      Effect.gen(function* () {
        const response = yield* ai.image.generate({
          model: alibaba.model("qwen-image-2.0", { api: "alibaba-images" }),
          prompt: "Keep the simple shape and change it from black to bright purple.",
          images: [
            Media.bytes(
              yield* Effect.promise(() => Bun.file("test/fixtures/images/edit-source.jpg").bytes()),
              "image/jpeg",
            ),
          ],
          providerOptions: { size: "512*512" },
        })

        expect(response.images).toHaveLength(1)
        expect(response.images[0].source.type).toBe("url")
      }),
    { timeout: 60_000 },
  )
})
