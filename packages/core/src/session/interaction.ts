export * as Interaction from "./interaction.js"

import { Context, Effect, Option, Schema } from "effect"
import type { SessionMessage } from "@opencode/schema/session-message"
import type { Session } from "@opencode/schema/session"
import { isRecord } from "@opencode/util/record"
import { Form } from "@opencode/schema/form"
import { Location } from "@opencode/schema/location"
import { SessionEvent } from "@opencode/schema/session-event"

const Wait = Schema.Struct({ kind: Schema.Literal("question"), form: Form.Info })

// Only the direct, opted-in executor borrows this slot. Nothing here is an authorization.
export interface Call {
  readonly id: string
  readonly suspend: () => boolean
  waiting?: typeof Wait.Type
  consume?: Effect.Effect<void>
}

export const Current = Context.Reference<Call | undefined>("@opencode/Interaction", {
  defaultValue: () => undefined,
})

// Saved on the original running Tool part, consumed by its existing terminal event.
export const Checkpoint = Schema.Struct({
  type: Schema.Literal("interaction@1"),
  location: Location.Ref,
  cwd: Schema.NullOr(Schema.Struct({ path: Schema.String, environment: Schema.String })),
  step: Schema.Int,
  end: SessionEvent.Step.Ended.data,
  wait: Wait,
})
export type Checkpoint = typeof Checkpoint.Type

export type Placement = Pick<Checkpoint, "location" | "cwd" | "step">

export const encode = Schema.encodeSync(Schema.toCodecJson(Checkpoint))
const decode = Schema.decodeUnknownOption(Checkpoint)

// Check ownership before making a persisted request visible to a new Location.
export const pending = (sessionID: Session.ID, message: SessionMessage.Assistant) =>
  message.content.flatMap((part) => {
    if (part.type !== "tool" || part.executed || part.state.status !== "running" || !part.state.data) return []
    const saved = Option.getOrUndefined(decode(part.state.data))
    if (!saved || saved.end.sessionID !== sessionID || saved.end.assistantMessageID !== message.id) return []
    const { form } = saved.wait
    const source = form.metadata?.tool
    if (part.name !== "question" || form.metadata?.kind !== "question" || form.sessionID !== sessionID) return []
    if (!isRecord(source) || source.id !== part.id || source.messageID !== message.id) return []
    return [{ part, saved, args: part.state.input }]
  })

// Invalidate the saved form while the caller owns it, before announcing the reply.
export const consume = (call?: Call) => call?.consume ?? Effect.void
