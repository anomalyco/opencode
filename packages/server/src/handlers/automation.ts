import { Automation } from "@opencode/core/automation"
import { Permission } from "@opencode/core/permission"
import {
  AutomationNotFoundError,
  ConflictError,
  ForbiddenError,
  InvalidCursorError,
  InvalidRequestError,
} from "@opencode/protocol/errors"
import type {
  LegacyCreatePayload,
  LegacyListQuery,
  LegacyUpdatePayload,
} from "@opencode/protocol/groups/automation"
import { Effect } from "effect"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Api } from "../api"
import { missingSession } from "./session-error"

const wrap = <A>(data: A) => ({ data })
const invalid = (error: Automation.InvalidError) =>
  Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" }))
const disabled = () => Effect.fail(new ForbiddenError({ message: new Automation.DisabledError().message }))
const missing = (error: { readonly automationID: Automation.ID }) =>
  Effect.fail(
    new AutomationNotFoundError({
      automationID: error.automationID,
      message: `Automation not found: ${error.automationID}`,
    }),
  )
const conflict = (id: Automation.ID) => (error: Automation.ConflictError) =>
  Effect.fail(new ConflictError({ message: error.message, resource: id }))

const baseErrors = { "Automation.NotFoundError": missing, "Automation.DisabledError": disabled }
const writeErrors = {
  "Automation.InvalidError": invalid,
  "Automation.DisabledError": disabled,
  "Permission.BlockedError": (error: Permission.BlockedError) =>
    Effect.fail(new ForbiddenError({ message: error.message })),
  "Permission.CorrectedError": (error: Permission.CorrectedError) =>
    Effect.fail(new ForbiddenError({ message: error.feedback })),
  "Session.NotFoundError": (error: Parameters<typeof missingSession>[0]) => Effect.fail(missingSession(error)),
}

// Stateless HTTP callers have no guaranteed UI listener to answer an interactive ask, so settle asks unattended.
const unattended = Effect.provideService(Permission.Unattended, [])

/** Stable `server.automation` (`/api/automation`) handlers. Every route requires automations to be enabled where it runs. */
export const AutomationHandler = HttpApiBuilder.group(
  Api,
  "server.automation",
  Effect.fnUntraced(function* (handlers) {
    const automations = yield* Automation.Service
    const stable = automations.stable
    const withConflict = <A>(
      id: Automation.ID,
      effect: Effect.Effect<A, Automation.NotFoundError | Automation.DisabledError | Automation.ConflictError>,
    ) => effect.pipe(Effect.map(wrap), Effect.catchTags({ ...baseErrors, "Automation.ConflictError": conflict(id) }))

    return handlers
      .handle("automation.create", (ctx) =>
        stable.create(ctx.payload).pipe(unattended, Effect.map(wrap), Effect.catchTags(writeErrors)),
      )
      .handle("automation.list", (ctx) =>
        stable.list(ctx.query).pipe(
          Effect.catchTags({
            "Automation.InvalidCursorError": (error) => Effect.fail(new InvalidCursorError({ message: error.message })),
            "Automation.InvalidError": invalid,
            "Automation.DisabledError": disabled,
            "Session.NotFoundError": writeErrors["Session.NotFoundError"],
          }),
        ),
      )
      .handle("automation.get", (ctx) =>
        stable.get(ctx.params.automationID).pipe(Effect.map(wrap), Effect.catchTags(baseErrors)),
      )
      .handle("automation.update", (ctx) =>
        stable.update(ctx.params.automationID, ctx.payload).pipe(
          unattended,
          Effect.map(wrap),
          Effect.catchTags({
            ...writeErrors,
            "Automation.NotFoundError": missing,
            "Automation.ConflictError": conflict(ctx.params.automationID),
          }),
        ),
      )
      .handle("automation.pause", (ctx) => withConflict(ctx.params.automationID, stable.pause(ctx.params.automationID)))
      .handle("automation.resume", (ctx) =>
        withConflict(ctx.params.automationID, stable.resume(ctx.params.automationID)),
      )
      .handle("automation.run", (ctx) => withConflict(ctx.params.automationID, stable.run(ctx.params.automationID)))
      .handle("automation.remove", (ctx) =>
        stable
          .remove(ctx.params.automationID)
          .pipe(Effect.as(HttpApiSchema.NoContent.make()), Effect.catchTags(baseErrors)),
      )
  }),
)

/**
 * Deprecated `automation.*` in the `server.experimental` group. Preserves the exact legacy flat shapes and status
 * codes until the next minor.
 */
export const makeAutomation = Effect.gen(function* () {
  const automations = yield* Automation.Service
  const managed = <A>(effect: Effect.Effect<A, Automation.NotFoundError | Automation.DisabledError>) =>
    effect.pipe(Effect.map(wrap), Effect.catchTags(baseErrors))

  return {
    create: (payload: LegacyCreatePayload) =>
      automations.create(payload).pipe(unattended, Effect.map(wrap), Effect.catchTags(writeErrors)),
    update: (id: Automation.ID, payload: LegacyUpdatePayload) =>
      automations
        .update({ ...payload, id })
        .pipe(unattended, Effect.map(wrap), Effect.catchTags({ ...writeErrors, "Automation.NotFoundError": missing })),
    list: (query: LegacyListQuery) =>
      automations.list(query).pipe(
        Effect.map(wrap),
        Effect.catchTags({
          "Automation.InvalidError": invalid,
          "Automation.DisabledError": disabled,
          "Session.NotFoundError": writeErrors["Session.NotFoundError"],
        }),
      ),
    get: (id: Automation.ID) => managed(automations.get(id)),
    pause: (id: Automation.ID) => managed(automations.pause(id)),
    resume: (id: Automation.ID) => managed(automations.resume(id)),
    run: (id: Automation.ID) =>
      automations
        .runNow(id)
        .pipe(Effect.map(wrap), Effect.catchTags({ ...baseErrors, "Automation.InvalidError": invalid })),
    remove: (id: Automation.ID) =>
      automations.remove(id).pipe(Effect.as(HttpApiSchema.NoContent.make()), Effect.catchTags(baseErrors)),
  }
})
