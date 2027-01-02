import type { OpenCodeClient, OpenCodeEvent } from "@opencode/client/effect"
import type { Agent } from "@opencode/schema/agent"
import type { Command } from "@opencode/schema/command"
import type { Model } from "@opencode/schema/model"
import type { Provider } from "@opencode/schema/provider"
import type { Skill } from "@opencode/schema/skill"
import { FSUtil } from "@opencode/util/fs-util"
import { Cause, Deferred, Duration, Effect, Exit, Ref, Schedule, Semaphore, Stream, SubscriptionRef } from "effect"
import { ACPError } from "./error"

export const builtinCommands = new Map([
  ["compact", { description: "Compact the session", start: "compaction" as const }],
])

export type Catalog = {
  readonly models: ReadonlyArray<Model.Info>
  readonly defaultModel: Model.Ref
  readonly modes: ReadonlyArray<{ id: Agent.ID; name: string; description?: string }>
  readonly defaultModeID: Agent.ID
  readonly commands: ReadonlyArray<Command.Info>
  /** Skills whose ID no command or built-in command already claims. */
  readonly skills: ReadonlyArray<Skill.Info>
  readonly providerNames: ReadonlyMap<Provider.ID, string>
}

export function findModel(models: ReadonlyArray<Model.Info>, ref: Model.Ref) {
  return models.find((model) => model.providerID === ref.providerID && model.id === ref.id)
}

export interface Interface {
  readonly get: (cwd: string) => Effect.Effect<Catalog, ACPError.CatalogError>
  readonly reload: (cwd: string) => Effect.Effect<void, ACPError.CatalogError>
  readonly changes: (cwd: string) => Stream.Stream<Catalog, ACPError.CatalogError>
}

type Entry = {
  readonly cwd: string
  readonly catalog: SubscriptionRef.SubscriptionRef<Catalog>
  readonly lock: Semaphore.Semaphore
  requestedGeneration: number
  loadedGeneration: number
}

const reloadOn = new Set<OpenCodeEvent["type"]>([
  "model.updated",
  "agent.updated",
  "command.updated",
  "skill.updated",
  "provider.updated",
])

export const make = Effect.fnUntraced(function* (client: OpenCodeClient) {
  const scope = yield* Effect.scope
  const entries = new Map<string, Deferred.Deferred<Entry, ACPError.CatalogError>>()
  const connected = yield* Deferred.make<void>()

  // Requests queued behind a running load share the next one.
  const reload = (entry: Entry) =>
    Effect.suspend(() => {
      const target = ++entry.requestedGeneration
      return entry.lock.withPermit(
        Effect.suspend(() => {
          if (entry.loadedGeneration >= target) return Effect.void
          const generation = entry.requestedGeneration
          return load(client, entry.cwd, false).pipe(
            Effect.flatMap((next) => SubscriptionRef.set(entry.catalog, next)),
            Effect.ignore,
            Effect.andThen(
              Effect.sync(() => {
                entry.loadedGeneration = generation
              }),
            ),
          )
        }),
      )
    })

  // Subscribe before the first read so an update between the read and the subscription is not lost.
  yield* client.event.subscribe().pipe(
    Stream.runForEach((event) => {
      if (event.type === "server.connected") return Deferred.succeed(connected, undefined)
      if (!reloadOn.has(event.type)) return Effect.void
      const directory = event.location?.directory
      const targets = directory === undefined ? [...entries.values()] : [entries.get(FSUtil.resolve(directory))]
      return Effect.forEach(
        targets.filter((entry) => entry !== undefined),
        (entry) => Deferred.await(entry).pipe(Effect.flatMap(reload), Effect.ignore, Effect.forkIn(scope)),
        { discard: true },
      )
    }),
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.logWarning("ACP catalog event stream failed", cause),
    ),
    Effect.ensuring(Deferred.succeed(connected, undefined)),
    Effect.forkScoped,
  )

  const create = Effect.fnUntraced(function* (cwd: string) {
    yield* Deferred.await(connected)
    return {
      cwd,
      catalog: yield* SubscriptionRef.make<Catalog>(yield* load(client, cwd, true)),
      lock: Semaphore.makeUnsafe(1),
      requestedGeneration: 0,
      loadedGeneration: 0,
    } satisfies Entry
  })

  const entry = (cwd: string) =>
    Effect.suspend(() => {
      const key = FSUtil.resolve(cwd)
      const cached = entries.get(key)
      if (cached) return Deferred.await(cached)
      const loading = Deferred.makeUnsafe<Entry, ACPError.CatalogError>()
      entries.set(key, loading)
      return create(cwd).pipe(
        Effect.onExit((exit) => {
          if (Exit.isFailure(exit)) entries.delete(key)
          return Deferred.done(loading, exit)
        }),
        Effect.forkIn(scope),
        Effect.andThen(Deferred.await(loading)),
      )
    })

  return {
    get: Effect.fnUntraced(function* (cwd) {
      const loaded = yield* entry(cwd)
      return yield* SubscriptionRef.get(loaded.catalog)
    }),
    reload: Effect.fn("cli.acp.catalog.reload")(function* (cwd) {
      yield* reload(yield* entry(cwd))
    }),
    changes: (cwd) => Stream.unwrap(entry(cwd).pipe(Effect.map((loaded) => SubscriptionRef.changes(loaded.catalog)))),
  } satisfies Interface
})

const interval = Schedule.spaced("25 millis")
const poll = interval.pipe(Schedule.upTo({ duration: "5 seconds" }))

const remaining = (deadline: number) => Math.max(0, deadline - Date.now())

// Providers can register after plugin activation (Go Console fetch, slow package resolution).
const settleProviders = Effect.fnUntraced(function* (client: OpenCodeClient, cwd: string, deadline: number) {
  const location = { directory: cwd }
  const state = yield* Ref.make({ providers: "", since: Date.now() })
  const sample = Effect.gen(function* () {
    const result = yield* client.model.list({ location })
    const providers = [...new Set(result.data.filter((model) => model.enabled).map((model) => model.providerID))]
      .toSorted()
      .join("\n")
    const previous = yield* Ref.get(state)
    const now = Date.now()
    const unchanged = providers !== "" && providers === previous.providers
    if (!unchanged) yield* Ref.set(state, { providers, since: now })
    return unchanged && now - previous.since >= 200
  }).pipe(Effect.catchCause(() => Effect.succeed(true)))
  yield* sample.pipe(
    Effect.repeat({
      until: (settled) => settled,
      schedule: interval.pipe(Schedule.upTo({ duration: Duration.millis(remaining(deadline)) })),
    }),
  )
})

// A cold Location lists no plugins until activation finishes, and providers may still discover models after that.
const load = Effect.fn("cli.acp.catalog.load")(function* (
  client: OpenCodeClient,
  cwd: string,
  settle: boolean,
) {
  yield* client.plugin
    .list({ location: { directory: cwd } })
    .pipe(Effect.repeat({ until: (plugins) => plugins.data.length > 0, schedule: poll }), Effect.ignore)
  const deadline = Date.now() + 5_000
  if (settle) yield* settleProviders(client, cwd, deadline).pipe(Effect.ignore)
  return yield* read(client, cwd).pipe(
    Effect.retry({
      while: (error) => error._tag === "ACPCatalogNotReadyError",
      schedule: interval.pipe(Schedule.upTo({ duration: Duration.millis(remaining(deadline)) })),
    }),
  )
})

const read = Effect.fnUntraced(function* (client: OpenCodeClient, cwd: string) {
  const location = { directory: cwd }
  const [modelResult, defaultResult, agentResult, commandResult, skillResult, providerResult] = yield* Effect.all(
    [
      client.model.list({ location }),
      client.model.default({ location }),
      client.agent.list({ location }),
      client.command.list({ location }),
      client.skill.list({ location }),
      client.provider.list({ location }),
    ],
    { concurrency: "unbounded" },
  ).pipe(Effect.mapError((cause) => new ACPError.CatalogLoadError({ cause })))
  const models = modelResult.data.filter((model) => model.enabled)
  const agents = agentResult.data.filter((agent) => agent.mode !== "subagent" && !agent.hidden)
  // Core lists its resolved default agent first, the same one a new session runs.
  const defaultAgent = agents[0]
  if (!defaultAgent) return yield* new ACPError.CatalogNotReadyError({ reason: "agents" })
  // A new session without a model runs on its agent's model and variant before the server default.
  const agentModel = defaultAgent.model && findModel(models, defaultAgent.model)
  const preferred = defaultResult.data
  // The parallel default read can name a model missing from this list.
  const defaultModel = agentModel ?? (preferred ? findModel(models, preferred) : models[0])
  if (!defaultModel) return yield* new ACPError.CatalogNotReadyError({ reason: "models" })
  const defaultVariant =
    (agentModel && defaultAgent.model?.variant) ?? defaultModel.variants.find((variant) => variant.id === "default")?.id
  const commands = commandResult.data.filter((command) => !builtinCommands.has(command.name))
  const commandNames = new Set(commands.map((command) => command.name))
  return {
    models,
    defaultModel: {
      providerID: defaultModel.providerID,
      id: defaultModel.id,
      variant: defaultVariant,
    },
    modes: agents.map((agent) => ({ id: agent.id, name: agent.name, description: agent.description })),
    defaultModeID: defaultAgent.id,
    commands,
    skills: skillResult.data.filter((skill) => !builtinCommands.has(skill.id) && !commandNames.has(skill.id)),
    providerNames: new Map(providerResult.data.map((provider) => [provider.id, provider.name])),
  } satisfies Catalog
})

export * as ACPCatalog from "./catalog"
