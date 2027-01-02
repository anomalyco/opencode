// Tables of server event handlers, keyed by event type, so a group of related events can live in its own module.

import type { OpenCodeEvent } from "../promise"

export type EventType = OpenCodeEvent["type"]
export type EventOf<Type extends EventType> = Extract<OpenCodeEvent, { type: Type }>
export type EventHandlers<Type extends EventType> = { readonly [Key in Type]: (event: EventOf<Key>) => void }

// Runs the table's handler for the event. Returns false, having done nothing, when the table has none.
export function dispatch<Type extends EventType>(handlers: EventHandlers<Type>, event: OpenCodeEvent) {
  if (!Object.hasOwn(handlers, event.type)) return false
  const handler = handlers[event.type as Type] as (event: OpenCodeEvent) => void
  handler(event)
  return true
}
