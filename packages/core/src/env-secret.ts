export * as EnvSecret from "./env-secret.js"

import { Context, Effect, Layer } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { EnvSecretRedact } from "./env-secret/redact.js"
import type { ProjectSchema } from "./project/schema.js"

export interface Interface {
  /**
   * Remembers a value the user typed through `request_secret` for the project it was delivered to, so later tool output
   * is scrubbed of it.
   */
  readonly remember: (name: string, value: string, projectID: ProjectSchema.ID) => Effect.Effect<void>
  /** Whether a value was delivered in this project, whose shell commands then keep their output off disk unscrubbed. */
  readonly delivered: (projectID: ProjectSchema.ID) => Effect.Effect<boolean>
  /** Redactor covering every value remembered during this server's lifetime. */
  readonly redactor: Effect.Effect<EnvSecretRedact.Redactor>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/EnvSecret") {}

const layer = Layer.sync(Service, () => {
  // Memory only, on purpose: OpenCode never writes these values anywhere, and a restart forgets them.
  const values = new Map<string, string>()
  const projects = new Set<ProjectSchema.ID>()
  let cached: EnvSecretRedact.Redactor | undefined

  return Service.of({
    remember: (name, value, projectID) =>
      Effect.sync(() => {
        values.set(value, name)
        projects.add(projectID)
        cached = undefined
      }),
    delivered: (projectID) => Effect.sync(() => projects.has(projectID)),
    redactor: Effect.sync(() => {
      cached ??= EnvSecretRedact.create(Array.from(values, ([value, name]) => ({ name, value })))
      return cached
    }),
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
