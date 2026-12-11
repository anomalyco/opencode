import { describe, expect } from "bun:test"
import { Deferred, Duration, Effect, Fiber, Layer, Stream } from "effect"
import * as TestClock from "effect/testing/TestClock"
import { AI, ai, type AIError, Media, Message } from "../src/effect.js"
import { Realtime } from "../src/experimental.js"
import { Auth } from "../src/route/auth.js"
import { mergeTransport, type RequestTimeout } from "../src/schema/index.js"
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
import { bind, languageModel } from "./lib/model.js"

const openai = OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" })
const model = openai.model("gpt-4.1-mini", { api: "chat-completions" })
const video = BytePlus.byteplus({ baseURL: "https://api.byteplus.test/v3", apiKey: "test" }).video("seedance-1-5", {
  api: "seedance-video",
})
const SSE = { headers: { "content-type": "text/event-stream" } }

const silentServer = dynamicResponse(() => Effect.never)
const silentClients = AI.layerWith(handlerLayer(() => Effect.never))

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

      expect(error.reason).toMatchObject({ _tag: "Timeout", operation: "request", scope: "headers" })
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

      expect(error.reason).toMatchObject({ _tag: "Timeout", operation: "read" })
      expect(error.reason.http).toMatchObject({ status: 200 })
      expect(error.reason).toMatchObject({ _tag: "Timeout", scope: "chunk" })
    }),
  )

  it.effect("applies a configured header timeout", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { headers: 1_000 } } }))
        .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("1 second")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Timeout", operation: "request" })
    }),
  )

  it.effect("applies a Duration timeout", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { headers: Duration.seconds(30) } } }))
        .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("29 seconds")
      expect(fiber.pollUnsafe()).toBeUndefined()
      yield* TestClock.adjust("1 second")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Timeout", scope: "headers" })
    }),
  )

  it.effect("reads a duration object as the whole-request timeout", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { seconds: 30 } } }))
        .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("30 seconds")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Timeout", scope: "total" })
    }),
  )

  it.effect("treats a zero whole-request timeout as no limit", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: 0 } }))
        .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("5 minutes")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Timeout", scope: "headers" })
    }),
  )

  it.effect("applies each timeout form to media calls", () =>
    Effect.gen(function* () {
      const image = openai.image("gpt-image-2")
      // Each form, the seconds until it fires, and the phase that fires; a zero total leaves the default header limit.
      const forms: ReadonlyArray<[RequestTimeout, number, "total" | "headers"]> = [
        [Duration.seconds(30), 30, "total"],
        [{ seconds: 30 }, 30, "total"],
        ["30 seconds", 30, "total"],
        [[30, 0], 30, "total"],
        [{ headers: Duration.seconds(30) }, 30, "headers"],
        [0, 300, "headers"],
      ]
      for (const [timeout, seconds, scope] of forms) {
        const fiber = yield* ai.image
          .generate({ model: image, prompt: "A kite", http: { timeout } })
          .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
        yield* TestClock.adjust(Duration.seconds(seconds - 1))
        expect(fiber.pollUnsafe()).toBeUndefined()
        yield* TestClock.adjust("1 second")
        const error = yield* Fiber.join(fiber)

        expect(error.reason).toMatchObject({ _tag: "Timeout", scope })
      }
    }),
  )

  it.effect("rejects a timeout that is not a non-negative duration", () =>
    Effect.gen(function* () {
      for (const timeout of [null, -1, { seconds: -1 }, "soon", { total: { seconds: -1 } }]) {
        const http = { timeout: timeout as RequestTimeout }
        const media = yield* ai.image
          .generate({ model: openai.image("gpt-image-2"), prompt: "A kite", http })
          .pipe(Effect.flip)
        const language = yield* ai.generate({ model, prompt: "Hello", http }).pipe(Effect.flip)

        expect([media.reason._tag, language.reason._tag]).toEqual(["InvalidRequest", "InvalidRequest"])
      }
    }).pipe(Effect.provide(silentServer)),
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

      expect(error.reason).toMatchObject({ _tag: "Timeout", operation: "read" })
      expect(error.reason).toMatchObject({ _tag: "Timeout", scope: "total" })
    }),
  )

  it.effect("bounds the header wait by a shorter whole-request timeout", () =>
    Effect.gen(function* () {
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { total: 1_000, headers: false } } }))
        .pipe(Effect.provide(silentServer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("1 second")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({ _tag: "Timeout", operation: "request" })
      expect(error.reason).toMatchObject({ _tag: "Timeout", scope: "total" })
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
      const options = { http: { timeout } }
      const timedOpenAI = OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" })
      const openaiConnection = {
        baseURL: "https://api.openai.test/v1/",
        auth: Auth.fromAuthentication(Provider.apiKey("OPENAI_API_KEY"), "test"),
      }
      const timedVideo = bind(
        SeedanceVideo.api.with({
          baseURL: "https://api.byteplus.test/v3",
          auth: Auth.fromAuthentication(Provider.apiKey("BYTEPLUS_API_KEY"), "test"),
        }),
        "byteplus",
        { id: "seedance-1-5", options },
      )
      const timedTranscription = bind(
        AssemblyAITranscription.api.with({
          baseURL: "https://assemblyai.test",
          auth: Auth.fromAuthentication(Provider.apiKey("ASSEMBLYAI_API_KEY", { prefix: "" }), "test"),
        }),
        "assemblyai",
        { id: "universal-2", options },
      )
      const timedSpeech = bind(OpenAISpeech.api.with(openaiConnection), "openai", {
        id: "gpt-4o-mini-tts",
        options,
      })
      const audio = Media.bytes(Uint8Array.from([0x49, 0x44, 0x33, 1, 2, 3]), "audio/mpeg")
      const image = bind(OpenAIImages.api.with(openaiConnection), "openai", { id: "gpt-image-2", options })
      const chat = {
        model: languageModel({
          ...timedOpenAI.model("gpt-4.1-mini", { api: "chat-completions" }),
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
        stream: drain(ai.stream(chat)),
        loop: drain(ai.loop(chat)),
        compact: ai.compact(
          ai.request({
            model: languageModel({ ...timedOpenAI.model("gpt-5"), options: { http: { timeout } } }),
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
          model: bind(OpenAIDecisions.api.with(openaiConnection), "openai", { id: "gpt-6-luna", options }),
          input: "hello",
          questions: [{ name: "greeting", type: "choice", instructions: "Greeting?", choices: [{ value: true }] }],
        }),
        "embedding.generate": ai.embedding.generate({
          model: bind(OpenAIEmbeddings.api.with(openaiConnection), "openai", {
            id: "text-embedding-3-small",
            options,
          }),
          values: ["hello"],
        }),
        "video.generate": ai.video.generate({ model: timedVideo, prompt: "A kite" }),
        "video.stream": drain(ai.video.stream({ model: timedVideo, prompt: "A kite" })),
        "video.start": ai.video.start({ model: timedVideo, prompt: "A kite" }),
        "video.status": ai.video.status(timedVideo, "job"),
        "video.result": ai.video.result(timedVideo, "job"),
        "video.cancel": ai.video.cancel(timedVideo, "job"),
        "speech.generate": ai.speech.generate({
          model: timedSpeech,
          text: "Hello",
        }),
        "speech.stream": drain(ai.speech.stream({ model: timedSpeech, text: "Hello" })),
        "transcription.generate": ai.transcription.generate({
          model: timedTranscription,
          audio,
        }),
        "transcription.stream": drain(ai.transcription.stream({ model: timedTranscription, audio })),
        "transcription.start": ai.transcription.start({ model: timedTranscription, audio }),
        "transcription.status": ai.transcription.status(timedTranscription, "tr_1"),
        "transcription.result": ai.transcription.result(timedTranscription, "tr_1"),
        "transcription.cancel": ai.transcription.cancel(timedTranscription, "tr_1"),
      }
      // Asset reads download with the asset's own options, not a model's.
      const local = [
        "bytes",
        "base64",
        "dataUrl",
        "chunks",
        "materialize",
        "file",
        "write",
        "request",
        "collect",
        "canCompact",
        "image.request",
        "decision.request",
        "embedding.request",
        "video.request",
        "speech.request",
        "transcription.request",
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
          if (error.reason._tag === "Unsupported") return
          expect(error.reason).toMatchObject({ _tag: "Timeout", operation: "request" })
        })

      for (const effect of Object.values(calls)) yield* check(effect)
      yield* check(
        Realtime.connect({
          engine: Realtime.engines[1],
          model: "gpt-realtime",
          apiKey: "test",
          transport: { type: "websocket" },
          timeout,
        }),
      )
    }),
  )
})
