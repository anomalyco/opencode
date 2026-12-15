export * as SessionScratchpad from "./scratchpad.js"

import path from "node:path"
import { Context, Effect, Layer, Schema } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Instructions } from "../instructions/index.js"
import type { SessionSchema } from "./schema.js"

/** The scratch root's name under the temporary directory, and the environment variable that replaces it. */
export const DIRECTORY = "scratch"
export const ENV = "OPENCODE_SCRATCHPAD_DIR"

export interface Interface {
  /** The session's scratch directory path, whether or not it exists yet. */
  readonly dir: (sessionID: SessionSchema.ID) => string
  /**
   * Creates the directory and returns its path, or `undefined` when the filesystem refuses: the session
   * then runs without a scratch directory instead of failing. The outcome is remembered for the
   * location's lifetime, so a refusal is reported once rather than on every request.
   */
  readonly ensure: (sessionID: SessionSchema.ID) => Effect.Effect<string | undefined>
  /** The session-scoped instruction naming the scratch directory, once one could be prepared. */
  readonly load: (sessionID: SessionSchema.ID) => Effect.Effect<Instructions.List>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionScratchpad") {}

const key = Instructions.Key.make("core/scratchpad")

const render = (directory: string) =>
  [
    `Scratch directory: ${directory}`,
    "This session's space for intermediate files, drafts, extracted data, and anything you would not keep. Prefer it over /tmp and over new files in the repository; it is pre-created and approved for reading and writing. Move anything worth keeping into the working directory before finishing.",
  ].join("\n")

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const global = yield* Global.Service
    const fs = yield* FSUtil.Service
    const prepared = new Map<string, string | undefined>()

    const dir = (sessionID: SessionSchema.ID) =>
      path.join(process.env[ENV] ?? path.join(global.tmp, DIRECTORY), sessionID)

    const ensure = Effect.fn("SessionScratchpad.ensure")(function* (sessionID: SessionSchema.ID) {
      if (prepared.has(sessionID)) return prepared.get(sessionID)
      const directory = dir(sessionID)
      const failure = yield* fs
        .ensureDir(directory)
        .pipe(
          Effect.as(undefined),
          Effect.catch((error) =>
            Effect.logWarning("failed to create the session scratch directory", { directory, cause: error }).pipe(
              Effect.as(error),
            ),
          ),
        )
      prepared.set(sessionID, failure === undefined ? directory : undefined)
      return failure === undefined ? directory : undefined
    })

    const load = Effect.fn("SessionScratchpad.load")(function* (sessionID: SessionSchema.ID) {
      const directory = yield* ensure(sessionID)
      return Instructions.make({
        key,
        codec: Schema.toCodecJson(Schema.String),
        read: Effect.succeed(directory ?? Instructions.removed),
        render: {
          initial: render,
          changed: (_previous, current) => render(current),
        },
      })
    })

    return Service.of({ dir, ensure, load })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [FSUtil.node, Global.node] })