export * as OpenCode from "./client.js"

import { SharedEvents } from "../shared-events.js"
import { OpenCode } from "./generated/index.js"
import type { ClientOptions } from "./generated/client.js"
import type { EventSubscribeInput } from "./generated/types.js"
import { makeRpc } from "./rpc.js"

export type { ClientOptions, RequestOptions } from "./generated/client.js"

export function make(options: ClientOptions) {
  const raw = OpenCode.make(options)
  const events = SharedEvents.make((signal, onActivity) => raw.event.subscribe(undefined, { signal, onActivity }))
  return {
    ...raw,
    rpc: Object.assign(makeRpc(raw, events), raw.rpc),
    event: {
      ...raw.event,
      subscribe: <Type extends NonNullable<EventSubscribeInput["types"]>[number]>(
        input?: SharedEvents.SubscribeOptions<Type> & Pick<EventSubscribeInput, "focusSessionIDs">,
      ) => {
        // A focused connection must not suppress events for the client's other subscribers or RPC listeners.
        if (input?.focusSessionIDs === undefined) return events.subscribe(input)
        return SharedEvents.make((signal, onActivity) =>
          raw.event.subscribe({ focusSessionIDs: input.focusSessionIDs, types: input.types }, { signal, onActivity }),
        ).subscribe(input)
      },
    },
  }
}
