import { Model } from "@opencode/core/model"
import { ModelsDev } from "@opencode/core/models-dev"
import type { CatalogEntry } from "@opencode/schema/model"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

// Prefer canonical maker entries over aggregator duplicates (e.g. openrouter/vercel).
const MAKERS = new Set([
  "openai",
  "anthropic",
  "google",
  "deepseek",
  "xai",
  "mistral",
  "qwen",
  "zhipuai",
  "moonshotai",
  "minimax",
  "meta",
  "cohere",
  "alibaba",
])

type Candidate = {
  readonly entry: CatalogEntry
  readonly idLower: string
  readonly nameLower: string
  readonly hay: string
  readonly maker: boolean
  readonly bare: boolean
  readonly deprecated: boolean
  readonly released: number
}

function searchCatalog(snapshots: readonly ModelsDev.Snapshot[], rawQuery: string | undefined) {
  const best = new Map<string, Candidate>()
  for (const snapshot of snapshots) {
    const maker = MAKERS.has(snapshot.info.id)
    for (const model of snapshot.models) {
      if (model.type !== undefined && model.type !== "chat") continue
      const slash = model.id.indexOf("/")
      const bare = slash < 0
      const canonicalID = bare ? model.id : model.id.slice(slash + 1)
      if (!canonicalID) continue
      const key = canonicalID.toLowerCase()
      const candidate: Candidate = {
        entry: {
          id: canonicalID,
          name: model.name,
          provider: snapshot.info.name,
          context: model.limit.context,
          output: model.limit.output,
          tools: model.capabilities.tools,
          images: model.capabilities.input.includes("image"),
          reasoning: model.variants.length > 0,
        },
        idLower: key,
        nameLower: model.name.toLowerCase(),
        hay: `${key} ${model.name.toLowerCase()} ${snapshot.info.name.toLowerCase()}`,
        maker,
        bare,
        deprecated: model.status === "deprecated",
        released: model.time.released,
      }
      const prev = best.get(key)
      if (!prev || prefer(candidate, prev)) best.set(key, candidate)
    }
  }
  const query = (rawQuery ?? "").trim().toLowerCase()
  const tokens = query ? query.split(/\s+/u).filter(Boolean) : []
  const limit = tokens.length > 0 ? 20 : 12
  const matched = Array.from(best.values()).filter(
    (item) => tokens.every((token) => item.hay.includes(token)) && (tokens.length > 0 || !item.deprecated),
  )
  matched.sort((a, b) => compareCandidates(a, b, query))
  return matched.slice(0, limit).map((item) => item.entry)
}

function prefer(next: Candidate, prev: Candidate) {
  if (next.deprecated !== prev.deprecated) return !next.deprecated
  if (next.maker !== prev.maker) return next.maker
  if (next.bare !== prev.bare) return next.bare
  return next.released > prev.released
}

function matchRank(item: Candidate, query: string) {
  if (!query) return 0
  if (item.idLower === query) return 0
  if (item.idLower.startsWith(query)) return 1
  if (item.nameLower === query) return 2
  if (item.nameLower.startsWith(query)) return 3
  if (item.idLower.includes(query)) return 4
  return 5
}

function compareCandidates(a: Candidate, b: Candidate, query: string) {
  const rank = matchRank(a, query) - matchRank(b, query)
  if (rank !== 0) return rank
  if (a.deprecated !== b.deprecated) return a.deprecated ? 1 : -1
  if (a.maker !== b.maker) return a.maker ? -1 : 1
  if (a.released !== b.released) return b.released - a.released
  return a.idLower.localeCompare(b.idLower)
}

export const ModelHandler = HttpApiBuilder.group(Api, "server.model", (handlers) =>
  Effect.gen(function* () {
    return handlers
      .handle(
        "model.list",
        Effect.fnUntraced(function* (ctx) {
          const models = yield* Model.Service
          return yield* response(models.available(ctx.query.types))
        }),
      )
      .handle(
        "model.default",
        Effect.fnUntraced(function* () {
          const models = yield* Model.Service
          return yield* response(models.default())
        }),
      )
      .handle(
        "model.catalog",
        Effect.fnUntraced(function* (ctx) {
          const modelsDev = yield* ModelsDev.Service
          return searchCatalog(yield* modelsDev.get(), ctx.query.q)
        }),
      )
  }),
)