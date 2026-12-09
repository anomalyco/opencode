import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { Effect, Schema } from "effect"
import { HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

const encodeModelList = Schema.encodeEffect(Location.response(Schema.Array(Model.Info)))
const textEncoder = new TextEncoder()
const MAX_FILTER_CACHE_ENTRIES = 32

type CachedResponse = {
  readonly directory: Location.Ref["directory"]
  readonly data: readonly Model.Info[]
  readonly bytes: Uint8Array
}

export const ModelHandler = HttpApiBuilder.group(Api, "server.model", (handlers) =>
  Effect.gen(function* () {
    const defaultCache = new WeakMap<Model.Interface, CachedResponse>()
    const filteredCache = new WeakMap<Model.Interface, Map<string, CachedResponse>>()

    const encodeBytes = (directory: Location.Ref["directory"], data: readonly Model.Info[]) =>
      encodeModelList({ location: { directory }, data }).pipe(
        Effect.map((encoded) => textEncoder.encode(JSON.stringify(encoded))),
        Effect.orDie,
      )

    return handlers
      .handle(
        "model.list",
        Effect.fnUntraced(function* (ctx) {
          const models = yield* Model.Service
          const location = yield* Location.Service
          const types = ctx.query.types
          const data = yield* models.available(types)
          if (types === undefined || types.length === 0) {
            const cached = defaultCache.get(models)
            if (cached && cached.directory === location.directory && cached.data === data) {
              return HttpServerResponse.uint8Array(cached.bytes, { contentType: "application/json" })
            }
            const bytes = yield* encodeBytes(location.directory, data)
            defaultCache.set(models, { directory: location.directory, data, bytes })
            return HttpServerResponse.uint8Array(bytes, { contentType: "application/json" })
          }
          const key = types.length === 1 ? types[0]! : types.join("\0")
          const entries = filteredCache.get(models) ?? new Map<string, CachedResponse>()
          if (!filteredCache.has(models)) filteredCache.set(models, entries)
          const cached = entries.get(key)
          if (cached && cached.directory === location.directory && cached.data === data) {
            return HttpServerResponse.uint8Array(cached.bytes, { contentType: "application/json" })
          }
          const bytes = yield* encodeBytes(location.directory, data)
          if (entries.size >= MAX_FILTER_CACHE_ENTRIES) entries.clear()
          entries.set(key, { directory: location.directory, data, bytes })
          return HttpServerResponse.uint8Array(bytes, { contentType: "application/json" })
        }),
      )
      .handle(
        "model.default",
        Effect.fnUntraced(function* () {
          const models = yield* Model.Service
          return yield* response(models.default())
        }),
      )
  }),
)
