import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Layer, Redacted, Stream } from "effect"
import * as TestClock from "effect/testing/TestClock"
import { AI, ai, type AIError, LanguageModel, Media, Message } from "../src/effect.js"
import { Realtime } from "../src/experimental.js"
import { Api } from "../src/api.js"
import { Auth } from "../src/route/auth.js"
import { RequestExecutor } from "../src/route/executor.js"
import { mergeTransport } from "../src/schema/index.js"
import { Provider } from "../src/provider.js"
import { AssemblyAITranscription } from "../src/protocols/assemblyai-transcription.js"
import { OpenAIDecisions } from "../src/protocols/openai-decisions.js"
import { OpenAIEmbeddings } from "../src/protocols/openai-embeddings.js"
import { OpenAIImages } from "../src/protocols/openai-images.js"
import { OpenAISpeech } from "../src/protocols/openai-speech.js"
import { SeedanceVideo } from "../src/protocols/seedance-video.js"
import { BytePlus } from "../src/providers/byteplus.js"
import { OpenAI } from "../src/providers/openai.js"
import { dynamicResponse, handlerLayer } from "./lib/http.js"
import { deltaChunk, finishChunk } from "./lib/openai-chunks.js"
import { sseEvents, sseRaw } from "./lib/sse.js"
import { it } from "./lib/effect.js"

const openai = OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" })
const model = openai.model("gpt-4.1-mini", { api: "chat-completions" })
const video = BytePlus.byteplus({ baseURL: "https://api.byteplus.test/v3", apiKey: "test" }).model("seedance-1-5", {
  api: "seedance-video",
})
const SSE = { headers: { "content-type": "text/event-stream" } }

const silentServer = dynamicResponse(() => Effect.never)
const silentClients = AI.layerWith(RequestExecutor.layer.pipe(Layer.provide(handlerLayer(() => Effect.never))))

const slowHeadersServer = dynamicResponse((input) =>
  Effect.sleep("10 minutes").pipe(
    Effect.as(input.respond(sseEvents(deltaChunk({ role: "assistant", content: "Hi" }), finishChunk("stop")), SSE)),
  ),
)

// Sends one chunk, then stalls until `resume` releases the rest of the body.
const stalledServer = Effect.gen(function* () {
  const stalled = yield* Deferred.make<void>()
  let resume = () => {}
  const released = new Promise<void>((resolve) => {
    resume = resolve
  })
  const encoder = new TextEncoder()
  const layer = dynamicResponse((input) =>
    Effect.sync(() =>
      input.respond(
        new ReadableStream<Uint8Array>({
          start(controller) {
            controller.enqueue(encoder.encode(sseRaw(`data: ${JSON.stringify(deltaChunk({ content: "Hi" }))}`)))
          },
          async pull(controller) {
            Deferred.doneUnsafe(stalled, Effect.void)
            await released
            controller.enqueue(encoder.encode(sseEvents(finishChunk("stop"))))
            controller.close()
          },
        }),
        SSE,
      ),
    ),
  )
  return { layer, stalled, resume: () => resume() }
})

describe("HTTP transport timeouts", () => {
  it.effect("fails when response headers take longer than five minutes", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello" }))
        .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("5 minutes")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({
        _tag: "Transport",
        transport: "http",
        operation: "request",
        code: "Timeout",
      })
    }),
  )

  it.effect("fails when the response body stalls for fifteen minutes", () =>
    Effect.gen(function* () {
      const server = yield* stalledServer
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello" }))
        .pipe(Effect.provide(server.layer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(server.stalled)
      yield* Effect.yieldNow
      yield* TestClock.adjust("15 minutes")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Transport", transport: "http", operation: "read", code: "Timeout" })
      expect(error.reason.http).toMatchObject({ status: 200 })
    }),
  )

  it.effect("applies a configured header timeout", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { headers: 1_000 } } }))
        .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("1 second")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Transport", operation: "request", code: "Timeout" })
    }),
  )

  it.effect("disables the header timeout with false", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { headers: false } } }))
        .pipe(Effect.provide(slowHeadersServer), Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("10 minutes")
      const response = yield* Fiber.join(fiber)

      expect(Message.text(response.message)).toBe("Hi")
    }),
  )

  it.effect("disables the chunk timeout with false", () =>
    Effect.gen(function* () {
      const server = yield* stalledServer
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { chunk: false } } }))
        .pipe(Effect.provide(server.layer), Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(server.stalled)
      yield* Effect.yieldNow
      yield* TestClock.adjust("10 minutes")
      server.resume()
      const response = yield* Fiber.join(fiber)

      expect(Message.text(response.message)).toBe("Hi")
    }),
  )

  it.effect("applies a whole-request timeout while the body is still streaming", () =>
    Effect.gen(function* () {
      const server = yield* stalledServer
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { total: 60_000, chunk: false } } }))
        .pipe(Effect.provide(server.layer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(server.stalled)
      yield* Effect.yieldNow
      yield* TestClock.adjust("1 minute")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Transport", operation: "read", code: "Timeout" })
    }),
  )

  it.effect("bounds the header wait by a shorter whole-request timeout", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { total: 1_000, headers: false } } }))
        .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("1 second")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Transport", operation: "request", code: "Timeout" })
    }),
  )

  it.effect("merges timeouts with later values winning", () =>
    Effect.sync(() => {
      const merged = mergeTransport(
        { http: { timeout: { total: 5_000, headers: 1_000, chunk: 2_000 } } },
        { http: { headers: { a: "b" } } },
        { http: { timeout: { chunk: false } } },
        { http: { timeout: 3_000 } },
      )

      expect(merged).toMatchObject({
        http: { headers: { a: "b" }, timeout: { total: 3_000, headers: 1_000, chunk: false } },
      })
      expect(mergeTransport({}, undefined)).toEqual({})
    }),
  )

  it.effect("applies provider-configured timeouts to every API method", () =>
    Effect.gen(function* () {
      const timeout = { headers: 1_000 }
      const transport = { http: { timeout } }
      const timedOpenAI = OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" })
      const openaiConnection = {
        baseURL: "https://api.openai.test/v1/",
        auth: Auth.fromAuthentication(Provider.apiKey("OPENAI_API_KEY"), "test"),
      }
      const timedVideo = Api.bind(
        SeedanceVideo.api.with({
          baseURL: "https://api.byteplus.test/v3",
          auth: Auth.fromAuthentication(Provider.apiKey("BYTEPLUS_API_KEY"), "test"),
        }),
        "byteplus",
      ).model({ id: "seedance-1-5", transport })
      const timedTranscription = Api.bind(
        AssemblyAITranscription.api.with({
          baseURL: "https://assemblyai.test",
          auth: Auth.fromAuthentication(Provider.apiKey("ASSEMBLYAI_API_KEY", { prefix: "" }), "test"),
        }),
        "assemblyai",
      ).model({ id: "universal-2", transport })
      const timedSpeech = Api.bind(OpenAISpeech.api.with(openaiConnection), "openai").model({
        id: "gpt-4o-mini-tts",
        transport,
      })
      const audio = Media.bytes(Uint8Array.from([0x49, 0x44, 0x33, 1, 2, 3]), "audio/mpeg")
      const image = Api.bind(OpenAIImages.api.with(openaiConnection), "openai").model({ id: "gpt-image-2", transport })
      const chat = {
        model: LanguageModel.update(timedOpenAI.model("gpt-4.1-mini", { api: "chat-completions" }), {
          options: { http: { timeout } },
        }),
        prompt: "Hello",
      }
      const drain = <A, E, R>(stream: Stream.Stream<A, E, R>) => Stream.runDrain(stream)

      // Every callable method on `ai` must be listed here (as a provider call or a local helper), so a new method
      // cannot ship without timeout coverage.
      const calls: Record<string, Effect.Effect<unknown, AIError, AI.Services>> = {
        generate: ai.generate(chat),
        text: ai.text(chat),
        object: ai.object({ ...chat, schema: { type: "object" } }),
        stream: drain(ai.stream(chat)),
        loop: drain(ai.loop(chat)),
        compact: ai.compact(
          ai.request({
            model: LanguageModel.update(timedOpenAI.model("gpt-5"), { options: { http: { timeout } } }),
            prompt: "Hello",
          }),
        ),
        "image.generate": ai.image.generate({ model: image, prompt: "A kite" }),
        "image.stream": drain(ai.image.stream({ model: image, prompt: "A kite" })),
        "image.start": ai.image.start({ model: image, prompt: "A kite" }),
        "image.status": ai.image.status(image, "job"),
        "image.result": ai.image.result(image, "job"),
        "image.cancel": ai.image.cancel(image, "job"),
        "decision.generate": ai.decision.generate({
          model: Api.bind(OpenAIDecisions.api.with(openaiConnection), "openai").model({ id: "gpt-6-luna", transport }),
          input: "hello",
          questions: [{ name: "greeting", type: "choice", instructions: "Greeting?", choices: [{ value: true }] }],
        }),
        "embedding.generate": ai.embedding.generate({
          model: Api.bind(OpenAIEmbeddings.api.with(openaiConnection), "openai").model({
            id: "text-embedding-3-small",
            transport,
          }),
          values: ["hello"],
        }),
        "video.generate": ai.video.generate({ model: timedVideo, prompt: "A kite" }),
        "video.stream": drain(ai.video.stream({ model: timedVideo, prompt: "A kite" })),
        "video.start": ai.video.start({ model: timedVideo, prompt: "A kite" }),
        "video.status": ai.video.status(timedVideo, "job"),
        "video.result": ai.video.result(timedVideo, "job"),
        "video.cancel": ai.video.cancel(timedVideo, "job"),
        "experimental.speech.generate": ai.experimental.speech.generate({
          model: timedSpeech,
          text: "Hello",
        }),
        "experimental.speech.stream": drain(ai.experimental.speech.stream({ model: timedSpeech, text: "Hello" })),
        "experimental.transcription.generate": ai.experimental.transcription.generate({
          model: timedTranscription,
          audio,
        }),
        "experimental.transcription.stream": drain(
          ai.experimental.transcription.stream({ model: timedTranscription, audio }),
        ),
        "experimental.transcription.start": ai.experimental.transcription.start({ model: timedTranscription, audio }),
        "experimental.transcription.status": ai.experimental.transcription.status(timedTranscription, "tr_1"),
        "experimental.transcription.result": ai.experimental.transcription.result(timedTranscription, "tr_1"),
        "experimental.transcription.cancel": ai.experimental.transcription.cancel(timedTranscription, "tr_1"),
      }
      const local = [
        "request",
        "collect",
        "canCompact",
        "image.request",
        "decision.request",
        "embedding.request",
        "video.request",
        "experimental.speech.request",
        "experimental.transcription.request",
      ]
      const listMethods = (value: object, prefix = ""): Array<string> =>
        Object.entries(value).flatMap(([key, entry]) => {
          if (typeof entry === "function") return [`${prefix}${key}`]
          if (typeof entry === "object" && entry !== null) return listMethods(entry, `${prefix}${key}.`)
          return []
        })
      expect(listMethods(ai).toSorted()).toEqual([...Object.keys(calls), ...local].toSorted())

      const check = (effect: Effect.Effect<unknown, AIError, AI.Services>) =>
        Effect.gen(function* () {
          const fiber = yield* effect.pipe(
            Effect.provide(silentClients),
            Effect.flip,
            Effect.forkChild({ startImmediately: true }),
          )
          // Retried status/result reads make up to 9 attempts with exponential backoff (< 4 min total, still under
          // the 5 min default header timeout), so finishing here proves the 1 s configured timeout applied.
          for (let i = 0; i < 240 && fiber.pollUnsafe() === undefined; i++) yield* TestClock.adjust("1 second")
          const error = yield* Fiber.join(fiber)
          if (error.reason._tag === "UnsupportedOperation") return
          expect(error.reason).toMatchObject({ _tag: "Transport", operation: "request", code: "Timeout" })
        })

      for (const effect of Object.values(calls)) yield* check(effect)
      yield* check(
        Realtime.connect({
          engine: Realtime.engines[1],
          model: "gpt-realtime",
          apiKey: Redacted.make("test"),
          transport: { type: "websocket" },
          timeout,
        }),
      )
    }),
  )
})
