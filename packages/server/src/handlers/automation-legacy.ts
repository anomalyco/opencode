import { Automation } from "@opencode/core/automation"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Permission } from "@opencode/core/permission"
import { AutomationLegacyAdapter } from "@opencode/core/plugin/automation-legacy"
import { Project } from "@opencode/core/project"
import { Session } from "@opencode/core/session"
import { AutomationNotFoundError, ForbiddenError, InvalidRequestError } from "@opencode/protocol/errors"
import type { CreatePayload, ListQuery, UpdatePayload } from "@opencode/protocol/groups/experimental/automation"
import { Effect } from "effect"
import { HttpApiSchema } from "effect/http-api"
import { missingSession } from "./session-error"

const wrap = <A>(data: A) => ({ data })
const invalid = (error: { readonly message: string }) =>
  Effect.fail(new InvalidRequestError({ message: error.message, kind: "automation" }))
const disabled = () => Effect.fail(new ForbiddenError({ message: new Automation.DisabledError().message }))
const missing = (error: { readonly automationID: Automation.ID }) =>
  Effect.fail(
    new AutomationNotFoundError({
      automationID: error.automationID,
      message: `Automation not found: ${error.automationID}`,
    }),
  )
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

/**
 * Deprecated `automation.*` adapter in `server.experimental`, preserving the flat shapes and old status codes
 * (`pause`/`resume` on `done` -> 200, `run` conflict -> 400) until the next minor.
 * @deprecated Removed in the next minor.
 */
export const makeAutomation = Effect.gen(function* () {
  const automations = yield* Automation.Service
  const sessions = yield* Session.Service
  const projects = yield* Project.Service
  const locations = yield* LocationServiceMap.Service
  const deps = { automations, sessions, projects, locations }

  const lifecycle = (
    id: Automation.ID,
    effect: Effect.Effect<Automation.Info, Automation.NotFoundError | Automation.DisabledError | Automation.ConflictError>,
  ) =>
    effect.pipe(
      Effect.catchTag("Automation.ConflictError", () => automations.get(id)),
      Effect.flatMap((info) => AutomationLegacyAdapter.render(automations, info)),
        Effect.map(wrap),
      Effect.catchTags(baseErrors),
    )

  return {
    create: (payload: CreatePayload) =>
      AutomationLegacyAdapter.create(deps, payload).pipe(unattended, Effect.map(wrap), Effect.catchTags(writeErrors)),
    update: (id: Automation.ID, payload: UpdatePayload) =>
      AutomationLegacyAdapter.update(deps, id, payload).pipe(
        unattended,
        Effect.map(wrap),
        Effect.catchTags({ ...writeErrors, "Automation.NotFoundError": missing }),
      ),
    list: (query: ListQuery) =>
      AutomationLegacyAdapter.list(deps, query).pipe(
        Effect.map(wrap),
        Effect.catchTags({
          "Automation.InvalidError": invalid,
          "Automation.DisabledError": disabled,
          "Session.NotFoundError": writeErrors["Session.NotFoundError"],
        }),
      ),
    get: (id: Automation.ID) =>
      automations.get(id).pipe(
        Effect.flatMap((info) => AutomationLegacyAdapter.render(automations, info)),
        Effect.map(wrap),
        Effect.catchTags(baseErrors),
      ),
    pause: (id: Automation.ID) => lifecycle(id, automations.pause(id)),
    resume: (id: Automation.ID) => lifecycle(id, automations.resume(id)),
    run: (id: Automation.ID) =>
      automations.runNow(id).pipe(
        Effect.flatMap((info) => AutomationLegacyAdapter.render(automations, info)),
        Effect.map(wrap),
        Effect.catchTags({ ...baseErrors, "Automation.ConflictError": invalid }),
      ),
    remove: (id: Automation.ID) =>
      automations.remove(id).pipe(Effect.as(HttpApiSchema.NoContent.make()), Effect.catchTags(baseErrors)),
  }
})
