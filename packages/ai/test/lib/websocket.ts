import { Context, Effect } from "effect"
import { WebSocket } from "../../src/effect.js"
import type { WebSocketChannelExecutor } from "../../src/route/transport/index.js"
import { WebSocketPool } from "../../src/route/transport/websocket-pool.js"

/** The per-call option for calls that `through` routes. */
export const session = { session: "test" }

/** Context that sends `webSocket: session` calls to `executor`, standing in for a pool. */
export const through = (executor: WebSocketChannelExecutor) =>
  Context.make(WebSocket.Service, {
    close: () => Effect.void,
    closeAll: Effect.void,
    [WebSocketPool.executorKey]: () => executor,
  })

/** Context whose WebSocket fails the test if a call uses it. */
export const unused = (message: string) => through({ execute: () => Effect.die(message) })
