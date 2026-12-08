export * as SessionCwd from "./cwd.js"

import { Effect, Option } from "effect"
import { Database } from "../database/database.js"
import { Environments } from "../environments.js"
import { Environment } from "../environment/index.js"
import { EnvironmentPath } from "../environment/path.js"
import { Flag } from "../flag.js"
import type { AbsolutePath } from "../schema.js"
import { read, readMcpApps, readStored, write, writeMcpApps, writeStored } from "./cwd-store.js"
import type { SessionSchema } from "./schema.js"

export { read, readMcpApps, readStored, write, writeMcpApps, writeStored }

/** A session cwd bound to its environment: where it is, and the files and commands it resolves against. */
export interface Resolved {
  readonly absolute: AbsolutePath
  readonly environment: Environment.Interface
}

/** A path in a cwd's environment as the model writes it: plain on the Location's own environment, `machine:/path` elsewhere. */
export const format = (cwd: Resolved, path: string, locationEnvironmentID: Environment.ID) =>
  cwd.environment.id === locationEnvironmentID ? path : EnvironmentPath.format(cwd.environment.id, path)

/** The cwd as the model writes it, naming the machine when the directory is on a paired machine. */
export const describe = (cwd: Resolved, locationEnvironmentID: Environment.ID) => ({
  path: format(cwd, cwd.absolute, locationEnvironmentID),
  machine: cwd.environment.id === locationEnvironmentID ? undefined : cwd.environment.id,
})

/**
 * Build once in a Location layer (or call `SessionCwd.current` directly where Location services are in context).
 * Resolves a session's stored cwd to its bound environment when the `machines` flag is on.
 */
export const make = Effect.gen(function* () {
  const database = Option.getOrUndefined(yield* Effect.serviceOption(Database.Service))
  const flags = Option.getOrUndefined(yield* Effect.serviceOption(Flag.Service))
  const environment = Option.getOrUndefined(yield* Effect.serviceOption(Environment.Service))
  const environments = Option.getOrUndefined(yield* Effect.serviceOption(Environments.Service))

  const resolve = Effect.fn("SessionCwd.current")(function* (sessionID: SessionSchema.ID) {
    if (!database || !flags || !environment) return undefined
    if (!(yield* flags.enabled("machines"))) return undefined
    const cwd = yield* read(database.db, sessionID)
    if (!cwd) return undefined
    if (cwd.environment.id === environment.id) return { absolute: cwd.absolute, environment }
    // Only the server's own Location may honor a cwd stored for another environment; a sandbox
    // Location stays inside its own environment rather than borrowing a local or paired-machine path.
    if (environment.id !== Environment.localID || !environments) return undefined
    return { absolute: cwd.absolute, environment: yield* environments.get(cwd.environment.id) }
  })

  return { current: resolve }
})

export const current = Effect.fn("SessionCwd.current")(function* (sessionID: SessionSchema.ID) {
  const resolver = yield* make
  return yield* resolver.current(sessionID)
})
