import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai } from "../../src/effect.js"
import { VercelAIGateway } from "../../src/providers/vercel-ai-gateway.js"
import { dimensions } from "../lib/image.js"
import { recordedTests } from "../recorded-test.js"

const model = VercelAIGateway.vercelAIGateway({
  apiKey: process.env.AI_GATEWAY_API_KEY ?? "fixture",
}).model("meta/muse-image-1.0", { api: "openai-images" })

const recorded = recordedTests({
  prefix: "vercel-ai-gateway-images",
  provider: "vercel-ai-gateway",
  protocol: "openai-images",
  requires: ["AI_GATEWAY_API_KEY"],
})

describe("Vercel AI Gateway Images recorded", () => {
  recorded.effect("generates an image", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.generate({
        model,
        prompt: "A simple flat black circle centered on a plain white background.",
        providerOptions: { outputFormat: "webp" },
      })

      expect(response.images).toHaveLength(1)
      expect(response.images[0].mediaType).toBe("image/webp")
      expect(new TextDecoder().decode((yield* response.images[0].bytes()).subarray(8, 12))).toBe("WEBP")
      expect(model.provider).toBe("vercel-ai-gateway")
      expect(response.usage?.providerMetadata).toHaveProperty("vercel-ai-gateway")
      expect(response.providerMetadata).toHaveProperty("vercel-ai-gateway")
    }),
  )

  // Grok ignores `size` behind the Gateway; replay matches the recorded `providerOptions.xai` body.
  recorded.effect(
    "sizes Grok through xAI provider options",
    () =>
      Effect.gen(function* () {
        const response = yield* ai.image.generate({
          model: VercelAIGateway.vercelAIGateway({ apiKey: process.env.AI_GATEWAY_API_KEY ?? "fixture" }).model(
            "spacexai/grok-imagine-image",
            { api: "openai-images" },
          ),
          prompt: "A simple flat black circle centered on a plain white background.",
          aspect: "16:9",
          resolution: "1K",
        })

        expect(dimensions(yield* response.images[0].bytes())).toEqual({ width: 1280, height: 720 })
      }),
    { timeout: 120_000 },
  )
})
