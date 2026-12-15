export * as ConfigIdentityPlugin from "./identity.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { FetchHttpClient } from "effect/http"
import { Config } from "../../config.js"
import { Flag } from "../../flag.js"
import { Identity } from "../../identity.js"
import { Integration } from "../../integration.js"
import { ConfigEntryObserver } from "./entry-observer.js"

// A provider that uses an OpenID Connect identity offers only "Sign in with <identity>", under its own name (see
// Integration's offered methods). The credential is the identity's, so one sign-in connects every provider and MCP
// server that uses it. A provider that uses a command identity needs no sign-in, and offers no sign-in or key of its own
// either, since its requests would ignore them. The identity has no entry of its own.
export const Plugin = define({
  id: "opencode.config.identity",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const integrations = yield* Integration.Service
    const fetch = yield* FetchHttpClient.Fetch
    // Whether a provider without a sign-in reports that it needs one. Config can turn the flag on or off, so it is read
    // again with each config change.
    const flags = yield* Flag.Service
    const required = { enabled: yield* flags.enabled("identity_status") }
    const loaded = yield* ConfigEntryObserver.observe(
      config,
      ctx.event,
      flags.enabled("identity_status").pipe(
        Effect.tap((enabled) => Effect.sync(() => (required.enabled = enabled))),
        Effect.andThen(integrations.reload()),
      ),
    )
    yield* integrations.transform((editor) => {
      const identities = Identity.configured(loaded.entries)
      for (const [providerID, provider] of Identity.providers(loaded.entries)) {
        const identity = identities[provider.identity]
        const integrationID = Integration.ID.make(providerID)
        if (identity?.type === "command") {
          // Its requests send the command's token, so a sign-in or key entered for the provider would be ignored.
          if (!editor.get(integrationID)) continue
          editor.update(integrationID, (integration) => {
            if (provider.name) integration.name = provider.name
          })
          for (const method of [...editor.method.list(integrationID)])
            if (method.type !== "env") editor.method.remove(integrationID, method)
          continue
        }
        if (identity?.type !== "oidc") continue
        editor.update(integrationID, (integration) => {
          if (provider.name) integration.name = provider.name
        })
        editor.method.update(
          Identity.signIn({
            integrationID,
            id: provider.identity,
            identity,
            fetch,
            required: required.enabled,
          }),
          { first: true },
        )
      }
    })
  }),
})
