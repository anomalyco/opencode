import { describe, expect, test } from "bun:test"
import { AI, ai } from "@opencode/ai/effect"
import { model as openai } from "@opencode/ai/providers/openai"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { WebSocketConstructor } from "@opencode/core/effect/websocket-constructor"
import { Session } from "@opencode/schema/session"
import { Effect, Layer, Metric } from "effect"
import { FetchHttpClient } from "effect/http"
import { makeWebSocketServer } from "./lib/websocket-server"

// The pool's own behavior is tested in packages/ai. This covers what core adds on top: the call's plugin taps and
// the lifecycle metrics.
const sessionID = Session.ID.make("ses_transport")

describe("SessionModelTransport", () => {
  test("routes the call's taps to the pool and records metadata-only lifecycle metrics", async () => {
    const requests: Array<Record<string, unknown>> = []
    await Effect.runPromise(
      Effect.gen(function* () {
        const server = yield* makeWebSocketServer({
          message: (socket, message) => {
            requests.push(JSON.parse(message.toString()))
            const id = `resp_${requests.length}`
            socket.send(JSON.stringify({ type: "response.created", response: { id } }))
            socket.send(JSON.stringify({ type: "response.completed", response: { id } }))
          },
        })
        const transport = yield* SessionModelTransport.Service
        const model = openai("gpt-5.2", {
          baseURL: server.url.replace(/^ws/, "http").replace(/responses$/, ""),
          apiKey: "local",
        })
        const received: string[] = []
        const call = (token: string) =>
          ai.generate(ai.request({ model, prompt: token }), { webSocket: { session: sessionID } }).pipe(
            Effect.provideContext(
              transport.context({
                handshake: (connect) =>
                  Effect.succeed({ url: connect.url, headers: { ...connect.headers, authorization: token } }),
                send: (frame) => Effect.succeed(frame.replace(`"${token}"`, `"${token}:sent"`)),
                receive: (frame) => Effect.sync(() => (received.push(frame), frame)),
              }),
            ),
          )
        yield* call("secret-one")
        yield* call("secret-one")
        yield* call("secret-two")
        // A refused upgrade falls back to HTTP and reports the snake_case labels the metric has always used.
        const refusing = yield* makeWebSocketServer({
          upgrade: () => false,
          http: () =>
            new Response(`data: ${JSON.stringify({ type: "response.completed", response: { id: "resp_http" } })}\n\n`, {
              headers: { "content-type": "text/event-stream" },
            }),
        })
        yield* ai
          .generate(
            ai.request({
              model: openai("gpt-5.2", {
                baseURL: refusing.url.replace(/^ws/, "http").replace(/responses$/, ""),
                apiKey: "local",
              }),
              prompt: "fallback",
            }),
            { webSocket: { session: Session.ID.make("ses_refused") } },
          )
          .pipe(Effect.provideContext(transport.context(undefined)))

        expect(server.state.headers.map((headers) => headers.authorization)).toEqual(["secret-one", "secret-two"])
        expect(JSON.stringify(requests[0])).toContain("secret-one:sent")
        expect(received).toHaveLength(6)
        const snapshots = yield* Metric.snapshot
        const lifecycle = snapshots.filter((item) => item.id === "opencode_session_websocket_events_total")
        expect(Array.from(new Set(lifecycle.map((item) => item.attributes?.event)))).toEqual(
          expect.arrayContaining([
            "connect",
            "reuse",
            "rotation",
            "reconnect",
            "send",
            "terminal",
            "connect_failure",
            "fallback",
          ]),
        )
        expect(JSON.stringify(lifecycle)).not.toContain("secret-one")
        expect(JSON.stringify(lifecycle)).not.toContain("secret-two")
      }).pipe(
        Effect.provide(
          Layer.mergeAll(
            SessionModelTransport.layer.pipe(Layer.provide(WebSocketConstructor.layer)),
            AI.layer.pipe(Layer.provide(FetchHttpClient.layer)),
          ),
        ),
        Effect.scoped,
        Effect.provideService(Metric.MetricRegistry, new Map()),
      ),
    )
  })
})
