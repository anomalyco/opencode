import { describe, expect, test } from "bun:test"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { Effect } from "effect"
import { AI, AIError, StreamEvent, Media, Message, type FetchMiddleware } from "../src/index.js"
import { AssemblyAI } from "../src/providers/assemblyai.js"
import { OpenAI } from "../src/providers/openai.js"
import { XAI } from "../src/providers/xai.js"
import { handlerFetch } from "./lib/http.js"
import { sseEvents } from "./lib/sse.js"

// Every Promise method that talks to a provider must send its requests through the caller's `middleware`. The
// Promise client runs the Effect API under `AI.withMiddleware`, so this covers the Effect side too.
// Adding a method to the client fails "lists every method" until it is listed here: as a provider call, with a way to
// call it, or as a local helper.

const openai = OpenAI.openai({ apiKey: "test", baseURL: "https://openai.test/v1" })
const video = XAI.xai({ apiKey: "test", baseURL: "https://xai.test/v1" }).video("grok-imagine-video-1.5", {
  api: "xai-video",
})
const transcription = AssemblyAI.assemblyai({ apiKey: "test", baseURL: "https://assemblyai.test" }).transcription(
  "universal-2",
  { api: "assemblyai-transcription" },
)
const audio = Media.bytes(Uint8Array.from([0x49, 0x44, 0x33, 1, 2, 3]), "audio/mpeg")
const image = openai.image("gpt-image-2", { api: "openai-images" })
const chat = { model: openai.model("gpt-4o-mini", { api: "chat-completions" }), prompt: "Hello" }

type Client = ReturnType<typeof AI.make>
type Call = (ai: Client, middleware: FetchMiddleware) => Promise<unknown> | AsyncIterable<unknown>

const providerCalls: Record<string, Call> = {
  generate: (ai, middleware) => ai.generate(chat, { middleware }),
  text: (ai, middleware) => ai.text(chat, { middleware }),
  object: (ai, middleware) => ai.object({ ...chat, schema: { type: "object" } }, { middleware }),
  stream: (ai, middleware) => ai.stream(chat, { middleware }),
  loop: (ai, middleware) => ai.loop(chat, { middleware }),
  compact: (ai, middleware) =>
    ai.compact(ai.request({ model: openai.model("gpt-5"), prompt: "Hello" }), { middleware }),
  "image.generate": (ai, middleware) => ai.image.generate({ model: image, prompt: "A lighthouse" }, { middleware }),
  "image.stream": (ai, middleware) => ai.image.stream({ model: image, prompt: "A lighthouse" }, { middleware }),
  "image.start": (ai, middleware) => ai.image.start({ model: image, prompt: "A lighthouse" }, { middleware }),
  "image.status": (ai, middleware) => ai.image.status(image, "job", { middleware }),
  "image.result": (ai, middleware) => ai.image.result(image, "job", { middleware }),
  "image.cancel": (ai, middleware) => ai.image.cancel(image, "job", { middleware }),
  "decision.generate": (ai, middleware) =>
    ai.decision.generate(
      {
        model: openai.decision("gpt-6-luna", { api: "openai-decisions" }),
        input: "Is this a greeting? hello",
        questions: [{ name: "greeting", type: "choice", instructions: "Greeting?", choices: [{ value: true }] }],
      },
      { middleware },
    ),
  "embedding.generate": (ai, middleware) =>
    ai.embedding.generate(
      { model: openai.embedding("text-embedding-3-small", { api: "openai-embeddings" }), values: ["hello"] },
      { middleware },
    ),
  "video.generate": (ai, middleware) => ai.video.generate({ model: video, prompt: "A balloon" }, { middleware }),
  "video.stream": (ai, middleware) => ai.video.stream({ model: video, prompt: "A balloon" }, { middleware }),
  "video.start": (ai, middleware) => ai.video.start({ model: video, prompt: "A balloon" }, { middleware }),
  "video.status": (ai, middleware) => ai.video.status(video, "job", { middleware }),
  "video.result": (ai, middleware) => ai.video.result(video, "job", { middleware }),
  "video.cancel": (ai, middleware) => ai.video.cancel(video, "job", { middleware }),
  "speech.generate": (ai, middleware) =>
    ai.speech.generate(
      { model: openai.speech("gpt-4o-mini-tts", { api: "openai-speech" }), text: "Hello" },
      { middleware },
    ),
  "speech.stream": (ai, middleware) =>
    ai.speech.stream(
      { model: openai.speech("gpt-4o-mini-tts", { api: "openai-speech" }), text: "Hello" },
      { middleware },
    ),
  "transcription.generate": (ai, middleware) =>
    ai.transcription.generate({ model: transcription, audio }, { middleware }),
  "transcription.stream": (ai, middleware) => ai.transcription.stream({ model: transcription, audio }, { middleware }),
  "transcription.start": (ai, middleware) => ai.transcription.start({ model: transcription, audio }, { middleware }),
  "transcription.status": (ai, middleware) => ai.transcription.status(transcription, "tr_1", { middleware }),
  "transcription.result": (ai, middleware) => ai.transcription.result(transcription, "tr_1", { middleware }),
  "transcription.cancel": (ai, middleware) => ai.transcription.cancel(transcription, "tr_1", { middleware }),
}

// No provider request of their own: request builders, local folds and asset helpers. Downloads use the asset's own
// `middleware` instead (see `Media.Asset`).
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
  "dispose",
]

const methods = (value: object, prefix = ""): Array<string> =>
  Object.entries(value).flatMap(([key, entry]) => {
    if (typeof entry === "function") return [`${prefix}${key}`]
    if (typeof entry === "object" && entry !== null) return methods(entry, `${prefix}${key}.`)
    return []
  })

const settle = async (result: Promise<unknown> | AsyncIterable<unknown>) => {
  if (Symbol.asyncIterator in result) {
    for await (const _ of result) break
    return
  }
  await result
}

describe("fetch middleware", () => {
  test("lists every method", () => {
    const ai = AI.make()
    expect(methods(ai).toSorted()).toEqual([...Object.keys(providerCalls), ...local].toSorted())
  })

  for (const [name, call] of Object.entries(providerCalls))
    test(`${name} sends its requests through the caller's middleware`, async () => {
      const hooked: Array<string> = []
      const unhooked: Array<string> = []
      const ai = AI.make({
        fetch: handlerFetch((input) =>
          Effect.sync(() => unhooked.push(input.request.url)).pipe(Effect.andThen(Effect.die("unhooked request"))),
        ),
      })
      // Answers 400 so the call stops at once: a transport failure would be retried.
      const middleware: FetchMiddleware = async (request) => {
        hooked.push(request.url)
        return new Response("{}", { status: 400 })
      }
      const error = await settle(call(ai, middleware)).then(
        () => undefined,
        (error: unknown) => error,
      )
      await ai.dispose()
      expect(unhooked).toEqual([])
      // A route that can't do the operation (no queued image route ships, xAI and AssemblyAI can't cancel) fails before any request.
      if (error instanceof AIError && error.reason._tag === "UnsupportedOperation") return
      expect(hooked.length).toBeGreaterThan(0)
    })

  test("forwards a changed request and returns the provider's response for inspection", async () => {
    const headers: Array<string | null> = []
    const ai = AI.make({
      fetch: chatFetch((request) => {
        headers.push(request.headers.get("x-user"))
        return new Response(chatBody, { headers: { "content-type": "text/event-stream", "x-request-id": "req_1" } })
      }),
    })
    const seen: Array<string> = []
    const response = await ai.generate(chat, {
      middleware: async (request, next) => {
        request.headers.set("x-user", "user-1")
        const response = await next(request)
        seen.push(`${response.status} ${response.headers.get("x-request-id")}`)
        return response
      },
    })
    await ai.dispose()
    expect(headers).toEqual(["user-1"])
    expect(seen).toEqual(["200 req_1"])
    expect(Message.text(response.message)).toBe("Hello world")
  })

  test("client middleware wraps every call, outside the call's own", async () => {
    const order: Array<string> = []
    const ai = AI.make({
      fetch: chatFetch((request) => {
        order.push(`fetch ${request.headers.get("x-client")} ${request.headers.get("x-call")}`)
        return new Response(chatBody, { headers: { "content-type": "text/event-stream" } })
      }),
      middleware: async (request, next) => {
        order.push(`client ${request.headers.get("x-call")}`)
        request.headers.set("x-client", "1")
        return next(request)
      },
    })
    await ai.generate(chat)
    await ai.generate(chat, {
      middleware: (request, next) => {
        order.push("call")
        request.headers.set("x-call", "1")
        return next(request)
      },
    })
    await ai.dispose()
    expect(order).toEqual(["client null", "fetch 1 null", "client null", "call", "fetch 1 1"])
  })

  test("streams the response body through without buffering it", async () => {
    // Sends one delta and never finishes, so a buffered body would never yield it.
    const ai = AI.make({
      fetch: chatFetch(
        () =>
          new Response(
            new ReadableStream({
              start: (controller) =>
                controller.enqueue(
                  new TextEncoder().encode(
                    `data: ${JSON.stringify({ choices: [{ delta: { content: "Hello" } }] })}\n\n`,
                  ),
                ),
            }),
            { headers: { "content-type": "text/event-stream" } },
          ),
      ),
    })
    const deltas: Array<string> = []
    for await (const event of ai.stream(chat, { middleware: (request, next) => next(request) })) {
      if (event.type !== "text-delta") continue
      deltas.push(event.text)
      break
    }
    await ai.dispose()
    expect(deltas).toEqual(["Hello"])
  })

  test("aborts the request it hands the middleware when the call is aborted", async () => {
    const ai = AI.make({ fetch: chatFetch(() => new Response(chatBody)) })
    const controller = new AbortController()
    const reason = new Error("mine")
    const observed = Promise.withResolvers<boolean>()
    const failure = await ai
      .generate(chat, {
        signal: controller.signal,
        middleware: (request) =>
          new Promise((_, reject) => {
            request.signal.addEventListener("abort", () => {
              observed.resolve(request.signal.aborted)
              reject(request.signal.reason)
            })
            controller.abort(reason)
          }),
      })
      .catch((error: unknown) => error)
    expect(failure).toBe(reason)
    expect(await observed.promise).toBe(true)
    await ai.dispose()
  })
})

describe("Media fetch middleware", () => {
  test("a url asset downloads through its own fetch middleware, not the caller's", async () => {
    const headers: Array<string | null> = []
    const ai = AI.make({
      fetch: chatFetch((request) => {
        headers.push(request.headers.get("authorization"))
        return new Response(Uint8Array.from([1, 2, 3]))
      }),
    })
    const asset = Media.url("https://cdn.test/a.png", {
      middleware: (request, next) => {
        request.headers.set("authorization", "Bearer asset")
        return next(request)
      },
    })
    const caller: FetchMiddleware = (request, next) => {
      request.headers.set("authorization", "Bearer caller")
      return next(request)
    }
    expect(await ai.bytes(asset, {})).toEqual(Uint8Array.from([1, 2, 3]))
    // @ts-expect-error Asset reads take no caller middleware.
    expect(await ai.bytes(asset, { middleware: caller })).toEqual(Uint8Array.from([1, 2, 3]))
    await ai.dispose()
    // The second read is cached, so only one download happens.
    expect(headers).toEqual(["Bearer asset"])
  })

  test("client middleware wraps a url asset's own middleware", async () => {
    const order: Array<string> = []
    const ai = AI.make({
      fetch: chatFetch(() => {
        order.push("fetch")
        return new Response(Uint8Array.from([1]))
      }),
      middleware: (request, next) => {
        order.push("client")
        return next(request)
      },
    })
    const asset = Media.url("https://cdn.test/a.png", {
      middleware: (request, next) => {
        order.push("asset")
        return next(request)
      },
    })
    await ai.bytes(asset)
    await ai.dispose()
    expect(order).toEqual(["client", "asset", "fetch"])
  })

  test("streams a download through the middleware without buffering it", async () => {
    const ai = AI.make({
      fetch: chatFetch(
        () =>
          new Response(
            new ReadableStream({
              start: (controller) => {
                controller.enqueue(Uint8Array.from([1, 2]))
                controller.enqueue(Uint8Array.from([3]))
                controller.close()
              },
            }),
          ),
      ),
    })
    const unread: Array<boolean> = []
    const asset = Media.url("https://cdn.test/a.bin", {
      middleware: async (request, next) => {
        const response = await next(request)
        unread.push(response.bodyUsed)
        return new Response(
          response.body?.pipeThrough(
            new TransformStream<Uint8Array, Uint8Array>({
              transform: (chunk, controller) => controller.enqueue(chunk.map((byte) => byte * 10)),
            }),
          ),
        )
      },
    })
    const dir = await mkdtemp(join(tmpdir(), "ai-media-middleware-"))
    try {
      await ai.write(asset, join(dir, "a.bin"))
      expect(await Bun.file(join(dir, "a.bin")).bytes()).toEqual(Uint8Array.from([10, 20, 30]))
      expect(unread).toEqual([false])
    } finally {
      await rm(dir, { recursive: true })
      await ai.dispose()
    }
  })
})

const chatBody = sseEvents(
  { choices: [{ delta: { content: "Hello" } }] },
  { choices: [{ delta: { content: " world" } }] },
  { choices: [{ delta: {}, finish_reason: "stop" }] },
)

const chatFetch = (respond: (request: Request) => Response) =>
  Object.assign(async (input: RequestInfo | URL, init?: RequestInit) => respond(new Request(input, init)), {
    preconnect: globalThis.fetch.preconnect,
  })
