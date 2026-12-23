import { Job } from "@opencode/schema/job"
import { Session } from "@opencode/schema/session"
import { Schema, SchemaGetter } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import { InvalidRequestError, SessionNotFoundError } from "../errors.js"

const BooleanFromString = Schema.Literals(["true", "false"]).pipe(
  Schema.decodeTo(Schema.Boolean, {
    decode: SchemaGetter.transform((value) => value === "true"),
    encode: SchemaGetter.transform((value): "true" | "false" => (value ? "true" : "false")),
  }),
)

export const ListQuery = Schema.Struct({
  sessionID: Schema.optional(Session.ID).annotate({
    description: "Filter to background jobs owned by this session.",
  }),
  kind: Schema.optional(Job.Kind).annotate({
    description: "Filter by background job kind.",
  }),
  status: Schema.optional(Job.Status).annotate({
    description: "Filter by job status (running, completed, error, or cancelled).",
  }),
  descendants: Schema.optional(BooleanFromString).annotate({
    description: "When sessionID is set, also include background jobs owned by child and nested subagent sessions.",
  }),
}).annotate({ identifier: "Job.ListQuery" })
export type ListQuery = typeof ListQuery.Type

export const CancelQuery = Schema.Struct({
  quiet: Schema.optional(BooleanFromString).annotate({
    description: "When true, cancel without queuing a cancellation notice because the caller reports it itself.",
  }),
}).annotate({ identifier: "Job.CancelQuery" })
export type CancelQuery = typeof CancelQuery.Type

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const JobEndpoints = [
  HttpApiEndpoint.get("job.list", "/api/experimental/job", {
    query: ListQuery,
    success: Schema.Struct({ data: Schema.Array(Job.Info) }),
    error: [InvalidRequestError, SessionNotFoundError],
  }).annotateMerge(
    OpenApi.annotations({
      identifier: "experimental.job.list",
      summary: "List background jobs",
      description:
        "List active and unconsumed background jobs, optionally filtered by owning session, descendants, or kind. Experimental: may change without compatibility guarantees.",
      transform: (operation) => ({ ...operation, tags: ["experimental"] }),
    }),
  ),
  HttpApiEndpoint.post("job.cancel", "/api/experimental/job/:id/cancel", {
    params: { id: Schema.String },
    query: CancelQuery,
    success: HttpApiSchema.NoContent,
  }).annotateMerge(
    OpenApi.annotations({
      identifier: "experimental.job.cancel",
      summary: "Cancel background job",
      description:
        "Cancel a running background job, interrupting the work it started. Cancelling a job that already finished does nothing. With quiet=true, no cancellation notice is queued because the caller reports it itself. Experimental: may change without compatibility guarantees.",
      transform: (operation) => ({ ...operation, tags: ["experimental"] }),
    }),
  ),
] as const
