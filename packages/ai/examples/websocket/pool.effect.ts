import { Effect, Layer } from "effect"
import { AI, ai, Message, WebSocket } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region pool
// The pool is a scoped resource that calls read from context as `WebSocket.Service`. Times take a Duration input.
// Without a connector it opens sockets with the `WebSocketConstructor` in context, else the global WebSocket.
const model = openai().model("gpt-4.1-mini")

export const program = Effect.gen(function* () {
  const events: Array<string> = []
  const pool = yield* WebSocket.pool({
    closeIdleAfter: "10 minutes",
    fallback: "never",
    onEvent: (event) => Effect.sync(() => events.push(event.type)),
  })
  const generate = (messages: ReadonlyArray<Message>) =>
    ai
      .generate({ model, messages }, { webSocket: { session: "chat-123", idleTimeout: "1 minute" } })
      .pipe(Effect.provide(Layer.succeed(WebSocket.Service, pool)))

  const messages: Array<Message> = [Message.user("Remember the number 7. Reply with ok.")]
  const first = yield* generate(messages)
  messages.push(first.message, Message.user("Which number did I ask you to remember?"))
  const second = yield* generate(messages)
  yield* pool.close("chat-123")
  return { answer: Message.text(second.message), events }
}).pipe(Effect.scoped)
// Or provide `WebSocket.layer({ ... })` beside `AI.layerFetch`.
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
