import { AI, Message, WebSocket, type AssistantMessage, type UserMessage } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch, connector?: WebSocket.Connector) {
  // #region pool
  // OpenAI Responses can stream over a WebSocket. A pool keeps one socket per session, so each call after the first
  // sends only the new input. Times are milliseconds; `connector` defaults to the global WebSocket.
  const events: Array<string> = []
  const pool = WebSocket.pool({
    closeIdleAfter: 10 * 60_000,
    fallback: "never", // fail instead of falling back to HTTP
    onEvent: (event) => {
      events.push(event.type)
    },
    connector,
  })
  // `webSocket: true` would give the client its own pool, closed by dispose().
  const ai = AI.make({ fetch, webSocket: pool })

  const model = openai().model("gpt-4.1-mini")
  const messages: Array<UserMessage | AssistantMessage> = [Message.user("Remember the number 7. Reply with ok.")]
  const first = await ai.generate({ model, messages }, { webSocket: { session: "chat-123" } })
  messages.push(first.message, Message.user("Which number did I ask you to remember?"))
  const second = await ai.generate({ model, messages }, { webSocket: { session: "chat-123", idleTimeout: 60_000 } })

  await pool.close("chat-123") // or pool.closeAll()
  // #endregion
  await ai.dispose()
  return { answer: Message.text(second.message), events }
}

if (import.meta.main) console.log(await main())
