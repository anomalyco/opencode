export * as Interaction from "./interaction.js"

import { Context, Effect, Option, Schema } from "effect"
import type { SessionMessage } from "@opencode/schema/session-message"
import type { Session } from "@opencode/schema/session"
import { isRecord } from "@opencode/util/record"
import { Form } from "@opencode/schema/form"
import { Location } from "@opencode/schema/location"
import { Permission } from "@opencode/schema/permission"
import { SessionEvent } from "@opencode/schema/session-event"

const Wait = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("question"), form: Form.Info }),
  Schema.Struct({ kind: Schema.Literal("permission"), request: Permission.Request }),
])

// Only the direct, opted-in executor borrows this slot. Nothing here is an authorization.
export interface Call {
  readonly id: string
  readonly suspend: () => boolean
  waiting?: typeof Wait.Type
  approved?: Permission.Request
  shell?: string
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
  shell: Schema.optionalKey(Schema.String),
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
    const wait = saved.wait
    const owner = wait.kind === "question" ? wait.form : wait.request
    const source = wait.kind === "question" ? wait.form.metadata?.tool : wait.request.source
    if (owner.sessionID !== sessionID || !isRecord(source) || source.id !== part.id || source.messageID !== message.id)
      return []
    if (wait.kind === "question" && (part.name !== "question" || wait.form.metadata?.kind !== "question")) return []
    return [{ part, saved, args: part.state.input }]
  })

// Both reply paths call this while they exclusively own the request and before acknowledging it.
// A new prompt within the same invocation will acquire its own checkpoint at shutdown.
export const consume = (call?: Call) =>
  call?.consume
    ? call.consume.pipe(
        Effect.tap(() =>
          Effect.sync(() => {
            call.consume = undefined
          }),
        ),
      )
    : Effect.void
