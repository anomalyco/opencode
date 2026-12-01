export * as OpenAISubscriptionModels from "./openai-subscription-models.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Credential } from "../../credential.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { SharedCache } from "../../shared-cache.js"
import { activeCredential, storedCredential } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

const Listed = Schema.Struct({
  models: Schema.Array(
    Schema.Struct({
      slug: Schema.String,
      visibility: Schema.String,
      supported_in_api: Schema.Boolean,
      service_tiers: Schema.optional(Schema.Array(Schema.Struct({ id: Schema.String }))),
    }),
  ),
})

/**
 * The models the signed-in account itself can use, with the service tiers each one offers there, refreshed like GitHub
 * Copilot's list and shared across Locations. `current` maps each model ID to its tiers ("priority", "ultrafast", ...),
 * and is undefined until the first good load for the active account, so callers fall back to the models.dev list.
 * A failed or empty load keeps the account's last good list.
 */
export const live = Effect.fnUntraced(function* (
  ctx: Context,
  input: {
    readonly methods: ReadonlySet<string>
    readonly request: (credential: Credential.OAuth) => HttpClientRequest.HttpClientRequest
  },
) {
  const cache = yield* SharedCache.Service
  const credentials = yield* Credential.Service
  const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
  return yield* ProviderRefresh.start({
    integrationID: "openai",
    initial: undefined as Readonly<Record<string, readonly string[]>> | undefined,
    active: ctx.integration.connection.active("openai"),
    reload: ctx.provider.reload(),
    load: Effect.fn("OpenAISubscriptionModels.live")(function* (_, options) {
      // Check the method on the stored credential first, so other connections never refresh a token or poll.
      const stored = yield* storedCredential(ctx, "openai").pipe(Effect.provideService(Credential.Service, credentials))
      if (!stored.connection || stored.credential?.type !== "oauth" || !input.methods.has(stored.credential.methodID))
        return { connection: stored.connection, value: undefined, poll: false }
      const { connection, credential } = yield* activeCredential(ctx, "openai")
      if (!connection || credential?.type !== "oauth") return { connection, value: undefined }
      const value = yield* cache
        .get({
          key: `openai-subscription-models:${credential.methodID}:${IntegrationConnection.key(connection)}`,
          ...options,
          load: http
            .execute(input.request(credential).pipe(HttpClientRequest.setHeader("User-Agent", App.useragent(ctx.app))))
            .pipe(
              Effect.flatMap(HttpClientResponse.schemaBodyJson(Listed)),
              Effect.flatMap((body) => {
                const models = body.models.filter((model) => model.visibility === "list" && model.supported_in_api)
                if (models.length === 0) return Effect.fail(new Error("The account lists no models"))
                return Effect.succeed(
                  Object.fromEntries(
                    models.map((model) => [model.slug, (model.service_tiers ?? []).map((tier) => tier.id).toSorted()]),
                  ),
                )
              }),
              Effect.timeout("15 seconds"),
            ),
        })
        .pipe(Effect.orElseSucceed(() => undefined))
      return { connection, value }
    }),
  })
})

// The speeds these sign-ins offer, by model ID suffix, and the tier each one asks for. Any other tier the account
// lists (flex, ...) is never offered.
const speeds: Readonly<Record<string, string>> = { fast: "priority", ultrafast: "ultrafast" }

/**
 * Whether the account's list allows a model: its base model must be listed, and a speed of it (`gpt-6.2-sol-fast`,
 * `-ultrafast`) only when the account offers that tier for it. Other modes (`-pro`) are never allowed.
 */
export function allowed(listed: Readonly<Record<string, readonly string[]>>, model: { id: string; modelID?: string }) {
  const base = model.modelID ?? model.id
  const tiers = listed[base]
  if (!tiers) return false
  if (model.id === base) return true
  const tier = speeds[model.id.slice(base.length + 1)]
  return model.id.startsWith(`${base}-`) && tier !== undefined && tiers.includes(tier)
}
