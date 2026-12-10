export * as WebSocket from "./promise-websocket.js"

import { makePool, type Settings } from "./promise-websocket-source.js"

export type { Channel, Connector, Pool, Settings } from "./promise-websocket-source.js"
export type { Event, EventType, Fallback, Handshake, Options } from "./route/transport/websocket-pool.js"

/**
 * A pool of one socket per session, reused across calls. Pass it to `AI.make({ webSocket: pool })`; it outlives the
 * client, so `closeAll()` it when done.
 */
export const pool = (settings?: Settings) => makePool(settings)
