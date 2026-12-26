import { Effect, Schema } from "effect"
import { createLocalProviderPlugin } from "./local.js"

const Details = Schema.Struct({
  parent_model: Schema.String.pipe(Schema.optional),
  format: Schema.String,
  family: Schema.String,
  families: Schema.Array(Schema.String).pipe(Schema.optional),
  parameter_size: Schema.String,
  quantization_level: Schema.String,
  runner: Schema.String.pipe(Schema.optional),
})

const RemoteModel = Schema.Struct({
  name: Schema.String,
  model: Schema.String,
  remote_model: Schema.String.pipe(Schema.optional),
  remote_host: Schema.String.pipe(Schema.optional),
  modified_at: Schema.String,
  size: Schema.Int,
  digest: Schema.String,
  details: Details,
})

const TagsResponse = Schema.Struct({ models: Schema.Array(RemoteModel) })
const ShowRequest = Schema.Struct({ model: Schema.String })
const ShowResponse = Schema.Struct({
  parameters: Schema.String.pipe(Schema.optional),
  license: Schema.String.pipe(Schema.optional),
  modified_at: Schema.String.pipe(Schema.optional),
  details: Details.pipe(Schema.optional),
  template: Schema.String.pipe(Schema.optional),
  capabilities: Schema.Array(Schema.String).pipe(Schema.optional),
  model_info: Schema.Record(Schema.String, Schema.Unknown).pipe(Schema.optional),
})

const PsResponse = Schema.Struct({
  models: Schema.Array(Schema.Struct({ digest: Schema.String, context_length: Schema.Int.pipe(Schema.optional) })),
})

type DiscoveredModel = typeof RemoteModel.Type & { show: typeof ShowResponse.Type; loaded: number | undefined }
type ShowCache = {
  apiKey?: string
  entries: Map<string, { digest: string; info: typeof ShowResponse.Type; loaded: number | undefined }>
}

const shows = new Map<string, ShowCache>()

export const make = createLocalProviderPlugin({
  id: "opencode.provider.ollama",
  providerID: "ollama",
  name: "Ollama",
  origin: "http://127.0.0.1:11434",
  stripPathSuffix: /\/(?:v1|api)$/,
  discover: (client) =>
    Effect.gen(function* () {
      const cached = shows.get(client.root)
      const previous = cached && cached.apiKey === client.apiKey ? cached.entries : new Map()
      shows.set(client.root, { apiKey: client.apiKey, entries: previous })
      const response = yield* client.getJson("/api/tags", TagsResponse)
      const summaries = response.models
        .filter((model) => model.model.length > 0)
        .toSorted((a, b) => a.model.localeCompare(b.model))
      // A loaded model reports the window Ollama runs it with, the only place the server's default shows up. Ollama
      // unloads idle models, so the last loaded window is kept for the digest.
      const running = yield* client.getJson("/api/ps", PsResponse).pipe(Effect.orElseSucceed(() => ({ models: [] })))
      const entries = new Map<string, { digest: string; info: typeof ShowResponse.Type; loaded: number | undefined }>()
      const models = yield* Effect.forEach(
        summaries,
        (model) =>
          Effect.gen(function* () {
            const saved = previous.get(model.model)
            const info =
              saved?.digest === model.digest
                ? saved.info
                : yield* client.postJson("/api/show", ShowRequest, { model: model.model }, ShowResponse)
            const loaded =
              running.models.find((item) => item.digest === model.digest)?.context_length ??
              (saved?.digest === model.digest ? saved.loaded : undefined)
            entries.set(model.model, { digest: model.digest, info, loaded })
            return { ...model, show: info, loaded }
          }).pipe(Effect.orElseSucceed(() => undefined)),
        { concurrency: 4 },
      )
      shows.set(client.root, { apiKey: client.apiKey, entries })
      return models.filter(
        (model): model is DiscoveredModel =>
          model !== undefined && (model.show.capabilities?.includes("completion") ?? false),
      )
    }),
  model: (item) => ({
    id: item.model,
    name: item.name || item.model,
    family: item.show.details?.family || item.details.family,
    tools: item.show.capabilities?.includes("tools"),
    vision: item.show.capabilities?.includes("vision"),
    context: contextLimit(item.show, item.loaded),
  }),
})

export const OllamaPlugin = make()

/**
 * Ollama runs the model with the Modelfile's `num_ctx`, or without one the server's default, which only `/api/ps` reports
 * for a loaded model. Either is capped at the trained `context_length`, and Ollama silently drops the oldest messages
 * beyond it. The MLX runner is the exception: it treats both as a memory hint and accepts prompts up to
 * `context_length`. A `num_ctx` wins over the loaded window, which another client's request may have set.
 */
function contextLimit(show: typeof ShowResponse.Type, loaded: number | undefined) {
  const trained = Object.entries(show.model_info ?? {}).flatMap(([key, value]) =>
    key.endsWith(".context_length") && typeof value === "number" && value > 0 ? [value] : [],
  )[0]
  if (show.details?.runner === "mlx") return trained
  const window = Number(show.parameters?.match(/^num_ctx\s+(\d+)\s*$/m)?.[1]) || loaded
  if (!window) return trained
  return trained ? Math.min(window, trained) : window
}
