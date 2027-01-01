import { Automation } from "@opencode/schema/automation"
import { AutomationLegacy } from "@opencode/schema/automation-legacy"
import { Session } from "@opencode/schema/session"
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import { AutomationNotFoundError, ForbiddenError, InvalidRequestError, SessionNotFoundError } from "../../errors.js"

const EXPERIMENTAL =
  "Experimental: may change without compatibility guarantees. Set automations to false in the directory's config to disable access."
const errors = [AutomationNotFoundError, ForbiddenError] as const
const params = { automationID: Automation.ID }
const annotations = (identifier: string, summary: string, description: string) =>
  OpenApi.annotations({
    identifier: `experimental.automation.${identifier}`,
    summary,
    description: `${description} ${EXPERIMENTAL} Deprecated: use /api/automation (client.automation.${identifier === "delete" ? "remove" : identifier}). Removed in the next minor.`,
    deprecated: true,
    // The routes share the `server.experimental` group with the persistent PTY prototype; tag them on their own.
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  })

/** @deprecated Use `Automation.CreateInput`. Removed in the next minor. */
export const CreatePayload = AutomationLegacy.CreateInput.annotate({
  identifier: "ExperimentalAutomation.CreatePayload",
})
/** @deprecated Use `Automation.CreateInput`. Removed in the next minor. */
export type CreatePayload = typeof CreatePayload.Type

/** @deprecated Use `Automation.Update`. Removed in the next minor. */
export const UpdatePayload = AutomationLegacy.Update.annotate({
  identifier: "ExperimentalAutomation.UpdatePayload",
})
/** @deprecated Use `Automation.Update`. Removed in the next minor. */
export type UpdatePayload = typeof UpdatePayload.Type

/** @deprecated Removed in the next minor. */
export const ListQuery = Schema.Struct({
  sessionID: Session.ID.pipe(Schema.optional).annotate({ description: "Only automations created by this Session." }),
  directory: Schema.String.pipe(Schema.optional).annotate({
    description: "Only automations in the project that owns this directory.",
  }),
}).annotate({ identifier: "ExperimentalAutomation.ListQuery" })
/** @deprecated Removed in the next minor. */
export type ListQuery = typeof ListQuery.Type

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const AutomationEndpoints = [
  HttpApiEndpoint.post("automation.create", "/api/experimental/automation", {
    payload: CreatePayload,
    success: Schema.Struct({ data: AutomationLegacy.Info }),
    error: [InvalidRequestError, SessionNotFoundError, ForbiddenError],
  }).annotateMerge(
    annotations(
      "create",
      "Create automation",
      "Create an automation that sends a prompt, runs a Code Mode program, or runs a shell command at a time, every interval, or on a cron. Creating an MCP event watch requires the automation_create tool in a local session; a session ID over HTTP is not a watch authorization.",
    ),
  ),
  HttpApiEndpoint.get("automation.list", "/api/experimental/automation", {
    query: ListQuery,
    success: Schema.Struct({ data: Schema.Array(AutomationLegacy.Info) }),
    error: [SessionNotFoundError, ForbiddenError, InvalidRequestError],
  }).annotateMerge(annotations("list", "List automations", "List automations, oldest first.")),
  HttpApiEndpoint.get("automation.get", "/api/experimental/automation/:automationID", {
    params,
    success: Schema.Struct({ data: AutomationLegacy.Info }),
    error: errors,
  }).annotateMerge(annotations("get", "Get automation", "Read one automation.")),
  HttpApiEndpoint.patch("automation.update", "/api/experimental/automation/:automationID", {
    params,
    payload: UpdatePayload,
    success: Schema.Struct({ data: AutomationLegacy.Info }),
    error: [...errors, InvalidRequestError, SessionNotFoundError],
  }).annotateMerge(
    annotations(
      "update",
      "Update automation",
      "Update an automation in place, keeping its id, session, run count, and omitted fields. A new trigger or expires reactivates a done automation (a paused one stays paused), and runs in progress finish with the old settings. Updating an MCP event watch requires the automation_update tool in a local session.",
    ),
  ),
  HttpApiEndpoint.post("automation.pause", "/api/experimental/automation/:automationID/pause", {
    params,
    success: Schema.Struct({ data: AutomationLegacy.Info }),
    error: errors,
  }).annotateMerge(annotations("pause", "Pause automation", "Stop an automation from running until it is resumed.")),
  HttpApiEndpoint.post("automation.resume", "/api/experimental/automation/:automationID/resume", {
    params,
    success: Schema.Struct({ data: AutomationLegacy.Info }),
    error: errors,
  }).annotateMerge(
    annotations(
      "resume",
      "Resume automation",
      "Resume a paused automation. A missed `at` runs once; repeating timers resume at their next slot. Event watches request replay from their saved cursor.",
    ),
  ),
  HttpApiEndpoint.post("automation.run", "/api/experimental/automation/:automationID/run", {
    params,
    success: Schema.Struct({ data: AutomationLegacy.Info }),
    error: [...errors, InvalidRequestError],
  }).annotateMerge(
    annotations(
      "run",
      "Run automation now",
      "Run an active timer automation once now. Its schedule stays as it was, so it still runs at its next slot. Event automations run only when their event arrives.",
    ),
  ),
  HttpApiEndpoint.delete("automation.delete", "/api/experimental/automation/:automationID", {
    params,
    success: HttpApiSchema.NoContent,
    error: errors,
  }).annotateMerge(annotations("delete", "Delete automation", "Delete an automation.")),
] as const
