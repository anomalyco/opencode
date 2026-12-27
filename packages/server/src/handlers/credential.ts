import { Credential } from "@opencode/core/credential"
import { FileSystem } from "@opencode/core/filesystem"
import { Integration } from "@opencode/core/integration"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { AbsolutePath } from "@opencode/core/schema"
import { ConflictError } from "@opencode/protocol/errors"
import { Global } from "@opencode/util/global"
import { Effect } from "effect"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Api } from "../api"
import { requireConnectable } from "./integration"

export const CredentialHandler = HttpApiBuilder.group(Api, "server.credential", (handlers) =>
  Effect.gen(function* () {
    const global = yield* Global.Service
    const locations = yield* LocationServiceMap.Service
    // Credentials are global, so `integration.connect` is read from the global config Location, which carries managed
    // policy, the Console document, and user config.
    const services = locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))
    return handlers
      .handle(
        "credential.list",
        Effect.fnUntraced(function* (query) {
          const credential = yield* Credential.Service
         return { data: entries(yield* credential.all(), query.query.reveal === true) }
        }),
      )
      .handle(
        "credential.create",
        Effect.fnUntraced(function* (ctx) {
          yield* requireConnectable(ctx.payload.integrationID).pipe(
            Effect.provide(services),
            // The global config directory always exists.
            Effect.catchIf((error) => error instanceof FileSystem.DirectoryNotFoundError, Effect.die),
          )
          const credential = yield* Credential.Service
          if (ctx.payload.id && (yield* credential.get(ctx.payload.id)))
            return yield* new ConflictError({
              resource: ctx.payload.id,
              message: `Credential already exists: ${ctx.payload.id}`,
            })
          const created = yield* credential.create(ctx.payload)
          const entry = entries(yield* credential.list(created.integrationID), true).find((item) => item.id === created.id)
          return { data: entry ?? { ...created, active: false } }
        }),
      )
      .handle(
        "credential.update",
        Effect.fnUntraced(function* (ctx) {
          const credential = yield* Credential.Service
          yield* credential.update(ctx.params.credentialID, { label: ctx.payload.label })
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "credential.activate",
        Effect.fnUntraced(function* (ctx) {
          const credential = yield* Credential.Service
          yield* credential.activate(ctx.params.credentialID)
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "credential.remove",
        Effect.fnUntraced(function* (ctx) {
          // Removal goes through Integration so a sign-in method can revoke the credential remotely first.
          // The global config directory always exists.
          const integrations = yield* Integration.Service.pipe(Effect.provide(services), Effect.orDie)
          yield* integrations.connection.remove(ctx.params.credentialID)
          return HttpApiSchema.NoContent.make()
        }),
      )
  }),
)

// Credential listings order each integration's selected credential last.
// Unless the caller asks to reveal secrets, every secret field is masked with a placeholder.
const MASKED = "**********"

function maskValue(value: Credential.Value): Credential.Value {
 if (value.type === "oauth") return { ...value, refresh: MASKED, access: MASKED }
 if (value.type === "key") return { ...value, key: MASKED }
 return value
}

function entries(credentials: Credential.Info[], reveal = false) {
 const selected = new Map(credentials.map((item) => [item.integrationID, item.id]))
 return credentials.map((item) => ({
 id: item.id,
 integrationID: item.integrationID,
 label: item.label,
 active: selected.get(item.integrationID) === item.id,
 value: reveal ? item.value : maskValue(item.value),
 }))
}
