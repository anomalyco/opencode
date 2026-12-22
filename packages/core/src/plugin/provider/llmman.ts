import { Effect, Schema } from "effect"
import { createOllamaProviderPlugin } from "./ollama.js"

// A search with `fit` asks the registries for each row's size, which can outlast the usual request limit.
const searchTimeout = "45 seconds"

const Amount = Schema.NullOr(Schema.Finite).pipe(Schema.optional)
const Search = Schema.Struct({
  models: Schema.Array(Schema.Struct({ name: Schema.String, size: Amount, fit: Amount, pulls: Amount })),
})
const Card = Schema.Struct({
  variants: Schema.Array(
    Schema.Struct({
      name: Schema.String,
      tag: Schema.String,
      size: Amount,
      // Older llmman releases report no fit per variant.
      fit: Amount,
      default: Schema.Boolean,
      unsupported: Schema.Boolean.pipe(Schema.optional),
    }),
  ),
})

export const make = createOllamaProviderPlugin({
  id: "opencode.provider.llmman",
  providerID: "llmman",
  name: "llmman",
  origin: "http://127.0.0.1:17434",
  // llmman finishes a download whether or not the client stays connected.
  cancel: "continues",
  search: {
    query: (client, query) =>
      client
        .getJson(query ? "/llmman/search" : "/llmman/search/popular", Search, {
          params: { ...(query ? { q: query } : {}), limit: "15", fit: "1" },
          timeout: searchTimeout,
        })
        .pipe(
          Effect.map((response) =>
            response.models.map((model) => ({
              name: model.name,
              size: model.size ?? undefined,
              fit: model.fit ?? undefined,
              pulls: model.pulls ?? undefined,
            })),
          ),
        ),
    variants: (client, name) =>
      client.getJson("/llmman/search/model", Card, { params: { name, fit: "1" }, timeout: searchTimeout }).pipe(
        Effect.map((card) =>
          card.variants.map((variant) => ({
            name: variant.name,
            tag: variant.tag,
            size: variant.size ?? undefined,
            fit: variant.fit ?? undefined,
            default: variant.default,
            unsupported: variant.unsupported ?? false,
          })),
        ),
      ),
  },
})

export const LlmmanPlugin = make()
