import { Automation } from "@opencode/schema/automation"
import { Project } from "@opencode/schema/project"
import { PositiveInt } from "@opencode/schema/schema"
import { Session } from "@opencode/schema/session"
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiGroup, HttpApiSchema, OpenApi } from "effect/http-api"
import {
  AutomationNotFoundError,
  ConflictError,
  ForbiddenError,
  InvalidCursorError,
  InvalidRequestError,
  SessionNotFoundError,
} from "../errors.js"

const errors = [AutomationNotFoundError, ForbiddenError] as const
const params = { automationID: Automation.ID }

export const CreatePayload = Automation.CreateInput.annotate({ identifier: "Automation.CreatePayload" })
export type CreatePayload = typeof CreatePayload.Type

export const UpdatePayload = Automation.Update.annotate({ identifier: "Automation.UpdatePayload" })
export type UpdatePayload = typeof UpdatePayload.Type

export const ListQuery = Schema.Struct({
  projectID: Project.ID.pipe(Schema.optional).annotateKey({
    description: "Only automations belonging to this project.",
  }),
  sessionID: Session.ID.pipe(Schema.optional).annotateKey({
    description: "Only automations created by this Session.",
  }),
  status: Automation.Status.pipe(Schema.optional).annotateKey({
    description: "Only automations in this lifecycle status.",
  }),
  limit: Schema.NumberFromString.pipe(
    Schema.decodeTo(PositiveInt.check(Schema.isLessThanOrEqualTo(200))),
    Schema.optional,
  ).annotateKey({
    description: "Maximum number of automations to return (1-200). Defaults to 50.",
  }),
  cursor: Automation.ListCursor.pipe(Schema.optional).annotateKey({
    description:
      "Opaque cursor from a previous page's cursor.next. It carries that page's filters, so projectID, sessionID, and status are ignored.",
  }),
}).annotate({ identifier: "Automation.ListQuery" })
export type ListQuery = typeof ListQuery.Type

export const ListResponse = Schema.Struct({
  data: Schema.Array(Automation.Info),
  cursor: Schema.Struct({
    next: Automation.ListCursor.pipe(Schema.optional),
  }),
}).annotate({ identifier: "Automation.ListResponse" })
export type ListResponse = typeof ListResponse.Type

export const AutomationGroup = HttpApiGroup.make("server.automation")
  .add(
    HttpApiEndpoint.post("automation.create", "/api/automation", {
      payload: CreatePayload,
      success: Schema.Struct({ data: Automation.Info }),
      error: [InvalidRequestError, SessionNotFoundError, ForbiddenError],
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "automation.create",
        summary: "Create automation",
        description:
          "Create a timer automation owned by a Session that sends a prompt, runs a Code Mode program, or runs a shell command at an instant, every interval, or on a cron. MCP event watches are read-only over HTTP and must be created with the automation_create tool in a local session.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.get("automation.list", "/api/automation", {
      query: ListQuery,
      success: ListResponse,
      error: [InvalidCursorError, InvalidRequestError, SessionNotFoundError, ForbiddenError],
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "automation.list",
        summary: "List automations",
        description:
          "List automations, oldest first by creation time and ID, skipping automations whose directory disables them. Pass cursor.next to read the following page.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.get("automation.get", "/api/automation/:automationID", {
      params,
      success: Schema.Struct({ data: Automation.Info }),
      error: errors,
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "automation.get",
        summary: "Get automation",
        description: "Read one automation.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.patch("automation.update", "/api/automation/:automationID", {
      params,
      payload: UpdatePayload,
      success: Schema.Struct({ data: Automation.Info }),
      error: [...errors, InvalidRequestError, SessionNotFoundError, ConflictError],
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "automation.update",
        summary: "Update automation",
        description:
          "Update an automation in place, keeping its id, session, run count, and omitted fields. Pass null to clear expires, args, timeout, or state. Switching action.type returns 409; remove and recreate the automation instead. Changing an MCP event watch's trigger or executable requires the automation_update tool in a local session.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.post("automation.pause", "/api/automation/:automationID/pause", {
      params,
      success: Schema.Struct({ data: Automation.Info }),
      error: [...errors, ConflictError],
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "automation.pause",
        summary: "Pause automation",
        description:
          "Stop an automation from running until it is resumed. Idempotent when already paused; returns 409 when done.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.post("automation.resume", "/api/automation/:automationID/resume", {
      params,
      success: Schema.Struct({ data: Automation.Info }),
      error: [...errors, ConflictError],
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "automation.resume",
        summary: "Resume automation",
        description:
          "Resume a paused automation. A missed `at` runs once; repeating timers resume at their next slot; event watches request replay from their saved cursor. Idempotent when already active; returns 409 when done.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.post("automation.run", "/api/automation/:automationID/run", {
      params,
      success: Schema.Struct({ data: Automation.Info }),
      error: [...errors, ConflictError],
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "automation.run",
        summary: "Run automation now",
        description:
          "Run an active timer automation once now without changing its schedule. Returns 409 when paused, done, already running, or backed by an MCP event watch.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.delete("automation.remove", "/api/automation/:automationID", {
      params,
      success: HttpApiSchema.NoContent,
      error: errors,
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "automation.remove",
        summary: "Remove automation",
        description: "Delete an automation.",
      }),
    ),
  )
  .annotateMerge(
    OpenApi.annotations({
      title: "automation",
      description: "Scheduled and event-driven automations.",
    }),
  )
