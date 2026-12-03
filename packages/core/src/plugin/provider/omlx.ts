import { define } from "@opencode/plugin/effect/plugin"
import { Effect, Schema } from "effect"
import { Flag } from "../../flag.js"
import type { PluginInternal } from "../internal.js"
import { createLocalProviderPlugin } from "./local.js"

const providerID = "omlx"

const RemoteModel = Schema.Struct({
  id: Schema.String,
  owned_by: Schema.String,
  model_type: Schema.String.pipe(Schema.optional),
  max_model_len: Schema.NullOr(Schema.Int).pipe(Schema.optional),
})

const Response = Schema.Struct({ data: Schema.Array(RemoteModel) })

// oMLX's model status reports the levels each model's chat template accepts and its effective output limit. It
// accepts the same API keys as inference, sub keys included.
const ModelStatus = Schema.Struct({
  id: Schema.String,
  // `/v1/models` lists an aliased model under its alias.
  model_alias: Schema.NullOr(Schema.String).pipe(Schema.optional),
  reasoning_levels: Schema.NullOr(Schema.Array(Schema.String)).pipe(Schema.optional),
  max_tokens: Schema.NullOr(Schema.Int).pipe(Schema.optional),
})

const StatusResponse = Schema.Struct({ models: Schema.Array(ModelStatus) })

export const make = createLocalProviderPlugin({
  id: "opencode.provider.omlx",
  providerID,
  name: "oMLX",
  origin: "http://127.0.0.1:8000",
  discover: (client) =>
    Effect.gen(function* () {
      const response = yield* client.getJson("/v1/models", Response)
      // Unlike `/v1/models`, the status needs a key even when oMLX allows inference without one, so models are still
      // listed, without its details, when it refuses.
      const status = yield* client.getJson("/v1/models/status", StatusResponse).pipe(
        Effect.map((result) => new Map(result.models.map((model) => [model.model_alias || model.id, model]))),
        Effect.orElseSucceed(() => new Map<string, typeof ModelStatus.Type>()),
      )
      return response.data
        .filter((model) => model.owned_by === providerID && model.id.length > 0)
        .map((model) => ({ ...model, status: status.get(model.id) }))
        .toSorted((a, b) => a.id.localeCompare(b.id))
    }),
  // oMLX returns tool calls through each model's chat template; discovery doesn't report templates without them.
  model: (item) => ({
    id: item.id,
    tools: true,
    vision: item.model_type === "vlm",
    context: item.max_model_len,
    output: item.status?.max_tokens,
    reasoning: item.status?.reasoning_levels ?? [],
  }),
})

const plugin = make()

export const OmlxPlugin = define({
  id: plugin.id,
  effect: Effect.fn(function* (ctx) {
    if (!(yield* Flag.enabled("omlx"))) return
    yield* plugin.effect(ctx)
  }),
} satisfies PluginInternal.InternalPlugin)
