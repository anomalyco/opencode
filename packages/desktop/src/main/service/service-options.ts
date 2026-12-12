export * as ServiceOptions from "./service-options"

import os from "node:os"
import path from "node:path"
import type { EnsureOptions } from "@opencode/client/service"
import { Effect, FileSystem, Option, Schema } from "effect"

const Saved = Schema.Struct({ env: Schema.optional(Schema.Record(Schema.String, Schema.String)) })

export function ensure(input: {
  readonly cli: { readonly command: readonly string[] }
  readonly file?: string
  readonly version?: string
  readonly isolated: boolean
  readonly env?: Readonly<Record<string, string>>
  readonly onStart: EnsureOptions["onStart"]
}): EnsureOptions {
  return {
    file: input.file,
    version: input.version,
    // Bun reads startup variables such as NODE_EXTRA_CA_CERTS only when the process starts, so the saved environment
    // goes into the spawn; the service applying it to its own process.env later is too late for the trust store.
    env: input.env,
    // A fixed port makes a second contender fail to bind and back off; port 0 never collides, so two
    // services could boot against the same database.
    command: [
      ...input.cli.command,
      "serve",
      "--service",
      ...(input.isolated ? ["--hostname", "0.0.0.0", "--port", String(0x0c0c)] : []),
    ],
    onStart: input.onStart,
  }
}

// The environment saved with `opencode service set env`. The CLI keeps it in its config directory under the
// registration file's name: service.json, or service-local.json for the local channel.
export const env = Effect.fn("ServiceOptions.env")(function* (registration: string, directory = configDirectory()) {
  const fs = yield* FileSystem.FileSystem
  const text = yield* fs.readFileString(path.join(directory, path.basename(registration))).pipe(Effect.option)
  const saved = Option.flatMap(text, Schema.decodeUnknownOption(Schema.fromJsonString(Saved)))

  if (Option.isNone(saved) || saved.value.env === undefined) return undefined
  // Like the CLI, keep the state directory Desktop looks in: a saved one would move the registration away from it.
  const { XDG_STATE_HOME: _state, ...rest } = saved.value.env

  return rest
})

export function configDirectory(env: NodeJS.ProcessEnv = process.env, home = os.homedir()) {
  return env.OPENCODE_CONFIG_DIR ?? path.join(env.XDG_CONFIG_HOME || path.join(home, ".config"), "opencode")
}
