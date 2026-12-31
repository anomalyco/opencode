export * as InteractionSettlement from "./interaction-settlement.js"

import { Effect } from "effect"
import type { Form } from "../form.js"
import type { Permission } from "../permission.js"
import type { SessionSchema } from "./schema.js"

/**
 * Settles the in-memory interactions a Session leaves behind, the way a Location's close does.
 * Form and Permission entries are per-Location caches, so a Session that is deleted or moves away
 * must cancel its forms and reject its permission requests instead of leaving them unanswerable.
 */
export const settle = Effect.fn("InteractionSettlement.settle")(function* (input: {
  readonly sessionID: SessionSchema.ID
  readonly forms?: Pick<Form.Interface, "list" | "cancel">
  readonly permission?: Pick<Permission.Interface, "forSession" | "reply">
}) {
  const forms = input.forms
  if (forms) {
    const pending = yield* forms.list({ sessionID: input.sessionID })
    yield* Effect.forEach(pending, (form) => forms.cancel(form.id).pipe(Effect.ignore), { discard: true })
  }
  const permission = input.permission
  if (permission) {
    const pending = yield* permission.forSession(input.sessionID)
    yield* Effect.forEach(
      pending,
      (request) => permission.reply({ requestID: request.id, reply: "reject", reason: "cancelled" }).pipe(Effect.ignore),
      { discard: true },
    )
  }
})
