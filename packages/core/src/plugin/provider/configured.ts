import { Effect, Option } from "effect"
import type { Document, Entry } from "@opencode/schema/config"
import { Config } from "../../config.js"
import { Provider } from "../../provider.js"

export const configuredSettings = Effect.fn("ProviderPlugin.configuredSettings")(function* (id: Provider.ID) {
  const providers = yield* Provider.Service
  const current = (yield* providers.get(id))?.settings
  const service = yield* Effect.serviceOption(Config.Service)
  const entries = Option.isSome(service) ? yield* service.value.entries() : []
  return foldSettings(entries, id, current)
})

export function foldSettings(entries: readonly Entry[], id: string, initial: Provider.Settings | undefined) {
  return entries
    .filter((entry): entry is Document => entry.type === "document")
    .reduce((settings, entry) => Provider.mergeOverlay(settings, entry.info.providers?.[id]?.settings), initial)
}

/** The provider's configured `settings.apiKey`, when it is a non-empty string. */
export function configuredAPIKey(settings: Provider.Settings | undefined) {
  return typeof settings?.apiKey === "string" && settings.apiKey !== "" ? settings.apiKey : undefined
}

/**
 * A provider's config across every document, as chat sees it once config's plugin applies it: settings and headers
 * merged, `env` lists joined, and the canonical, discovery, identity and package the last document names.
 */
export function foldProvider(entries: readonly Entry[], id: string) {
  const items = entries
    .filter((entry): entry is Document => entry.type === "document")
    .flatMap((entry) => (entry.info.providers?.[id] ? [entry.info.providers[id]] : []))
  return {
    settings: foldSettings(entries, id, undefined),
    headers: items.reduce<Record<string, string> | undefined>(
      (headers, item) => Provider.mergeHeaders(headers, item.headers),
      undefined,
    ),
    env: items.flatMap((item) => item.env ?? []),
    canonical: items.findLast((item) => item.canonical !== undefined)?.canonical,
    discovery: items.findLast((item) => item.discovery !== undefined)?.discovery,
    identity: items.findLast((item) => item.identity)?.identity,
    package: items.findLast((item) => item.package !== undefined)?.package,
  }
}
