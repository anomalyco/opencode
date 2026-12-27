import { describe, expect, spyOn } from "bun:test"
import { gunzipSync, zstdDecompressSync } from "node:zlib"
import { Effect, Stream } from "effect"
import { Headers, HttpClientRequest } from "effect/http"
import { ai, type RequestEncoding } from "../src/effect.js"
import { OpenResponsesChannel } from "../src/protocols/open-responses-channel.js"
import { openai } from "../src/providers/openai.js"
import { Auth } from "../src/route/auth.js"
import { dynamicResponse } from "./lib/http.js"
import { deltaChunk, finishChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"
import { it } from "./lib/effect.js"
import { session, through } from "./lib/websocket.js"

const model = openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-4.1-mini", {
  api: "chat-completions",
})

const send = (prompt: string, encoding?: RequestEncoding) =>
  Effect.gen(function* () {
    const seen: { encoding: string | null; body: Uint8Array }[] = []
    const server = dynamicResponse((input) =>
      Effect.gen(function* () {
        const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
        seen.push({
          encoding: web.headers.get("content-encoding"),
          body: new Uint8Array(yield* Effect.promise(() => web.arrayBuffer())),
        })
        return input.respond(sseEvents(deltaChunk({ role: "assistant", content: "Hi" }), finishChunk("stop")), {
          headers: { "content-type": "text/event-stream" },
        })
      }),
    )
    yield* ai
      .generate(ai.request({ model, prompt, http: encoding ? { encoding } : undefined }))
      .pipe(Effect.provide(server))
    return seen[0]
  })

describe("HTTP request encoding", () => {
  it.effect("compresses the JSON body with the requested encoding", () =>
    Effect.gen(function* () {
      const zstd = yield* send("Hello", "zstd")
      expect(zstd.encoding).toBe("zstd")
      expect(JSON.parse(zstdDecompressSync(zstd.body).toString())).toMatchObject({ model: "gpt-4.1-mini" })

      const gzip = yield* send("Hello", "gzip")
      expect(gzip.encoding).toBe("gzip")
      expect(JSON.parse(gunzipSync(gzip.body).toString())).toMatchObject({ model: "gpt-4.1-mini" })
    }),
  )

  it.effect("sends plain JSON when unset or none", () =>
    Effect.gen(function* () {
      for (const sent of [yield* send("Hello"), yield* send("Hello", "none")]) {
        expect(sent.encoding).toBeNull()
        expect(JSON.parse(new TextDecoder().decode(sent.body))).toMatchObject({ model: "gpt-4.1-mini" })
      }
    }),
  )

  it.effect("compresses JSON bodies on media, decision, and embedding routes", () =>
    Effect.gen(function* () {
      const provider = openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" })
      const sendEmbedding = (encoding?: RequestEncoding) =>
        Effect.gen(function* () {
          const seen: { encoding: string | null; body: Uint8Array }[] = []
          const server = dynamicResponse((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              seen.push({
                encoding: web.headers.get("content-encoding"),
                body: new Uint8Array(yield* Effect.promise(() => web.arrayBuffer())),
              })
              return input.respond(JSON.stringify({ data: [{ embedding: [0.1], index: 0 }] }), {
                headers: { "content-type": "application/json" },
              })
            }),
          )
          yield* ai.embedding
            .generate({
              model: provider.embedding("text-embedding-3-small"),
              values: ["hi"],
              http: encoding ? { encoding } : undefined,
            })
            .pipe(Effect.provide(server))
          return seen[0]
        })

      const gzip = yield* sendEmbedding("gzip")
      expect(gzip.encoding).toBe("gzip")
      expect(JSON.parse(gunzipSync(gzip.body).toString())).toMatchObject({ model: "text-embedding-3-small" })

      const zstd = yield* sendEmbedding("zstd")
      expect(zstd.encoding).toBe("zstd")
      expect(JSON.parse(zstdDecompressSync(zstd.body).toString())).toMatchObject({ model: "text-embedding-3-small" })

      const plain = yield* sendEmbedding("none")
      expect(plain.encoding).toBeNull()
      expect(JSON.parse(new TextDecoder().decode(plain.body))).toMatchObject({ model: "text-embedding-3-small" })
    }),
  )

  it.effect("defers Responses HTTP fallback serialization and zstd compression until fallback", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => spyOn(process.getBuiltinModule("node:zlib"), "zstdCompress")),
      (zstdSpy) =>
        Effect.gen(function* () {
          const responsesModel = openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-5")
          const request = ai.request({ model: responsesModel, prompt: "Hello", http: { encoding: "zstd" } })
          const completed = { type: "response.completed", response: { id: "resp_1" } }

          const captureServer = (seen: { encoding: string | null; contentType: string | null; body: Uint8Array }[]) =>
            dynamicResponse((input) =>
              Effect.gen(function* () {
                const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                seen.push({
                  encoding: web.headers.get("content-encoding"),
                  contentType: web.headers.get("content-type"),
                  body: new Uint8Array(yield* Effect.promise(() => web.arrayBuffer())),
                })
                return input.respond(sseEvents(completed), { headers: { "content-type": "text/event-stream" } })
              }),
            )

          // Successful WebSocket turn: no zstd compression and no HTTP request.
          yield* ai.generate(request, { webSocket: session }).pipe(
            Effect.provideContext(
              through({
                execute: () =>
                  Effect.succeed({
                    frames: Stream.make(JSON.stringify(completed)),
                    complete: Effect.void,
                  }),
              }),
            ),
            Effect.provide(dynamicResponse(() => Effect.die("unexpected HTTP request"))),
          )
          expect(zstdSpy).toHaveBeenCalledTimes(0)

          // WebSocket fallback: compresses lazily and memoizes across repeated fallback() calls.
          const fallbackSeen: { encoding: string | null; contentType: string | null; body: Uint8Array }[] = []
          yield* ai.generate(request, { webSocket: session }).pipe(
            Effect.provideContext(
              through({
                execute: (exchange) =>
                  Effect.gen(function* () {
                    expect(zstdSpy).toHaveBeenCalledTimes(0)
                    yield* Stream.runDrain(exchange.fallback())
                    return { frames: exchange.fallback(), complete: Effect.void }
                  }),
              }),
            ),
            Effect.provide(captureServer(fallbackSeen)),
          )
          expect(zstdSpy).toHaveBeenCalledTimes(1)
          expect(fallbackSeen).toHaveLength(2)

          // Non-WebSocket HTTP: compresses and produces the exact same request as fallback.
          const httpSeen: { encoding: string | null; contentType: string | null; body: Uint8Array }[] = []
          yield* ai.generate(request).pipe(Effect.provide(captureServer(httpSeen)))
          expect(zstdSpy).toHaveBeenCalledTimes(2)
          expect(httpSeen).toHaveLength(1)
          expect(httpSeen[0].encoding).toBe("zstd")
          expect(fallbackSeen[0]).toEqual(httpSeen[0])
          expect(JSON.parse(zstdDecompressSync(fallbackSeen[0].body).toString())).toMatchObject({ model: "gpt-5" })
        }),
      (zstdSpy) => Effect.sync(() => zstdSpy.mockRestore()),
    ),
  )

  it.effect("defers body serialization on WebSocket turns unless auth reads the body", () =>
    Effect.gen(function* () {
      const responsesModel = openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-5")
      const request = ai.request({ model: responsesModel, prompt: "Hello" })
      const channel = OpenResponsesChannel.transport<Record<string, unknown>>({ id: "test", name: "Test" })
      const webSocket = { execute: () => Effect.die("unused") }
      const body = { model: "gpt-5", stream: true, input: [] }

      let encodes = 0
      const encodeBody = (value: Record<string, unknown>) => {
        encodes += 1
        return JSON.stringify(value)
      }

      // Bodyless auth (bearer, none, remove, and compositions) skips encodeBody during prepare.
      yield* channel.prepare({
        body,
        request,
        endpoint: { baseURL: "https://api.openai.test/v1", path: "/responses" },
        auth: Auth.bearer("test").andThen(Auth.remove("x-unused")),
        encodeBody,
        webSocket,
      })
      expect(encodes).toBe(0)

      // Custom auth (including when composed via andThen) still gets the eagerly serialized body.
      let seenBody: string | undefined
      const signer = Auth.custom((input) => {
        seenBody = input.body
        return Effect.succeed(Headers.set(input.headers, "x-sig", "ok"))
      })
      yield* channel.prepare({
        body,
        request,
        endpoint: { baseURL: "https://api.openai.test/v1", path: "/responses" },
        auth: Auth.bearer("test").andThen(signer),
        encodeBody,
        webSocket,
      })
      expect(encodes).toBe(1)
      expect(seenBody).toBe(JSON.stringify(body))

      // Non-WebSocket prepare stays eager.
      yield* channel.prepare({
        body,
        request,
        endpoint: { baseURL: "https://api.openai.test/v1", path: "/responses" },
        auth: Auth.bearer("test"),
        encodeBody,
      })
      expect(encodes).toBe(2)
    }),
  )
})
