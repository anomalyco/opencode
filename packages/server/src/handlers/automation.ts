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

/** Stable `server.automation` (`/api/automation`) handlers. Every route requires automations to be enabled where it runs. */
export const AutomationHandler = HttpApiBuilder.group(
  Api,
  "server.automation",
  Effect.fnUntraced(function* (handlers) {
    const automations = yield* Automation.Service
    const stable = automations.stable

    return handlers
      .handle("automation.create", (ctx) =>
        // Stateless HTTP callers have no guaranteed UI listener to answer an interactive ask, so settle asks unattended.
        stable.create(ctx.payload).pipe(
          Effect.provideService(Permission.Unattended, []),
          Effect.map((data) => ({ data })),
          Effect.catchTags({
            "Automation.InvalidError": (error) =>
              Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" })),
            "Automation.DisabledError": () => Effect.fail(disabled()),
            "Permission.BlockedError": (error) => Effect.fail(new ForbiddenError({ message: error.message })),
            "Permission.CorrectedError": (error) => Effect.fail(new ForbiddenError({ message: error.feedback })),
            "Session.NotFoundError": (error) => Effect.fail(missingSession(error)),
          }),
        ),
      )
      .handle("automation.list", (ctx) =>
        stable.list(ctx.query).pipe(
          Effect.catchTags({
            "Automation.InvalidCursorError": (error) => Effect.fail(new InvalidCursorError({ message: error.message })),
            "Automation.InvalidError": (error) =>
              Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" })),
            "Automation.DisabledError": () => Effect.fail(disabled()),
            "Session.NotFoundError": (error) => Effect.fail(missingSession(error)),
          }),
        ),
      )
      .handle("automation.get", (ctx) =>
        managed(stable.get(ctx.params.automationID).pipe(Effect.map((data) => ({ data })))),
      )
      .handle("automation.update", (ctx) =>
        stable.update(ctx.params.automationID, ctx.payload).pipe(
          Effect.provideService(Permission.Unattended, []),
          Effect.map((data) => ({ data })),
          Effect.catchTags({
            "Automation.InvalidError": (error) =>
              Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" })),
            "Automation.ConflictError": (error) => Effect.fail(conflict(error, ctx.params.automationID)),
            "Automation.NotFoundError": (error) => Effect.fail(missingAutomation(error)),
            "Automation.DisabledError": () => Effect.fail(disabled()),
            "Permission.BlockedError": (error) => Effect.fail(new ForbiddenError({ message: error.message })),
            "Permission.CorrectedError": (error) => Effect.fail(new ForbiddenError({ message: error.feedback })),
            "Session.NotFoundError": (error) => Effect.fail(missingSession(error)),
          }),
        ),
      )
      .handle("automation.pause", (ctx) =>
        managedConflict(
          ctx.params.automationID,
          stable.pause(ctx.params.automationID).pipe(Effect.map((data) => ({ data }))),
        ),
      )
      .handle("automation.resume", (ctx) =>
        managedConflict(
          ctx.params.automationID,
          stable.resume(ctx.params.automationID).pipe(Effect.map((data) => ({ data }))),
        ),
      )
      .handle("automation.run", (ctx) =>
        managedConflict(
          ctx.params.automationID,
          stable.run(ctx.params.automationID).pipe(Effect.map((data) => ({ data }))),
        ),
      )
      .handle("automation.remove", (ctx) =>
        managed(stable.remove(ctx.params.automationID).pipe(Effect.as(HttpApiSchema.NoContent.make()))),
      )
  }),
)

/**
 * Deprecated `automation.*` in the `server.experimental` group. Preserves the exact legacy flat shapes and status
 * codes until the next minor.
 */
export const makeAutomation = Effect.gen(function* () {
  const automations = yield* Automation.Service

  return {
    create: (payload: LegacyCreatePayload) =>
      // Stateless HTTP callers have no guaranteed UI listener to answer an interactive ask, so settle asks unattended.
      automations.create(payload).pipe(
        Effect.provideService(Permission.Unattended, []),
        Effect.map((data) => ({ data })),
        Effect.catchTags({
          "Automation.InvalidError": (error) =>
            Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" })),
          "Automation.DisabledError": () => Effect.fail(disabled()),
          "Permission.BlockedError": (error) => Effect.fail(new ForbiddenError({ message: error.message })),
          "Permission.CorrectedError": (error) => Effect.fail(new ForbiddenError({ message: error.feedback })),
          "Session.NotFoundError": (error) => Effect.fail(missingSession(error)),
        }),
      ),
    update: (id: Automation.ID, payload: LegacyUpdatePayload) =>
      automations.update({ ...payload, id }).pipe(
        Effect.provideService(Permission.Unattended, []),
        Effect.map((data) => ({ data })),
        Effect.catchTags({
          "Automation.InvalidError": (error) =>
            Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" })),
          "Automation.NotFoundError": (error) => Effect.fail(missingAutomation(error)),
          "Automation.DisabledError": () => Effect.fail(disabled()),
          "Permission.BlockedError": (error) => Effect.fail(new ForbiddenError({ message: error.message })),
          "Permission.CorrectedError": (error) => Effect.fail(new ForbiddenError({ message: error.feedback })),
          "Session.NotFoundError": (error) => Effect.fail(missingSession(error)),
        }),
      ),
    list: (query: LegacyListQuery) =>
      automations.list(query).pipe(
        Effect.map((data) => ({ data })),
        Effect.catchTags({
          "Automation.InvalidError": (error) =>
            Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" })),
          "Automation.DisabledError": () => Effect.fail(disabled()),
          "Session.NotFoundError": (error) => Effect.fail(missingSession(error)),
        }),
      ),
    get: (id: Automation.ID) => managed(automations.get(id).pipe(Effect.map((data) => ({ data })))),
    pause: (id: Automation.ID) => managed(automations.pause(id).pipe(Effect.map((data) => ({ data })))),
    resume: (id: Automation.ID) => managed(automations.resume(id).pipe(Effect.map((data) => ({ data })))),
    run: (id: Automation.ID) =>
      automations.runNow(id).pipe(
        Effect.map((data) => ({ data })),
        Effect.catchTags({
          "Automation.InvalidError": (error) =>
            Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" })),
          "Automation.NotFoundError": (error) => Effect.fail(missingAutomation(error)),
          "Automation.DisabledError": () => Effect.fail(disabled()),
        }),
      ),
    remove: (id: Automation.ID) => managed(automations.remove(id).pipe(Effect.as(HttpApiSchema.NoContent.make()))),
  }
})

function managed<A>(effect: Effect.Effect<A, Automation.NotFoundError | Automation.DisabledError>) {
  return effect.pipe(
    Effect.catchTags({
      "Automation.NotFoundError": (error) => Effect.fail(missingAutomation(error)),
      "Automation.DisabledError": () => Effect.fail(disabled()),
    }),
  )
}

function managedConflict<A>(
  id: Automation.ID,
  effect: Effect.Effect<A, Automation.NotFoundError | Automation.DisabledError | Automation.ConflictError>,
) {
  return effect.pipe(
    Effect.catchTags({
      "Automation.NotFoundError": (error) => Effect.fail(missingAutomation(error)),
      "Automation.DisabledError": () => Effect.fail(disabled()),
      "Automation.ConflictError": (error) => Effect.fail(conflict(error, id)),
    }),
  )
}

function conflict(error: Automation.ConflictError, id: Automation.ID) {
  return new ConflictError({ message: error.message, resource: id })
}

function missingAutomation(error: { readonly automationID: Automation.ID }) {
  return new AutomationNotFoundError({
    automationID: error.automationID,
    message: `Automation not found: ${error.automationID}`,
  })
}

function disabled() {
  return new ForbiddenError({ message: new Automation.DisabledError().message })
}
