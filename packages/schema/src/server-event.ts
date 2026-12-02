export * as ServerEvent from "./server-event.js"

import { Event } from "./event.js"

export const Connected = Event.ephemeral({ type: "server.connected", schema: {} })
export const Paired = Event.ephemeral({ type: "server.paired", schema: {} })
export const Disposed = Event.ephemeral({ type: "global.disposed", schema: {} })

export const Definitions = Event.inventory(Connected, Paired, Disposed)
