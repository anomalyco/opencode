import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { FetchHttpClient } from "effect/http"
import {
  ai,
  AI,
  AIError,
  ImageModel,
  LanguageModel,
  StreamEvent,
  Media,
  RawEvent,
  SpeechModel,
  TranscriptionModel,
} from "@opencode/ai/effect"
import { Api, RequestExecutor, WebSocketTransport } from "@opencode/ai/internal"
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
  openrouter,
  Provider,
  typesafeAI,
  vercelAIGateway,
  xai,
  zai,
} from "@opencode/ai/providers"
import { AnthropicMessages, OpenAIChat, OpenAIResponses } from "@opencode/ai/internal/protocols"
import { TestLLM } from "@opencode/ai/testing"
import manifest from "../package.json"

describe("public exports", () => {
  test("modality, provider, API and protocol entrypoints load first in a fresh process", async () => {
    const results = await Promise.all(
      ["image", "video", "speech", "transcription", "providers", "apis", "internal", "internal/protocols"].map(
        async (entry) => {
          const child = Bun.spawn(
            [process.execPath, "-e", `await import(${JSON.stringify(`${import.meta.dir}/../src/${entry}.ts`)})`],
            { stderr: "pipe" },
          )
          return {
            entry,
            exitCode: await child.exited,
            stderr: await new Response(child.stderr).text(),
          }
        },
      ),
    )
    expect(results.filter((result) => result.exitCode !== 0)).toEqual([])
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
    expect(LanguageModel.make).toBeFunction()
    expect(Media.bytes).toBeFunction()
    expect(ai.image.generate).toBeFunction()
    expect(ai.video.generate).toBeFunction()
    expect(ai.video.stream).toBeFunction()
    expect(ai.video.start).toBeFunction()
    expect(ai.video.status).toBeFunction()
    expect(ai.video.result).toBeFunction()
    expect(ai.video.cancel).toBeFunction()
    expect(AI.fetchLayer).toBeDefined()
    expect(promise.ai.video.start).toBeFunction()
    expect(ai.speech.generate).toBeFunction()
    expect(ai.speech.stream).toBeFunction()
    expect(ai.transcription.generate).toBeFunction()
    expect(promise.ai.speech.stream).toBeFunction()
    expect(promise.ai.transcription.start).toBeFunction()
    expect(promise.SpeechModel).toBe(SpeechModel)
    expect(promise.TranscriptionModel).toBe(TranscriptionModel)
    expect(promise.ai.dataUrl).toBeFunction()
    const experimental = await import("@opencode/ai/experimental")
    expect(Object.keys(experimental).filter((name) => /^(Speech|Transcription)/.test(name))).toEqual([])
    expect(experimental.Realtime).toBeDefined()
    expect(experimental.Extraction).toBeDefined()
    expect(TestLLM.testLayer).toBeFunction()
    expect(TestLLM.Test.of).toBeFunction()
    expect(ai.decision.generate).toBeFunction()
    expect(ai.embedding.generate).toBeFunction()
    expect(promise.ai.embedding.generate).toBeFunction()
  })

  test("both entry points build custom providers and APIs", async () => {
    const promise = await import("@opencode/ai")
    const effect = await import("@opencode/ai/effect")
    expect(promise.Provider).toBe(Provider)
    expect(effect.Provider).toBe(Provider)
    expect(Object.keys(promise.Api).filter((name) => name !== "Api")).toEqual(["make"])
    expect(Object.keys(effect.Api).filter((name) => name !== "Api")).toEqual(["make"])
    expect(effect.Api.make).toBe(Api.make)
    expect(promise.Api.make).not.toBe(Api.make)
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
      OpenResponses: "language:responses",
      Responses: "language:responses",
      SystemOne: "decision:system-one",
    })
    expect(apis.ChatCompletions).toBe(OpenAIChat.api)
    expect(apis.Responses).toBe(OpenAIResponses.api)
    expect(apis.Messages).toBe(AnthropicMessages.api)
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
        return RequestExecutor.Service.of({
          execute: () => Effect.die("unexpected request"),
        })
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

  test("AI.layer sends through the HttpClient in context", async () => {
    const seen: Array<string> = []
    const fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
      seen.push(new Request(input, init).url)
      return new Response(
        'data: {"choices":[{"delta":{"content":"Hi"}}]}\n\ndata: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\n',
        { headers: { "content-type": "text/event-stream" } },
      )
    }
    const text = await Effect.runPromise(
      ai
        .text({
          model: openai({
            apiKey: "key",
            baseURL: "https://openai.test/v1",
          }).model("gpt-4o-mini", { api: "chat-completions" }),
          prompt: "Hi",
        })
        .pipe(
          Effect.provide(
            AI.layer.pipe(
              Layer.provide(FetchHttpClient.layer),
              Layer.provide(
                Layer.succeed(
                  FetchHttpClient.Fetch,
                  Object.assign(fetch, {
                    preconnect: globalThis.fetch.preconnect,
                  }),
                ),
              ),
            ),
          ),
        ),
    )
    expect(text).toBe("Hi")
    expect(seen).toEqual(["https://openai.test/v1/chat/completions"])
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

  test("providers entry exports Provider and one function per provider", async () => {
    const providers = await import("@opencode/ai/providers")
    const entries = Object.entries(providers).filter(([name]) => name !== "Provider")
    expect(entries.filter(([name, value]) => typeof value !== "function" || name[0] !== name[0].toLowerCase())).toEqual(
      [],
    )
    const names = entries.map(([name]) => name)
    expect(names).toContain("openai")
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

  test("provider functions build models on each of their APIs", () => {
    expect(openai({ apiKey: "fixture" }).model("gpt-5.4").api.name).toBe("responses")
    expect(cloudflareAIGateway({ accountId: "fixture", gatewayApiKey: "fixture" }).model).toBeFunction()
    expect(cloudflareWorkersAI({ accountId: "fixture", apiKey: "fixture" }).model).toBeFunction()
    expect(typesafeAI().model("jev-latest").route.id).toBe("system-one")
    expect(opencode().model("jev-latest").route.id).toBe("system-one")
    expect(vercelAIGateway().model("typesafe-ai/jev", { api: "openai-decisions" }).route.id).toBe("openai-decisions")
    expect(baseten().model("m", { api: "baseten-system-one" }).route.id).toBe("baseten-system-one")
    expect(digitalocean().model("m", { api: "system-one" }).route.id).toBe("system-one")
    expect(openrouter().model("m", { api: "system-one" }).route.id).toBe("system-one")
    expect(openai().model("gpt-6-luna", { api: "openai-decisions" }).route.id).toBe("openai-decisions")
    const grok = xai({ apiKey: "fixture" })
    expect(grok.model("grok-4.3").api.name).toBe("responses")
    expect(grok.model("grok-4.3", { api: "chat-completions" }).api.name).toBe("chat-completions")
    expect(grok.model("grok-imagine-image", { api: "xai-images" }).route.id).toBe("xai-images")
    expect(grok.model("grok-imagine-video-1.5", { api: "xai-video" }).route.id).toBe("xai-video")
    const gpt = openai({ apiKey: "fixture" })
    expect(gpt.model("gpt-image-2", { api: "openai-images" }).route.id).toBe("openai-images")
    expect(gpt.model("gpt-4o-mini-tts", { api: "openai-speech" }).route.id).toBe("openai-speech")
    expect(gpt.model("gpt-transcribe", { api: "openai-transcription" }).route.kind).toBe("stream")
    const gemini = google({ apiKey: "fixture" })
    expect(gemini.model("imagen-4.0-generate-001", { api: "google-images" }).route.id).toBe("google-images")
    expect(gemini.model("gemini-2.5-flash-preview-tts", { api: "google-speech" }).route.id).toBe("google-speech")
    expect(gemini.model("gemini-3.5-transcribe", { api: "google-transcription" }).route.kind).toBe("stream")
    expect(meta({ apiKey: "fixture" }).model("muse-image", { api: "meta-images" }).route.id).toBe("meta-images")
    expect(zai({ apiKey: "fixture" }).model("glm-image", { api: "zai-images" }).route.id).toBe("zai-images")
    expect(
      minimax({ apiKey: "fixture" }).model("image-01", {
        api: "minimax-images",
      }).route.id,
    ).toBe("minimax-images")
    expect(
      alibaba({ region: "ap-southeast-1", apiKey: "fixture" }).model("qwen-image-2.0", {
        api: "alibaba-images",
      }).route.id,
    ).toBe("alibaba-images")
    expect(
      vercelAIGateway({ apiKey: "fixture" }).model("meta/muse-image-1.0", {
        api: "openai-images",
      }).route.id,
    ).toBe("openai-images")
    expect(
      cloudflareWorkersAI({ accountId: "fixture", apiKey: "fixture" }).model("@cf/black-forest-labs/flux-1-schnell", {
        api: "cloudflare-workers-ai-images",
      }).route.id,
    ).toBe("cloudflare-workers-ai-images")
    const eleven = elevenlabs({ apiKey: "fixture" })
    expect(eleven.model("eleven_flash_v2_5").route.id).toBe("elevenlabs-speech")
    expect(eleven.model("scribe_v2", { api: "elevenlabs-transcription" }).route.kind).toBe("inline")
    expect(cartesia({ apiKey: "fixture" }).model("sonic-3").route.id).toBe("cartesia-speech")
    const aura = deepgram({ apiKey: "fixture" })
    expect(aura.model("aura-2-thalia-en").route.id).toBe("deepgram-speech")
    expect(aura.model("nova-3", { api: "deepgram-transcription" }).route.kind).toBe("inline")
    expect(assemblyai({ apiKey: "fixture" }).model("universal-3-5-pro").route.kind).toBe("queued")
  })

  test("provider kind accessors build each kind's model on its first API unless one is named", () => {
    const gpt = openai({ apiKey: "fixture" })
    expect(gpt.image("gpt-image-2")).toBeInstanceOf(ImageModel)
    expect(gpt.image("gpt-image-2").route.id).toBe("openai-images")
    expect(gpt.speech("gpt-4o-mini-tts").route.id).toBe("openai-speech")
    expect(gpt.transcription("gpt-4o-transcribe").route.id).toBe("openai-transcription")
    expect(gpt.decision("gpt-6-luna").route.id).toBe("openai-decisions")
    expect(gpt.embedding("text-embedding-3-small").route.id).toBe("openai-embeddings")
    expect(google({ apiKey: "fixture" }).video("veo-3.1-generate-preview").route.id).toBe("google-interactions-video")
    expect(vercelAIGateway().decision("typesafe-ai/jev", { api: "openai-decisions" }).route.id).toBe("openai-decisions")
    expect(elevenlabs({ apiKey: "fixture" }).transcription("scribe_v2").route.id).toBe("elevenlabs-transcription")
    expect(Object.keys(xai({ apiKey: "fixture" })).filter((key) => key !== "model")).toEqual([
      "image",
      "video",
      "id",
      "apis",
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
