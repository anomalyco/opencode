import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Bus } from "@opencode/core/bus"
import { Command } from "@opencode/core/command"
import { Config } from "@opencode/core/config"
import { Flag } from "@opencode/core/flag"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { State } from "@opencode/core/state"
import { Tool } from "@opencode/core/tool"
import { Agent } from "@opencode/schema/agent"
import { Document, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { Effect, Exit, Option, Scope } from "effect"
import { openCoreApp, type CoreApp } from "./harness"
import simple, {
  buildPluginConfigLayer,
  isPluginConfigAction,
  pluginConfigAct,
  pluginConfigCheck,
  pluginConfigChoices,
  pluginConfigObserve,
  pluginConfigReply,
  pluginConfigState,
  type PluginConfigAction,
  type PluginConfigServices,
  type PluginConfigSnap,
  type PluginConfigState,
} from "./plugin-config.simple.tear"

const DET_TKEYS = ["d-t0", "d-t1", "d-t2"] as const
type DetTKey = (typeof DET_TKEYS)[number]
const DET_THOOKS = ["d-th0", "d-th1"] as const
type DetTHook = (typeof DET_THOOKS)[number]
type DetPluginID = "d-p0" | "d-p1" | "d-p2"
interface PluginSpec {
  readonly id: DetPluginID
  readonly rev: string
  readonly fail?: boolean
}

const PRESETS: ReadonlyArray<ReadonlyArray<PluginSpec>> = [
  [
    { id: "d-p0", rev: "r1" },
    { id: "d-p1", rev: "r1" },
  ],
  [
    { id: "d-p0", rev: "r1" },
    { id: "d-p1", rev: "r1" },
    { id: "d-p2", rev: "r1" },
  ],
  [
    { id: "d-p0", rev: "r1" },
    { id: "d-p1", rev: "r2", fail: true },
    { id: "d-p2", rev: "r1" },
  ],
  [
    { id: "d-p0", rev: "r1" },
    { id: "d-p1", rev: "r2" },
  ],
  [{ id: "d-p0", rev: "r2", fail: true }],
  [],
]

type Action =
  | PluginConfigAction
  | { readonly op: "pcd:state"; readonly kind: "reg" | "del"; readonly key: DetTKey; readonly nested: boolean }
  | { readonly op: "pcd:stateOp"; readonly kind: "closeParent" | "batch" | "memo" | "groupFail" }
  | { readonly op: "pcd:toolHook"; readonly slot: DetTHook; readonly on: boolean; readonly fail: boolean }
  | { readonly op: "pcd:pluginActivate"; readonly preset: number }
  | { readonly op: "pcd:pluginFailTransform"; readonly id: DetPluginID }
  | { readonly op: "pcd:pluginHoldRead" }
  | { readonly op: "pcd:configUpdate"; readonly mcpApps: boolean | null; readonly envSecrets: boolean | null }
  | { readonly op: "pcd:flagMatrix"; readonly variant: 0 | 1 | 2 }

interface DetState extends PluginConfigState {
  detGen: number
  detSeq: number
  detTransforms: ReadonlyArray<{
    readonly key: DetTKey
    readonly tag: string
    readonly nested: boolean
    readonly seq: number
  }>
  detToolHooks: ReadonlyArray<{ readonly slot: DetTHook; readonly fail: boolean; readonly seq: number }>
  detPlugins: ReadonlyArray<{
    readonly id: DetPluginID
    readonly status: "active" | "failed"
    readonly hasEffects: boolean
  }>
  detPlugSeq: number
  detPlugMinEvents: number
  detCfgMcp: boolean | undefined
  detCfgEnv: boolean | undefined
  detCfgSeq: number
}

interface DetSnap extends PluginConfigSnap {
  readonly detEntries: string[]
  readonly detToolOk: boolean
  readonly detToolInvoked: string[]
  readonly detPluginShell: string[]
  readonly detPluginList: { readonly id: string; readonly status: "active" | "failed" }[]
  readonly detCommands: string[]
  readonly detPlugUpdated: number
}

interface DetRuntime {
  seq: number
  readonly state: State.Interface<{ entries: string[] }, { add: (item: string) => void }>
  readonly transforms: Map<DetTKey, { readonly scope: Scope.Closeable; readonly nested: boolean }>
  parentScope: Scope.Closeable | undefined
  readonly toolHooks: Map<DetTHook, Scope.Closeable>
  readonly failFlags: Map<DetPluginID, boolean>
  readonly startCounts: Map<string, number>
  lastLead: { readonly id: string; readonly rev: string } | undefined
  activating: number
  plugUpdated: number
  busReady: boolean
}

const detRuntimes = new WeakMap<PluginHooks.Interface, DetRuntime>()

function getDetRuntime(hooks: PluginHooks.Interface): DetRuntime {
  const existing = detRuntimes.get(hooks)
  if (existing) return existing
  const rt: DetRuntime = {
    seq: 0,
    state: State.create<{ entries: string[] }, { add: (item: string) => void }>({
      name: "pc-det-state",
      initial: () => ({ entries: [] }),
      editor: (v) => ({ add: (item) => v.entries.push(item) }),
    }),
    transforms: new Map(),
    parentScope: undefined,
    toolHooks: new Map(),
    failFlags: new Map(),
    startCounts: new Map(),
    lastLead: undefined,
    activating: 0,
    plugUpdated: 0,
    busReady: false,
  }
  detRuntimes.set(hooks, rt)
  return rt
}

const ensureBus = (bus: Bus.Interface, rt: DetRuntime) =>
  rt.busReady
    ? Effect.void
    : Effect.sync(() => {
        rt.busReady = true
      }).pipe(
        Effect.andThen(
          bus.listen((ev) =>
            Effect.sync(() => {
              if (ev.type === Plugin.Event.Updated.type) rt.plugUpdated += 1
            }),
          ),
        ),
      )

const makeToolEv = (invoked: string[]) => ({
  tool: "pcd-tool",
  codemode: false,
  sessionID: Session.ID.make("ses_pcd_0"),
  agent: Agent.ID.make("pcd-agent"),
  messageID: SessionMessage.ID.make("msg_pcd_0"),
  id: Tool.CallID.make("pcd-call"),
  input: { invoked },
})

const makeGen = (rt: DetRuntime, spec: PluginSpec): Plugin.Generation => ({
  id: spec.id,
  revision: spec.rev,
  effect: (ctx) =>
    Effect.gen(function* () {
      const k = `${spec.id}:${spec.rev}`
      rt.startCounts.set(k, (rt.startCounts.get(k) ?? 0) + 1)
      if (spec.fail) return yield* Effect.die(new Error(`setup-fail:${k}`))
      yield* ctx.command.transform((ed) => {
        ed.add({ name: `pcd-cmd-${spec.id}`, execute: () => Effect.void })
        if (rt.failFlags.get(spec.id)) throw new Error(`transform-fail:${spec.id}`)
      })
      yield* ctx.shell.hook("create.before", (ev) =>
        Effect.sync(() => {
          const tag = `pcd-plug-${spec.id}`
          ev.env.pcd_plug = ev.env.pcd_plug ? `${ev.env.pcd_plug},${tag}` : tag
        }),
      )
    }),
})

const snapshotPlugins = (
  list: ReadonlyArray<{ readonly id?: string; readonly state: { readonly status: string } }>,
  cmds: string[],
) =>
  list.map((p) => ({
    id: String(p.id) as DetPluginID,
    status: p.state.status === "active" ? ("active" as const) : ("failed" as const),
    hasEffects: cmds.includes(`pcd-cmd-${p.id}`),
  }))

function runStateOp(rt: DetRuntime, kind: "closeParent" | "batch" | "memo" | "groupFail", gen: number) {
  return Effect.gen(function* () {
    if (kind === "closeParent") {
      const parent = rt.parentScope
      if (!parent) return { op: "pcd:stateOp", gen, kind, ok: false }
      rt.parentScope = undefined
      for (const [k, entry] of rt.transforms) if (entry.nested) rt.transforms.delete(k)
      yield* Scope.close(parent, Exit.void)
      return { op: "pcd:stateOp", gen, kind, ok: true }
    }
    if (kind === "batch") {
      let notifies = 0
      const st = State.create<{ n: number }, { inc: () => void }>({
        name: "pcd-batch",
        initial: () => ({ n: 0 }),
        editor: (v) => ({
          inc: () => {
            v.n += 1
          },
        }),
        notify: () =>
          Effect.sync(() => {
            notifies += 1
          }),
      })
      const scope = yield* Scope.make()
      yield* State.batch(
        Effect.gen(function* () {
          yield* st.transform((ed) => ed.inc()).pipe(Effect.provideService(Scope.Scope, scope))
          yield* st.transform((ed) => ed.inc()).pipe(Effect.provideService(Scope.Scope, scope))
        }),
      )
      const batchNotifies = notifies
      const val = st.get().n
      yield* Scope.close(scope, Exit.void)
      return { op: "pcd:stateOp", gen, kind, ok: batchNotifies === 1 && val === 2, batchNotifies, val }
    }
    if (kind === "memo") {
      let rebuilds = 0
      const st = State.create<{ n: number }, { inc: () => void }>({
        name: "pcd-memo",
        initial: () => {
          rebuilds += 1
          return { n: 0 }
        },
        editor: (v) => ({
          inc: () => {
            v.n += 1
          },
        }),
      })
      st.get()
      const b0 = rebuilds
      st.get()
      st.get()
      const memoDelta = rebuilds - b0
      const rev0 = st.revision()
      st.invalidate()
      const rev1 = st.revision()
      const b1 = rebuilds
      st.get()
      return { op: "pcd:stateOp", gen, kind, ok: memoDelta === 0 && rev1 > rev0 && rebuilds - b1 === 1 }
    }
    let reported: string | undefined
    let boom = false
    const st = State.create<{ entries: string[] }, { add: (x: string) => void }>({
      name: "pcd-grp",
      initial: () => ({ entries: [] }),
      editor: (v) => ({ add: (x) => v.entries.push(x) }),
    })
    const scope = yield* Scope.make()
    yield* st
      .transform((ed) => {
        ed.add("ephemeral")
        if (boom) throw new Error("grp-boom")
      })
      .pipe(
        State.group((f) => {
          reported = f.state
        }),
        Effect.provideService(Scope.Scope, scope),
      )
    boom = true
    st.invalidate()
    const after = st.get().entries
    yield* Scope.close(scope, Exit.void)
    return { op: "pcd:stateOp", gen, kind, ok: reported === "pcd-grp" && !after.includes("ephemeral") }
  })
}

function runFlagMatrix(variant: 0 | 1 | 2) {
  const doc = (exp: ConstructorParameters<typeof ConfigExperimental.Info>[0]) =>
    new Document({ type: "document", info: new Info({ experimental: new ConfigExperimental.Info(exp) }) })
  if (variant === 0) {
    const r = Flag.resolve({
      entries: [doc({ mcp_apps: false })],
      channel: "latest",
      overrides: "all,-mcp_apps,env_secrets",
    })
    return {
      op: "pcd:flagMatrix",
      variant,
      ok:
        !r.mcp_apps.enabled &&
        r.mcp_apps.source === "env" &&
        r.full_codemode.enabled &&
        r.env_secrets.enabled &&
        !r.todo.enabled &&
        !r.opencode_api.enabled,
    }
  }
  if (variant === 1) {
    const p = Config.parseInline(`{ "experimental": { "all_flags": true, "mcp_apps": false } }`)
    if (Option.isNone(p)) return { op: "pcd:flagMatrix", variant, ok: false }
    const r = Flag.resolve({ entries: [p.value, doc({ subagent_depth: 2 })], channel: "latest", overrides: undefined })
    return { op: "pcd:flagMatrix", variant, ok: r.full_codemode.enabled && r.mcp_apps.enabled && !r.todo.enabled }
  }
  const r = Flag.resolve({
    entries: [doc({ all_flags: true }), doc({ all_flags: false })],
    channel: "dev",
    overrides: "-opencode_api",
  })
  return {
    op: "pcd:flagMatrix",
    variant,
    ok: !r.opencode_api.enabled && r.opencode_api.source === "env" && r.full_codemode.enabled,
  }
}

const detailedHost = host<CoreApp<PluginConfigServices>, Action, unknown, DetSnap>({
  open: (_ctx: HostCtx) => openCoreApp({ prefix: "plugin-config-det", buildLayer: buildPluginConfigLayer }),
  close: (app) => app.close(),
  act: async (app, action) => {
    if (isPluginConfigAction(action)) return pluginConfigAct(app, action)
    if (action.op === "pcd:flagMatrix") return runFlagMatrix(action.variant)
    if (action.op === "pcd:stateOp")
      return app.run(
        Effect.gen(function* () {
          return yield* runStateOp(getDetRuntime(yield* PluginHooks.Service), action.kind, app.generation)
        }),
      )
    if (action.op === "pcd:state") {
      const tag = app.nextId("dt")
      return app.run(
        Effect.gen(function* () {
          const rt = getDetRuntime(yield* PluginHooks.Service)
          if (action.kind === "del") {
            const entry = rt.transforms.get(action.key)
            if (!entry) return { op: action.op, gen: app.generation, kind: "del", key: action.key, ok: false }
            rt.transforms.delete(action.key)
            yield* Scope.close(entry.scope, Exit.void)
            return { op: action.op, gen: app.generation, kind: "del", key: action.key, ok: true }
          }
          if (rt.transforms.has(action.key))
            return { op: action.op, gen: app.generation, kind: "reg", key: action.key, ok: false }
          if (action.nested && !rt.parentScope) rt.parentScope = yield* Scope.make()
          const scope = action.nested && rt.parentScope ? yield* Scope.fork(rt.parentScope) : yield* Scope.make()
          const seq = ++rt.seq
          yield* rt.state
            .transform((ed) => ed.add(`${action.key}:${tag}`))
            .pipe(Effect.provideService(Scope.Scope, scope))
          rt.transforms.set(action.key, { scope, nested: action.nested })
          return {
            op: action.op,
            gen: app.generation,
            kind: "reg",
            key: action.key,
            tag,
            nested: action.nested,
            seq,
            ok: true,
          }
        }),
      )
    }
    if (action.op === "pcd:toolHook") {
      return app.run(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getDetRuntime(hooks)
          if (!action.on) {
            const scope = rt.toolHooks.get(action.slot)
            if (!scope) return { op: action.op, gen: app.generation, slot: action.slot, on: false, ok: false }
            rt.toolHooks.delete(action.slot)
            yield* Scope.close(scope, Exit.void)
            return { op: action.op, gen: app.generation, slot: action.slot, on: false, ok: true }
          }
          if (rt.toolHooks.has(action.slot))
            return { op: action.op, gen: app.generation, slot: action.slot, on: true, ok: false }
          const scope = yield* Scope.make()
          const seq = ++rt.seq
          yield* hooks
            .register("tool", "execute.before", (ev) => {
              ;(ev.input as { invoked: string[] }).invoked.push(action.slot)
              return action.fail ? Effect.fail(new Tool.Error({ message: `fail:${action.slot}` })) : Effect.void
            })
            .pipe(Effect.provideService(Scope.Scope, scope))
          rt.toolHooks.set(action.slot, scope)
          return { op: action.op, gen: app.generation, slot: action.slot, on: true, fail: action.fail, seq, ok: true }
        }),
      )
    }
    if (action.op === "pcd:pluginActivate") {
      const specs = PRESETS[action.preset % PRESETS.length]!
      return app.run(
        Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const hooks = yield* PluginHooks.Service
          const commands = yield* Command.Service
          const rt = getDetRuntime(hooks)
          yield* ensureBus(yield* Bus.Service, rt)
          const concurrent = rt.activating > 0
          rt.activating += 1
          try {
            for (const s of specs) rt.failFlags.delete(s.id)
            const first = specs[0]
            const fk = first ? `${first.id}:${first.rev}` : undefined
            const beforeStarts = fk ? (rt.startCounts.get(fk) ?? 0) : 0
            const curFirst = (yield* plugins.list())[0]
            const sameLead =
              !concurrent &&
              first !== undefined &&
              curFirst?.id === first.id &&
              curFirst.state.status === "active" &&
              rt.lastLead?.id === first.id &&
              rt.lastLead?.rev === first.rev
            yield* plugins.activate(specs.map((s) => makeGen(rt, s)))
            yield* plugins.awaitActivation
            const opSeq = ++rt.seq
            rt.lastLead = first ? { id: first.id, rev: first.rev } : undefined
            const afterStarts = fk ? (rt.startCounts.get(fk) ?? 0) : 0
            const cmds = (yield* commands.list()).map((c) => c.name).filter((n) => n.startsWith("pcd-cmd-"))
            return {
              op: action.op,
              gen: app.generation,
              opSeq,
              prefixRestarted: sameLead && afterStarts > beforeStarts,
              list: snapshotPlugins(yield* plugins.list(), cmds),
            }
          } finally {
            rt.activating -= 1
          }
        }),
      )
    }
    if (action.op === "pcd:pluginFailTransform") {
      return app.run(
        Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const commands = yield* Command.Service
          const rt = getDetRuntime(yield* PluginHooks.Service)
          yield* ensureBus(yield* Bus.Service, rt)
          if (!(yield* plugins.list()).some((p) => p.id === action.id && p.state.status === "active")) {
            return { op: action.op, gen: app.generation, id: action.id, triggered: false }
          }
          rt.failFlags.set(action.id, true)
          yield* commands.reload()
          yield* plugins.awaitActivation
          yield* Effect.yieldNow
          const cmds = (yield* commands.list()).map((c) => c.name).filter((n) => n.startsWith("pcd-cmd-"))
          return {
            op: action.op,
            gen: app.generation,
            id: action.id,
            triggered: true,
            opSeq: ++rt.seq,
            list: snapshotPlugins(yield* plugins.list(), cmds),
          }
        }),
      )
    }
    if (action.op === "pcd:pluginHoldRead") {
      return app.run(
        Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const hooks = yield* PluginHooks.Service
          const commands = yield* Command.Service
          const release = yield* plugins.hold()
          const ok = yield* Effect.gen(function* () {
            yield* plugins.list()
            yield* commands.list()
            yield* hooks.trigger("shell", "create.before", {
              command: "pcd-held",
              cwd: ".",
              timeout: 1000,
              shell: "sh",
              env: {},
            })
            return true
          }).pipe(Effect.ensuring(release))
          yield* plugins.awaitActivation
          return { op: action.op, gen: app.generation, ok }
        }),
      )
    }
    return app.run(
      Effect.gen(function* () {
        const config = yield* Config.Service
        const rt = getDetRuntime(yield* PluginHooks.Service)
        if (!config.update) return { op: action.op, gen: app.generation, skipped: true }
        const exit = yield* config
          .update({ experimental: { mcp_apps: action.mcpApps, env_secrets: action.envSecrets } })
          .pipe(Effect.exit)
        return {
          op: action.op,
          gen: app.generation,
          opSeq: ++rt.seq,
          mcpApps: action.mcpApps,
          envSecrets: action.envSecrets,
          ok: Exit.isSuccess(exit),
          error: Exit.isFailure(exit) ? String(exit.cause) : undefined,
        }
      }),
    )
  },
  observe: async (app) => {
    const base = await pluginConfigObserve(app)
    const extra = await app.run(
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        const plugins = yield* Plugin.Service
        const commands = yield* Command.Service
        const rt = getDetRuntime(hooks)
        yield* ensureBus(yield* Bus.Service, rt)
        const sh = yield* hooks.trigger("shell", "create.before", {
          command: "pcd-obs",
          cwd: ".",
          timeout: 1000,
          shell: "sh",
          env: {},
        })
        const invoked: string[] = []
        const toolExit = yield* hooks.trigger("tool", "execute.before", makeToolEv(invoked)).pipe(Effect.exit)
        const detPluginList = (yield* plugins.list()).map((p) => ({
          id: String(p.id),
          status: p.state.status === "active" ? ("active" as const) : ("failed" as const),
        }))
        const detCommands = (yield* commands.list())
          .map((c) => c.name)
          .filter((n) => n.startsWith("pcd-cmd-"))
          .sort()
        const detPluginShell = sh.env.pcd_plug
          ? sh.env.pcd_plug
              .split(",")
              .filter((x) => x.startsWith("pcd-plug-"))
              .sort()
          : []
        return {
          detEntries: [...rt.state.get().entries],
          detToolOk: Exit.isSuccess(toolExit),
          detToolInvoked: invoked,
          detPluginShell,
          detPluginList,
          detCommands,
          detPlugUpdated: rt.plugUpdated,
        }
      }),
    )
    return { ...base, ...extra }
  },
})

export default test({
  ...simple,
  id: "plugin-config-detailed",
  maxSteps: 28,
  concurrency: 2,
  hosts: { app: detailedHost },
  state: (): DetState => ({
    ...pluginConfigState(),
    detGen: 1,
    detSeq: 0,
    detTransforms: [],
    detToolHooks: [],
    detPlugins: [],
    detPlugSeq: 0,
    detPlugMinEvents: 0,
    detCfgMcp: undefined,
    detCfgEnv: undefined,
    detCfgSeq: 0,
  }),
  choices: (w): Choice<Action>[] => {
    const out: Choice<Action>[] = [...pluginConfigChoices(w.state, w.snapshots.app, w.step)]
    for (const key of DET_TKEYS) {
      const active = w.state.detTransforms.some((t) => t.key === key)
      out.push(choice({ op: "pcd:state", kind: active ? "del" : "reg", key, nested: key !== "d-t0" }, 2))
    }
    if (w.state.detTransforms.some((t) => t.nested)) out.push(choice({ op: "pcd:stateOp", kind: "closeParent" }, 2))
    out.push(
      choice({ op: "pcd:stateOp", kind: "batch" }, 1),
      choice({ op: "pcd:stateOp", kind: "memo" }, 1),
      choice({ op: "pcd:stateOp", kind: "groupFail" }, 1),
    )
    for (const slot of DET_THOOKS) {
      const active = w.state.detToolHooks.some((h) => h.slot === slot)
      out.push(choice({ op: "pcd:toolHook", slot, on: !active, fail: slot === "d-th0" && w.state.detSeq % 2 === 0 }, 2))
    }
    out.push(choice({ op: "pcd:pluginActivate", preset: w.state.detSeq % PRESETS.length }, 3))
    for (const p of w.state.detPlugins)
      if (p.status === "active") out.push(choice({ op: "pcd:pluginFailTransform", id: p.id }, 2))
    const cf = w.state.detSeq % 3
    out.push(
      choice({ op: "pcd:pluginHoldRead" }, 2),
      choice(
        cf === 0
          ? { op: "pcd:configUpdate", mcpApps: true, envSecrets: true }
          : cf === 1
            ? { op: "pcd:configUpdate", mcpApps: false, envSecrets: null }
            : { op: "pcd:configUpdate", mcpApps: null, envSecrets: false },
        2,
      ),
      choice({ op: "pcd:flagMatrix", variant: (w.state.detSeq % 3) as 0 | 1 | 2 }, 1),
    )
    return out
  },
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, sent, raw) => {
    const r = raw as Record<string, unknown>
    w.state.detSeq += 1
    const gen = typeof r.gen === "number" ? r.gen : w.state.detGen
    if (gen > w.state.detGen) {
      w.state.detGen = gen
      w.state.detTransforms = []
      w.state.detToolHooks = []
      w.state.detPlugins = []
      w.state.detPlugSeq = 0
      w.state.detPlugMinEvents = 0
    }
    if (isPluginConfigAction(sent.action)) {
      pluginConfigReply(w.state, raw)
      return
    }
    if (r.op === "pcd:flagMatrix") {
      assert(r.ok === true, "pcd.flag-matrix", JSON.stringify(r))
      return
    }
    if (r.op === "pcd:configUpdate" && !r.skipped) {
      assert(r.ok === true, "pcd.config-update-ok", JSON.stringify(r))
      if ((r.opSeq as number) >= w.state.detCfgSeq) {
        w.state.detCfgSeq = r.opSeq as number
        w.state.detCfgMcp = r.mcpApps === null ? undefined : (r.mcpApps as boolean)
        w.state.detCfgEnv = r.envSecrets === null ? undefined : (r.envSecrets as boolean)
      }
      return
    }
    if (gen < w.state.detGen) return
    if (r.op === "pcd:state" && r.ok === true) {
      const key = r.key as DetTKey
      const rest = w.state.detTransforms.filter((t) => t.key !== key)
      w.state.detTransforms =
        r.kind === "reg"
          ? [...rest, { key, tag: String(r.tag), nested: Boolean(r.nested), seq: Number(r.seq) }].sort(
              (a, b) => a.seq - b.seq,
            )
          : rest
      return
    }
    if (r.op === "pcd:stateOp") {
      if (r.kind === "closeParent") {
        if (r.ok === true) w.state.detTransforms = w.state.detTransforms.filter((t) => !t.nested)
        return
      }
      assert(r.ok === true, `pcd.state-${String(r.kind)}`, JSON.stringify(r))
      return
    }
    if (r.op === "pcd:toolHook" && r.ok === true) {
      const slot = r.slot as DetTHook
      const rest = w.state.detToolHooks.filter((h) => h.slot !== slot)
      w.state.detToolHooks =
        r.on === true
          ? [...rest, { slot, fail: Boolean(r.fail), seq: Number(r.seq) }].sort((a, b) => a.seq - b.seq)
          : rest
      return
    }
    if (r.op === "pcd:pluginActivate") {
      assert(r.prefixRestarted === false, "pcd.plugin-prefix-not-restarted", JSON.stringify(r))
      if ((r.opSeq as number) >= w.state.detPlugSeq) {
        const next = r.list as DetState["detPlugins"]
        const changed =
          JSON.stringify(w.state.detPlugins.map((p) => [p.id, p.status])) !==
          JSON.stringify(next.map((p) => [p.id, p.status]))
        w.state.detPlugSeq = r.opSeq as number
        w.state.detPlugins = next
        if (changed) w.state.detPlugMinEvents += 1
      }
      return
    }
    if (r.op === "pcd:pluginFailTransform" && r.triggered === true && (r.opSeq as number) >= w.state.detPlugSeq) {
      const next = r.list as DetState["detPlugins"]
      const target = next.find((p) => p.id === r.id)
      assert(
        target?.status === "failed" && !target.hasEffects,
        "pcd.plugin-transform-fail-disables",
        JSON.stringify({ id: r.id, target }),
      )
      w.state.detPlugSeq = r.opSeq as number
      w.state.detPlugins = next
      w.state.detPlugMinEvents += 1
      return
    }
    if (r.op === "pcd:pluginHoldRead") assert(r.ok === true, "pcd.plugin-hold-non-blocking", JSON.stringify(r))
  },
  check: (w) => {
    pluginConfigCheck(w.state, w.snapshots.app)
    const s = w.snapshots.app
    const expEntries = w.state.detTransforms.map((t) => `${t.key}:${t.tag}`)
    assert(
      JSON.stringify(s.detEntries) === JSON.stringify(expEntries),
      "pcd.state-replay",
      JSON.stringify({ got: s.detEntries, exp: expEntries }),
    )
    const expInvoked: string[] = []
    let expToolOk = true
    for (const h of w.state.detToolHooks) {
      expInvoked.push(h.slot)
      if (h.fail) {
        expToolOk = false
        break
      }
    }
    assert(s.detToolOk === expToolOk, "pcd.tool-hook-ok", JSON.stringify({ got: s.detToolOk, exp: expToolOk }))
    assert(
      JSON.stringify(s.detToolInvoked) === JSON.stringify(expInvoked),
      "pcd.tool-hook-order",
      JSON.stringify({ got: s.detToolInvoked, exp: expInvoked }),
    )
    const expPlugs = w.state.detPlugins.map((p) => ({ id: p.id, status: p.status }))
    assert(
      JSON.stringify(s.detPluginList) === JSON.stringify(expPlugs),
      "pcd.plugin-inventory",
      JSON.stringify({ got: s.detPluginList, exp: expPlugs }),
    )
    const expCmds = w.state.detPlugins
      .filter((p) => p.hasEffects)
      .map((p) => `pcd-cmd-${p.id}`)
      .sort()
    assert(
      JSON.stringify(s.detCommands) === JSON.stringify(expCmds),
      "pcd.plugin-commands",
      JSON.stringify({ got: s.detCommands, exp: expCmds }),
    )
    const expPlugShell = w.state.detPlugins
      .filter((p) => p.hasEffects)
      .map((p) => `pcd-plug-${p.id}`)
      .sort()
    assert(
      JSON.stringify(s.detPluginShell) === JSON.stringify(expPlugShell),
      "pcd.plugin-shell-hooks",
      JSON.stringify({ got: s.detPluginShell, exp: expPlugShell }),
    )
    assert(
      s.detPlugUpdated >= w.state.detPlugMinEvents,
      "pcd.plugin-updated-events",
      `${s.detPlugUpdated} < ${w.state.detPlugMinEvents}`,
    )
    assert(
      s.pcFlags.mcp_apps === (w.state.detCfgMcp === true),
      "pcd.config-mcp-durable",
      JSON.stringify({ got: s.pcFlags.mcp_apps, exp: w.state.detCfgMcp === true }),
    )
    assert(
      s.pcFlags.env_secrets === (w.state.detCfgEnv === true),
      "pcd.config-env-durable",
      JSON.stringify({ got: s.pcFlags.env_secrets, exp: w.state.detCfgEnv === true }),
    )
  },
})
