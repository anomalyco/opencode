import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai } from "../../src/effect.js"
import { ZAI } from "../../src/providers/zai.js"
import { recordedTests } from "../recorded-test.js"

const model = ZAI.zai({ apiKey: process.env.ZAI_API_KEY ?? "fixture" }).model("cogview-4-250304", { api: "zai-images" })

const recorded = recordedTests({
  prefix: "zai-images",
  provider: "zai",
  protocol: "zai-images",
  requires: ["ZAI_API_KEY"],
})

describe("Z.ai Images recorded", () => {
  recorded.effect("generates an image", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.generate({
        model,
        prompt: "A simple flat red circle centered on a plain white background.",
        aspect: "1:1",
        providerOptions: { quality: "standard", userID: "opencode-image-test" },
      })

      expect(response.images).toHaveLength(1)
      expect(response.images[0].mediaType).toBe("application/octet-stream")
      expect(response.images[0].source.type).toBe("url")
      expect(response.images[0].source.type === "url" && response.images[0].source.url).toStartWith("https://")
      expect(response.providerMetadata?.zai).toBeDefined()
    }),
  )
})
