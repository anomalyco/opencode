export * as ConfigIdentityPlugin from "./identity.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Effect, Stream } from "effect"
import { FetchHttpClient } from "effect/http"
import { Config } from "../../config.js"
import { Flag } from "../../flag.js"
import { Identity } from "../../identity.js"
import { ConfigEntryObserver } from "./entry-observer.js"

// Registers each OpenID Connect identity as an integration with one OAuth method, so one sign-in in /connect covers
// every provider and MCP server that names it. Command identities need no sign-in.
export const Plugin = define({
  id: "opencode.config.identity",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const flags = yield* Flag.Service
    const fetch = yield* FetchHttpClient.Fetch
    const loaded = yield* ConfigEntryObserver.observe(config, ctx.event, ctx.integration.reload(), Identity.configured)
    yield* flags.changes().pipe(
      Stream.filter((changed) => changed.has("identities")),
      Stream.runForEach(() => ctx.integration.reload()),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* ctx.integration.transform((integrations) => {
      if (!flags.current().identities.enabled) return
      for (const [id, identity] of Object.entries(Identity.configured(loaded.entries))) {
        if (identity.type !== "oidc") continue
        const integrationID = Identity.integrationID(id)
        integrations.update(integrationID, (integration) => {
          integration.name = identity.name
        })
        integrations.method.update({
          integrationID,
          method: { id: Identity.METHOD, type: "oauth", label: identity.name },
          authorize: () =>
            Effect.gen(function* () {
              const { IdentityOidc } = yield* Effect.promise(() => import("../../identity/oidc.js"))
              return yield* IdentityOidc.authorize({ id, identity, methodID: Identity.METHOD })
            }).pipe(Effect.provideService(FetchHttpClient.Fetch, fetch)),
          // Refuses a credential issued for another issuer or client under this ID.
          refresh: (credential) =>
            Effect.gen(function* () {
              const { IdentityOidc } = yield* Effect.promise(() => import("../../identity/oidc.js"))
              return yield* IdentityOidc.refresh(identity, credential)
            }).pipe(Effect.provideService(FetchHttpClient.Fetch, fetch)),
        })
      }
    })
  }),
})
