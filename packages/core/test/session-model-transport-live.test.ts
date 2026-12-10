import { describe, expect, test } from "bun:test"
import { AI, ai, Message } from "@opencode/ai/effect"
import { model as openai } from "@opencode/ai/providers/openai"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { WebSocketConstructor } from "@opencode/core/effect/websocket-constructor"
import { Session } from "@opencode/schema/session"
import { Effect, Layer } from "effect"
import { HttpClient } from "effect/http"
import { makeWebSocketServer, type WebSocketServerFixture, type WebSocketServerOptions } from "./lib/websocket-server"

const sessionID = Session.ID.make("ses_live_websocket")

const withServer = <A>(
  options: WebSocketServerOptions,
  effect: (server: WebSocketServerFixture) => Effect.Effect<A, unknown, SessionModelTransport.Service>,
) =>
  Effect.runPromise(
    Effect.gen(function* () {
      const server = yield* makeWebSocketServer(options)
      return yield* effect(server).pipe(Effect.provide(SessionModelTransport.layer))
    }).pipe(Effect.scoped, Effect.provide(WebSocketConstructor.layer)),
  )

describe("SessionModelTransport local WebSocket server", () => {
  test("continues a real Responses connection with only the appended input", async () => {
    const requests: Array<Record<string, unknown>> = []
    await withServer(
      {
        message: (socket, message) => {
          const request = JSON.parse(message.toString())
          requests.push(request)
          const index = requests.length
          const id = `msg_${index}`
          const text = index === 1 ? "Hello" : "Brief"
          const reasoning = { type: "reasoning", id: `rs_${index}`, summary: [], encrypted_content: "stream-encrypted" }
          const item = {
            type: "message",
            id,
            status: "completed",
            role: "assistant",
            content: [{ type: "output_text", text, annotations: [], logprobs: [] }],
          }
          socket.send(JSON.stringify({ type: "response.created", response: { id: `resp_${index}` } }))
          socket.send(JSON.stringify({ type: "response.output_item.done", item: reasoning }))
          socket.send(JSON.stringify({ type: "response.output_item.added", item: { type: "message", id } }))
          socket.send(JSON.stringify({ type: "response.output_text.delta", item_id: id, delta: text }))
          socket.send(JSON.stringify({ type: "response.output_text.done", item_id: id, text }))
          socket.send(
            JSON.stringify({
              type: "response.output_item.done",
              item,
            }),
          )
          socket.send(
            JSON.stringify({
              type: "response.completed",
              response: {
                id: `resp_${index}`,
                output: [{ ...reasoning, encrypted_content: "terminal-encrypted" }, item],
              },
            }),
          )
        },
      },
      (server) =>
        Effect.gen(function* () {
          const transport = yield* SessionModelTransport.Service
          const pooled = transport.context(undefined)
          const model = openai("gpt-5.2", {
            baseURL: server.url.replace(/^ws/, "http").replace(/responses$/, ""),
            apiKey: "local",
          })
          const client = AI.Service
          const layer = AI.layer.pipe(
            Layer.provide(
              Layer.succeed(
                HttpClient.HttpClient,
                HttpClient.make(() => Effect.die("Unexpected HTTP request")),
              ),
            ),
          )

          const first = yield* client
            .use((llm) => llm.generate(ai.request({ model, prompt: "First" }), { webSocket: { session: sessionID } }))
            .pipe(Effect.provide(layer), Effect.provideContext(pooled))
          const second = yield* client
            .use((llm) =>
              llm.generate(
                ai.request({
                  model,
                  messages: [Message.user("First"), first.message, Message.user("Be brief")],
                }),
                { webSocket: { session: sessionID } },
              ),
            )
            .pipe(Effect.provide(layer), Effect.provideContext(pooled))

          expect(Message.text(first.message)).toBe("Hello")
          expect(Message.text(second.message)).toBe("Brief")
          expect(server.state.opens).toBe(1)
          expect(requests[1]).toMatchObject({
            previous_response_id: "resp_1",
            input: [{ role: "user", content: [{ type: "input_text", text: "Be brief" }] }],
          })
        }),
    )
  })

  test("clears a rejected continuation and keeps one provider request per attempt", async () => {
    const requests: Array<Record<string, unknown>> = []
    await withServer(
      {
        message: (socket, message) => {
          requests.push(JSON.parse(message.toString()))
          const index = requests.length
          if (index === 2) {
            socket.send(
              JSON.stringify({
                type: "error",
                error: { code: "previous_response_not_found", message: "Missing response" },
              }),
            )
            return
          }
          const id = `msg_${index}`
          const text = index === 1 ? "Hello" : "Recovered"
          socket.send(JSON.stringify({ type: "response.created", response: { id: `resp_${index}` } }))
          socket.send(JSON.stringify({ type: "response.output_item.added", item: { type: "message", id } }))
          socket.send(JSON.stringify({ type: "response.output_text.delta", item_id: id, delta: text }))
          socket.send(JSON.stringify({ type: "response.output_text.done", item_id: id, text }))
          socket.send(
            JSON.stringify({
              type: "response.output_item.done",
              item: {
                type: "message",
                id,
                role: "assistant",
                content: [{ type: "output_text", text }],
              },
            }),
          )
          socket.send(JSON.stringify({ type: "response.completed", response: { id: `resp_${index}` } }))
        },
      },
      (server) =>
        Effect.gen(function* () {
          const transport = yield* SessionModelTransport.Service
          const pooled = transport.context(undefined)
          const model = openai("gpt-5.2", {
            baseURL: server.url.replace(/^ws/, "http").replace(/responses$/, ""),
            apiKey: "local",
          })
          const layer = AI.layer.pipe(
            Layer.provide(
              Layer.succeed(
                HttpClient.HttpClient,
                HttpClient.make(() => Effect.die("Unexpected HTTP request")),
              ),
            ),
          )
          const request = ai.request({
            model,
            messages: [Message.user("First"), Message.assistant("Hello"), Message.user("Continue")],
          })

          yield* AI.Service.use((llm) =>
            llm.generate(ai.request({ model, prompt: "First" }), { webSocket: { session: sessionID } }),
          ).pipe(Effect.provide(layer), Effect.provideContext(pooled))
          const rejected = yield* AI.Service.use((llm) =>
            llm.generate(request, { webSocket: { session: sessionID } }),
          ).pipe(Effect.provide(layer), Effect.provideContext(pooled), Effect.flip)
          const recovered = yield* AI.Service.use((llm) =>
            llm.generate(request, { webSocket: { session: sessionID } }),
          ).pipe(Effect.provide(layer), Effect.provideContext(pooled))

          expect(rejected.reason).toMatchObject({
            _tag: "Transport",
            delivery: "rejected",
            recovery: "retry-full",
          })
          expect(Message.text(recovered.message)).toBe("Recovered")
          expect(requests).toHaveLength(3)
          expect(requests[1]).toHaveProperty("previous_response_id", "resp_1")
          expect(requests[2]).not.toHaveProperty("previous_response_id")
          expect(server.state.opens).toBe(2)
        }),
    )
  })
})
