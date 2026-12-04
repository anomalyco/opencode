import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AI, ai, Media } from "../../src/effect.js"
import { opencode } from "../../src/providers/opencode.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, observe, type Call } from "../lib/http.js"

const provider = opencode({ apiKey: "opencode-key" })

// Every request is answered with a 400, so each case only checks what the model sent.
const sent = (send: (layer: Layer.Layer<AI>) => Effect.Effect<unknown, unknown>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* send(
      AI.layer.pipe(
        Layer.provide(
          dynamicResponse((input) => observe(calls, input).pipe(Effect.as(input.respond("{}", { status: 400 })))),
        ),
      ),
    ).pipe(Effect.exit)
    expect(calls).toHaveLength(1)
    return calls[0]!
  })

const text = (model: ReturnType<typeof provider.model>) => (layer: Layer.Layer<AI>) =>
  ai.generate({ model, prompt: "Say hello." }).pipe(Effect.provide(layer))

const bearer = ["authorization", "Bearer opencode-key"] as const

describe("OpenCode", () => {
  const language = [
    {
      api: "chat-completions",
      model: provider.model("kimi-k3"),
      url: "https://opencode.ai/inference/openai/v1/chat/completions",
      auth: bearer,
      metadataKey: "opencode",
    },
    {
      api: "messages",
      model: provider.model("claude-opus-4-7", { api: "messages" }),
      url: "https://opencode.ai/inference/anthropic/v1/messages",
      auth: ["x-api-key", "opencode-key"],
      headers: { "anthropic-version": "2023-06-01" },
      metadataKey: "anthropic",
    },
    {
      api: "responses",
      model: provider.model("gpt-5.5", { api: "responses" }),
      url: "https://opencode.ai/inference/openai/v1/responses",
      auth: bearer,
      body: { store: false, include: ["reasoning.encrypted_content"] },
      metadataKey: "openai",
    },
    {
      api: "generate-content",
      model: provider.model("gemini-3.5-flash", { api: "generate-content" }),
      url: "https://opencode.ai/inference/google/v1beta/models/gemini-3.5-flash:streamGenerateContent?alt=sse",
      auth: ["x-goog-api-key", "opencode-key"],
      metadataKey: "google",
    },
    {
      api: "interactions",
      model: provider.model("gemini-3.5-flash", { api: "interactions" }),
      url: "https://opencode.ai/inference/google/v1beta/interactions",
      auth: ["x-goog-api-key", "opencode-key"],
      metadataKey: "google",
    },
    {
      api: "mistral-chat",
      model: provider.model("mistral-large-4", { api: "mistral-chat" }),
      url: "https://opencode.ai/inference/openai/v1/chat/completions",
      auth: bearer,
      metadataKey: "mistral",
    },
  ] as const

  for (const entry of language) {
    it.effect(`sends ${entry.api} to its OpenCode endpoint`, () =>
      Effect.gen(function* () {
        expect(entry.model).toMatchObject({ provider: "opencode", api: { name: entry.api } })
        expect(entry.model.api.metadataKey).toBe(entry.metadataKey)
        const call = yield* sent(text(entry.model))
        expect(call.url).toBe(entry.url)
        expect(call.headers.get(entry.auth[0])).toBe(entry.auth[1])
        expect(Object.fromEntries(call.headers)).toMatchObject("headers" in entry ? entry.headers : {})
        expect(JSON.parse(call.body)).toMatchObject({ ...("body" in entry ? entry.body : {}) })
      }),
    )
  }

  const image = (model: ReturnType<typeof provider.image>) => (layer: Layer.Layer<AI>) =>
    ai.image.generate({ model, prompt: "A red circle" }).pipe(Effect.provide(layer))
  const video = (model: ReturnType<typeof provider.video>) => (layer: Layer.Layer<AI>) =>
    ai.video.start({ model, prompt: "A red circle" }).pipe(Effect.provide(layer))

  const media = [
    {
      api: "openai-images",
      send: image(provider.image("gpt-image-2", { api: "openai-images" })),
      url: "https://opencode.ai/inference/openai/v1/images/generations",
      auth: bearer,
    },
    {
      api: "google-images",
      send: image(provider.image("gemini-nano-banana-2.1", { api: "google-images" })),
      url: "https://opencode.ai/inference/google/v1beta/models/gemini-nano-banana-2.1:generateContent",
      auth: ["x-goog-api-key", "opencode-key"],
    },
    {
      api: "xai-images",
      send: image(provider.image("grok-imagine-image-2.0", { api: "xai-images" })),
      url: "https://opencode.ai/inference/xai/v1/images/generations",
      auth: bearer,
    },
    {
      api: "google-interactions-video",
      send: video(provider.video("gemini-omni-1.2-flash", { api: "google-interactions-video" })),
      url: "https://opencode.ai/inference/google/v1beta/interactions",
      auth: ["x-goog-api-key", "opencode-key"],
    },
    {
      api: "xai-video",
      send: video(provider.video("grok-imagine-video-1.5", { api: "xai-video" })),
      url: "https://opencode.ai/inference/xai/v1/videos/generations",
      auth: bearer,
    },
    {
      api: "openai-transcription",
      send: (layer: Layer.Layer<AI>) =>
        ai.transcription
          .generate({
            model: provider.transcription("gpt-transcribe"),
            audio: Media.bytes(new Uint8Array([1, 2, 3]), "audio/wav"),
          })
          .pipe(Effect.provide(layer)),
      url: "https://opencode.ai/inference/openai/v1/audio/transcriptions",
      auth: bearer,
    },
    {
      api: "openai-embeddings",
      send: (layer: Layer.Layer<AI>) =>
        ai.embedding.generate({ model: provider.embedding("bge-m3"), values: ["x"] }).pipe(Effect.provide(layer)),
      url: "https://opencode.ai/inference/openai/v1/embeddings",
      auth: bearer,
    },
    {
      api: "system-one",
      send: (layer: Layer.Layer<AI>) =>
        ai.decision
          .generate({
            model: provider.decision("jev-1.14"),
            input: [{ type: "text", text: "The sky is red." }],
            questions: [{ name: "red", type: "predicate", instructions: "Is the sky red?" }],
          })
          .pipe(Effect.provide(layer)),
      url: "https://opencode.ai/inference/systemone/v1/systemone",
      auth: bearer,
      headers: { "typesafe-danger-zone-images": "true" },
    },
  ] as const

  for (const entry of media) {
    it.effect(`sends ${entry.api} to its OpenCode endpoint`, () =>
      Effect.gen(function* () {
        const call = yield* sent(entry.send)
        expect(call.url).toBe(entry.url)
        expect(call.headers.get(entry.auth[0])).toBe(entry.auth[1])
        expect(Object.fromEntries(call.headers)).toMatchObject("headers" in entry ? entry.headers : {})
      }),
    )
  }
})
