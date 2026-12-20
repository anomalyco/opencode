import { expect } from "bun:test"
import { Effect, Stream } from "effect"
import { ai, Message } from "../../src/effect.js"
import { WebSocketTransport } from "../../src/route/transport/index.js"
import { OpenAI } from "../../src/providers/openai.js"
import { testEffect } from "../lib/effect.js"
import { fixedResponse } from "../lib/http.js"
import { generateResponse } from "../lib/response.js"
import { session, through } from "../lib/websocket.js"

testEffect(fixedResponse("unexpected HTTP fallback")).effect(
  "WebSocket responses preserve compaction options and replay state",
  () =>
    Effect.gen(function* () {
      const checkpoint = { type: "compaction", id: "cmp_ws", encrypted_content: "opaque" }
      const sent: unknown[] = []
      const webSocket = WebSocketTransport.makeDirect(() =>
        Effect.succeed({
          send: (message) =>
            Effect.sync(() => {
              const body = JSON.parse(message)
              expect(body.context_management).toEqual([{ type: "compaction", compact_threshold: 100000 }])
              expect(body.stream).toBeUndefined()
              if (sent.length) expect(body.input[1]).toEqual(checkpoint)
              sent.push(body)
            }),
          receive: Stream.fromIterable(
            [
              { type: "response.created", response: { id: "resp_ws" } },
              { type: "response.output_item.done", item: checkpoint },
              { type: "response.completed", response: { id: "resp_ws", output: [checkpoint] } },
            ].map((event) => JSON.stringify(event)),
          ),
          close: Effect.void,
        }),
      )
      const request = ai.request({
        model: OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex"),
        prompt: "hello",
        native: { contextManagement: [{ type: "compaction", compactThreshold: 100000 }] },
      })
      const first = yield* generateResponse(request, { webSocket: session }).pipe(
        Effect.provideContext(through(webSocket)),
      )
      expect(first.message.content).toHaveLength(1)
      expect(first.message.content[0]?.type).toBe("compaction")
      yield* ai
        .generate(
          { ...request, messages: [...request.messages, first.message, Message.user("continue")] },
          { webSocket: session },
        )
        .pipe(Effect.provideContext(through(webSocket)))
      expect(sent).toHaveLength(2)
    }),
)
