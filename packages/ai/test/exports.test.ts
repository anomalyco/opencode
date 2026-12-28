import { internal } from "../src/api-internal.js"
import { describe, expect, test } from "bun:test"
import { Effect, Layer, Schema } from "effect"
import { HttpClient } from "effect/http"
import { ai, AI, AIError, Media, Provider, RawEvent, StreamEvent, WebSocket } from "@opencode/ai/effect"
import {
  alibaba,
  assemblyai,
  baseten,
  cartesia,
  cloudflareAIGateway,
  cloudflareWorkersAI,
  deepgram,
  digitalocean,
  elevenlabs,
  google,
  meta,
  minimax,
  opencode,
  openai,
  openaiCompatible,
  openrouter,
  typesafeAI,
  vercelAIGateway,
  xai,
  zai,
} from "@opencode/ai/providers"
import { TestLLM } from "@opencode/ai/testing"
import { AnthropicMessages } from "../src/protocols/anthropic-messages.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAIResponses } from "../src/protocols/openai-responses.js"
import { OpenResponses } from "../src/protocols/open-responses.js"
import { Api } from "../src/api.js"
import manifest from "../package.json"

describe("public exports", () => {
  test("modality, provider, API and protocol entrypoints load first in a fresh process", async () => {
    const results = await Promise.all(
      ["image", "video", "speech", "transcription", "providers", "apis"].map(async (entry) => {
        const child = Bun.spawn(
          [process.execPath, "-e", `await import(${JSON.stringify(`${import.meta.dir}/../src/${entry}.ts`)})`],
          { stderr: "pipe" },
        )
        return { entry, exitCode: await child.exited, stderr: await new Response(child.stderr).text() }
      }),
    )
    expect(results.filter((result) => result.exitCode !== 0)).toEqual([])
  })

  test("models come only from providers", async () => {
    const entries = [await import("@opencode/ai"), await import("@opencode/ai/effect")]
    expect(entries.flatMap((entry) => Object.keys(entry).filter((name) => /Model$/.test(name)))).toEqual([])
  })

  test("package exports no protocol modules", () => {
    expect(Object.keys(manifest.exports).filter((path) => path.startsWith("./protocols"))).toEqual([])
    expect(manifest.exports["./apis"]).toBe("./src/apis.ts")
  })

  test("root exposes app-facing runtime APIs", async () => {
    const promise = await import("@opencode/ai")
    expect(ai.request).toBeFunction()
    expect(AI.Service).toBeFunction()
    expect(AI.layer).toBeDefined()
    expect(AIError).toBeFunction()
    expect(Media.bytes).toBeFunction()
    expect(WebSocket.pool).toBeFunction()
    expect(WebSocket.layer).toBeFunction()
    expect(WebSocket.Service).toBeFunction()
    expect(promise.WebSocket.pool).toBeFunction()
    expect(ai.image.generate).toBeFunction()
    expect(ai.video.generate).toBeFunction()
    expect(ai.video.stream).toBeFunction()
    expect(ai.video.start).toBeFunction()
    expect(ai.video.status).toBeFunction()
    expect(ai.video.result).toBeFunction()
    expect(ai.video.cancel).toBeFunction()
    expect(AI.layerFetch).toBeDefined()
    expect(promise.ai.video.start).toBeFunction()
    expect(ai.speech.generate).toBeFunction()
    expect(ai.speech.stream).toBeFunction()
    expect(ai.transcription.generate).toBeFunction()
    expect(promise.ai.speech.stream).toBeFunction()
    expect(promise.ai.transcription.start).toBeFunction()
    expect(promise.ai.media.dataUrl).toBeFunction()
    const experimental = await import("@opencode/ai/experimental")
    expect(Object.keys(experimental).filter((name) => /^(Speech|Transcription)/.test(name))).toEqual([])
    expect(experimental.Realtime).toBeDefined()
    expect(experimental.Extraction).toBeDefined()
    expect(TestLLM.layer).toBeFunction()
    expect(TestLLM.Test.of).toBeFunction()
    expect(ai.decide).toBeFunction()
    expect(ai.embed).toBeFunction()
    expect(promise.ai.decide).toBeFunction()
    expect(promise.ai.embed).toBeFunction()
  })

  test("the Promise root exports only the constructor values a Promise caller uses", async () => {
    const promise = await import("@opencode/ai")
    expect(
      Object.entries(promise)
        .filter(([, value]) => Schema.isSchema(value))
        .map(([name]) => name)
        .sort(),
    ).toEqual([
      "AIError",
      "CompactionPart",
      "EffortPart",
      "MediaPart",
      "Message",
      "ModelID",
      "ProviderID",
      "ReasoningPart",
      "StreamEvent",
      "SystemPart",
      "TextPart",
      "ToolCallPart",
      "ToolDefinition",
      "ToolEntry",
      "ToolNamespace",
      "ToolResultPart",
      "ToolResultValue",
    ])
    for (const removed of ["ContentBlockID", "ResponseID", "ToolCallID", "StepStartEvent", "MediaEvent", "RawEvent"]) {
      expect(removed in promise).toBe(false)
    }
    for (const removed of [
      "AspectRatio",
      "AssetEncoded",
      "AssetSchema",
      "ImageAssetSchema",
      "Info",
      "Kind",
      "Source",
    ]) {
      expect(removed in promise.Media).toBe(false)
    }
  })

  test("both entry points build custom providers and APIs", async () => {
    const promise = await import("@opencode/ai")
    const effect = await import("@opencode/ai/effect")
    expect(promise.Provider.make).toBe(Provider.make)
    expect(effect.Provider).toBe(Provider)
    expect(Object.keys(promise.Api).filter((name) => name !== "Api")).toEqual(["make"])
    expect(
      Object.keys(effect.Api)
        .filter((name) => name !== "Api")
        .sort(),
    ).toEqual(["make", "with"])
    expect(effect.Api.make).toBe(Api.make)
    expect(promise.Api.make).not.toBe(Api.make)
    const { ChatCompletions } = await import("@opencode/ai/apis")
    const lazy = effect.Api.with(ChatCompletions, { baseURL: Effect.succeed("https://lazy.example/v1") })
    const model = effect.Provider.make({ id: "lazy", apis: { language: lazy } })().model("m")
    expect(model.api.baseURL).toBe("https://lazy.example/v1")
  })

  test("apis entry exposes each wire API under its name", async () => {
    const apis = await import("@opencode/ai/apis")
    expect(Object.fromEntries(Object.entries(apis).map(([name, api]) => [name, `${api.kind}:${api.name}`]))).toEqual({
      ChatCompletions: "language:chat-completions",
      CohereChat: "language:cohere-chat",
      Converse: "language:converse",
      Gemini: "language:generate-content",
      Interactions: "language:interactions",
      Messages: "language:messages",
      MistralChat: "language:mistral-chat",
      OpenAIEmbeddings: "embedding:openai-embeddings",
      OpenAIImages: "image:openai-images",
      Responses: "language:responses",
      SystemOne: "decision:system-one",
    })
    expect(apis.ChatCompletions).toBe(OpenAIChat.api)
    expect(apis.Responses).toBe(OpenResponses.api)
    expect(apis.Messages).toBe(AnthropicMessages.api)
  })

  test("both entry points support RawEvent and string providers on CompactionPart.make", async () => {
    const promise = await import("@opencode/ai")
    const event: RawEvent = promise.StreamEvent.raw({ data: { type: "ping" } })
    expect(event.type).toBe("raw")
    const part = promise.CompactionPart.make({ provider: "anthropic", text: "summary" })
    expect(part.type).toBe("compaction")
    expect(String(part.provider)).toBe("anthropic")
  })

  test("AI.layerWith shares one HttpClient across every client and download", async () => {
    let built = 0
    const counting = Layer.effect(
      HttpClient.HttpClient,
      Effect.sync(() => {
        built++
        return HttpClient.make(() => Effect.die("unexpected request"))
      }),
    )
    await Effect.runPromise(
      Effect.gen(function* () {
        yield* AI.Service
        yield* HttpClient.HttpClient
      }).pipe(Effect.provide(AI.layerWith(counting))),
    )
    expect(built).toBe(1)
  })

  test("providers entry exports only built-in provider functions, not Provider", async () => {
    const providers = await import("@opencode/ai/providers")
    expect("Provider" in providers).toBe(false)
    const entries = Object.entries(providers)
    expect(entries.filter(([name, value]) => typeof value !== "function" || name[0] !== name[0].toLowerCase())).toEqual(
      [],
    )
    const names = entries.map(([name]) => name)
    expect(names).toContain("openai")
    expect(names).toContain("openaiCompatible")
    expect(names).not.toContain("openaiCompatibleResponses")
    expect(names).toContain("zaiCodingPlan")
  })

  test("provider package paths keep model and leak no internals", async () => {
    const paths = Object.keys(manifest.exports).filter((path) => path.startsWith("./providers/"))
    const modules = await Promise.all(
      paths.map(async (path) => [path, await import(`@opencode/ai${path.slice(1)}`)] as const),
    )
    const leaked = ["protocol", "api", "authEnvVars", "loadADCClient", "host", "extractionModel"]
    expect(
      modules.flatMap(([path, module]) => leaked.filter((name) => name in module).map((name) => `${path}: ${name}`)),
    ).toEqual([])
    const { model } = await import("@opencode/ai/providers/openai")
    expect(model("gpt-5.4", { apiKey: "fixture" }).api.name).toBe("responses")
  })

  test("every language provider path and subpath exports model, while media-only provider modules do not", async () => {
    const providers = await import("@opencode/ai/providers")
    const providerFns = new Set<unknown>(Object.values(providers).filter((value) => typeof value === "function"))
    const paths = Object.keys(manifest.exports).filter((path) => path.startsWith("./providers/"))
    const mismatches = (
      await Promise.all(
        paths.map(async (path) => {
          const mod = (await import(`@opencode/ai${path.slice(1)}`)) as Record<string, unknown>
          const provider = Object.values(mod).find((value) => providerFns.has(value)) as
            | ((settings: Record<string, never>) => { readonly apis: Record<string, unknown> })
            | undefined
          const expectsModel = provider === undefined || provider({}).apis.language !== undefined
          const hasModel = typeof mod.model === "function"
          return hasModel === expectsModel ? [] : [`${path}: expected model=${expectsModel}, got ${hasModel}`]
        }),
      )
    ).flat()
    expect(mismatches).toEqual([])
  })

  test("provider functions build models on each of their APIs", () => {
    expect(openai({ apiKey: "fixture" }).model("gpt-5.4").api.name).toBe("responses")
    const compatible = openaiCompatible({ apiKey: "fixture", baseURL: "https://compatible.test/v1" })
    expect(compatible.model("m").api.name).toBe("chat-completions")
    expect(compatible.model("m", { api: "responses" }).api.name).toBe("responses")
    expect(cloudflareAIGateway({ accountId: "fixture", gatewayApiKey: "fixture" }).model).toBeFunction()
    expect(cloudflareWorkersAI({ accountId: "fixture", apiKey: "fixture" }).model).toBeFunction()
    expect(typesafeAI().decision("jev-latest").api.name).toBe("system-one")
    expect(opencode().decision("jev-latest").api.name).toBe("system-one")
    expect(vercelAIGateway().decision("typesafe-ai/jev", { api: "openai-decisions" }).api.name).toBe("openai-decisions")
    expect(baseten().decision("m", { api: "baseten-system-one" }).api.name).toBe("baseten-system-one")
    expect(digitalocean().decision("m", { api: "system-one" }).api.name).toBe("system-one")
    expect(openrouter().decision("m", { api: "system-one" }).api.name).toBe("system-one")
    expect(openai().decision("gpt-6-luna", { api: "openai-decisions" }).api.name).toBe("openai-decisions")
    const grok = xai({ apiKey: "fixture" })
    expect(grok.model("grok-4.3").api.name).toBe("responses")
    expect(grok.model("grok-4.3", { api: "chat-completions" }).api.name).toBe("chat-completions")
    expect(grok.image("grok-imagine-image", { api: "xai-images" }).api.name).toBe("xai-images")
    expect(grok.video("grok-imagine-video-1.5", { api: "xai-video" }).api.name).toBe("xai-video")
    const gpt = openai({ apiKey: "fixture" })
    expect(gpt.image("gpt-image-2", { api: "openai-images" }).api.name).toBe("openai-images")
    expect(gpt.speech("gpt-4o-mini-tts", { api: "openai-speech" }).api.name).toBe("openai-speech")
    expect(internal(gpt.transcription("gpt-transcribe", { api: "openai-transcription" }).api).protocol.kind).toBe(
      "stream",
    )
    const gemini = google({ apiKey: "fixture" })
    expect(gemini.image("imagen-4.0-generate-001", { api: "google-images" }).api.name).toBe("google-images")
    expect(gemini.image("paper-volcano-eap", { api: "interactions-images" }).api.name).toBe("interactions-images")
    expect(gemini.speech("gemini-2.5-flash-preview-tts", { api: "google-speech" }).api.name).toBe("google-speech")
    expect(
      internal(gemini.transcription("gemini-3.5-transcribe", { api: "google-transcription" }).api).protocol.kind,
    ).toBe("stream")
    expect(meta({ apiKey: "fixture" }).image("muse-image", { api: "meta-images" }).api.name).toBe("meta-images")
    expect(zai({ apiKey: "fixture" }).image("glm-image", { api: "zai-images" }).api.name).toBe("zai-images")
    expect(minimax({ apiKey: "fixture" }).image("image-01", { api: "minimax-images" }).api.name).toBe("minimax-images")
    expect(
      alibaba({ region: "ap-southeast-1", apiKey: "fixture" }).image("qwen-image-2.0", {
        api: "alibaba-images",
      }).api.name,
    ).toBe("alibaba-images")
    expect(vercelAIGateway({ apiKey: "fixture" }).image("meta/muse-image-1.0", { api: "openai-images" }).api.name).toBe(
      "openai-images",
    )
    expect(
      cloudflareWorkersAI({ accountId: "fixture", apiKey: "fixture" }).image("@cf/black-forest-labs/flux-1-schnell", {
        api: "cloudflare-workers-ai-images",
      }).api.name,
    ).toBe("cloudflare-workers-ai-images")
    const eleven = elevenlabs({ apiKey: "fixture" })
    expect(eleven.speech("eleven_flash_v2_5").api.name).toBe("elevenlabs-speech")
    expect(internal(eleven.transcription("scribe_v2", { api: "elevenlabs-transcription" }).api).protocol.kind).toBe(
      "inline",
    )
    expect(cartesia({ apiKey: "fixture" }).speech("sonic-3").api.name).toBe("cartesia-speech")
    expect(xai({ apiKey: "fixture" }).speech("grok-tts").api.name).toBe("xai-speech")
    const aura = deepgram({ apiKey: "fixture" })
    expect(aura.speech("aura-2-thalia-en").api.name).toBe("deepgram-speech")
    expect(internal(aura.transcription("nova-3", { api: "deepgram-transcription" }).api).protocol.kind).toBe("inline")
    expect(internal(assemblyai({ apiKey: "fixture" }).transcription("universal-3-5-pro").api).protocol.kind).toBe(
      "queued",
    )
  })

  test("provider kind accessors build each kind's model on its first API unless one is named", () => {
    const gpt = openai({ apiKey: "fixture" })
    expect(gpt.image("gpt-image-2").kind).toBe("image")
    expect(gpt.image("gpt-image-2").api.name).toBe("openai-images")
    expect(gpt.speech("gpt-4o-mini-tts").api.name).toBe("openai-speech")
    expect(gpt.transcription("gpt-4o-transcribe").api.name).toBe("openai-transcription")
    expect(gpt.decision("gpt-6-luna").api.name).toBe("openai-decisions")
    expect(gpt.embedding("text-embedding-3-small").api.name).toBe("openai-embeddings")
    expect(google({ apiKey: "fixture" }).video("veo-3.1-generate-preview").api.name).toBe("google-interactions-video")
    expect(vercelAIGateway().decision("typesafe-ai/jev", { api: "openai-decisions" }).api.name).toBe("openai-decisions")
    expect(elevenlabs({ apiKey: "fixture" }).transcription("scribe_v2").api.name).toBe("elevenlabs-transcription")
    expect(Object.keys(xai({ apiKey: "fixture" })).filter((key) => key !== "model")).toEqual([
      "image",
      "video",
      "speech",
      "id",
      "apis",
      "models",
    ])
    expect(() =>
      // @ts-expect-error the name is another kind's API.
      gpt.image("gpt-image-2", { api: "openai-speech" }),
    ).toThrow("openai serves no image API named openai-speech")
  })

  test("protocol modules expose their APIs", () => {
    expect(OpenAIChat.api.name).toBe("chat-completions")
    expect(OpenAIResponses.api.name).toBe("responses")
    expect(AnthropicMessages.api.name).toBe("messages")
  })
})
