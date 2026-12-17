export * as ReasoningReplay from "./reasoning-replay.js"

import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Layer } from "effect"
import type { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"

export interface Interface {
  /** Drops the provider state of reasoning from assistant messages whose reasoning the provider rejected. */
  readonly apply: (
    sessionID: SessionSchema.ID,
    messages: ReadonlyArray<SessionMessage.Info>,
    pending?: ReadonlySet<string>,
  ) => ReadonlyArray<SessionMessage.Info>
  /** Records that the provider rejected the reasoning replayed from these assistant messages. */
  readonly reject: (sessionID: SessionSchema.ID, messageIDs: Iterable<string>) => void
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ReasoningReplay") {}

const layer = Layer.sync(Service, () => {
  // Per Session: reasoning Bedrock refused stays refused, while later turns carry state it accepts.
  const rejected = new Map<SessionSchema.ID, Set<string>>()
  return Service.of({
    apply: (sessionID, messages, pending) => {
      const ids = rejected.get(sessionID)
      if (ids === undefined && pending === undefined) return messages
      return messages.map((message) =>
        message.type !== "assistant" || !(ids?.has(message.id) || pending?.has(message.id))
          ? message
          : {
              ...message,
              content: message.content.map((item) =>
                item.type === "reasoning" && item.native !== undefined ? { ...item, native: undefined } : item,
              ),
            },
      )
    },
    reject: (sessionID, messageIDs) => {
      const ids = rejected.get(sessionID) ?? new Set<string>()
      for (const id of messageIDs) ids.add(id)
      rejected.set(sessionID, ids)
    },
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
