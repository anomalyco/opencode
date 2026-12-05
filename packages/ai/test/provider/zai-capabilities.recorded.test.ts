import { expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent, Media, Message } from "../../src/effect.js"
import { ZAI } from "../../src/providers/zai.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"

const apiKey = process.env.ZAI_API_KEY ?? "fixture"
const recorded = recordedTests({ prefix: "zai-chat", provider: "zai", protocol: "zai-chat", requires: ["ZAI_API_KEY"] })

recorded.effect.with(
  "GLM 5.3 rejects disabled thinking",
  { tags: ["thinking", "model-specific", "error"] },
  () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(
          ai.request({
            model: ZAI.zai({ apiKey, thinking: { type: "disabled" } }).model("glm-5.3"),
            prompt: "What is 173 multiplied by 219? Reply with only the final integer.",
            maxTokens: 4096,
          }),
        )
        .pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
      expect(error.reason.http?.status).toBe(400)
      expect(error.message).toContain("always engages in thinking and cannot be disabled")
    }),
  120_000,
)

recorded.effect.with(
  "GLM 5.3 Flash reads image bytes",
  { tags: ["image", "reasoning"] },
  () =>
    Effect.gen(function* () {
      const bytes = yield* Effect.promise(() =>
        Bun.file(new URL("../fixtures/media/restroom.png", import.meta.url)).bytes(),
      )
      const response = yield* generateResponse(
        ai.request({
          model: ZAI.zai({ apiKey, reasoningEffort: "low" }).model("glm-5.3-flash"),
          messages: [
            Message.user([
              { type: "text", text: "Read the three words in this image. Reply with only the words in order." },
              { type: "media", media: Media.bytes(bytes, "image/png") },
            ]),
          ],
          maxTokens: 4096,
        }),
      )
      expect(response.text.toLowerCase()).toContain("jiggling restroom prison")
      expect(response.finish.reason).toBe("stop")
      expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
    }),
  120_000,
)

recorded.effect.with(
  "GLM 5.3 returns a JSON object",
  { tags: ["structured-output"] },
  () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: ZAI.zai({ apiKey, reasoningEffort: "low", responseFormat: { type: "json_object" } }).model("glm-5.3"),
          prompt: 'Return a JSON object with one key "city" set to the capital city of France.',
          maxTokens: 4096,
        }),
      )
      expect(JSON.parse(response.text)).toEqual({ city: "Paris" })
      expect(response.finish.reason).toBe("stop")
    }),
  120_000,
)
