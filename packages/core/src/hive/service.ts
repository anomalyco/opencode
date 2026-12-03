export * as HiveService from "./service.js"

import { Hive } from "@opencode/schema/hive"
import { Model as ModelSchema } from "@opencode/schema/model"
import type { SessionID } from "@opencode/schema/session-id"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { Context, Deferred, Duration, Effect, Layer, Option, PubSub, Result, Schema, Semaphore, Stream } from "effect"
import os from "os"
import path from "path"
import { Bus } from "../bus.js"
import { Flag } from "../flag.js"
import { Model } from "../model.js"
import { HiveBuiltin } from "./builtin.js"
import { HiveCompile } from "./compile.js"
import { HiveHarness } from "./harness.js"
import { HivePaths } from "./paths.js"
import { HiveStack } from "./stack.js"
import { HiveStore } from "./store.js"

/** A parked dispatch waiting for the user to pick another route. */
export interface RerouteRequest {
  readonly id: string
  readonly sessionID: SessionID
  readonly agentID: string
  readonly route: Hive.Route
  readonly error: string
}

/** The user's answer. A missing `route` cancels: the step then fails with its original error. */
export interface RerouteReply {
  readonly route?: Hive.Route
  readonly scope: "agent" | "provider"
}

export interface Interface {
  readonly status: () => Effect.Effect<Hive.Status>
  /** The active swarm. */
  readonly swarm: () => Effect.Effect<Hive.Swarm | undefined>
  /** Built-in and user swarms. */
  readonly swarms: () => Effect.Effect<ReadonlyArray<Hive.Swarm>>
  readonly route: (agentID: string) => Effect.Effect<Hive.Route | undefined>
  readonly selectSwarm: (name: string | undefined) => Effect.Effect<void, Hive.InvalidFile>
  /** Clears every pin. */
  readonly selectStack: (name: string) => Effect.Effect<void, Hive.InvalidFile>
  readonly setRouteKind: (stack: string, kind: Hive.RouteKind) => Effect.Effect<void>
  /** `agent` is an agent or orchestrator name of the active swarm (a full `hive/<swarm>/<name>` ID is accepted too). */
  readonly pin: (agent: string, route: Hive.Route) => Effect.Effect<void, Hive.InvalidFile>
  /** Like `pin` for several agents; all are validated first, then persisted and announced once. */
  readonly pinMany: (
    pins: ReadonlyArray<{ readonly agent: string; readonly route: Hive.Route }>,
  ) => Effect.Effect<void, Hive.InvalidFile>
  /** `exists: true` with `replace: false` writes nothing; the caller confirms and calls again with `replace: true`. */
  readonly addSwarm: (path: string, replace: boolean) => Effect.Effect<{ name: string; exists: boolean }, Hive.InvalidFile>
  readonly addStack: (path: string, replace: boolean) => Effect.Effect<{ name: string; exists: boolean }, Hive.InvalidFile>
  /** Built-in swarms and auto stacks are refused. */
  readonly remove: (kind: "swarm" | "stack", name: string) => Effect.Effect<void, Hive.InvalidFile>
  readonly files: (directory?: string) => Effect.Effect<HiveStore.Directory>
  /** Parallel limit of the swarm that owns the agent, for the queue. */
  readonly maxParallel: (agentID: string) => Effect.Effect<number | undefined>
  /** Emits after every change to swarms, stacks, state, models or harnesses. */
  readonly changes: Stream.Stream<void>
  /**
   * Extension of the swarm contract for reroute: publishes `Hive.Event.RerouteRequested`, parks the caller until
   * `rerouteReply` answers, runs `act` with the reply, then publishes `Hive.Event.RerouteResolved`.
   */
  readonly rerouteRequest: (
    input: Omit<RerouteRequest, "id">,
    act: (reply: RerouteReply) => Effect.Effect<void>,
  ) => Effect.Effect<void>
  /** Answers a parked request. False when the ID is unknown (already answered). */
  readonly rerouteReply: (id: string, reply: RerouteReply) => Effect.Effect<boolean>
  /** Requests that still wait for an answer. */
  readonly pending: () => Effect.Effect<ReadonlyArray<RerouteRequest>>
  /** Publishes a global `Hive.Event.Notice`, which the TUI shows as a toast. */
  readonly notice: (variant: "info" | "warning" | "error", message: string) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Hive") {}

/** How long a parked reroute waits for an answer before it counts as a cancel (nobody is watching a headless run). */
export const RerouteTimeout = Context.Reference<Duration.Input>("@opencode/Hive/RerouteTimeout", {
  defaultValue: () => Duration.minutes(10),
})

const disabled = (message = "Hive is not enabled.") => new Hive.InvalidFile({ path: "", message })

const REFRESH_INTERVAL_MS = 30_000

const isName = Schema.is(Hive.Name)

const routeOf = (ref: ModelSchema.Ref) => `${ref.providerID}/${ref.id}${ref.variant ? `#${ref.variant}` : ""}`

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const global = yield* Global.Service
    const bus = yield* Bus.Service
    const flags = yield* Flag.Service
    const models = yield* Model.Service
    const harnesses = yield* HiveHarness.Service
    const config = global.config
    const changes = yield* PubSub.unbounded<void>()
    yield* Effect.addFinalizer(() => PubSub.shutdown(changes))
    const lock = Semaphore.makeUnsafe(1)
    const parked = new Map<string, { readonly request: RerouteRequest; readonly reply: Deferred.Deferred<RerouteReply> }>()
    const cache = { state: HivePaths.emptyState as Hive.State }
    const scope = yield* Effect.scope
    const refreshed = { at: 0 }
    const initialized = { done: false }
    const initLock = Semaphore.makeUnsafe(1)

    // Reads the persisted state and writes the built-in compiled agents once, on first enabled access. IO failures
    // are logged and degrade to the empty state; they must never break startup or the caller.
    const init = Effect.suspend(() =>
      initialized.done
        ? Effect.void
        : initLock.withPermit(
            Effect.suspend(() => {
              if (initialized.done) return Effect.void
              return Effect.gen(function* () {
                cache.state = yield* Effect.tryPromise(() => HiveStore.readState(config))
                yield* Effect.tryPromise(() => HiveStore.ensureCompiled(config, HiveBuiltin.swarms))
              }).pipe(
                Effect.catchCause((cause) => Effect.logWarning("hive initialization failed", { cause })),
                Effect.ensuring(Effect.sync(() => void (initialized.done = true))),
              )
            }),
          ),
    )

    /** The `hive` flag; when on, the lazy initialization has run. */
    const enabled = Effect.gen(function* () {
      if (!(yield* flags.enabled("hive"))) return false
      yield* init
      return true
    })

    const ioFailed = (file: string) => (error: unknown) =>
      new Hive.InvalidFile({ path: file, message: `File access failed: ${error instanceof Error ? error.message : String(error)}` })
    const io = <A>(file: string, run: () => Promise<A>) => Effect.tryPromise({ try: run, catch: ioFailed(file) })

    const announce = Effect.gen(function* () {
      yield* PubSub.publish(changes, undefined)
      yield* bus.publish(Hive.Event.Updated, {}, { global: true })
    })

    // Models and harnesses arrive asynchronously from plugins; every stack and route depends on them.
    // One fiber per source: Stream.merge subscribes a fiber hop late and could miss an early change.
    yield* bus.subscribe(Model.Event.Updated).pipe(
      Stream.runForEach(() => announce),
      Effect.forkScoped({ startImmediately: true }),
    )

    const notice = (variant: "info" | "warning" | "error", message: string) =>
      bus.publish(Hive.Event.Notice, { variant, message }, { global: true })

    // Each key is announced once while its condition holds; `settle` forgets keys whose condition cleared.
    const announced = new Set<string>()
    const noticeOnce = (key: string, variant: "info" | "warning" | "error", message: string) =>
      Effect.suspend(() => {
        if (announced.has(key)) return Effect.void
        announced.add(key)
        return notice(variant, message)
      })
    const settle = (prefix: string, active: ReadonlySet<string>) =>
      announced.forEach((key) => {
        if (key.startsWith(prefix) && !active.has(key)) announced.delete(key)
      })

    const harnessNotices = Effect.gen(function* () {
      if (!(yield* flags.enabled("hive"))) return
      const found = yield* harnesses.list()
      yield* Effect.forEach(
        found.filter((harness) => harness.found && harness.signedIn === false),
        (harness) =>
          noticeOnce(
            `harness:${harness.id}`,
            "warning",
            harness.problem ?? `${harness.id} is not signed in. Run \`${harness.command} --login\` once.`,
          ),
      )
    })

    yield* harnesses.changes.pipe(
      Stream.runForEach(() => Effect.andThen(announce, harnessNotices.pipe(Effect.ignore))),
      Effect.forkScoped({ startImmediately: true }),
    )
    // Probing can be slow: the first look at the harnesses never blocks startup.
    yield* harnessNotices.pipe(Effect.ignore, Effect.forkScoped)

    const selecting = Semaphore.makeUnsafe(1)

    // Never a silent fallback: with a swarm active and no usable stack, the first auto stack without problems is used.
    const ensureStack = (data: {
      readonly state: Hive.State
      readonly swarms: ReadonlyArray<Hive.Swarm>
      readonly stacks: ReadonlyArray<Hive.Stack>
    }) =>
      selecting.withPermit(
        Effect.gen(function* () {
          const state = cache.state
          if (activeOf({ state, swarms: data.swarms }) === undefined) return state
          if (state.stack !== undefined && data.stacks.some((item) => item.name === state.stack)) return state
          const first = data.stacks.find((item) => item.source === "auto" && item.problems.length === 0)
          if (first === undefined) return state
          // A stack that vanished takes its pins with it; an unset stack leaves them alone.
          yield* persist({ ...state, stack: first.name, ...(state.stack === undefined ? {} : { pins: {} }) }).pipe(
            Effect.catch((error) => Effect.logWarning("hive stack was not selected", { error })),
          )
          return cache.state
        }),
      )

    const snapshot = Effect.gen(function* () {
      const [files, stackFiles, available, found] = yield* Effect.all([
        Effect.promise(() => HiveStore.readSwarms(config)),
        Effect.promise(() => HiveStore.readStacks(config)),
        models.available(),
        harnesses.list(),
      ])
      const builtinNames = new Set(HiveBuiltin.swarms.map((swarm) => swarm.name))
      const swarms = [...HiveBuiltin.swarms, ...files.swarms.filter((swarm) => !builtinNames.has(swarm.name))]
      const usable = found.filter((harness) => harness.found)
      const reachable = new Set([
        ...available.map((model) => `${model.providerID}/${model.id}`),
        ...usable.flatMap((harness) => harness.models.map((model) => `${harness.providerID}/${model.id}`)),
      ])
      const stacks = [
        ...HiveStack.autoStacks(
          available
            .filter((model) => !HivePaths.isAcp(model.providerID))
            .map((model) => ({
              providerID: model.providerID,
              id: model.id,
              name: model.name,
              ...(model.family === undefined ? {} : { family: model.family }),
              ...(model.cost[0] === undefined ? {} : { cost: model.cost[0].output }),
            })),
          usable.map((harness) => ({ providerID: harness.providerID, models: harness.models })),
        ),
        ...stackFiles.stacks.map((file) => HiveStack.customStack(file, reachable)),
      ]
      const state = yield* ensureStack({ state: cache.state, swarms, stacks })
      return { state, swarms, stacks, harnesses: found, reachable, invalid: [...files.invalid, ...stackFiles.invalid] }
    })

    const activeOf = (data: { state: Hive.State; swarms: ReadonlyArray<Hive.Swarm> }) =>
      data.state.swarm === undefined ? undefined : data.swarms.find((swarm) => swarm.name === data.state.swarm)

    const isReachable = (route: string, data: { reachable: ReadonlySet<string>; harnesses: ReadonlyArray<Hive.Harness> }) => {
      const ref = route.split("#")[0]
      if (HivePaths.isAcp(route)) return data.harnesses.some((harness) => harness.found && route.startsWith(`${harness.providerID}/`))
      return data.reachable.has(ref)
    }

    // The file is written first: a failed write leaves the cache, and so every reader, on the last persisted state.
    const persist = (state: Hive.State) =>
      Effect.gen(function* () {
        yield* io(HivePaths.dirs(config).state, () => HiveStore.writeState(config, state))
        cache.state = state
        yield* announce
      })

    // Mutations that can fail report a disabled Hive as InvalidFile instead of dying.
    const guarded = <A>(effect: Effect.Effect<A, Hive.InvalidFile>) =>
      lock.withPermit(
        Effect.gen(function* () {
          if (!(yield* enabled)) return yield* Effect.fail(disabled())
          return yield* effect
        }),
      )

    const status = Effect.fn("Hive.status")(function* () {
      if (!(yield* enabled)) return { state: HivePaths.emptyState, swarms: [], stacks: [], harnesses: [], agents: [] } satisfies Hive.Status
      // Newly installed or signed-in harnesses show up on a later status; never block this one on probing.
      if (Date.now() - refreshed.at >= REFRESH_INTERVAL_MS) {
        refreshed.at = Date.now()
        yield* harnesses.refresh().pipe(Effect.ignore, Effect.forkIn(scope))
      }
      const data = yield* snapshot
      const active = activeOf(data)
      const stack = data.stacks.find((item) => item.name === data.state.stack)
      const agents = active
        ? [
            ...active.orchestrators.map((agent) => ({ agent, orchestrator: true, default: agent.default })),
            ...active.agents.map((agent) => ({ agent, orchestrator: false, default: false })),
          ].map((item): Hive.AgentView => {
            const route = HiveStack.resolve({
              stack,
              state: data.state,
              swarm: active.name,
              agent: { name: item.agent.name, tier: item.agent.tier },
            })
            const pinned = data.state.pins[active.name]?.[item.agent.name] !== undefined
            const problem = problemOf({
              stack,
              route,
              harnesses: data.harnesses,
              reachable: route === undefined ? false : isReachable(route, data),
              tier: item.agent.tier,
              orchestrator: item.orchestrator,
            })
            return {
              id: HivePaths.agentID(active.name, item.agent.name),
              name: item.agent.name,
              tier: item.agent.tier,
              role: item.agent.role,
              ...(item.agent.description === undefined ? {} : { description: item.agent.description }),
              orchestrator: item.orchestrator,
              default: item.default,
              ...(route === undefined ? {} : { route }),
              pinned,
              ...(problem === undefined ? {} : { problem }),
            }
          })
        : []
      yield* orchestratorNotices(agents)
      return {
        state: data.state,
        swarms: data.swarms.map((swarm) => ({
          name: swarm.name,
          ...(swarm.description === undefined ? {} : { description: swarm.description }),
          builtin: swarm.builtin,
        })),
        stacks: data.stacks,
        harnesses: data.harnesses,
        agents,
        ...(active === undefined ? {} : { maxParallel: active.maxParallel }),
      } satisfies Hive.Status
    })

    // An orchestrator that cannot run (no route, or on a harness that cannot host the subagent bridge) is announced once.
    const orchestratorNotices = (agents: ReadonlyArray<Hive.AgentView>) =>
      Effect.gen(function* () {
        const active = new Set<string>()
        yield* Effect.forEach(
          agents.filter(
            (agent) => agent.orchestrator && (agent.route === undefined || agent.problem?.includes(bridgeSuffix) === true),
          ),
          (agent) => {
            const key = `orchestrator:${agent.id}:${agent.route ?? ""}`
            active.add(key)
            return noticeOnce(
              key,
              "warning",
              agent.route === undefined
                ? `${agent.name} has no route${agent.problem ? ` (${agent.problem})` : ""}. Open /hive to choose a stack.`
                : `${agent.name}: ${agent.problem}`,
            )
          },
        )
        settle("orchestrator:", active)
      })

    const find = Effect.fn("Hive.find")(function* (agentID: string) {
      const parsed = HivePaths.parseAgentID(agentID)
      if (parsed === undefined) return undefined
      const data = yield* snapshot
      const swarm = data.swarms.find((item) => item.name === parsed.swarm)
      if (swarm === undefined) return undefined
      return { data, swarm, agent: [...swarm.orchestrators, ...swarm.agents].find((item) => item.name === parsed.agent) }
    })

    const addSource = Effect.fn("Hive.addSource")(function* <A extends { readonly name: string }>(input: {
      readonly file: string
      readonly validate: (input: unknown, path: string) => Result.Result<A, Hive.InvalidFile>
      readonly directory: string
      readonly replace: boolean
      readonly refuse: (value: A) => Hive.InvalidFile | undefined
      readonly write: (value: A, source: string) => Promise<void>
    }) {
      const source = yield* io(input.file, () => HiveStore.readSource(input.file))
      if (source === undefined) return yield* new Hive.InvalidFile({ path: input.file, message: "The file cannot be read." })
      const parsed = HiveStore.parse(source, input.file, input.validate)
      if (Result.isFailure(parsed)) return yield* parsed.failure
      const refused = input.refuse(parsed.success)
      if (refused) return yield* refused
      const exists = yield* io(input.file, () => HiveStore.exists(path.join(input.directory, `${parsed.success.name}.json`)))
      if (exists && !input.replace) return { name: parsed.success.name, exists }
      yield* io(input.file, () => input.write(parsed.success, source))
      return { name: parsed.success.name, exists }
    })

    const listing = (directory: string | undefined) =>
      Effect.promise(async () => {
        const desktop = path.join(os.homedir(), "Desktop")
        const start = directory ?? ((await Bun.file(desktop).exists()) || (await HiveStore.listDirectory(desktop)).entries.length > 0 ? desktop : os.homedir())
        return HiveStore.listDirectory(start)
      })

    const pinMany = (pins: ReadonlyArray<{ readonly agent: string; readonly route: Hive.Route }>) =>
      guarded(
        Effect.gen(function* () {
          const data = yield* snapshot
          const active = activeOf(data)
          const first = pins[0]
          if (first === undefined) return
          if (active === undefined) return yield* new Hive.InvalidFile({ path: first.agent, message: "No swarm is active." })
          const known = new Set([...active.orchestrators, ...active.agents].map((item) => item.name))
          const resolved = yield* Effect.forEach(pins, (pin) =>
            Effect.gen(function* () {
              const name = HivePaths.parseAgentID(pin.agent)?.agent ?? pin.agent
              if (!isName(name)) return yield* new Hive.InvalidFile({ path: pin.agent, message: `Invalid agent name: ${name}.` })
              if (!known.has(name))
                return yield* new Hive.InvalidFile({ path: pin.agent, message: `Swarm ${active.name} has no agent named ${name}.` })
              if (!isReachable(pin.route, data))
                return yield* new Hive.InvalidFile({
                  path: pin.route,
                  message: `Route ${pin.route} is not reachable: its provider is not connected or its harness was not found.`,
                })
              return [name, pin.route] as const
            }),
          )
          yield* persist({
            ...data.state,
            pins: { ...data.state.pins, [active.name]: { ...data.state.pins[active.name], ...Object.fromEntries(resolved) } },
          })
        }),
      )

    return Service.of({
      status,
      swarm: Effect.fn("Hive.swarm")(function* () {
        if (!(yield* enabled)) return undefined
        return activeOf(yield* snapshot)
      }),
      swarms: Effect.fn("Hive.swarms")(function* () {
        if (!(yield* enabled)) return []
        return (yield* snapshot).swarms
      }),
      route: Effect.fn("Hive.route")(function* (agentID) {
        if (!(yield* enabled)) return undefined
        const found = yield* find(agentID)
        if (found?.agent === undefined || found.data.state.swarm !== found.swarm.name) return undefined
        return HiveStack.resolve({
          stack: found.data.stacks.find((item) => item.name === found.data.state.stack),
          state: found.data.state,
          swarm: found.swarm.name,
          agent: { name: found.agent.name, tier: found.agent.tier },
        })
      }),
      selectSwarm: (name) =>
        guarded(
          Effect.gen(function* () {
            if (name !== undefined && !isName(name))
              return yield* new Hive.InvalidFile({ path: name, message: `Invalid swarm name: ${name}.` })
            const data = yield* snapshot
            if (name !== undefined && !data.swarms.some((swarm) => swarm.name === name))
              return yield* new Hive.InvalidFile({ path: name, message: `Unknown swarm: ${name}.` })
            const { swarm: _previous, ...rest } = data.state
            yield* persist(name === undefined ? rest : { ...rest, swarm: name })
          }),
        ),
      selectStack: (name) =>
        guarded(
          Effect.gen(function* () {
            const data = yield* snapshot
            const stack = data.stacks.find((item) => item.name === name)
            if (stack === undefined) return yield* new Hive.InvalidFile({ path: name, message: `Unknown stack: ${name}.` })
            if (stack.problems.length > 0)
              return yield* new Hive.InvalidFile({ path: name, message: `Stack ${name} cannot be used: ${stack.problems.join("; ")}` })
            // A new stack means new routes; stale pins would silently override them.
            yield* persist({ ...data.state, stack: name, pins: {} })
          }),
        ),
      setRouteKind: (stack, kind) =>
        lock.withPermit(
          Effect.gen(function* () {
            if (!(yield* enabled)) return
            yield* persist({ ...cache.state, routeKind: { ...cache.state.routeKind, [stack]: kind } })
          }).pipe(Effect.catch((error) => Effect.logWarning("hive route kind was not saved", { error }))),
        ),
      pin: (agent, route) => pinMany([{ agent, route }]),
      pinMany,
      addSwarm: (file, replace) =>
        guarded(
          Effect.gen(function* () {
            const result = yield* addSource({
              file,
              validate: HiveCompile.validateSwarm,
              directory: HivePaths.dirs(config).swarms,
              replace,
              refuse: (swarm) =>
                HiveBuiltin.swarms.some((item) => item.name === swarm.name)
                  ? new Hive.InvalidFile({ path: file, message: `${swarm.name} is a built-in swarm name. Rename the swarm.` })
                  : undefined,
              write: (swarm, source) => HiveStore.writeSwarm(config, swarm, source, HiveCompile.compile(swarm)),
            })
            if (result.exists && !replace) return result
            // A replaced swarm may have different agents; its old pins no longer mean anything.
            const { [result.name]: _cleared, ...pins } = cache.state.pins
            yield* persist({ ...cache.state, pins })
            return result
          }),
        ),
      addStack: (file, replace) =>
        guarded(
          Effect.gen(function* () {
            const result = yield* addSource({
              file,
              validate: HiveCompile.validateStack,
              directory: HivePaths.dirs(config).stacks,
              replace,
              refuse: () => undefined,
              write: (stack, source) => HiveStore.writeStack(config, stack.name, source),
            })
            if (!(result.exists && !replace)) yield* announce
            return result
          }),
        ),
      remove: (kind, name) =>
        guarded(
          Effect.gen(function* () {
            const data = yield* snapshot
            if (kind === "swarm") {
              if (!isName(name)) return yield* new Hive.InvalidFile({ path: name, message: `Invalid swarm name: ${name}.` })
              if (HiveBuiltin.swarms.some((swarm) => swarm.name === name))
                return yield* new Hive.InvalidFile({ path: name, message: `${name} is a built-in swarm and cannot be removed.` })
              // Only a name read back from the swarms directory is ever joined into a path.
              if (!data.swarms.some((swarm) => swarm.name === name && !swarm.builtin))
                return yield* new Hive.InvalidFile({ path: name, message: `Unknown swarm: ${name}.` })
              yield* io(name, () => HiveStore.removeSwarm(config, name))
              const { [name]: _pins, ...pins } = data.state.pins
              const { swarm: active, ...rest } = data.state
              yield* persist(active === name ? { ...rest, pins } : { ...data.state, pins })
              return
            }
            const stack = data.stacks.find((item) => item.name === name)
            if (stack?.source !== "custom")
              return yield* new Hive.InvalidFile({ path: name, message: `${name} is not a custom stack and cannot be removed.` })
            if (!isName(name)) return yield* new Hive.InvalidFile({ path: name, message: `Invalid stack name: ${name}.` })
            yield* io(name, () => HiveStore.removeStack(config, name))
            const { stack: active, ...rest } = data.state
            yield* persist(active === name ? { ...rest, pins: {} } : data.state)
          }),
        ),
      files: (directory) =>
        Effect.gen(function* () {
          if (!(yield* enabled)) return { directory: directory ?? os.homedir(), entries: [] } satisfies HiveStore.Directory
          return yield* listing(directory)
        }),
      maxParallel: Effect.fn("Hive.maxParallel")(function* (agentID) {
        if (!(yield* enabled)) return undefined
        return (yield* find(agentID))?.swarm.maxParallel
      }),
      changes: Stream.fromPubSub(changes),
      rerouteRequest: (input, act) =>
        Effect.gen(function* () {
          const request = { ...input, id: `reroute_${crypto.randomUUID()}` }
          const reply = yield* Deferred.make<RerouteReply>()
          parked.set(request.id, { request, reply })
          yield* bus.publish(Hive.Event.RerouteRequested, request, { global: true })
          // Interruption while parked resolves the request too, and drops its pending entry.
          const timeout = yield* RerouteTimeout
          yield* Effect.gen(function* () {
            // Nobody answered (headless run): the same as a cancel, so the step fails with its original error.
            const answer = yield* Deferred.await(reply).pipe(Effect.timeoutOption(timeout))
            yield* act(Option.getOrElse(answer, (): RerouteReply => ({ scope: "agent" })))
          }).pipe(
            Effect.ensuring(
              Effect.suspend(() => {
                parked.delete(request.id)
                return bus.publish(Hive.Event.RerouteResolved, { id: request.id }, { global: true })
              }),
            ),
          )
        }),
      rerouteReply: (id, reply) =>
        Effect.gen(function* () {
          if (!(yield* enabled)) return false
          const entry = parked.get(id)
          if (entry === undefined) return false
          parked.delete(id)
          return yield* Deferred.succeed(entry.reply, reply)
        }),
      notice,
      pending: () =>
        Effect.gen(function* () {
          if (!(yield* enabled)) return []
          return [...parked.values()].map((entry) => entry.request)
        }),
    })
  }),
)

function problemOf(input: {
  readonly stack: Hive.Stack | undefined
  readonly route: Hive.Route | undefined
  readonly harnesses: ReadonlyArray<Hive.Harness>
  readonly reachable: boolean
  readonly tier: Hive.Tier
  readonly orchestrator: boolean
}) {
  if (input.stack === undefined) return "No stack is selected."
  if (input.stack.problems.length > 0) return `Stack ${input.stack.name}: ${input.stack.problems.join("; ")}`
  if (input.route === undefined) return `Stack ${input.stack.name} has no model for tier ${input.tier}.`
  if (!input.reachable) return `Route ${input.route} is not reachable.`
  const harness = input.harnesses.find((item) => HivePaths.isAcp(input.route ?? "") && input.route?.startsWith(`${item.providerID}/`))
  if (harness?.signedIn === false) return harness.problem ?? `Run \`${harness.command} --login\` once.`
  if (input.orchestrator && harness?.mcpHttp === false) return bridgeProblem(harness.id)
  return undefined
}

const bridgeSuffix = "cannot host the subagent bridge; orchestrators routed to it cannot dispatch"
const bridgeProblem = (harness: string) => `${harness} ${bridgeSuffix}`

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Global.node, Bus.node, Flag.node, Model.node, HiveHarness.node],
})

export { layer, routeOf }
