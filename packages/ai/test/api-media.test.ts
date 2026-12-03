import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { Api } from "../src/api.js"
import { DecisionModel } from "../src/decision.js"
import { AI, ai, Media, type EmbeddingModel } from "../src/effect.js"
import { ImageModel } from "../src/image.js"
import { SpeechModel } from "../src/speech.js"
import { TranscriptionModel } from "../src/transcription.js"
import { VideoModel } from "../src/video.js"
import { CartesiaSpeech } from "../src/protocols/cartesia-speech.js"
import { OpenAIDecisions } from "../src/protocols/openai-decisions.js"
import { OpenAIEmbeddings } from "../src/protocols/openai-embeddings.js"
import { Auth } from "../src/route/auth.js"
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

describe("media Api.bind", () => {
  it.effect("names the model after the API and the provider it binds to", () =>
    Effect.sync(() => {
      const model = Api.bind(CartesiaSpeech.api.with({ baseURL, auth }), "proxy").model({ id: "sonic" })
      expect(String(model.provider)).toBe("proxy")
      expect(model.route.id).toBe("cartesia-speech")
    }),
  )

  it.effect("splits embedding requests by the API's maxValues", () =>
    Effect.gen(function* () {
      const binding = Api.bind(OpenAIEmbeddings.api.with({ baseURL, auth, maxValues: 2 }), "openai")
      const calls = yield* sent(binding.model({ id: "test-model" }))
      expect(calls.map((call) => JSON.parse(call.body).input)).toEqual([["one", "two"], ["three"]])
    }),
  )

  it.effect("picks maxValues by model ID", () =>
    Effect.gen(function* () {
      const binding = Api.bind(
        OpenAIEmbeddings.api.with({ baseURL, auth, maxValues: (id) => (id === "one-at-a-time" ? 1 : undefined) }),
        "openai",
      )
      expect((yield* sent(binding.model({ id: "one-at-a-time" }))).length).toBe(3)
      expect((yield* sent(binding.model({ id: "batched" }))).length).toBe(1)
    }),
  )

  it.effect("sends the API's query and headers under the model's", () =>
    Effect.gen(function* () {
      const api = { ...CartesiaSpeech.api, headers: { "Cartesia-Version": "api", "x-pin": "api" } }.with({
        baseURL,
        auth,
        query: { v: "2" },
        headers: { "x-pin": "host" },
      })
      const model = Api.bind(api, "proxy").model({ id: "sonic", transport: { http: { headers: { "x-model": "1" } } } })
      const calls = yield* sent(model)
      expect(new URL(calls[0]?.url ?? "").searchParams.get("v")).toBe("2")
      expect(calls[0]?.headers).toMatchObject({ "cartesia-version": "api", "x-pin": "host", "x-model": "1" })
    }),
  )

  it.effect("sends the API's query and headers on decision and embedding APIs", () =>
    Effect.gen(function* () {
      const binding = Api.bind(
        { ...OpenAIDecisions.api, headers: { "x-version": "1", "x-pin": "api" } }.with({
          baseURL,
          auth,
          query: { v: "2" },
          headers: { "x-pin": "host" },
        }),
        "openai",
      )
      const calls = yield* sent(binding.model({ id: "test-model" }))
      expect(calls[0]?.url).toBe(`${baseURL}/decisions?v=2`)
      expect(calls[0]?.headers).toMatchObject({ "x-version": "1", "x-pin": "host" })
    }),
  )

  it.effect("reads an effect base URL when the request is sent", () =>
    Effect.gen(function* () {
      const binding = Api.bind(OpenAIEmbeddings.api.with({ baseURL: Effect.succeed(baseURL), auth }), "openai")
      expect((yield* sent(binding.model({ id: "test-model" })))[0]?.url).toBe(`${baseURL}/embeddings`)
    }),
  )
})
