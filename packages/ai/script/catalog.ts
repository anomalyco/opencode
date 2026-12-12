#!/usr/bin/env bun
/**
 * Writes each provider's bundled models (`src/providers/catalog/<provider>.json`) from the models.dev v2 catalog
 * and syncs the byte-identical Rust copies in `packages/ai-rs/crates/opencode-ai/catalog/`.
 *
 *   bun run catalog [path-or-url]
 *   bun script/catalog.ts [path-or-url]
 *
 * A file holds a provider's chat models grouped by the API they default to, one model per line. A model's API is its
 * `recommended_api` when the provider serves it, else the first one it serves; the `sdk.opencodeai` entrypoint names
 * the provider's API. APIs the provider doesn't serve at its own base URL are skipped.
 */
import path from "node:path"
import { syncCatalogs } from "../../ai-rs/script/sync-catalog.ts"

// models.dev provider -> `sdk.opencodeai` entrypoint -> [API name, base URL the provider sends that API to].
const PROVIDERS: Record<string, Record<string, readonly [string, string]>> = {
  anthropic: { "@opencode/ai/providers/anthropic": ["messages", "https://api.anthropic.com/v1"] },
  openai: {
    "@opencode/ai/providers/openai/responses": ["responses", "https://api.openai.com/v1"],
    "@opencode/ai/providers/openai/chat": ["chat-completions", "https://api.openai.com/v1"],
  },
  opencode: {
    "@opencode/ai/providers/openai-compatible": ["chat-completions", "https://opencode.ai/inference/openai/v1"],
    "@opencode/ai/providers/anthropic": ["messages", "https://opencode.ai/inference/anthropic/v1"],
    "@opencode/ai/providers/openai/responses": ["responses", "https://opencode.ai/inference/openai/v1"],
    "@opencode/ai/providers/google": ["generate-content", "https://opencode.ai/inference/google/v1beta"],
    "@opencode/ai/providers/google/interactions": ["interactions", "https://opencode.ai/inference/google/v1beta"],
    "@opencode/ai/providers/mistral": ["mistral-chat", "https://opencode.ai/inference/openai/v1"],
  },
}

type Json = Record<string, any>

function isRecord(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

async function loadCatalog(source: string): Promise<Json> {
  const data: unknown = source.startsWith("https://")
    ? await fetch(source).then(async (response) => {
        if (!response.ok) throw new Error(`${source} returned ${response.status} ${response.statusText}`)
        return response.json()
      })
    : await Bun.file(source).json()
  if (!isRecord(data)) throw new Error(`Expected JSON object from ${source}`)
  return data
}

const source = process.argv[2] ?? "https://models.dev/experimental/v2.0/api.json"
const catalog = await loadCatalog(source)

for (const [provider, entrypoints] of Object.entries(PROVIDERS)) {
  const providerData = catalog[provider]
  if (!isRecord(providerData) || !isRecord(providerData.models)) {
    throw new Error(`Missing provider "${provider}" models in ${source}`)
  }

  const models = Object.entries(providerData.models)
    .flatMap(([key, model]) => {
      if (!isRecord(model) || typeof model.id !== "string" || model.id.length === 0) {
        console.warn(`Skipping invalid models.dev entry ${provider}/${key}: expected object with string id`)
        return []
      }
      return [model]
    })
    .sort((a, b) => a.id.localeCompare(b.id))

  const groups = new Map<string, string[]>()
  for (const model of models) {
    try {
      if (model.type !== "chat" && model.type !== "image") continue
      const apiRecord = model.api === undefined ? {} : isRecord(model.api) ? model.api : undefined
      if (!apiRecord) {
        console.warn(`Skipping invalid models.dev entry ${provider}/${model.id}: expected api object`)
        continue
      }
      const served = Object.entries(apiRecord).flatMap(([protocol, entry]) => {
        if (!isRecord(entry)) return []
        const sdk = isRecord(entry.sdk) && typeof entry.sdk.opencodeai === "string" ? entry.sdk.opencodeai : undefined
        const api = sdk ? entrypoints[sdk] : undefined
        return api && api[1] === entry.base_url ? [{ protocol, entry, name: api[0] }] : []
      })
      const api = served.find((item) => item.protocol === model.recommended_api) ?? served[0]
      if (!api) continue
      const entry = model.type === "chat" ? (definition(model, api.entry, api.name) ?? {}) : {}
      const line = `${JSON.stringify(model.id)}:${JSON.stringify(entry)}`
      groups.set(api.name, [...(groups.get(api.name) ?? []), line])
    } catch (error) {
      console.warn(`Skipping invalid models.dev entry ${provider}/${model.id}:`, error)
    }
  }
  const body = [...groups].map(([api, lines]) => `${JSON.stringify(api)}:{\n${lines.join(",\n")}\n}`).join(",\n")
  await Bun.write(path.join(import.meta.dir, `../src/providers/catalog/${provider}.json`), `{\n${body}\n}\n`)
}

await syncCatalogs({ providers: Object.keys(PROVIDERS) })

function definition(model: Json, api: Json, name: string) {
  return defined({
    capabilities: capabilities(
      isRecord(model.capabilities) ? model.capabilities : {},
      isRecord(api.capabilities) ? api.capabilities : {},
      name,
    ),
    compatibility: defined({
      reasoningField: api.compatibility?.reasoning_field,
      maxTokensField: api.compatibility?.max_tokens_field,
    }),
    limits: defined({ context: model.limit?.context, input: model.limit?.input, output: model.limit?.output }),
    cost: camel(model.cost),
    modalities: model.modalities,
  })
}

// models.dev states the mid-conversation flags and `prompt_cache_key` false when untested, so only a yes is kept:
// unset leaves the protocol's own detection.
function capabilities(model: Json, api: Json, name: string) {
  const yes = (value: unknown) => (value === true ? true : undefined)
  const reasoning = isRecord(model.reasoning) ? model.reasoning : undefined
  const cache = model.cache
  return defined({
    tools: defined({
      ...(isRecord(model.tools) ? model.tools : undefined),
      ...(isRecord(api.tools) ? api.tools : undefined),
      updates: nonEmpty(api.tools?.updates ?? model.tools?.updates),
      // Only Responses lowers async tools so far, so another API's flag (Anthropic Messages') stays out.
      async: name === "responses" ? yes(api.tools?.async ?? model.tools?.async) : undefined,
    }),
    reasoning: defined({
      ...reasoning,
      updates: yes(api.effort_updates ?? model.effort_updates),
    }),
    cache:
      cache === undefined || cache === false
        ? cache
        : isRecord(cache)
          ? defined({
              implicit:
                cache.implicit === true
                  ? true
                  : isRecord(cache.implicit)
                    ? (defined({ ttl: cache.implicit.ttl, minTokens: cache.implicit.min_tokens }) ?? true)
                    : undefined,
              explicit:
                cache.explicit === true
                  ? true
                  : isRecord(cache.explicit)
                    ? (defined({
                        ttl: cache.explicit.ttl,
                        maxBreakpoints: cache.explicit.max_breakpoints,
                        targets: cache.explicit.targets,
                        minTokens: cache.explicit.min_tokens,
                      }) ?? true)
                    : undefined,
              affinity: yes(model.prompt_cache_key),
            })
          : undefined,
    structuredOutput: model.structured_output,
    temperature: model.temperature,
    topP: model.top_p,
    topK: model.top_k,
    systemUpdates: yes(api.system_updates ?? model.system_updates),
    store: model.store,
    streamUsage: model.stream_usage,
    serviceTier: model.service_tier,
  })
}

// models.dev's cost as it is, with keys in camelCase like every other field. Cache lifetimes ("5m") and condition values
// are data, and have no underscores to convert.
function camel(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(camel)
  if (typeof value !== "object" || value === null) return value
  return Object.fromEntries(
    Object.entries(value).map(([key, item]) => [
      key.replace(/_([a-z])/g, (_, char) => char.toUpperCase()),
      camel(item),
    ]),
  )
}

function nonEmpty<A>(list: ReadonlyArray<A> | undefined) {
  return list === undefined || list.length === 0 ? undefined : list
}

function defined(record: Json) {
  const entries = Object.entries(record).filter(([, value]) => value !== undefined)
  return entries.length === 0 ? undefined : Object.fromEntries(entries)
}
