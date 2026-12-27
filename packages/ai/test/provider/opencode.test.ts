import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { AI, ai } from "../../src/effect.js"
import { Anthropic } from "../../src/providers/anthropic.js"
import { OpenAI } from "../../src/providers/openai.js"
import { OpenCode, opencode } from "../../src/providers/opencode.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, observe, type Call } from "../lib/http.js"

const provider = opencode({ apiKey: "opencode-key" })
const text = (model: ReturnType<typeof provider.model>) => ai.generate({ model, prompt: "Say hello." })

describe("OpenCode", () => {
  test("a bundled model gets its models.dev definition unless the caller defines it", () => {
    const bundled = provider.model("claude-opus-5-5")
    expect(bundled.api.name).toBe("messages")
    expect(bundled.limits).toEqual({ context: 1_000_000, output: 128_000 })
    expect(bundled.capabilities?.reasoning?.updates).toBe(true)
    expect(provider.models).toContain("claude-opus-5-5")

    // A definition replaces the bundled one whole, even with only `api` or only one fact in it.
    const named = provider.model("claude-opus-5-5", { api: "messages" })
    expect([named.capabilities, named.limits]).toEqual([{ cache: { explicit: true } }, undefined])
    const defined = provider.model("claude-opus-5-5", { limits: { context: 200_000 } })
    expect([defined.api.name, defined.capabilities, defined.limits]).toEqual([
      "chat-completions",
      undefined,
      { context: 200_000 },
    ])

    const unknown = provider.model("new-model")
    expect([unknown.api.name, unknown.limits]).toEqual(["chat-completions", undefined])
    // Package paths are how hosts with their own catalog build models, so they never read the bundled one.
    expect(Anthropic.model("claude-opus-5-5", { apiKey: "key" }).limits).toBeUndefined()
  })

  test("package path model() resolves identically to opencode(settings).model(id)", () => {
    const settings = { apiKey: "opencode-key", headers: { "x-trace": "1" } }
    for (const id of [
      "claude-opus-5-5",
      "gpt-5",
      "gemini-3.5-flash",
      "mistral-large-4",
      "kimi-k3",
      "new-model",
    ] as const) {
      const fromPath = OpenCode.model(id, settings)
      const fromProvider = opencode(settings).model(id)
      expect(fromPath.api.name).toBe(fromProvider.api.name)
      expect(fromPath.api.baseURL).toBe(fromProvider.api.baseURL)
      expect(fromPath.api.metadataKey).toBe(fromProvider.api.metadataKey)
      expect(fromPath.limits).toEqual(fromProvider.limits)
      expect(fromPath.capabilities).toEqual(fromProvider.capabilities)
      expect(fromPath.options).toEqual(fromProvider.options)
    }
    expect(OpenCode.model("claude-opus-5-5", { apiKey: "opencode-key", custom: true }).options?.native).toEqual({
      custom: true,
    })
  })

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

  it.effect("sends a speech language to Zen, which OpenAI's own speech API rejects", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const layer = AI.layer.pipe(
        Layer.provide(
          dynamicResponse((input) =>
            observe(calls, input).pipe(
              Effect.as(input.respond(Uint8Array.from([1, 2, 3]), { headers: { "content-type": "audio/mpeg" } })),
            ),
          ),
        ),
      )
      yield* ai.speech
        .generate({ model: provider.speech("gpt-4o-mini-tts"), text: "Hola", voice: "coral", language: "es" })
        .pipe(Effect.provide(layer))
      const direct = yield* ai.speech
        .generate({
          model: OpenAI.openai({ apiKey: "key" }).speech("gpt-4o-mini-tts", { api: "openai-speech" }),
          text: "Hola",
          language: "es",
        })
        .pipe(Effect.provide(layer), Effect.flip)

      expect(calls.map((call) => [call.url, JSON.parse(call.body)])).toEqual([
        [
          "https://opencode.ai/inference/openai/v1/audio/speech",
          { model: "gpt-4o-mini-tts", input: "Hola", voice: "coral", language: "es" },
        ],
      ])
      expect(direct.reason).toMatchObject({ _tag: "Unsupported", operation: "media.language" })
    }),
  )
})
