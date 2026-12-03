import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { ai, AI, AIError, Generation, LanguageModel, StreamEvent, Media, RawEvent } from "@opencode/ai/effect"
import { Speech, SpeechEvent } from "@opencode/ai/experimental"
import { Api, RequestExecutor, WebSocketTransport } from "@opencode/ai/internal"
import {
  Alibaba,
  AssemblyAI,
  Baseten,
  Cartesia,
  CloudflareAIGateway,
  CloudflareWorkersAI,
  Deepgram,
  DeepSeek,
  DigitalOcean,
  ElevenLabs,
  Fireworks,
  Google,
  Meta,
  MiniMax,
  OpenCode,
  OpenAI,
  OpenAICompatible,
  OpenRouter,
  Provider,
  TypeSafeAI,
  VercelAIGateway,
  XAI,
  ZAI,
} from "@opencode/ai/providers"
import { AnthropicMessages, OpenAIChat, OpenAIResponses } from "@opencode/ai/internal/protocols"
import { TestLLM } from "@opencode/ai/testing"

describe("public exports", () => {
  test("modality, provider, and protocol entrypoints load first in a fresh process", async () => {
    const results = await Promise.all(
      ["image", "video", "speech", "transcription", "providers", "internal", "internal/protocols"].map(
        async (entry) => {
          const child = Bun.spawn(
            [process.execPath, "-e", `await import(${JSON.stringify(`${import.meta.dir}/../src/${entry}.ts`)})`],
            { stderr: "pipe" },
          )
          return { entry, exitCode: await child.exited, stderr: await new Response(child.stderr).text() }
        },
      ),
    )
    expect(results.filter((result) => result.exitCode !== 0)).toEqual([])
  })

  test("root exposes app-facing runtime APIs", async () => {
    const promise = await import("@opencode/ai")
    expect(ai.request).toBeFunction()
    expect(AI.Service).toBeFunction()
    expect(AI.layer).toBeDefined()
    expect(AIError).toBeFunction()
    expect(LanguageModel.make).toBeFunction()
    expect(Media.bytes).toBeFunction()
    expect(ai.image.generate).toBeFunction()
    expect(ai.video.start).toBeFunction()
    expect(ai.video.status).toBeFunction()
    expect(ai.video.result).toBeFunction()
    expect(ai.video.cancel).toBeFunction()
    expect(AI.Service).toBeFunction()
    expect(AI.layer).toBeDefined()
    expect(AI.fetchLayer).toBeDefined()
    expect(promise.ai.video.start).toBeFunction()
    expect(Speech.generate).toBeFunction()
    expect(Speech.stream).toBeFunction()
    expect(Generation).toBeFunction()
    expect(TestLLM.testLayer).toBeFunction()
    expect(TestLLM.Test.of).toBeFunction()
    expect(ai.decision.generate).toBeFunction()
    expect(ai.embedding.generate).toBeFunction()
    expect(promise.ai.embedding.generate).toBeFunction()
  })

  test("both entry points export the raw event type", async () => {
    const promise = await import("@opencode/ai")
    const event: RawEvent = StreamEvent.raw({ data: { type: "ping" } })
    const promiseEvent: InstanceType<typeof promise.RawEvent> = event
    expect(RawEvent).toBe(promise.RawEvent)
    expect(promiseEvent.type).toBe("raw")
  })

  test("AI.layerWith shares one executor across every client", async () => {
    let built = 0
    const counting = Layer.effect(
      RequestExecutor.Service,
      Effect.sync(() => {
        built++
        return RequestExecutor.Service.of({ execute: () => Effect.die("unexpected request") })
      }),
    )
    await Effect.runPromise(
      Effect.gen(function* () {
        yield* AI.Service
        yield* RequestExecutor.Service
      }).pipe(Effect.provide(AI.layerWith(counting))),
    )
    expect(built).toBe(1)
  })

  test("internal exposes API authoring", () => {
    expect(Api.http).toBeFunction()
    expect(Api.make).toBeFunction()
    expect(Provider.make).toBeFunction()
    expect(WebSocketTransport.makeDirect).toBeFunction()
  })

  test("internal entrypoints expose what other workspace packages use", async () => {
    const internal = await import("@opencode/ai/internal")
    const protocols = await import("@opencode/ai/internal/protocols")
    expect(internal.RequestExecutor).toBe(RequestExecutor)
    expect(internal.WebSocketTransport).toBe(WebSocketTransport)
    expect(protocols.OpenAIChat).toBe(OpenAIChat)
    expect(protocols.OpenAIResponses).toBe(OpenAIResponses)
    expect(protocols.AnthropicMessages).toBe(AnthropicMessages)
  })

  test("provider barrels expose provider functions and package entrypoints", () => {
    expect(OpenAI.model).toBeFunction()
    expect(OpenAI.openai({ apiKey: "fixture" }).model("gpt-5.4").api.name).toBe("responses")
    for (const provider of [Baseten, DeepSeek, Fireworks]) expect(provider.model).toBeFunction()
    for (const name of ["baseten", "cerebras", "deepinfra", "deepseek", "fireworks", "groq", "togetherai"]) {
      expect(OpenAICompatible).not.toHaveProperty(name)
    }
    expect(
      CloudflareAIGateway.cloudflareAIGateway({ accountId: "fixture", gatewayApiKey: "fixture" }).model,
    ).toBeFunction()
    expect(CloudflareWorkersAI.cloudflareWorkersAI({ accountId: "fixture", apiKey: "fixture" }).model).toBeFunction()
    expect(TypeSafeAI.typesafeAI().model("jev-latest").route.id).toBe("system-one")
    expect(OpenCode.opencode().model("jev-latest").route.id).toBe("system-one")
    expect(VercelAIGateway.vercelAIGateway().model("typesafe-ai/jev", { api: "openai-decisions" }).route.id).toBe(
      "openai-decisions",
    )
    expect(Baseten.baseten().model("m", { api: "baseten-system-one" }).route.id).toBe("baseten-system-one")
    expect(DigitalOcean.digitalocean().model("m", { api: "system-one" }).route.id).toBe("system-one")
    expect(OpenRouter.openrouter().model("m", { api: "system-one" }).route.id).toBe("system-one")
    expect(OpenAI.openai().model("gpt-6-luna", { api: "openai-decisions" }).route.id).toBe("openai-decisions")
    const xai = XAI.xai({ apiKey: "fixture" })
    expect(xai.model("grok-4.3").api.name).toBe("responses")
    expect(xai.model("grok-4.3", { api: "chat-completions" }).api.name).toBe("chat-completions")
    expect(xai.model("grok-imagine-image", { api: "xai-images" }).route.id).toBe("xai-images")
    expect(xai.model("grok-imagine-video-1.5", { api: "xai-video" }).route.id).toBe("xai-video")
    const openai = OpenAI.openai({ apiKey: "fixture" })
    expect(openai.model("gpt-image-2", { api: "openai-images" }).route.id).toBe("openai-images")
    expect(openai.model("gpt-4o-mini-tts", { api: "openai-speech" }).route.id).toBe("openai-speech")
    expect(openai.model("gpt-transcribe", { api: "openai-transcription" }).route.kind).toBe("stream")
    const google = Google.google({ apiKey: "fixture" })
    expect(google.model("imagen-4.0-generate-001", { api: "google-images" }).route.id).toBe("google-images")
    expect(google.model("gemini-2.5-flash-preview-tts", { api: "google-speech" }).route.id).toBe("google-speech")
    expect(google.model("gemini-3.5-transcribe", { api: "google-transcription" }).route.kind).toBe("stream")
    expect(Meta.meta({ apiKey: "fixture" }).model("muse-image", { api: "meta-images" }).route.id).toBe("meta-images")
    expect(ZAI.zai({ apiKey: "fixture" }).model("glm-image", { api: "zai-images" }).route.id).toBe("zai-images")
    expect(MiniMax.minimax({ apiKey: "fixture" }).model("image-01", { api: "minimax-images" }).route.id).toBe(
      "minimax-images",
    )
    expect(
      Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "fixture" }).model("qwen-image-2.0", {
        api: "alibaba-images",
      }).route.id,
    ).toBe("alibaba-images")
    expect(
      VercelAIGateway.vercelAIGateway({ apiKey: "fixture" }).model("meta/muse-image-1.0", { api: "openai-images" })
        .route.id,
    ).toBe("openai-images")
    expect(
      CloudflareWorkersAI.cloudflareWorkersAI({ accountId: "fixture", apiKey: "fixture" }).model(
        "@cf/black-forest-labs/flux-1-schnell",
        { api: "cloudflare-workers-ai-images" },
      ).route.id,
    ).toBe("cloudflare-workers-ai-images")
    const elevenlabs = ElevenLabs.elevenlabs({ apiKey: "fixture" })
    expect(elevenlabs.model("eleven_flash_v2_5").route.id).toBe("elevenlabs-speech")
    expect(elevenlabs.model("scribe_v2", { api: "elevenlabs-transcription" }).route.kind).toBe("inline")
    expect(Cartesia.cartesia({ apiKey: "fixture" }).model("sonic-3").route.id).toBe("cartesia-speech")
    const deepgram = Deepgram.deepgram({ apiKey: "fixture" })
    expect(deepgram.model("aura-2-thalia-en").route.id).toBe("deepgram-speech")
    expect(deepgram.model("nova-3", { api: "deepgram-transcription" }).route.kind).toBe("inline")
    expect(AssemblyAI.assemblyai({ apiKey: "fixture" }).model("universal-3-5-pro").route.kind).toBe("queued")
  })

  test("protocol modules expose their APIs", () => {
    expect(OpenAIChat.api.name).toBe("chat-completions")
    expect(OpenAIResponses.api.name).toBe("responses")
    expect(AnthropicMessages.api.name).toBe("messages")
  })
})
