export * as HivePlugin from "./plugin.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Model } from "@opencode/schema/model"
import { Effect, Stream } from "effect"
import { Flag } from "../flag.js"
import { HiveMemoryPlugin } from "./memory/plugin.js"
import { HivePaths } from "./paths.js"
import { HivePermissions } from "./permissions.js"
import { HiveReroute } from "./reroute.js"
import { HiveService } from "./service.js"
import { HiveStack } from "./stack.js"

interface Snapshot {
  readonly enabled: boolean
  readonly swarm: string | undefined
  readonly routes: ReadonlyMap<string, Model.Ref>
  readonly orchestrator: string | undefined
}

/**
 * Applies Hive to the agent list. It must run after the config agent plugin (which loads the compiled files under
 * `agent/hive/`), because transforms apply in registration order.
 */
export const Plugin = define({
  id: "opencode.hive",
  effect: Effect.fn("HivePlugin")(function* (ctx) {
    const hive = yield* HiveService.Service
    const flags = yield* Flag.Service
    // Transforms are synchronous, so routes are read here and the transform reads this value.
    const current = { value: { enabled: false, swarm: undefined, routes: new Map(), orchestrator: undefined } as Snapshot }

    const read = Effect.gen(function* () {
      const enabled = yield* flags.enabled("hive")
      // Probing harnesses can be slow, so nothing is read while no swarm is active.
      const swarm = enabled ? yield* hive.swarm() : undefined
      if (swarm === undefined) return { enabled, swarm: undefined, routes: new Map(), orchestrator: undefined } satisfies Snapshot
      const status = yield* hive.status()
      return {
        enabled,
        swarm: swarm.name,
        routes: new Map(
          status.agents.flatMap((agent) => (agent.route === undefined ? [] : [[agent.id, Model.Ref.parse(agent.route)] as const])),
        ),
        orchestrator: status.agents.find((agent) => agent.orchestrator && agent.default)?.id,
      } satisfies Snapshot
    })

    // Reading the routes may probe harnesses, so startup never waits for it: until the first read lands, no swarm is
    // active (its agents are hidden and the others carry the isolation rules), and the reload below applies the routes.
    current.value = { enabled: yield* flags.enabled("hive"), swarm: undefined, routes: new Map(), orchestrator: undefined }

    yield* ctx.agent.transform((editor) => {
      const snapshot = current.value
      editor.list().forEach((item) => {
        const parsed = HivePaths.parseAgentID(item.id)
        if (parsed === undefined) {
          if (snapshot.enabled && !item.id.startsWith("hive/"))
            editor.update(item.id, (agent) => agent.permissions.push(...HivePermissions.outsiderRules))
          return
        }
        if (!snapshot.enabled || parsed.swarm !== snapshot.swarm) {
          editor.remove(item.id)
          return
        }
        const route = snapshot.routes.get(item.id)
        if (route) editor.update(item.id, (agent) => void (agent.model = route))
      })
      if (snapshot.orchestrator) editor.default(snapshot.orchestrator)
    })

    const refresh = Effect.gen(function* () {
      current.value = yield* read
      yield* ctx.agent.reload()
    })
    // One fiber per source: Stream.merge subscribes a fiber hop late, so a change right after activation would be missed.
    yield* hive.changes.pipe(Stream.runForEach(() => refresh), Effect.forkScoped({ startImmediately: true }))
    yield* flags.changes().pipe(
      Stream.filter((keys) => keys.has("hive")),
      Stream.runForEach(() => refresh),
      Effect.forkScoped({ startImmediately: true }),
    )

    yield* refresh.pipe(
      Effect.catchCause((cause) => Effect.logWarning("hive first read failed", { cause })),
      Effect.forkScoped,
    )

    yield* HiveReroute.hook(ctx)
  }),
})

/**
 * The memory plugin with the active stack's `$` tier route as its model for OpenSpec conversion. Wrapped here
 * because it needs the Hive service and internal plugins are otherwise static.
 */
export const MemoryPlugin = define({
  id: HiveMemoryPlugin.Plugin.id,
  effect: Effect.fn("HiveMemoryPlugin.wrapped")(function* (ctx) {
    const hive = yield* HiveService.Service
    // The `$` tier route of the active stack, chosen like any agent's route. No route means no archive.
    const model = () =>
      hive.status().pipe(
        Effect.map((status) => {
          const stack = status.stacks.find((item) => item.name === status.state.stack)
          const tier = stack === undefined ? undefined : HiveStack.tierModel(stack, "$")
          const route = stack === undefined || tier === undefined ? undefined : HiveStack.pickRoute(tier, status.state.routeKind[stack.name])
          return route === undefined ? undefined : Model.Ref.parse(route)
        }),
      )
    yield* HiveMemoryPlugin.make({ model, notice: hive.notice }).effect(ctx)
  }),
})
