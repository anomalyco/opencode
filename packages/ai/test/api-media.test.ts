import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { Api } from "../src/api.js"
import { DecisionModel } from "../src/decision.js"
import { AI, ai, Media, type EmbeddingModel } from "../src/effect.js"
import { ImageModel } from "../src/image.js"
import { SpeechModel } from "../src/speech.js"
import { TranscriptionModel } from "../src/transcription.js"
import { VideoModel } from "../src/video.js"
import { AlibabaImages } from "../src/protocols/alibaba-images.js"
import { AssemblyAITranscription } from "../src/protocols/assemblyai-transcription.js"
import { CartesiaSpeech } from "../src/protocols/cartesia-speech.js"
import { CloudflareRunDecisions } from "../src/protocols/cloudflare-run-decisions.js"
import { CloudflareWorkersAIImages } from "../src/protocols/cloudflare-workers-ai-images.js"
import { DeepgramSpeech } from "../src/protocols/deepgram-speech.js"
import { DeepgramTranscription } from "../src/protocols/deepgram-transcription.js"
import { ElevenLabsSpeech } from "../src/protocols/elevenlabs-speech.js"
import { ElevenLabsTranscription } from "../src/protocols/elevenlabs-transcription.js"
import { GoogleDecisions } from "../src/protocols/google-decisions.js"
import { GoogleEmbedContent } from "../src/protocols/google-embed-content.js"
import { GoogleImages } from "../src/protocols/google-images.js"
import { GoogleInteractionsVideo } from "../src/protocols/google-interactions-video.js"
import { GoogleSpeech } from "../src/protocols/google-speech.js"
import { GoogleTranscription } from "../src/protocols/google-transcription.js"
import { GoogleVertexEmbedContent } from "../src/protocols/google-vertex-embed-content.js"
import { GoogleVertexPredictEmbeddings } from "../src/protocols/google-vertex-predict-embeddings.js"
import { MetaImages } from "../src/protocols/meta-images.js"
import { MiniMaxImages } from "../src/protocols/minimax-images.js"
import { MiniMaxVideo } from "../src/protocols/minimax-video.js"
import { OpenAIDecisions } from "../src/protocols/openai-decisions.js"
import { OpenAIEmbeddings } from "../src/protocols/openai-embeddings.js"
import { OpenAIImages } from "../src/protocols/openai-images.js"
import { OpenAISpeech } from "../src/protocols/openai-speech.js"
import { OpenAITranscription } from "../src/protocols/openai-transcription.js"
import { OpenRouterVideo } from "../src/protocols/openrouter-video.js"
import { SeedanceVideo } from "../src/protocols/seedance-video.js"
import { SystemOne } from "../src/protocols/system-one.js"
import { XAIImages } from "../src/protocols/xai-images.js"
import { XAIVideo } from "../src/protocols/xai-video.js"
import { ZAIImages } from "../src/protocols/zai-images.js"
import { GoogleVertex } from "../src/providers.js"
import { Auth } from "../src/route/auth.js"
import type { DecisionRoute } from "../src/route/decision.js"
import type { EmbeddingRoute } from "../src/route/embedding.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"

const baseURL = "https://media.test/v1"
const auth = Auth.bearer("fixture")

type Model = ImageModel | SpeechModel | TranscriptionModel | VideoModel | DecisionModel | EmbeddingModel

// Every request is answered with a 400, so each case only compares what the two models sent.
interface Options {
  readonly id?: string
  /** Deepgram picks the voice by model id and rejects `voice`. */
  readonly voice?: boolean
}

const sent = (model: Model, options: Options = {}) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* run(model, options).pipe(
      Effect.exit,
      Effect.provide(
        AI.layer.pipe(
          Layer.provide(
            dynamicResponse((input) => observe(calls, input).pipe(Effect.as(input.respond("{}", { status: 400 })))),
          ),
        ),
      ),
    )
    return calls.map(normalize)
  })

const run = (model: Model, options: Options): Effect.Effect<unknown, unknown, AI.Service> => {
  if (model instanceof ImageModel) return ai.image.generate({ model, prompt: "A red circle" })
  if (model instanceof SpeechModel)
    return ai.experimental.speech.generate({
      model,
      text: "Hello",
      voice: options.voice === false ? undefined : "voice-1",
    })
  if (model instanceof TranscriptionModel)
    return ai.experimental.transcription.generate({
      model,
      audio: Media.bytes(Uint8Array.from([1, 2, 3]), "audio/mpeg"),
    })
  if (model instanceof VideoModel) return ai.video.start({ model, prompt: "A red circle" })
  if (model instanceof DecisionModel)
    return ai.decision.generate({
      model,
      input: [{ type: "text", text: "The sky is red." }],
      questions: [{ name: "red", type: "predicate", instructions: "Is the sky red?" }],
    })
  return ai.embedding.generate({ model, values: ["one", "two", "three"] })
}

// Trace headers differ per request and multipart boundaries per body.
const normalize = (call: Call) => {
  const replace = (text: string) => text.replaceAll(/WebKitFormBoundary\w+/g, "BOUNDARY")
  return {
    method: call.method,
    url: call.url,
    headers: Object.fromEntries(
      [...call.headers.entries()]
        .filter(([name]) => name !== "b3" && name !== "traceparent")
        .map(([name, value]) => [name, replace(value)]),
    ),
    body: replace(call.body),
  }
}

const mediaHost = (protocol: { readonly id: string; readonly provider: string }) => ({
  provider: protocol.provider,
  diagnosticID: protocol.id,
  baseURL,
  auth,
})

const media = [
  ["AlibabaImages", AlibabaImages],
  ["CloudflareWorkersAIImages", CloudflareWorkersAIImages],
  ["GoogleImages", GoogleImages],
  ["MetaImages", MetaImages],
  ["MiniMaxImages", MiniMaxImages],
  ["OpenAIImages", OpenAIImages],
  ["XAIImages", XAIImages],
  ["ZAIImages", ZAIImages],
  ["CartesiaSpeech", CartesiaSpeech],
  ["DeepgramSpeech", DeepgramSpeech, { voice: false }],
  ["ElevenLabsSpeech", ElevenLabsSpeech],
  ["GoogleSpeech", GoogleSpeech],
  ["OpenAISpeech", OpenAISpeech],
  ["AssemblyAITranscription", AssemblyAITranscription],
  ["DeepgramTranscription", DeepgramTranscription],
  ["ElevenLabsTranscription", ElevenLabsTranscription],
  ["GoogleTranscription", GoogleTranscription, { id: "gemini-3.5-transcribe" }],
  ["OpenAITranscription", OpenAITranscription],
  ["GoogleInteractionsVideo", GoogleInteractionsVideo],
  ["MiniMaxVideo", MiniMaxVideo],
  ["OpenRouterVideo", OpenRouterVideo],
  ...(["volcengine", "byteplus"] as const).map(
    (provider) =>
      [
        `SeedanceVideo ${provider}`,
        {
          protocol: { id: SeedanceVideo.protocol.id, provider },
          api: SeedanceVideo.api,
          model: (input: { id: string; auth: Auth.Definition; baseURL: string }) =>
            SeedanceVideo.model({ ...input, provider }),
        },
      ] as const,
  ),
  ["XAIVideo", XAIVideo],
] as const satisfies ReadonlyArray<
  readonly [
    string,
    {
      readonly protocol: { readonly id: string; readonly provider: string }
      readonly api: Api.Media
      readonly model: (input: { id: string; auth: Auth.Definition; baseURL: string }) => Model
    },
    Options?,
  ]
>

const json = [
  ["OpenAIDecisions", OpenAIDecisions],
  ["GoogleDecisions", GoogleDecisions],
  ["CloudflareRunDecisions", CloudflareRunDecisions],
  ["SystemOne", SystemOne],
  ["OpenAIEmbeddings", OpenAIEmbeddings],
  ["GoogleEmbedContent", GoogleEmbedContent],
] as const satisfies ReadonlyArray<
  readonly [
    string,
    { readonly route: DecisionRoute.Route | EmbeddingRoute.Route; readonly api: Api.Decision | Api.Embedding },
  ]
>

const jsonHost = (route: DecisionRoute.Route | EmbeddingRoute.Route) => ({
  provider: route.provider,
  diagnosticID: route.id,
  metadataKey: route.providerMetadataKey,
  baseURL,
  auth,
})

// Overloads cannot take the union of both route kinds.
const bindJson = (api: Api.Decision | Api.Embedding, host: Api.MediaHost) =>
  api.kind === "decision" ? Api.bind(api, host) : Api.bind(api, host)

describe("media Api.bind", () => {
  media.forEach(([name, module, options]: (typeof media)[number]) => {
    it.effect(`sends what ${name}.model sends`, () =>
      Effect.gen(function* () {
        const id = options?.id ?? "test-model"
        const bound = Api.bind(module.api, mediaHost(module.protocol)).model({ id })
        const legacy = module.model({ id, auth, baseURL })
        expect(bound.constructor).toBe(legacy.constructor)
        expect(bound.provider).toBe(legacy.provider)
        expect(bound.route.id).toBe(legacy.route.id)
        expect(bound.route.kind).toBe(legacy.route.kind)
        const calls = yield* sent(bound, options)
        expect(calls.length).toBeGreaterThan(0)
        expect(calls).toEqual(yield* sent(legacy, options))
      }),
    )
  })

  json.forEach(([name, module]) => {
    it.effect(`sends what ${name}.route sends`, () =>
      Effect.gen(function* () {
        const route = bindJson(module.api, jsonHost(module.route))
        const legacyRoute = module.route.with({ endpoint: { baseURL }, auth })
        expect(route.id).toBe(legacyRoute.id)
        expect(route.providerMetadataKey).toBe(legacyRoute.providerMetadataKey)
        const calls = yield* sent(route.model({ id: "test-model" }))
        expect(calls.length).toBeGreaterThan(0)
        expect(calls).toEqual(yield* sent(legacyRoute.model({ id: "test-model" })))
      }),
    )
  })

  const vertex = GoogleVertex.configure({ accessToken: "fixture", baseURL })
  const vertexHost = {
    provider: "google-vertex",
    metadataKey: "vertex",
    baseURL,
    auth,
  }
  ;[
    ["text-embedding-005", GoogleVertexPredictEmbeddings.api],
    ["endpoints/123", GoogleVertexPredictEmbeddings.api],
    ["gemini-embedding-2", GoogleVertexEmbedContent.api],
  ].forEach(([id, api]) => {
    it.effect(`sends what the Vertex embedding model sends for ${id}`, () =>
      Effect.gen(function* () {
        const route = Api.bind(api, { ...vertexHost, diagnosticID: api.name })
        const calls = yield* sent(route.model({ id }))
        expect(calls.length).toBeGreaterThan(0)
        expect(calls).toEqual(yield* sent(vertex.embedding(id)))
      }),
    )
  })

  it.effect("splits embedding requests by the API's maxValues", () =>
    Effect.gen(function* () {
      const route = Api.bind({ ...OpenAIEmbeddings.api, maxValues: 2 }, jsonHost(OpenAIEmbeddings.route))
      const calls = yield* sent(route.model({ id: "test-model" }))
      expect(calls.map((call) => JSON.parse(call.body).input)).toEqual([["one", "two"], ["three"]])
    }),
  )

  it.effect("sends the host's provider, query and headers over the API's", () =>
    Effect.gen(function* () {
      const api = { ...CartesiaSpeech.api, headers: { "Cartesia-Version": "api", "x-pin": "api" } }
      const model = Api.bind(api, {
        ...mediaHost(CartesiaSpeech.protocol),
        provider: "proxy",
        query: { v: "2" },
        headers: { "x-pin": "host" },
      }).model({ id: "sonic", transport: { http: { headers: { "x-model": "1" } } } })
      expect(model.provider).toBe("proxy")
      const calls = yield* sent(model)
      expect(new URL(calls[0]?.url ?? "").searchParams.get("v")).toBe("2")
      expect(calls[0]?.headers).toMatchObject({ "cartesia-version": "api", "x-pin": "host", "x-model": "1" })
    }),
  )

  it.effect("sends the host's query and headers on decision and embedding APIs", () =>
    Effect.gen(function* () {
      const route = Api.bind(
        { ...OpenAIDecisions.api, headers: { "x-version": "1", "x-pin": "api" } },
        { ...jsonHost(OpenAIDecisions.route), query: { v: "2" }, headers: { "x-pin": "host" } },
      )
      const calls = yield* sent(route.model({ id: "test-model" }))
      expect(calls[0]?.url).toBe(`${baseURL}/decisions?v=2`)
      expect(calls[0]?.headers).toMatchObject({ "x-version": "1", "x-pin": "host" })
    }),
  )
})
