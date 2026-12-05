import { Model } from "@opencode/core/model"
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
          return yield* response(
            models
              .available(ctx.query.types)
              .pipe(Effect.map((list) => (ctx.query.mime ? list : list.map(withoutMime)))),
          )
        }),
      )
      .handle(
        "model.default",
        Effect.fnUntraced(function* (ctx) {
          const models = yield* Model.Service
          return yield* response(
            models.default().pipe(Effect.map((model) => (ctx.query.mime || !model ? model : withoutMime(model)))),
          )
        }),
      )
  }),
)

// Clients built before exact MIME types expect only kinds in these lists.
function withoutMime(model: Model.Info): Model.Info {
  const kinds = (list: readonly string[]) => list.filter((item) => !item.includes("/"))
  return {
    ...model,
    capabilities: {
      ...model.capabilities,
      input: kinds(model.capabilities.input),
      output: kinds(model.capabilities.output),
    },
  }
}
