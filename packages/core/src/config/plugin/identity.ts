export * as ConfigIdentityPlugin from "./identity.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { FetchHttpClient } from "effect/http"
import { Config } from "../../config.js"
import { Identity } from "../../identity.js"
import { Integration } from "../../integration.js"
import { ConfigEntryObserver } from "./entry-observer.js"

// A provider that uses an OpenID Connect identity offers only "Sign in with <identity>", under its own name (see
// Integration's offered methods). The credential is the identity's, so one sign-in connects every provider and MCP
// server that uses it. Command identities need no sign-in, so their providers offer no methods. The identity has no
// entry of its own.
export const Plugin = define({
  id: "opencode.config.identity",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const integrations = yield* Integration.Service
    const fetch = yield* FetchHttpClient.Fetch
    const loaded = yield* ConfigEntryObserver.observe(config, ctx.event, integrations.reload())
    yield* integrations.transform((editor) => {
      const identities = Identity.configured(loaded.entries)
      for (const [providerID, provider] of Identity.providers(loaded.entries)) {
        const identity = identities[provider.identity]
        if (!identity) continue
        const integrationID = Integration.ID.make(providerID)
        editor.identity(integrationID)
        if (identity.type !== "oidc") continue
        editor.update(integrationID, (integration) => {
          if (provider.name) integration.name = provider.name
        })
        editor.method.update(
          Identity.signIn({
            integrationID,
            id: provider.identity,
            identity,
            fetch,
            required: true,
          }),
          { first: true },
        )
      }
    })
  }),
})
