export * as OpenCode from "./client.js"

import { SharedEvents } from "../shared-events.js"
import { OpenCode } from "./generated/index.js"
import type { ClientOptions as GeneratedClientOptions } from "./generated/client.js"
import { makeRpc } from "./rpc.js"
import { createWebSocketFetch } from "./ws-fetch.js"

export type { RequestOptions } from "./generated/client.js"

export interface ClientOptions extends GeneratedClientOptions {
  /** Use `"ws"` to multiplex HTTP requests and event streams over a single persistent WebSocket. Defaults to `"http"`. */
  readonly transport?: "http" | "ws"
  /** Custom WebSocket constructor used when `transport` is `"ws"`. Defaults to `globalThis.WebSocket`. */
  readonly WebSocket?: typeof globalThis.WebSocket
}

export function make(options: ClientOptions) {
  const ws =
    options.transport === "ws" && !options.fetch
      ? createWebSocketFetch({
          url: options.baseUrl,
          headers: options.headers,
          WebSocket: options.WebSocket,
        })
      : undefined
  const raw = OpenCode.make(ws ? { ...options, fetch: ws.fetch } : options)
  const events = SharedEvents.make((signal, onActivity) => raw.event.subscribe(undefined, { signal, onActivity }))
  return {
    ...raw,
    rpc: Object.assign(makeRpc(raw, events), raw.rpc),
    event: events,
    [Symbol.dispose]: () => {
      ws?.close()
    },
  }
}
