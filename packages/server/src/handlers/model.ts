import { Model } from "@opencode/core/model"
import { ProviderRefresh } from "@opencode/core/plugin/provider/refresh"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

export const ModelHandler = HttpApiBuilder.group(Api, "server.model", (handlers) =>
  Effect.gen(function* () {
    return handlers
      .handle(
        "model.list",
        Effect.fnUntraced(function* (ctx) {
          const models = yield* Model.Service
          const refreshes = yield* ProviderRefresh.Service
          // Sample before the read so discovery finishing during it cannot mark a stale snapshot as complete.
          const discovering = yield* refreshes.discovering
          const result = yield* response(models.available(ctx.query.types))
          return discovering ? { ...result, discovering } : result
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
