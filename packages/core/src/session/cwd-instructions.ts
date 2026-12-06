export * as SessionCwdInstructions from "./cwd-instructions.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { containsDirectory } from "@opencode/util/path"
import { eq } from "drizzle-orm"
import { Context, Effect, Layer, Option, Schema } from "effect"
import { Database } from "../database/database.js"
import { Environments } from "../environments.js"
import { Environment } from "../environment/index.js"
import { InstructionDiscovery } from "../instruction-discovery.js"
import { Instructions } from "../instructions/index.js"
import { Location } from "../location.js"
import { SessionCwd } from "./cwd.js"
import { SessionInstructions } from "./instructions.js"
import type { SessionSchema } from "./schema.js"
import { InstructionStateTable } from "./sql.js"

const key = Instructions.Key.make("core/cwd-instructions")
const Value = Schema.Union([InstructionDiscovery.File, Schema.Array(InstructionDiscovery.File)])
type Value = typeof Value.Type

export interface Interface {
  /**
   * Loads the working directory's own instruction file(s): AGENTS.md, or the CLAUDE.md that stands in
   * for it. On non-local locations, walks ancestors up to `location.project.directory`. Skips when
   * project discovery is off or when local InstructionDiscovery already covers the directory.
   */
  readonly load: (
    cwd: SessionCwd.Resolved | undefined,
    sessionID?: SessionSchema.ID,
  ) => Effect.Effect<Instructions.List>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionCwdInstructions") {}

export const codec = Schema.toCodecJson(Value)
export const render = (value: Value) => InstructionDiscovery.render(Array.isArray(value) ? value : [value])

const source = (read: Effect.Effect<Value | Instructions.Unavailable | Instructions.Removed>) =>
  Instructions.make<Value>({
    key,
    codec: Schema.toCodecJson(Value),
    read,
    render: {
      initial: render,
      changed: (_previous, current) => render(current),
      removed: () => "The previous working directory instructions no longer apply.",
    },
  })

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const database = Option.getOrUndefined(yield* Effect.serviceOption(Database.Service))
    const discovery = yield* InstructionDiscovery.Service
    const environment = yield* Environment.Service
    const environments = yield* Environments.Service
    const location = yield* Location.Service

    const hasStoredInstructions = (sessionID: SessionSchema.ID | undefined) => {
      if (!database || !sessionID) return Effect.succeed(false)
      return database.db
        .select({ values: InstructionStateTable.current_values })
        .from(InstructionStateTable)
        .where(eq(InstructionStateTable.session_id, sessionID))
        .get()
        .pipe(
          Effect.orDie,
          Effect.map((row) => row !== undefined && Object.hasOwn(row.values, key)),
        )
    }

    const coveredByDiscovery = (cwd: SessionCwd.Resolved) =>
      environment.local &&
      cwd.environment.id === environment.id &&
      (cwd.absolute === location.directory ||
        (containsDirectory(location.project.directory, cwd.absolute) &&
          containsDirectory(cwd.absolute, location.directory)))

    const read = (cwd: SessionCwd.Resolved, sessionID: SessionSchema.ID | undefined) =>
      Effect.gen(function* () {
        const stop =
          !environment.local &&
          cwd.environment.id === environment.id &&
          containsDirectory(location.project.directory, cwd.absolute)
            ? location.project.directory
            : cwd.absolute
        const discovered = yield* SessionInstructions.discoverUp({
          environment: cwd.environment,
          start: cwd.absolute,
          stop,
          names: InstructionDiscovery.filenames(discovery),
          formatPath: (target) => SessionCwd.format(cwd, target, environment.id),
        })
        // On a transient error, preserve previously loaded instructions via `unavailable`; when nothing
        // was loaded yet, keep any successfully read ancestor files or return `removed` so an offline
        // or flaky environment never blocks the first step.
        if (discovered.unavailable && (yield* hasStoredInstructions(sessionID))) return Instructions.unavailable
        if (discovered.files.length === 0) return Instructions.removed
        return discovered.files.length === 1 ? discovered.files[0] : discovered.files
      })

    return Service.of({
      load: Effect.fn("SessionCwdInstructions.load")(function* (
        cwd: SessionCwd.Resolved | undefined,
        sessionID?: SessionSchema.ID,
      ) {
        const effective = cwd ?? (environment.local ? undefined : { absolute: location.directory, environment })
        if (!effective || !discovery.project || coveredByDiscovery(effective) || !effective.environment.available)
          return source(Effect.succeed(Instructions.removed))
        // Do not wake a cold or lazy sandbox just to probe for AGENTS.md before the model calls a tool.
        if ((yield* environments.availability(effective.environment.id))._tag !== "Ready")
          return source(
            hasStoredInstructions(sessionID).pipe(
              Effect.map((stored) => (stored ? Instructions.unavailable : Instructions.removed)),
            ),
          )
        return source(read(effective, sessionID))
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Database.node, Environment.node, Environments.node, InstructionDiscovery.node, Location.node],
})
