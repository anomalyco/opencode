import { Credential } from "@opencode/schema/credential"
import { ProjectID } from "@opencode/schema/project-id"
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import { ForbiddenError, InvalidRequestError } from "../errors.js"

const EXPERIMENTAL = "Experimental: may change without compatibility guarantees."

export const ListQuery = Schema.Struct({
  projectID: Schema.optional(ProjectID).annotate({
    description: "Optional project ID to include project-scoped secrets alongside global secrets.",
  }),
  scope: Schema.optional(Credential.SecretScope).annotate({
    description: "Optional scope filter: global or project.",
  }),
}).annotate({ identifier: "Credential.SecretListQuery" })
export type ListQuery = typeof ListQuery.Type

export const RemoveQuery = Schema.Struct({
  name: Credential.SecretName,
  scope: Credential.SecretScope,
  projectID: Schema.optional(ProjectID),
}).annotate({ identifier: "Credential.SecretRemoveQuery" })
export type RemoveQuery = typeof RemoveQuery.Type

const annotations = (identifier: string, summary: string, description: string) =>
  OpenApi.annotations({
    identifier: `experimental.secret.${identifier}`,
    summary,
    description: `${description} ${EXPERIMENTAL}`,
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  })

/** Lives in the `server.experimental` group. */
export const SecretEndpoints = [
  HttpApiEndpoint.get("secret.list", "/api/experimental/secret", {
    query: ListQuery,
    success: Schema.Struct({ data: Schema.Array(Credential.SecretSummary) }),
    error: [ForbiddenError],
  }).annotateMerge(
    annotations(
      "list",
      "List automation secrets",
      "List write-only secret metadata. Secret values are never returned.",
    ),
  ),
  HttpApiEndpoint.put("secret.set", "/api/experimental/secret", {
    payload: Credential.SecretSetInput,
    success: Schema.Struct({ data: Credential.SecretSummary }),
    error: [ForbiddenError, InvalidRequestError],
  }).annotateMerge(
    annotations("set", "Set automation secret", "Create or rotate a named secret in global or project scope."),
  ),
  HttpApiEndpoint.delete("secret.remove", "/api/experimental/secret", {
    query: RemoveQuery,
    success: HttpApiSchema.NoContent,
    error: [ForbiddenError, InvalidRequestError],
  }).annotateMerge(annotations("remove", "Remove automation secret", "Delete a named secret by scope.")),
] as const
