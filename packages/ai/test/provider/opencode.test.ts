import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AI, ai } from "../../src/effect.js"
import { opencode } from "../../src/providers/opencode.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, observe, type Call } from "../lib/http.js"

const provider = opencode({ apiKey: "opencode-key" })
const text = (model: ReturnType<typeof provider.model>) => ai.generate({ model, prompt: "Say hello." })

describe("OpenCode", () => {
  it.effect("sends each API to its endpoint with the auth header it expects", () =>
    Effect.gen(function* () {
      const cases = [
        [text(provider.model("kimi-k3")), "openai/v1/chat/completions", "authorization", "Bearer opencode-key"],
        [
          text(provider.model("claude-opus-4-7", { api: "messages" })),
          "anthropic/v1/messages",
          "x-api-key",
          "opencode-key",
        ],
        [
          text(provider.model("gemini-3.5-flash", { api: "generate-content" })),
          "google/v1beta/models/gemini-3.5-flash:streamGenerateContent?alt=sse",
          "x-goog-api-key",
          "opencode-key",
        ],
        [
          ai.image.generate({
            model: provider.image("grok-imagine-image-2.0", { api: "xai-images" }),
            prompt: "A circle",
          }),
          "xai/v1/images/generations",
          "authorization",
          "Bearer opencode-key",
        ],
        [
          ai.video.start({ model: provider.video("minimax-hailuo-3", { api: "minimax-video" }), prompt: "A circle" }),
          "minimax/v2/video_generation",
          "authorization",
          "Bearer opencode-key",
        ],
        [
          ai.video.start({ model: provider.video("seedance-2.0", { api: "seedance-video" }), prompt: "A circle" }),
          "byteplus/api/v3/contents/generations/tasks",
          "authorization",
          "Bearer opencode-key",
        ],
      ] as const
      for (const [send, path, header, value] of cases) {
        const calls: Array<Call> = []
        yield* (send as Effect.Effect<unknown, unknown, AI>).pipe(
          Effect.provide(
            AI.layer.pipe(
              Layer.provide(
                dynamicResponse((input) => observe(calls, input).pipe(Effect.as(input.respond("{}", { status: 400 })))),
              ),
            ),
          ),
          Effect.exit,
        )
        expect(calls.map((call) => [call.url, call.headers.get(header)])).toEqual([
          [`https://opencode.ai/inference/${path}`, value],
        ])
      }
    }),
  )
})
