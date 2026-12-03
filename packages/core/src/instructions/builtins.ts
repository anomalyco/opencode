export * as InstructionBuiltIns from "./builtins.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, DateTime, Effect, Layer, Schema } from "effect"
import { Global } from "@opencode/util/global"
import { EnvSecret } from "../env-secret.js"
import { Flag } from "../flag.js"
import { Location } from "../location.js"
import { Instructions } from "./index.js"

const SecretEntry = Schema.Struct({
  name: EnvSecret.Name,
  scope: EnvSecret.Scope,
})

const formatSecrets = (entries: ReadonlyArray<typeof SecretEntry.Type>) =>
  [
    "<env-secrets>",
    "The following environment secrets are configured and injected automatically into shell command process.env (their values are hidden and scrubbed from tool output):",
    ...entries.map((entry) => `  - ${entry.name} (${entry.scope})`),
    "</env-secrets>",
  ].join("\n")

export interface Interface {
  readonly load: () => Effect.Effect<Instructions.List>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/InstructionBuiltIns") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const global = yield* Global.Service
    const location = yield* Location.Service
    const envSecrets = yield* EnvSecret.Service
    const flags = yield* Flag.Service
    return Service.of({
      load: () =>
        Effect.succeed(
          Instructions.combine([
            Instructions.make({
              key: Instructions.Key.make("core/date"),
              codec: Schema.toCodecJson(Schema.String),
              read: DateTime.nowAsDate.pipe(Effect.map((date) => date.toDateString())),
              render: {
                initial: (date) => `Today's date: ${date}`,
                changed: (_previous, date) => `Today's date is now: ${date}`,
              },
            }),
            Instructions.make({
              key: Instructions.Key.make("core/environment"),
              codec: Schema.toCodecJson(Schema.String),
              read: Effect.sync(() =>
                [
                  "<env>",
                  `  Working directory: ${location.directory}`,
                  `  Workspace root folder: ${location.project.directory}`,
                  `  Is directory a git repo: ${location.vcs?.type === "git" ? "yes" : "no"}`,
                  `  Platform: ${process.platform}`,
                  `  Prefer ${global.tmp} over generic system temporary directories such as /tmp; it is pre-created and approved for external access.`,
                  "</env>",
                ].join("\n"),
              ),
              render: {
                initial: (environment) =>
                  ["Here is some useful information about the environment you are running in:", environment].join("\n"),
                changed: (_previous, environment) =>
                  ["The environment you are running in is now:", environment].join("\n"),
              },
            }),
            Instructions.make({
              key: Instructions.Key.make("core/secrets"),
              codec: Schema.toCodecJson(Schema.Array(SecretEntry)),
              read: Effect.gen(function* () {
                if (!(yield* flags.enabled("env_secrets"))) return Instructions.removed
                const list = yield* envSecrets.list({ projectID: location.project.id })
                const effective = new Map<EnvSecret.Name, EnvSecret.Scope>()
                for (const item of list) {
                  if (item.scope === "global") effective.set(item.name, "global")
                }
                for (const item of list) {
                  if (item.scope === "project") effective.set(item.name, "project")
                }
                if (effective.size === 0) return Instructions.removed
                return Array.from(effective.entries())
                  .toSorted(([a], [b]) => a.localeCompare(b))
                  .map(([name, scope]) => ({ name, scope }))
              }),
              render: {
                initial: (entries) => formatSecrets(entries),
                changed: (_previous, entries) =>
                  ["The available environment secrets have been updated:", formatSecrets(entries)].join("\n"),
                removed: () =>
                  "No environment secrets are currently configured. Use request_secret if a command requires one.",
              },
            }),
          ]),
        ),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Global.node, Location.node, EnvSecret.node, Flag.node],
})