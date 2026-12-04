#!/usr/bin/env bun
/**
 * Writes each provider's bundled models (`src/providers/catalog/<provider>.json`) from the models.dev v2 catalog.
 *
 *   bun script/catalog.ts [path-or-url]
 *
 * A file holds a provider's chat models grouped by the API they default to, one model per line. A model's API is its
 * `recommended_api` when the provider serves it, else the first one it serves; the `sdk.opencodeai` entrypoint names
 * the provider's API. APIs the provider doesn't serve at its own base URL are skipped.
 */
import path from "node:path"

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

const source = process.argv[2] ?? "https://models.dev/experimental/v2.0/api.json"
const catalog: Json = source.startsWith("https://") ? await (await fetch(source)).json() : await Bun.file(source).json()

for (const [provider, entrypoints] of Object.entries(PROVIDERS)) {
  const groups = new Map<string, string[]>()
  for (const model of Object.values<Json>(catalog[provider].models).sort((a, b) => a.id.localeCompare(b.id))) {
    if (model.type !== "chat") continue
    const served = Object.entries<Json>(model.api ?? {}).flatMap(([protocol, entry]) => {
      const api = entrypoints[entry.sdk?.opencodeai]
      return api && api[1] === entry.base_url ? [{ protocol, entry, name: api[0] }] : []
    })
    const api = served.find((item) => item.protocol === model.recommended_api) ?? served[0]
    if (!api) continue
    const line = `${JSON.stringify(model.id)}:${JSON.stringify(definition(model, api.entry))}`
    groups.set(api.name, [...(groups.get(api.name) ?? []), line])
  }
  const body = [...groups].map(([api, lines]) => `${JSON.stringify(api)}:{\n${lines.join(",\n")}\n}`).join(",\n")
  await Bun.write(path.join(import.meta.dir, `../src/providers/catalog/${provider}.json`), `{\n${body}\n}\n`)
}

function definition(model: Json, api: Json) {
  return defined({
    capabilities: capabilities(model.capabilities, api.capabilities ?? {}),
    compatibility: defined({
      reasoningField: api.compatibility?.reasoning_field,
      maxTokensField: api.compatibility?.max_tokens_field,
    }),
    limits: defined({ context: model.limit?.context, input: model.limit?.input, output: model.limit?.output }),
    cost: cost(model.cost?.text),
    modalities: model.modalities,
  })
}

// models.dev states the mid-conversation flags and `prompt_cache_key` false when untested, so only a yes is kept:
// unset leaves the protocol's own detection.
function capabilities(model: Json, api: Json) {
  const yes = (value: unknown) => (value === true ? true : undefined)
  const reasoning = model.reasoning
  const cache = model.cache
  return defined({
    tools: defined({ ...model.tools, ...api.tools, updates: nonEmpty(api.tools?.updates ?? model.tools?.updates) }),
    reasoning: defined({
      ...reasoning,
      updates: yes(api.effort_updates ?? model.effort_updates),
    }),
    cache:
      cache === undefined || cache === false
        ? cache
        : defined({
            implicit:
              cache.implicit === true
                ? true
                : cache.implicit &&
                  (defined({ ttl: cache.implicit.ttl, minTokens: cache.implicit.min_tokens }) ?? true),
            explicit:
              cache.explicit === true
                ? true
                : cache.explicit &&
                  (defined({
                    ttl: cache.explicit.ttl,
                    maxBreakpoints: cache.explicit.max_breakpoints,
                    targets: cache.explicit.targets,
                    minTokens: cache.explicit.min_tokens,
                  }) ??
                    true),
            affinity: yes(model.prompt_cache_key),
          }),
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

// Per-token text prices in USD per million tokens: the base, then one entry per context size that changes them.
function cost(text: Json | undefined) {
  const perToken = (side: Json | undefined) => side && (side.unit === undefined || side.unit === "token")
  if (!perToken(text?.input) || !perToken(text?.output)) return undefined
  const prices = (input: Json, output: Json) =>
    defined({
      input: input.price,
      output: output.price,
      cacheRead: input.cache?.read,
      cacheWrite: typeof input.cache?.write === "object" ? Object.values(input.cache.write)[0] : input.cache?.write,
    })
  const base = prices(text!.input, text!.output)
  const above = new Map<number, Json>()
  for (const [side, overrides] of [
    ["input", text!.input.overrides],
    ["output", text!.output.overrides],
  ] as const)
    for (const override of overrides ?? []) {
      const context = Object.keys(override.when).length === 1 ? override.when.context : undefined
      const size = context?.gt ?? context?.gte
      if (size === undefined) continue
      const current = above.get(size) ?? { ...base, above: size }
      const next =
        side === "input"
          ? prices({ ...text!.input, ...override }, { price: current.output })
          : { output: override.price }
      above.set(size, { ...current, ...defined(next) })
    }
  return [base, ...above.values()]
}

function nonEmpty<A>(list: ReadonlyArray<A> | undefined) {
  return list === undefined || list.length === 0 ? undefined : list
}

function defined(record: Json) {
  const entries = Object.entries(record).filter(([, value]) => value !== undefined)
  return entries.length === 0 ? undefined : Object.fromEntries(entries)
}
