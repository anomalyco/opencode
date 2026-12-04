import { Effect, Layer } from "effect"
import { FetchHttpClient, HttpClient } from "effect/http"
import { createWebSocketFetch, type WebSocketFetchOptions } from "../promise/ws-fetch.js"

/**
 * Provides an `HttpClient.HttpClient` backed by a single persistent WebSocket connection
 * to the OpenCode server's `/api/ws` transport. Closes the socket when the Layer scope exits.
 */
export function webSocketHttpClientLayer(options: WebSocketFetchOptions): Layer.Layer<HttpClient.HttpClient> {
  return Layer.effect(
    HttpClient.HttpClient,
    Effect.gen(function* () {
      const ws = yield* Effect.acquireRelease(
        Effect.sync(() => createWebSocketFetch(options)),
        (transport) => Effect.sync(() => transport.close()),
      )
      const client = yield* HttpClient.HttpClient.pipe(Effect.provide(FetchHttpClient.layer))
      return HttpClient.transformResponse(client, Effect.provideService(FetchHttpClient.Fetch, ws.fetch))
    }),
  )
}
