export * as OpenAISubscriptionModels from "./openai-subscription-models.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Bus } from "../../bus.js"
import { Credential } from "../../credential.js"
import { Flag } from "../../flag.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Provider } from "../../provider.js"
import { ModelsDev } from "../../models-dev.js"
import { SharedCache } from "../../shared-cache.js"
import { storedCredential } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

// Temporary stopgap, OpenAI-only, until opencode moves to the official v2 models.dev API. The Codex and Sign in with
// ChatGPT sign-ins can use only some OpenAI models, and models.dev lists them as the hidden `openai-codex` and
// `openai-chatgpt` providers so the lists can change without a release. The v2 API returns them by default, so this
// special case goes away then, though they'll still need handling so they don't show up as separate providers.

/**
 * Keeps a copy of the model IDs models.dev lists for one OpenAI subscription sign-in, and runs `reload` when a catalog
 * refresh changes them. `current` is undefined when the catalog has no list for it (a cache or bundled snapshot from
 * before it was added, or a custom mirror) or the list is empty, so callers fall back to their own rules.
 */
export const track = Effect.fnUntraced(function* (
  list: "openai-codex" | "openai-chatgpt",
  reload: Effect.Effect<void>,
) {
  const modelsDev = yield* ModelsDev.Service
  const bus = yield* Bus.Service
  const flags = yield* Flag.Service
  // Same catalog view as the models.dev plugin, so both read one cached copy.
  const read = Effect.suspend(() => modelsDev.get(flags.current().model_speeds.enabled)).pipe(
    Effect.map((data) => {
      const ids = data.find((provider) => provider.info.id === Provider.ID.openai)?.subscriptions?.[list]
      // An empty list is treated as missing, so a bad catalog edit can't hide every model.
      return ids?.length ? new Set(ids) : undefined
    }),
  )
  const state: { current: ReadonlySet<string> | undefined } = { current: yield* read }
  const update = read.pipe(
    Effect.flatMap((next) => {
      if (same(next, state.current)) return Effect.void
      state.current = next
      return reload
    }),
  )
  yield* bus.subscribe(ModelsDev.Event.Refreshed).pipe(
    Stream.runForEach(() => update),
    Effect.forkScoped({ startImmediately: true }),
  )
  yield* flags.changes().pipe(
    Stream.filter((keys) => keys.has("model_speeds")),
    Stream.runForEach(() => update),
    Effect.forkScoped({ startImmediately: true }),
  )
  // A refresh between the first read and the subscription published to nobody here; on a cold cache that read
  // served the bundled snapshot, so read again instead of waiting for the next refresh.
  yield* update
  return state
})

function same(left: ReadonlySet<string> | undefined, right: ReadonlySet<string> | undefined) {
  if (!left || !right) return left === right
  return left.size === right.size && [...left].every((id) => right.has(id))
}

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
    readonly changes?: Stream.Stream<unknown>
  },
) {
  const cache = yield* SharedCache.Service
  const credentials = yield* Credential.Service
  const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
  const state = yield* ProviderRefresh.start({
    integrationID: "openai",
    initial: undefined as
      | { readonly connection: string; readonly models: Readonly<Record<string, readonly string[]>> }
      | undefined,
    changes: input.changes,
    active: ctx.integration.connection.active("openai"),
    reload: ctx.provider.reload(),
    load: Effect.fn("OpenAISubscriptionModels.live")(function* (_, options) {
      // Check the method on the stored credential first, so other connections never refresh a token or poll.
      const stored = yield* storedCredential(ctx, "openai").pipe(Effect.provideService(Credential.Service, credentials))
      if (!stored.connection || stored.credential?.type !== "oauth" || !input.methods.has(stored.credential.methodID))
        return { connection: stored.connection, value: undefined, poll: false }
      const connection = stored.connection
      const credential = yield* ctx.integration.connection
        .resolve(connection)
        .pipe(Effect.orElseSucceed(() => undefined))
      if (!credential) return { connection, value: undefined }
      if (
        credential.type !== "oauth" ||
        !input.methods.has(credential.methodID) ||
        IntegrationConnection.key(connection) !==
          IntegrationConnection.key(yield* ctx.integration.connection.active("openai"))
      )
        return { connection, value: undefined, poll: false }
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
      return {
        connection,
        value: value ? { connection: IntegrationConnection.key(connection)!, models: value } : undefined,
      }
    }),
  })
  return {
    currentFor: (connection: Parameters<typeof IntegrationConnection.key>[0]) => {
      const current = state.current
      return connection && current?.connection === IntegrationConnection.key(connection) ? current?.models : undefined
    },
    refresh: state.refresh,
  }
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
