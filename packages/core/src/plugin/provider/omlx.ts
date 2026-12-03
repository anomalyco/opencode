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

// oMLX reads the levels each model's chat template accepts and reports them only on its admin API.
const AdminResponse = Schema.Struct({
  models: Schema.Array(
    Schema.Struct({
      id: Schema.String,
      reasoning_levels: Schema.NullOr(Schema.Array(Schema.String)).pipe(Schema.optional),
      // `/v1/models` lists an aliased model under its alias.
      settings: Schema.NullOr(Schema.Struct({ model_alias: Schema.NullOr(Schema.String).pipe(Schema.optional) })).pipe(
        Schema.optional,
      ),
    }),
  ),
})

export const make = createLocalProviderPlugin({
  id: "opencode.provider.omlx",
  providerID,
  name: "oMLX",
  origin: "http://127.0.0.1:8000",
  discover: (client) =>
    Effect.gen(function* () {
      const response = yield* client.getJson("/v1/models", Response)
      // The admin API is undocumented and may require a signed-in session, so models are listed without reasoning
      // levels when it doesn't answer.
      const admin = yield* client.getJson("/admin/api/models", AdminResponse).pipe(
        Effect.map(
          (result) =>
            new Map(
              result.models.map((model) => [model.settings?.model_alias || model.id, model.reasoning_levels ?? []]),
            ),
        ),
        Effect.orElseSucceed(() => new Map<string, readonly string[]>()),
      )
      return response.data
        .filter((model) => model.owned_by === providerID && model.id.length > 0)
        .map((model) => ({ ...model, reasoning: admin.get(model.id) ?? [] }))
        .toSorted((a, b) => a.id.localeCompare(b.id))
    }),
  // oMLX returns tool calls through each model's chat template; discovery doesn't report templates without them.
  model: (item) => ({
    id: item.id,
    tools: true,
    vision: item.model_type === "vlm",
    context: item.max_model_len,
    reasoning: item.reasoning,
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
