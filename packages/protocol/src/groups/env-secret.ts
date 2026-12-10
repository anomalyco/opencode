import { EnvSecret } from "@opencode/schema/env-secret"
import { ProjectID } from "@opencode/schema/project-id"
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import { ForbiddenError, InvalidRequestError } from "../errors.js"

const EXPERIMENTAL = "Experimental: may change without compatibility guarantees."

export const ListQuery = Schema.Struct({
  projectID: Schema.optional(ProjectID).annotate({
    description: "Optional project ID to include project-scoped secrets alongside global secrets.",
  }),
  scope: Schema.optional(EnvSecret.Scope).annotate({
    description: "Optional scope filter: global or project.",
  }),
}).annotate({ identifier: "EnvSecret.ListQuery" })
export type ListQuery = typeof ListQuery.Type

export const RemoveQuery = Schema.Struct({
  name: EnvSecret.Name,
  scope: EnvSecret.Scope,
  projectID: Schema.optional(ProjectID),
}).annotate({ identifier: "EnvSecret.RemoveQuery" })
export type RemoveQuery = typeof RemoveQuery.Type

const annotations = (identifier: string, summary: string, description: string) =>
  OpenApi.annotations({
    identifier: `experimental.secret.${identifier}`,
    summary,
    description: `${description} ${EXPERIMENTAL}`,
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  })

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const EnvSecretEndpoints = [
  HttpApiEndpoint.get("secret.list", "/api/experimental/secret", {
    query: ListQuery,
    success: Schema.Struct({ data: Schema.Array(EnvSecret.Summary) }),
    error: [ForbiddenError],
  }).annotateMerge(
    annotations(
      "list",
      "List environment secrets",
      "List stored environment secret metadata (names, scopes, timestamps). Secret values are never returned.",
    ),
  ),
  HttpApiEndpoint.put("secret.set", "/api/experimental/secret", {
    payload: EnvSecret.SetInput,
    success: Schema.Struct({ data: EnvSecret.Summary }),
    error: [ForbiddenError, InvalidRequestError],
  }).annotateMerge(
    annotations(
      "set",
      "Set environment secret",
      "Create or rotate a write-only environment secret in global or project scope.",
    ),
  ),
  HttpApiEndpoint.delete("secret.remove", "/api/experimental/secret", {
    query: RemoveQuery,
    success: HttpApiSchema.NoContent,
    error: [ForbiddenError, InvalidRequestError],
  }).annotateMerge(
    annotations("remove", "Remove environment secret", "Delete a stored environment secret by name and scope."),
  ),
] as const