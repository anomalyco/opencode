export * as EnvSecretInstructions from "./instructions.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Schema } from "effect"
import { EnvSecret } from "../env-secret.js"
import { Flag } from "../flag.js"
import { Instructions } from "../instructions/index.js"
import { Location } from "../location.js"

const SecretEntry = Schema.Struct({
  name: EnvSecret.Name,
  scope: EnvSecret.Scope,
})

const formatSecrets = (entries: ReadonlyArray<typeof SecretEntry.Type>) =>
  [
    "<env-secrets>",
    "The following environment secrets are configured and injected automatically into shell command process.env (values are hidden and best-effort scrubbed from tool output):",
    ...entries.map((entry) => `  - ${entry.name} (${entry.scope})`),
    "</env-secrets>",
  ].join("\n")

export interface Interface {
  readonly load: () => Effect.Effect<Instructions.List>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/EnvSecretInstructions") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const location = yield* Location.Service
    const envSecrets = yield* EnvSecret.Service
    const flags = yield* Flag.Service

    return Service.of({
      load: () =>
        Effect.succeed(
          Instructions.make({
            key: Instructions.Key.make("core/secrets"),
            codec: Schema.toCodecJson(Schema.Array(SecretEntry)),
            read: Effect.gen(function* () {
              if (!(yield* flags.enabled("env_secrets"))) return Instructions.removed
              const list = yield* envSecrets.list({ projectID: location.project.id })
              const effective = new Map<EnvSecret.Name, EnvSecret.Scope>([
                ...list.filter((item) => item.scope === "global").map((item) => [item.name, "global" as const] as const),
                ...list
                  .filter((item) => item.scope === "project")
                  .map((item) => [item.name, "project" as const] as const),
              ])
              if (effective.size === 0) return Instructions.removed
              return Array.from(effective.entries())
                .toSorted(([a], [b]) => a.localeCompare(b))
                .map(([name, scope]) => ({ name, scope }))
            }),
            render: {
              initial: formatSecrets,
              changed: (_previous, entries) =>
                ["The available environment secrets have been updated:", formatSecrets(entries)].join("\n"),
              removed: () => "No environment secrets are currently configured.",
            },
          }),
        ),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Location.node, EnvSecret.node, Flag.node],
})
