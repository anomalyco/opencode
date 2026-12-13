export * as StepContext from "./step-context.js"

import { Message } from "@opencode/ai/effect"
import type { SessionStep } from "@opencode/plugin/effect/session"
import { Clock, Effect, Schema } from "effect"
import type { PluginHooks } from "../../plugin/hooks.js"
import type { SessionContext } from "../context.js"
import { SessionMessage } from "../message.js"

export type Stored = SessionMessage.StepContext
const decode = Schema.decodeUnknownSync(SessionMessage.StepContext)

export function render(context: Stored) {
  return context.messages.map((m) => (m.type === "system" ? Message.system(m.text) : Message.user(m.text)))
}

export type Turn = SessionStep["turn"]

export const start = Effect.fnUntraced(function* (previous?: Stored["turn"]) {
  const started = previous?.started ?? (yield* Clock.currentTimeMillis)
  const turn: Turn = {
    id: previous?.id ?? SessionMessage.ID.create(),
    started,
    state: { ...previous?.state },
  }
  return turn
})

export const prepare = Effect.fnUntraced(function* (
  hooks: PluginHooks.Interface,
  loaded: SessionContext.Loaded,
  turn: Turn,
  id: SessionMessage.ID,
) {
  const model = loaded.model.ref
  // A provider-filtered hook may be absent while a different route serves one step of the same turn.
  if (!(yield* hooks.has("session", "experimental.step", model.providerID)))
    return Object.keys(turn.state).length ? { turn: structuredClone(turn), messages: [] } : null
  const event = yield* hooks.trigger("session", "experimental.step", {
    sessionID: loaded.session.id,
    parentID: loaded.session.parentID,
    agent: loaded.agent.id,
    model,
    turn: structuredClone(turn),
    step: { id, started: yield* Clock.currentTimeMillis },
    compactionID: loaded.messages.findLast((m) => m.type === "compaction" && m.status === "completed")?.id,
    messages: [],
  })
  if (!event.messages.length && !Object.keys(event.turn.state).length && !Object.keys(turn.state).length) return null
  // Commit only the proposed state and messages. Turn identity belongs to the runner.
  return decode({ turn: { ...turn, state: event.turn.state }, messages: event.messages })
})
