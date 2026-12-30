import { expect } from "bun:test"
import { AI, Message } from "../../src/effect.js"
import { Effect, Stream } from "effect"
import type { StreamOptions } from "../../src/route/client.js"
import { ResponseFold, type TextRequest, type StreamEvent } from "../../src/schema/index.js"

/** The `AI` service's stream: exactly the events the request's protocol emitted, with no fold over them. */
export const protocolStream = (request: TextRequest, options?: StreamOptions) =>
  Stream.unwrap(AI.Service.useSync((client) => client.stream(request, options)))

/** The response folded from collected events, with the events and the folded message's text, reasoning and calls. */
export const responseOf = (events: ReadonlyArray<StreamEvent>) => {
  const response = ResponseFold.complete(events.reduce(ResponseFold.reduce, ResponseFold.empty()))
  if (!response) return undefined
  return {
    ...response,
    events,
    text: Message.text(response.message),
    reasoning: Message.reasoning(response.message),
    toolCalls: events.filter((event) => event.type === "tool-call"),
  }
}

export type TestResponse = NonNullable<ReturnType<typeof responseOf>>

/** Run one call like `ai.generate`, keeping its events for tests that assert what a protocol emitted. */
export const generateResponse = (request: TextRequest, options?: StreamOptions) =>
  Effect.gen(function* () {
    const response = responseOf(Array.from(yield* protocolStream(request, options).pipe(Stream.runCollect)))
    if (response) return response
    return yield* Effect.die(new Error("The stream ended without a finish event"))
  })

export const expectUsage = (response: TestResponse) => {
  expect(response.usage?.inputTokens).toBeGreaterThan(0)
  expect(response.usage?.outputTokens).toBeGreaterThan(0)
  expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
}
