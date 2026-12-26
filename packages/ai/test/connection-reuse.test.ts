import { expect } from "bun:test"
import { Effect, Queue, Stream } from "effect"
import { FetchHttpClient } from "effect/http"
import { ai, WebSocket } from "../src/effect.js"
import { OpenAI } from "../src/providers/openai.js"
import { testEffect } from "./lib/effect.js"
import { runtimeLayer } from "./lib/http.js"
import { deltaChunk, finishChunk } from "./lib/openai-chunks.js"
import { sseEvents, sseRaw } from "./lib/sse.js"

const it = testEffect(runtimeLayer(FetchHttpClient.layer))
const encoder = new TextEncoder()

// Sends a whole reply, then `trailing`, and closes the body after `closeAfter`, as providers do when the last bytes
// arrive separately.
const serve = (closeAfter: number, trailing?: string) =>
  Effect.acquireRelease(
    Effect.sync(() => {
      const connections = new Set<number | undefined>()
      const server = Bun.serve({
        hostname: "127.0.0.1",
        port: 0,
        fetch(request, server) {
          connections.add(server.requestIP(request)?.port)
          return new Response(
            new ReadableStream({
              async start(controller) {
                controller.enqueue(encoder.encode(sseEvents(deltaChunk({ content: "Hi" }), finishChunk("stop"))))
                if (trailing !== undefined) {
                  await Bun.sleep(closeAfter)
                  if (!request.signal.aborted) controller.enqueue(encoder.encode(trailing))
                }
                await Bun.sleep(closeAfter)
                if (!request.signal.aborted) controller.close()
              },
            }),
            { headers: { "content-type": "text/event-stream" } },
          )
        },
      })
      const model = OpenAI.openai({ baseURL: `http://127.0.0.1:${server.port}/v1`, apiKey: "test" }).model(
        "gpt-4.1-mini",
        { api: "chat-completions" },
      )
      return { server, connections, model }
    }),
    ({ server }) => Effect.promise(() => server.stop(true)),
  )

it.live("reuses the connection when the body closes after the terminal event", () =>
  Effect.gen(function* () {
    const { connections, model } = yield* serve(20)
    // The pause stands in for the tool call between two steps.
    yield* Effect.forEach([1, 2, 3, 4], () =>
      ai.stream({ model, prompt: "Hello" }).pipe(Stream.runDrain, Effect.andThen(Effect.sleep("100 millis"))),
    )
    expect(connections.size).toBe(1)
  }),
)

it.live("reuses the connection when an invalid event follows the terminal event", () =>
  Effect.gen(function* () {
    const { connections, model } = yield* serve(10, sseRaw("data: {not-json"))
    yield* Effect.forEach([1, 2, 3, 4], () =>
      ai.stream({ model, prompt: "Hello" }).pipe(Stream.runDrain, Effect.andThen(Effect.sleep("100 millis"))),
    )
    expect(connections.size).toBe(1)
  }),
)

it.live("settles a WebSocket exchange before the call returns", () =>
  Effect.gen(function* () {
    const events: string[] = []
    const pool = yield* WebSocket.pool({
      connector: {
        connect: () =>
          Effect.gen(function* () {
            const messages = yield* Queue.unbounded<string>()
            return {
              send: () =>
                Effect.sync(() => {
                  for (const type of ["response.created", "response.completed"])
                    Queue.offerUnsafe(messages, JSON.stringify({ type, response: { id: "resp_1" } }))
                }),
              receive: Stream.fromQueue(messages),
              close: Queue.shutdown(messages),
            }
          }),
      },
      onEvent: (event) => Effect.sync(() => events.push(event.type)),
    })
    const model = OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex")
    yield* ai
      .generate({ model, prompt: "Hello" }, { webSocket: { session: "chat" } })
      .pipe(Effect.provideService(WebSocket.Service, pool))
    expect(events).toEqual(["connect", "send", "terminal"])
    yield* pool.close("chat")
    expect(events).toEqual(["connect", "send", "terminal", "close"])
  }),
)

it.live("aborts the response when the caller stops before the terminal event", () =>
  Effect.gen(function* () {
    const aborted = Promise.withResolvers<void>()
    const server = yield* Effect.acquireRelease(
      Effect.sync(() =>
        Bun.serve({
          hostname: "127.0.0.1",
          port: 0,
          fetch(request) {
            request.signal.addEventListener("abort", () => aborted.resolve())
            return new Response(
              new ReadableStream({
                start: (controller) =>
                  controller.enqueue(encoder.encode(sseRaw(`data: ${JSON.stringify(deltaChunk({ content: "Hi" }))}`))),
              }),
              { headers: { "content-type": "text/event-stream" } },
            )
          },
        }),
      ),
      (server) => Effect.promise(() => server.stop(true)),
    )
    const model = OpenAI.openai({ baseURL: `http://127.0.0.1:${server.port}/v1`, apiKey: "test" }).model(
      "gpt-4.1-mini",
      { api: "chat-completions" },
    )
    yield* ai.stream({ model, prompt: "Hello" }).pipe(Stream.take(1), Stream.runDrain)
    yield* Effect.promise(() => aborted.promise).pipe(Effect.timeout("500 millis"))
  }),
)
