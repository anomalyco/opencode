import type { ConfigEntry, ExperimentalConfigUpdateInput } from "@opencode/client/promise"
import { Predicate } from "effect"
import { globalConfigDocuments } from "@/settings/general/controllers"

/** The request formats a custom provider can speak. */
export type CustomProviderApi = "openai" | "anthropic"

export type CustomProviderModel = { readonly id: string; readonly name?: string }

type ProviderConfig = NonNullable<NonNullable<ExperimentalConfigUpdateInput["providers"]>[string]>

const CUSTOM_PROVIDER_APIS: readonly CustomProviderApi[] = ["openai", "anthropic"]

export const CUSTOM_PROVIDER_PACKAGES = {
  openai: "@opencode/ai/providers/openai-compatible",
  anthropic: "@opencode/ai/providers/anthropic-compatible",
} as const satisfies Record<CustomProviderApi, string>

/** A provider ID for `name` that model references like `acme/qwen3-coder` can use and no other provider has. */
export function customProviderID(name: string, taken: readonly string[]) {
  const base =
    name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/gu, "-")
      .replace(/^-+|-+$/gu, "") || "custom"

  const used = new Set(taken)

  if (!used.has(base)) return base

  const suffix = Array.from({ length: used.size + 1 }, (_, index) => index + 2).find(
    (index) => !used.has(`${base}-${index}`),
  )

  return `${base}-${suffix}`
}

/** The first field that keeps the form from being saved, if any. */
export function customProviderIssue(input: {
  readonly name: string
  readonly baseURL: string
  readonly models: readonly string[]
}) {
  if (!input.name.trim()) return "name" as const

  if (!URL.canParse(input.baseURL.trim()) || !/^https?:$/u.test(new URL(input.baseURL.trim()).protocol))
    return "baseURL" as const

  if (input.models.length === 0) return "models" as const

  return undefined
}

/** The `providers.<id>` config entry for a custom provider, the same shape the docs show for hand-written ones. */
export function customProviderConfig(input: {
  readonly name: string
  readonly api: CustomProviderApi
  readonly baseURL: string
  readonly models: readonly CustomProviderModel[]
}): ProviderConfig {
  return {
    name: input.name.trim(),
    package: CUSTOM_PROVIDER_PACKAGES[input.api],
    settings: { baseURL: input.baseURL.trim().replace(/\/+$/u, "") },
    models: Object.fromEntries(input.models.map((model) => [model.id, model.name ? { name: model.name } : {}])),
  }
}

/** Custom providers defined in the global config, as Settings created them; a later document's definition wins. */
export function savedCustomProviders(entries: readonly ConfigEntry[]) {
  const latest = new Map(
    globalConfigDocuments(entries).flatMap((document) => Object.entries(document.info.providers ?? {})),
  )

  return [...latest].flatMap(([id, provider]) => {
    const api = CUSTOM_PROVIDER_APIS.find(
      (key) => CUSTOM_PROVIDER_PACKAGES[key] === provider.package,
    )

    if (!api) return []

    return [
      {
        id,
        name: provider.name || id,
        api,
        baseURL: Predicate.isString(provider.settings?.baseURL) ? provider.settings.baseURL : undefined,
        models: Object.entries(provider.models ?? {}).map(
          ([model, config]): CustomProviderModel => (config.name ? { id: model, name: config.name } : { id: model }),
        ),
      },
    ]
  })
}
