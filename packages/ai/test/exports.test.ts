import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { ai, AI, AIError, Generation, LanguageModel, StreamEvent, Media, RawEvent } from "@opencode/ai/effect"
import { Speech, SpeechEvent } from "@opencode/ai/experimental"
import { Route, Protocol, RequestExecutor, WebSocketTransport } from "@opencode/ai/route"
import { ModelHost } from "@opencode/ai/internal"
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
  TypeSafeAI,
  VercelAIGateway,
  XAI,
  ZAI,
} from "@opencode/ai/providers"
import {
  AnthropicMessages,
  OpenAIChat,
  OpenAICompatibleChat,
  OpenAICompatibleResponses,
  OpenAIResponses,
  OpenResponses,
  OpenResponsesChannel,
} from "@opencode/ai/protocols"
import { TestLLM } from "@opencode/ai/testing"

describe("public exports", () => {
  test("modality, provider, and protocol entrypoints load first in a fresh process", async () => {
    const results = await Promise.all(
      ["image", "video", "speech", "transcription", "providers", "protocols", "internal", "internal/protocols"].map(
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

  test("route barrel exposes route-authoring APIs", () => {
    expect(Route.make).toBeFunction()
    expect(Protocol.make).toBeFunction()
    expect(WebSocketTransport.makeDirect).toBeFunction()
  })

  test("internal entrypoints expose what other workspace packages use", async () => {
    const internal = await import("@opencode/ai/internal")
    const protocols = await import("@opencode/ai/internal/protocols")
    expect(internal.RequestExecutor).toBe(RequestExecutor)
    expect(internal.WebSocketTransport).toBe(WebSocketTransport)
    expect(internal.ModelHost.diagnosticID).toBeFunction()
    expect(protocols.OpenAIChat).toBe(OpenAIChat)
    expect(protocols.OpenAIResponses).toBe(OpenAIResponses)
    expect(protocols.AnthropicMessages).toBe(AnthropicMessages)
  })

  test("provider barrels expose user-facing facades", async () => {
    const { OpenAICompatibleResponses } = await import("@opencode/ai/providers")

    expect(OpenAI.model).toBeFunction()
    expect(OpenAI.embedding).toBeFunction()
    expect(OpenAI.provider.responses).toBe(OpenAI.responses)
    expect(OpenAI.configure({ apiKey: "fixture" }).responses).toBeFunction()
    for (const provider of [Baseten, DeepSeek, Fireworks]) {
      expect(provider.configure).toBeFunction()
      expect(provider.model).toBeFunction()
    }
    for (const name of ["baseten", "cerebras", "deepinfra", "deepseek", "fireworks", "groq", "togetherai"]) {
      expect(OpenAICompatible).not.toHaveProperty(name)
    }
    expect(
      ModelHost.diagnosticID(
        OpenAICompatibleResponses.configure({ baseURL: "https://responses.test/v1" }).model("fixture"),
      ),
    ).toBe("openai-compatible-responses")
    expect(CloudflareAIGateway.configure).toBeFunction()
    expect(CloudflareAIGateway.configure({ accountId: "fixture", gatewayApiKey: "fixture" }).model).toBeFunction()
    expect(CloudflareWorkersAI.configure).toBeFunction()
    expect(CloudflareWorkersAI.configure({ accountId: "fixture", apiKey: "fixture" }).model).toBeFunction()
    expect(OpenRouter.model).toBeFunction()
    expect(OpenRouter.decision).toBeFunction()
    expect(TypeSafeAI.decision).toBeFunction()
    expect(OpenCode.decision).toBeFunction()
    expect(ModelHost.diagnosticID(VercelAIGateway.decision("typesafe-ai/jev"))).toBe("openai-decisions")
    expect(Baseten.decision).toBeFunction()
    expect(DigitalOcean.decision).toBeFunction()
    expect(ModelHost.diagnosticID(OpenAI.decision("gpt-6-luna"))).toBe("openai-decisions")
    expect(XAI.model).toBeFunction()
    expect(XAI.provider.responses).toBe(XAI.responses)
    expect(XAI.provider.chat).toBe(XAI.chat)
    expect(ModelHost.diagnosticID(XAI.configure({ apiKey: "fixture" }).responses("grok-4.3"))).toBe("xai-responses")
    expect(ModelHost.diagnosticID(XAI.configure({ apiKey: "fixture" }).chat("grok-4.3"))).toBe("xai-chat")
    expect(ModelHost.diagnosticID(OpenAI.configure({ apiKey: "fixture" }).image("gpt-image-2"))).toBe("openai-images")
    expect(OpenAI.provider.image).toBe(OpenAI.image)
    expect(ModelHost.diagnosticID(Google.configure({ apiKey: "fixture" }).image("imagen-4.0-generate-001"))).toBe(
      "google-images",
    )
    expect(Google.provider.image).toBe(Google.image)
    expect(ModelHost.diagnosticID(XAI.configure({ apiKey: "fixture" }).image("grok-imagine-image"))).toBe("xai-images")
    expect(XAI.provider.image).toBe(XAI.image)
    expect(ModelHost.diagnosticID(Meta.configure({ apiKey: "fixture" }).image("muse-image"))).toBe("meta-images")
    expect(Meta.provider.image).toBe(Meta.image)
    expect(ModelHost.diagnosticID(ZAI.configure({ apiKey: "fixture" }).image("glm-image"))).toBe("zai-images")
    expect(ZAI.provider.image).toBe(ZAI.image)
    expect(ModelHost.diagnosticID(MiniMax.configure({ apiKey: "fixture" }).image("image-01"))).toBe("minimax-images")
    expect(MiniMax.provider.image).toBe(MiniMax.image)
    expect(
      ModelHost.diagnosticID(
        Alibaba.configure({ region: "ap-southeast-1", apiKey: "fixture" }).image("qwen-image-2.0"),
      ),
    ).toBe("alibaba-images")
    expect(ModelHost.diagnosticID(VercelAIGateway.configure({ apiKey: "fixture" }).image("meta/muse-image-1.0"))).toBe(
      "openai-images",
    )
    expect(VercelAIGateway.provider.image).toBe(VercelAIGateway.image)
    expect(
      ModelHost.diagnosticID(
        CloudflareWorkersAI.configure({ accountId: "fixture", apiKey: "fixture" }).image(
          "@cf/black-forest-labs/flux-1-schnell",
        ),
      ),
    ).toBe("cloudflare-workers-ai-images")
    expect(ModelHost.diagnosticID(XAI.configure({ apiKey: "fixture" }).video("grok-imagine-video-1.5"))).toBe(
      "xai-video",
    )
    expect(XAI.provider.video).toBe(XAI.video)
    expect(ModelHost.diagnosticID(OpenAI.configure({ apiKey: "fixture" }).speech("gpt-4o-mini-tts"))).toBe(
      "openai-speech",
    )
    expect(ModelHost.diagnosticID(Google.configure({ apiKey: "fixture" }).speech("gemini-2.5-flash-preview-tts"))).toBe(
      "google-speech",
    )
    expect(ModelHost.diagnosticID(ElevenLabs.configure({ apiKey: "fixture" }).speech("eleven_flash_v2_5"))).toBe(
      "elevenlabs-speech",
    )
    expect(ModelHost.diagnosticID(Cartesia.configure({ apiKey: "fixture" }).speech("sonic-3"))).toBe("cartesia-speech")
    expect(ModelHost.diagnosticID(Deepgram.configure({ apiKey: "fixture" }).speech("aura-2-thalia-en"))).toBe(
      "deepgram-speech",
    )
    expect(OpenAI.configure({ apiKey: "fixture" }).transcription("gpt-transcribe").route.kind).toBe("stream")
    expect(Google.configure({ apiKey: "fixture" }).transcription("gemini-3.5-transcribe").route.kind).toBe("stream")
    expect(Deepgram.configure({ apiKey: "fixture" }).transcription("nova-3").route.kind).toBe("inline")
    expect(AssemblyAI.configure({ apiKey: "fixture" }).transcription("universal-3-5-pro").route.kind).toBe("queued")
    expect(ModelHost.diagnosticID(ElevenLabs.configure({ apiKey: "fixture" }).transcription("scribe_v2"))).toBe(
      "elevenlabs-transcription",
    )
    expect(ElevenLabs.configure({ apiKey: "fixture" }).transcription("scribe_v2").route.kind).toBe("inline")
    expect(ElevenLabs.provider.transcription).toBe(ElevenLabs.transcription)
  })

  test("protocol barrels expose supported low-level routes", () => {
    expect(ModelHost.diagnosticID(OpenAIChat)).toBe("openai-chat")
    expect(ModelHost.diagnosticID(OpenAICompatibleChat)).toBe("openai-compatible-chat")
    expect(OpenResponses.protocol.id).toBe("open-responses")
    expect(OpenResponsesChannel.transport).toBeFunction()
    expect(ModelHost.diagnosticID(OpenAICompatibleResponses)).toBe("openai-compatible-responses")
    expect(OpenAICompatibleResponses.route.protocol).toBe("open-responses")
    expect(OpenAIResponses.route.id).toBe("openai-responses")
    expect(ModelHost.diagnosticID(AnthropicMessages)).toBe("anthropic-messages")
  })
})
