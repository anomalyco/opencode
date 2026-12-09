export * as EnvSecret from "./env-secret.js"

import { Context, Effect, Layer } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { EnvSecretRedact } from "./env-secret/redact.js"

export interface Interface {
  /** Remembers a value the user typed through `request_secret`, so later tool output is scrubbed of it. */
  readonly remember: (name: string, value: string) => Effect.Effect<void>
  /** Redactor covering every value remembered during this server's lifetime. */
  readonly redactor: Effect.Effect<EnvSecretRedact.Redactor>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/EnvSecret") {}

const layer = Layer.sync(Service, () => {
  // Memory only, on purpose: OpenCode never writes these values anywhere, and a restart forgets them.
  const values = new Map<string, string>()
  let cached: EnvSecretRedact.Redactor | undefined

  return Service.of({
    remember: (name, value) =>
      Effect.sync(() => {
        values.set(value, name)
        cached = undefined
      }),
    redactor: Effect.sync(() => {
      cached ??= EnvSecretRedact.create(Array.from(values, ([value, name]) => ({ name, value })))
      return cached
    }),
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
