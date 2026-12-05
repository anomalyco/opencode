import { expect } from "bun:test"
import { AI } from "../../src/effect.js"
import { Effect, Stream } from "effect"
import type { StreamOptions } from "../../src/route/client.js"
import { LLMResponse, type LLMRequest } from "../../src/schema/index.js"

/** The `AI` service's stream: exactly the events the request's protocol emitted, with no fold over them. */
export const protocolStream = (request: LLMRequest, options?: StreamOptions) =>
  Stream.unwrap(AI.Service.useSync((client) => client.stream(request, options)))

/** Run one call like `ai.generate`, keeping its events for tests that assert what a protocol emitted. */
export const generateResponse = (request: LLMRequest, options?: StreamOptions) =>
  Effect.gen(function* () {
    const response = LLMResponse.fromEvents(Array.from(yield* protocolStream(request, options).pipe(Stream.runCollect)))
    if (response) return response
    return yield* Effect.die(new Error("The stream ended without a finish event"))
  })

export const expectUsage = (response: LLMResponse) => {
  expect(response.usage?.inputTokens).toBeGreaterThan(0)
  expect(response.usage?.outputTokens).toBeGreaterThan(0)
  expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
}
