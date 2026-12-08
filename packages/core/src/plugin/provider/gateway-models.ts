import { define } from "@opencode/plugin/effect/plugin"
import { Event } from "@opencode/schema/config"
import { Effect, FiberHandle, Option, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { isDeepStrictEqual } from "node:util"
import { Bus } from "../../bus.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { Flag } from "../../flag.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import type { PluginInternal } from "../internal.js"
import { activeCredential } from "./credential-settings.js"

const Inventory = Schema.Struct({ data: Schema.Array(Schema.Unknown) })
const decodeModel = Schema.decodeUnknownOption(Schema.Struct({ id: Schema.NonEmptyString }))

type InventoryEntry = {
  readonly id: string
  readonly key: string
  readonly models: readonly string[]
}

export const GatewayModelsPlugin = define({
  id: "opencode.provider.gateway-models",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const bus = yield* Bus.Service
    const providers = yield* Provider.Service
    const cache = yield* SharedCache.Service
    const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
    const loaded = { entries: [] as readonly InventoryEntry[] }

    yield* ctx.provider.transform((editor) => {
      for (const entry of loaded.entries) {
        const provider = editor.get(entry.id)
        if (!provider) continue
        for (const id of entry.models) {
          if (provider.models.has(id)) continue
          editor.models.update(entry.id, id, () => {})
        }
      }
    })

    const apply = Effect.fnUntraced(function* (entries: readonly InventoryEntry[]) {
      if (isDeepStrictEqual(entries, loaded.entries)) return
      loaded.entries = entries
      yield* ctx.provider.reload()
    })

    const refresh = Effect.fn("GatewayModelsPlugin.refresh")(function* () {
      const enabled = yield* Flag.enabled("gateway_models")
      const configured = new Map(
        (yield* config.entries())
          .filter((entry) => entry.type === "document")
          .flatMap((entry) => Object.entries(entry.info.providers ?? {}))
          .filter(([, provider]) => provider.discovery !== undefined)
          .map(([id, provider]) => [id, provider.discovery]),
      )
      const targets = yield* Effect.forEach(
        (yield* providers.all()).filter((provider) => enabled && configured.get(provider.id)),
        (provider) =>
          Effect.gen(function* () {
            const baseURL = provider.settings?.baseURL
            const url = typeof baseURL === "string" ? URL.parse(baseURL) : null
            if (!url || (url.protocol !== "https:" && url.protocol !== "http:")) return undefined
            url.pathname = `${url.pathname.replace(/\/+$/, "")}/models`
            url.hash = ""
            const active = yield* activeCredential(ctx, provider.integrationID ?? provider.id)
            const apiKey = active.credential?.type === "key" ? active.credential.key : provider.settings?.apiKey
            const request = HttpClientRequest.get(url.toString()).pipe(
              HttpClientRequest.acceptJson,
              typeof apiKey === "string" ? HttpClientRequest.bearerToken(apiKey) : (request) => request,
              HttpClientRequest.setHeaders(provider.headers ?? {}),
            )
            const key = `gateway-models:${SharedCache.fingerprint(
              JSON.stringify([provider.id, request.url, Object.entries(request.headers)]),
            )}`
            return { id: provider.id, key, request }
          }),
      ).pipe(Effect.map((items) => items.filter((item) => item !== undefined)))

      // A different endpoint or credential must never inherit the previous connection's inventory.
      yield* apply(loaded.entries.filter((entry) => targets.some((target) => target.key === entry.key)))
      const entries = yield* Effect.forEach(
        targets,
        (target) =>
          cache
            .get({
              key: target.key,
              load: http.execute(target.request).pipe(
                Effect.flatMap(HttpClientResponse.schemaBodyJson(Inventory)),
                Effect.map((response) =>
                  Array.from(
                    new Set(
                      response.data.flatMap((raw) => {
                        const model = Option.getOrUndefined(decodeModel(raw))
                        return model ? [model.id] : []
                      }),
                    ),
                  ).toSorted(),
                ),
                Effect.timeout("15 seconds"),
              ),
            })
            .pipe(
              Effect.map((models) => ({ id: target.id, key: target.key, models })),
              Effect.orElseSucceed(() => undefined),
            ),
        { concurrency: "unbounded" },
      )
      yield* apply(entries.filter((entry) => entry !== undefined))
    })

    const loading = yield* FiberHandle.make<void, never>()
    yield* bus.subscribe([Event.Updated, Provider.Event.Updated, Credential.Event.Switched]).pipe(
      Stream.runForEach(() => FiberHandle.run(loading, refresh())),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* FiberHandle.run(loading, refresh())
    yield* Effect.sleep(SharedCache.interval).pipe(
      Effect.andThen(FiberHandle.run(loading, refresh(), { onlyIfMissing: true })),
      Effect.forever,
      Effect.forkScoped,
    )
  }),
} satisfies PluginInternal.InternalPlugin)
