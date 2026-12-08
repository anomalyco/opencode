export * as WebSocket from "./websocket.js"

import { Layer } from "effect"
import { WebSocketPool } from "./route/transport/websocket-pool.js"

export type {
  Channel,
  Connector,
  Event,
  EventType,
  Fallback,
  Handshake,
  Hooks,
  Options,
  Pool,
  Settings,
  Source,
} from "./route/transport/websocket-pool.js"

/**
 * The pool or connector that `webSocket: { session }` calls go through, read from context. Provide a pool with `layer`,
 * or your own connector with `Layer.succeed(WebSocket.Service, connector)`: a connector opens one socket per request.
 */
export const Service = WebSocketPool.Service
export type Service = WebSocketPool.Service

/** A pool of one socket per session, reused across calls and closed when its scope closes. */
export const pool = WebSocketPool.make

/** A pool in context, beside the AI layer: `Layer.mergeAll(AI.fetchLayer, WebSocket.layer({ ... }))`. */
export const layer = (settings?: WebSocketPool.Settings) => Layer.effect(Service, pool(settings))
