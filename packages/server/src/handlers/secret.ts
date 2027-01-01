import { Credential } from "@opencode/core/credential"
import { FileSystem } from "@opencode/core/filesystem"
import { Flag } from "@opencode/core/flag"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { ForbiddenError, InvalidRequestError } from "@opencode/protocol/errors"
import type { ListQuery, RemoveQuery } from "@opencode/protocol/groups/secret"
import { Effect } from "effect"
import type { HttpServerRequest } from "effect/http"
import { HttpApiSchema } from "effect/http-api"
import { requestRef } from "../location"

export const makeSecret = Effect.gen(function* () {
  const credentials = yield* Credential.Service
  const locations = yield* LocationServiceMap.Service

  const requireEnabled = (request: HttpServerRequest.HttpServerRequest) =>
    Effect.gen(function* () {
      const flags = yield* Flag.Service
      if (yield* flags.enabled("agent_automations")) return
      return yield* new ForbiddenError({
        message: "Automation secrets are disabled; enable experimental.agent_automations.",
      })
    }).pipe(
      Effect.provide(locations.get(requestRef(request))),
      Effect.catchIf((error) => error instanceof FileSystem.DirectoryNotFoundError, Effect.die),
    )

  const mapInvalid = <A>(effect: Effect.Effect<A, Credential.InvalidError>) =>
    effect.pipe(
      Effect.catchTag("Credential.InvalidError", (error) =>
        Effect.fail(
          new InvalidRequestError({
            message: error.message,
            kind: "credential_secret_invalid",
            ...(error.field === undefined ? {} : { field: error.field }),
          }),
        ),
      ),
    )

  return {
    list: Effect.fn("CredentialSecretHandler.list")(function* (query: ListQuery, request: HttpServerRequest.HttpServerRequest) {
      yield* requireEnabled(request)
      return {
        data: yield* credentials.secrets({
          ...(query.projectID === undefined ? {} : { projectID: query.projectID }),
          ...(query.scope === undefined ? {} : { scope: query.scope }),
        }),
      }
    }),
    set: Effect.fn("CredentialSecretHandler.set")(function* (
      payload: Credential.SecretSetInput,
      request: HttpServerRequest.HttpServerRequest,
    ) {
      yield* requireEnabled(request)
      return { data: yield* credentials.setSecret(payload).pipe(mapInvalid) }
    }),
    remove: Effect.fn("CredentialSecretHandler.remove")(function* (
      query: RemoveQuery,
      request: HttpServerRequest.HttpServerRequest,
    ) {
      yield* requireEnabled(request)
      yield* credentials
        .removeSecret({
          name: query.name,
          scope: query.scope,
          ...(query.projectID === undefined ? {} : { projectID: query.projectID }),
        })
        .pipe(mapInvalid)
      return HttpApiSchema.NoContent.make()
    }),
  }
})
