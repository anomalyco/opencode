import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { App } from "@opencode/core/app"
import { Command } from "@opencode/core/command"
import { Config } from "@opencode/core/config"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { AbsolutePath } from "@opencode/core/schema"
import { State } from "@opencode/core/state"
import { Effect, Exit, Layer, Scope } from "effect"
import { location } from "../test/fixture/location"
import { makePluginTestLayer } from "../test/plugin/fixture"
import eventBusSimple, {
  eventBusAct,
  eventBusCheck,
  eventBusChoices,
  eventBusObserve,
  eventBusReply,
  eventBusState,
  isEventBusAction,
  type EventBusAction,
  type EventBusServices,
  type EventBusSnap,
  type EventBusState,
} from "./event-bus.simple.tear"
import { baseReplacements, openCoreApp, type CoreApp, type CoreAppCtx } from "./harness"

export type PluginConfigServices =
  | EventBusServices
  | Plugin.Service
  | PluginHooks.Service
  | Config.Service
  | Flag.Service
  | Command.Service
  | App.Service

export const PC_TKEYS = ["pc-t0", "pc-t1", "pc-t2"] as const
export type PcTransformKey = (typeof PC_TKEYS)[number]
export const PC_HSLOTS = ["pc-h0", "pc-h1"] as const
export type PcHookSlot = (typeof PC_HSLOTS)[number]

export type PluginConfigAction =
  | EventBusAction
  | { readonly op: "pc:state"; readonly key: PcTransformKey; readonly on: boolean }
  | { readonly op: "pc:hook"; readonly slot: PcHookSlot; readonly on: boolean }
  | { readonly op: "pc:probe" }

const PC_OPS = new Set(["pc:state", "pc:hook", "pc:probe"])
export function isPluginConfigAction(action: { readonly op: string }): action is PluginConfigAction {
  return isEventBusAction(action) || PC_OPS.has(action.op)
}

export interface PluginConfigState extends EventBusState {
  pcTransforms: ReadonlyArray<{ readonly key: PcTransformKey; readonly tag: string; readonly seq: number }>
  pcHooks: ReadonlyArray<{ readonly slot: PcHookSlot; readonly seq: number }>
}

export interface PluginConfigSnap extends EventBusSnap {
  readonly pcEntries: string[]
  readonly pcHasHook: boolean
  readonly pcHookOrder: PcHookSlot[]
  readonly pcFlags: { readonly mcp_apps: boolean; readonly env_secrets: boolean }
  readonly pcFlagsExpected: { readonly mcp_apps: boolean; readonly env_secrets: boolean }
}

interface PcRuntime {
  seq: number
  readonly state: State.Interface<{ entries: string[] }, { add: (item: string) => void }>
  readonly transforms: Map<PcTransformKey, Scope.Closeable>
  readonly hooks: Map<PcHookSlot, Scope.Closeable>
}

const pcRuntimes = new WeakMap<PluginHooks.Interface, PcRuntime>()

function getPcRuntime(hooks: PluginHooks.Interface): PcRuntime {
  const existing = pcRuntimes.get(hooks)
  if (existing) return existing
  const rt: PcRuntime = {
    seq: 0,
    state: State.create<{ entries: string[] }, { add: (item: string) => void }>({
      name: "pc-simple-state",
      initial: () => ({ entries: [] }),
      editor: (value) => ({ add: (item) => value.entries.push(item) }),
    }),
    transforms: new Map(),
    hooks: new Map(),
  }
  pcRuntimes.set(hooks, rt)
  return rt
}

const parseSlots = (raw: string | undefined): PcHookSlot[] =>
  raw ? raw.split(",").filter((x): x is PcHookSlot => x === "pc-h0" || x === "pc-h1") : []

const readProbe = (cmd: string) =>
  Effect.gen(function* () {
    const hooks = yield* PluginHooks.Service
    const config = yield* Config.Service
    const flag = yield* Flag.Service
    const appInfo = yield* App.Service
    const rt = getPcRuntime(hooks)
    const pcHasHook = yield* hooks.has("shell", "create.before")
    const ev = yield* hooks.trigger("shell", "create.before", {
      command: cmd,
      cwd: ".",
      timeout: 1000,
      shell: "sh",
      env: {},
    })
    const resolved = Flag.resolve({ entries: yield* config.entries(), channel: appInfo.channel, overrides: undefined })
    return {
      pcEntries: [...rt.state.get().entries],
      pcHasHook,
      pcHookOrder: parseSlots(ev.env.pc_order),
      pcFlags: { mcp_apps: yield* flag.enabled("mcp_apps"), env_secrets: yield* flag.enabled("env_secrets") },
      pcFlagsExpected: { mcp_apps: resolved.mcp_apps.enabled, env_secrets: resolved.env_secrets.enabled },
    }
  })

export function buildPluginConfigLayer(ctx: CoreAppCtx): Layer.Layer<PluginConfigServices> {
  const ref = Location.Ref.make({ directory: AbsolutePath.make(ctx.dir("pc-project")) })
  return makePluginTestLayer(undefined, undefined, [
    ...baseReplacements(ctx),
    Location.node.replace(Layer.succeed(Location.Service, Location.Service.of(location(ref)))),
    Watcher.node.replace(Watcher.testLayer),
    App.node.replace(App.layer({ channel: "latest" })),
    Config.node.replace(Config.configured({ project: false, system: false, claude: false })),
  ]).pipe(Layer.provide(Layer.succeed(Flag.Overrides, undefined))) as Layer.Layer<PluginConfigServices>
}

export function pluginConfigState(): PluginConfigState {
  return { ...eventBusState(), pcTransforms: [], pcHooks: [] }
}

export async function pluginConfigAct(
  app: CoreApp<PluginConfigServices>,
  action: PluginConfigAction,
): Promise<unknown> {
  if (isEventBusAction(action)) return eventBusAct(app, action)
  if (action.op === "pc:state") {
    const tag = app.nextId("pc_t")
    return app.run(
      Effect.gen(function* () {
        const rt = getPcRuntime(yield* PluginHooks.Service)
        if (!action.on) {
          const scope = rt.transforms.get(action.key)
          if (!scope) return { op: action.op, gen: app.generation, key: action.key, on: false, ok: false }
          rt.transforms.delete(action.key)
          yield* Scope.close(scope, Exit.void)
          return { op: action.op, gen: app.generation, key: action.key, on: false, ok: true }
        }
        if (rt.transforms.has(action.key))
          return { op: action.op, gen: app.generation, key: action.key, on: true, ok: false }
        const scope = yield* Scope.make()
        const seq = ++rt.seq
        yield* rt.state
          .transform((ed) => ed.add(`${action.key}:${tag}`))
          .pipe(Effect.provideService(Scope.Scope, scope))
        rt.transforms.set(action.key, scope)
        return { op: action.op, gen: app.generation, key: action.key, on: true, tag, seq, ok: true }
      }),
    )
  }
  if (action.op === "pc:hook") {
    return app.run(
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        const rt = getPcRuntime(hooks)
        if (!action.on) {
          const scope = rt.hooks.get(action.slot)
          if (!scope) return { op: action.op, gen: app.generation, slot: action.slot, on: false, ok: false }
          rt.hooks.delete(action.slot)
          yield* Scope.close(scope, Exit.void)
          return { op: action.op, gen: app.generation, slot: action.slot, on: false, ok: true }
        }
        if (rt.hooks.has(action.slot))
          return { op: action.op, gen: app.generation, slot: action.slot, on: true, ok: false }
        const scope = yield* Scope.make()
        const seq = ++rt.seq
        yield* hooks
          .register("shell", "create.before", (ev) =>
            Effect.sync(() => {
              ev.env.pc_order = ev.env.pc_order ? `${ev.env.pc_order},${action.slot}` : action.slot
            }),
          )
          .pipe(Effect.provideService(Scope.Scope, scope))
        rt.hooks.set(action.slot, scope)
        return { op: action.op, gen: app.generation, slot: action.slot, on: true, seq, ok: true }
      }),
    )
  }
  return { op: "pc:probe", gen: app.generation, ...(await app.run(readProbe("pc-probe"))) }
}

export async function pluginConfigObserve(app: CoreApp<PluginConfigServices>): Promise<PluginConfigSnap> {
  return { ...(await eventBusObserve(app)), ...(await app.run(readProbe("pc-obs"))) }
}

export const pluginConfigHost = host<CoreApp<PluginConfigServices>, PluginConfigAction, unknown, PluginConfigSnap>({
  open: (_ctx: HostCtx) => openCoreApp({ prefix: "plugin-config", buildLayer: buildPluginConfigLayer }),
  close: (app) => app.close(),
  act: (app, action) => pluginConfigAct(app, action),
  observe: (app) => pluginConfigObserve(app),
})

export function pluginConfigChoices(
  state: PluginConfigState,
  snap: PluginConfigSnap,
  step: number,
): Choice<PluginConfigAction>[] {
  const out: Choice<PluginConfigAction>[] = [...eventBusChoices(state, snap, step)]
  for (const key of PC_TKEYS) {
    const active = state.pcTransforms.some((t) => t.key === key)
    out.push(choice({ op: "pc:state", key, on: !active }, active ? 2 : 3))
  }
  for (const slot of PC_HSLOTS) {
    const active = state.pcHooks.some((h) => h.slot === slot)
    out.push(choice({ op: "pc:hook", slot, on: !active }, active ? 2 : 3))
  }
  out.push(choice({ op: "pc:probe" }, 2))
  return out
}

export function pluginConfigReply(state: PluginConfigState, raw: unknown) {
  const r = raw as Record<string, unknown>
  const gen = typeof r.gen === "number" ? r.gen : state.ebGen
  if (gen > state.ebGen) {
    state.ebGen = gen
    state.ebListening = false
    state.pcTransforms = []
    state.pcHooks = []
  }
  if (r.op === "core:restart") return
  if (isEventBusAction({ op: String(r.op) })) {
    eventBusReply(state, raw)
    return
  }
  if (gen < state.ebGen) return
  if (r.op === "pc:state" && r.ok === true) {
    const key = r.key as PcTransformKey
    const rest = state.pcTransforms.filter((t) => t.key !== key)
    state.pcTransforms =
      r.on === true ? [...rest, { key, tag: String(r.tag), seq: Number(r.seq) }].sort((a, b) => a.seq - b.seq) : rest
    return
  }
  if (r.op === "pc:hook" && r.ok === true) {
    const slot = r.slot as PcHookSlot
    const rest = state.pcHooks.filter((h) => h.slot !== slot)
    state.pcHooks = r.on === true ? [...rest, { slot, seq: Number(r.seq) }].sort((a, b) => a.seq - b.seq) : rest
    return
  }
  if (r.op === "pc:probe")
    assert(JSON.stringify(r.pcFlags) === JSON.stringify(r.pcFlagsExpected), "pc.probe-flags-match", JSON.stringify(r))
}

export function pluginConfigCheck(state: PluginConfigState, snap: PluginConfigSnap) {
  eventBusCheck(state, snap)
  const expEntries = state.pcTransforms.map((t) => `${t.key}:${t.tag}`)
  assert(
    JSON.stringify(snap.pcEntries) === JSON.stringify(expEntries),
    "pc.state-replay",
    JSON.stringify({ got: snap.pcEntries, exp: expEntries }),
  )
  const expHooks = state.pcHooks.map((h) => h.slot)
  assert(
    JSON.stringify(snap.pcHookOrder) === JSON.stringify(expHooks),
    "pc.hook-order",
    JSON.stringify({ got: snap.pcHookOrder, exp: expHooks }),
  )
  if (expHooks.length > 0) assert(snap.pcHasHook, "pc.hook-has-active", JSON.stringify(expHooks))
  assert(
    JSON.stringify(snap.pcFlags) === JSON.stringify(snap.pcFlagsExpected),
    "pc.flags-match-resolve",
    JSON.stringify({ got: snap.pcFlags, exp: snap.pcFlagsExpected }),
  )
}

export default test({
  ...eventBusSimple,
  id: "plugin-config-simple",
  maxSteps: 16,
  hosts: { app: pluginConfigHost },
  state: pluginConfigState,
  choices: (w) => pluginConfigChoices(w.state, w.snapshots.app, w.step),
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, _sent, r) => pluginConfigReply(w.state, r),
  check: (w) => pluginConfigCheck(w.state, w.snapshots.app),
})
