import { EnvSecret } from "@opencode/core/env-secret"
import { InvalidRequestError } from "@opencode/protocol/errors"
import type { ListQuery, RemoveQuery } from "@opencode/protocol/groups/env-secret"
import { Effect } from "effect"
import { HttpApiSchema } from "effect/http-api"

/** `secret.*` in the `server.experimental` group. */
export const makeEnvSecret = Effect.gen(function* () {
  const secrets = yield* EnvSecret.Service

  const mapInvalid = <A>(effect: Effect.Effect<A, EnvSecret.InvalidError>) =>
    effect.pipe(
      Effect.catchTag("EnvSecret.InvalidError", (error) =>
        Effect.fail(
          new InvalidRequestError({
            message: error.message,
            kind: "env_secret_invalid",
            ...(error.field === undefined ? {} : { field: error.field }),
          }),
        ),
      ),
    )

  return {
    list: Effect.fn("EnvSecretHandler.list")(function* (query: ListQuery) {
      return {
        data: yield* secrets.list({
          ...(query.projectID === undefined ? {} : { projectID: query.projectID }),
          ...(query.scope === undefined ? {} : { scope: query.scope }),
        }),
      }
    }),
    set: Effect.fn("EnvSecretHandler.set")(function* (payload: EnvSecret.SetInput) {
      return {
        data: yield* secrets.set(payload).pipe(mapInvalid),
      }
    }),
    remove: Effect.fn("EnvSecretHandler.remove")(function* (query: RemoveQuery) {
      yield* secrets
        .remove({
          name: query.name,
          scope: query.scope,
          ...(query.projectID === undefined ? {} : { projectID: query.projectID }),
        })
        .pipe(mapInvalid)
      return HttpApiSchema.NoContent.make()
    }),
  }
})
