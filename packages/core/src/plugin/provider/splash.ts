import { Effect, Schema } from "effect"
import { createLocalProviderPlugin } from "./local.js"

const providerID = "splash"

// Splash reports what the served chat template does with each reasoning effort. `thinks` is null where a request's
// effort decides nothing (the template never switches reasoning or the server pins every request's effort), and
// `default` names the effort a request that sends none renders like, or null. There is no variant for the default:
// a request that sends no `reasoning_effort` gets the server's own default.
const Reasoning = Schema.Struct({
  thinks: Schema.NullOr(Schema.Boolean),
  efforts: Schema.Array(Schema.String),
  default: Schema.NullOr(Schema.String),
})

const RemoteModel = Schema.Struct({
  id: Schema.String,
  owned_by: Schema.String,
  context_length: Schema.optional(Schema.NullOr(Schema.Int)),
  max_model_len: Schema.optional(Schema.NullOr(Schema.Int)),
  vision: Schema.optional(Schema.NullOr(Schema.Boolean)),
  input_modalities: Schema.optional(Schema.NullOr(Schema.Array(Schema.String))),
  reasoning: Schema.optional(Schema.NullOr(Reasoning)),
})

const Response = Schema.Struct({ data: Schema.Array(RemoteModel) })

export const make = createLocalProviderPlugin({
  id: "opencode.provider.splash",
  providerID,
  name: "Splash",
  origin: "http://127.0.0.1:8000",
  discover: (client) =>
    Effect.gen(function* () {
      yield* client.get("/health")
      const response = yield* client.getJson("/v1/models", Response)
      return response.data
        .filter((model) => model.owned_by === providerID && model.id.length > 0)
        .toSorted((a, b) => a.id.localeCompare(b.id))
    }),
  // Tool calling depends on the served chat format, which discovery does not report.
  model: (item) => {
    const reasoning = item.reasoning
    // The efforts are the ones the template renders distinctly; "none" is always sendable where the template
    // reasons, so a model that thinks by default also offers it as a way to switch reasoning off.
    const values = [...(reasoning?.thinks ? ["none"] : []), ...(reasoning?.efforts ?? [])]
    const context = item.context_length ?? item.max_model_len
    // The context window includes the output allowance. Mirroring Splash's launcher splits it the same way so
    // compaction keeps its normal reserve instead of overflowing when a model writes at full length.
    const output =
      typeof context === "number" && context > 0 ? Math.min(32_768, Math.max(1, Math.floor(context / 4))) : undefined
    return {
      id: item.id,
      context,
      ...(typeof context === "number" && output !== undefined ? { input: context - output, output } : {}),
      vision: item.vision === true,
      pdf: (item.input_modalities ?? []).includes("pdf"),
      ...(values.length > 0 ? { reasoning: [{ type: "effort" as const, values }] } : {}),
    }
  },
})

export const SplashPlugin = make()