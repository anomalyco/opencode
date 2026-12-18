import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { App } from "@opencode/core/app"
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
import type { ModelSlice } from "../compose"
import { eventBusSimpleSlice } from "../event-bus/simple"
import type { PluginConfigApp } from "./app"

export const DETAIL_STATE_IDS = ["s0", "s1"] as const
export type DetailStateID = (typeof DETAIL_STATE_IDS)[number]

export const DETAIL_TRANSFORM_KEYS = ["pc-t0", "pc-t1", "pc-t2"] as const
export type DetailTransformKey = (typeof DETAIL_TRANSFORM_KEYS)[number]

export const DETAIL_SHELL_HOOKS = ["pc-sh0", "pc-sh1"] as const
export type DetailShellHook = (typeof DETAIL_SHELL_HOOKS)[number]

export const DETAIL_TOOL_HOOKS = ["pc-th0", "pc-th1"] as const
export type DetailToolHook = (typeof DETAIL_TOOL_HOOKS)[number]

export const DETAIL_PLUGINS = ["pc-p0", "pc-p1", "pc-p2"] as const
export type DetailPluginID = (typeof DETAIL_PLUGINS)[number]

export type PluginMode = "ok" | "setup-fail"

export type PluginConfigDetailedAction =
  | {
      readonly op: "stateRegister"
      readonly stateID: DetailStateID
      readonly key: DetailTransformKey
      readonly tag: string
      readonly nested: boolean
    }
  | { readonly op: "stateDispose"; readonly stateID: DetailStateID; readonly key: DetailTransformKey }
  | { readonly op: "stateCloseParent"; readonly stateID: DetailStateID }
  | { readonly op: "stateBatchRegister"; readonly stateID: DetailStateID; readonly tag: string }
  | { readonly op: "stateCheckMemoAndInvalidate"; readonly stateID: DetailStateID }
  | { readonly op: "stateGroupFailureTest"; readonly stateID: DetailStateID }
  | { readonly op: "hookRegisterShell"; readonly slot: DetailShellHook }
  | { readonly op: "hookDisposeShell"; readonly slot: DetailShellHook }
  | { readonly op: "hookRegisterTool"; readonly slot: DetailToolHook; readonly shouldFail: boolean }
  | { readonly op: "hookDisposeTool"; readonly slot: DetailToolHook }
  | { readonly op: "hookTriggerAll" }
  | {
      readonly op: "pluginActivate"
      readonly specs: ReadonlyArray<{
        readonly id: DetailPluginID
        readonly rev: string
        readonly mode: PluginMode
      }>
    }
  | { readonly op: "pluginTriggerTransformFailure"; readonly id: DetailPluginID }
  | { readonly op: "pluginHoldAndReadNonBlocking" }
  | {
      readonly op: "configUpdate"
      readonly mcpApps: boolean | null
      readonly envSecrets: boolean | null
    }
  | { readonly op: "flagResolveMatrix"; readonly variant: 0 | 1 | 2 }

interface TransformTrack {
  readonly key: DetailTransformKey
  readonly tag: string
  readonly nested: boolean
  readonly seq: number
}

interface ShellHookTrack {
  readonly slot: DetailShellHook
  readonly seq: number
}

interface ToolHookTrack {
  readonly slot: DetailToolHook
  readonly shouldFail: boolean
  readonly seq: number
}

interface PluginSlotState {
  readonly id: DetailPluginID
  readonly rev: string
  readonly status: "active" | "failed"
  readonly hasActiveEffects: boolean
}

export interface PluginConfigDetailedState {
  nextTagNum: number
  stateTransforms: Record<DetailStateID, TransformTrack[]>
  shellHooks: ShellHookTrack[]
  toolHooks: ToolHookTrack[]
  plugins: PluginSlotState[]
  pluginOpSeq: number
  configMcpApps: boolean | undefined
  configEnvSecrets: boolean | undefined
  configOpSeq: number
  pluginUpdatedMinEvents: number
}

export interface PluginConfigDetailedSnap {
  readonly stateEntries: Record<DetailStateID, string[]>
  readonly shellProbeOrder: string[]
  readonly toolProbe: {
    readonly ok: boolean
    readonly invoked: string[]
    readonly errorMessage?: string
  }
  readonly pluginList: ReadonlyArray<{ readonly id: string; readonly status: "active" | "failed" }>
  readonly commandNames: string[]
  readonly pluginUpdatedCount: number
  readonly flagObserved: { readonly mcp_apps: boolean; readonly env_secrets: boolean }
  readonly flagExpected: { readonly mcp_apps: boolean; readonly env_secrets: boolean }
}

interface ManagedState {
  readonly state: State.Interface<{ entries: string[] }, { add: (item: string) => void }>
  readonly transforms: Map<DetailTransformKey, { readonly scope: Scope.Closeable; readonly nested: boolean }>
  parentScope: Scope.Closeable | undefined
  rebuilds: number
  notifies: number
}

interface DetailedRuntime {
  seq: number
  readonly states: Record<DetailStateID, ManagedState>
  readonly shellHooks: Map<DetailShellHook, Scope.Closeable>
  readonly toolHooks: Map<DetailToolHook, { readonly scope: Scope.Closeable; readonly shouldFail: boolean }>
  readonly pluginFailFlags: Map<DetailPluginID, boolean>
  readonly pluginStartCounts: Map<string, number>
  lastLeadingPlugin: { readonly id: string; readonly rev: string } | undefined
  pluginUpdatedCount: number
  busListenerInstalled: boolean
}

const runtimes = new WeakMap<PluginHooks.Interface, DetailedRuntime>()

function makeManagedState(name: string): ManagedState {
  const managed: ManagedState = {
    state: undefined as unknown as State.Interface<{ entries: string[] }, { add: (item: string) => void }>,
    transforms: new Map(),
    parentScope: undefined,
    rebuilds: 0,
    notifies: 0,
  }
  const state = State.create<{ entries: string[] }, { add: (item: string) => void }>({
    name,
    initial: () => {
      managed.rebuilds += 1
      return { entries: [] }
    },
    editor: (value) => ({
      add: (item: string) => {
        value.entries.push(item)
      },
    }),
    notify: () =>
      Effect.sync(() => {
        managed.notifies += 1
      }),
  })
  return {
    ...managed,
    state,
    get rebuilds() {
      return managed.rebuilds
    },
    set rebuilds(v: number) {
      managed.rebuilds = v
    },
    get notifies() {
      return managed.notifies
    },
    set notifies(v: number) {
      managed.notifies = v
    },
  }
}

function getRuntime(hooks: PluginHooks.Interface): DetailedRuntime {
  const existing = runtimes.get(hooks)
  if (existing) return existing
  const rt: DetailedRuntime = {
    seq: 0,
    states: {
      s0: makeManagedState("pc-detail-s0"),
      s1: makeManagedState("pc-detail-s1"),
    },
    shellHooks: new Map(),
    toolHooks: new Map(),
    pluginFailFlags: new Map(),
    pluginStartCounts: new Map(),
    lastLeadingPlugin: undefined,
    pluginUpdatedCount: 0,
    busListenerInstalled: false,
  }
  runtimes.set(hooks, rt)
  return rt
}

const ensureBusListener = (bus: Bus.Interface, rt: DetailedRuntime) =>
  Effect.gen(function* () {
    if (rt.busListenerInstalled) return
    rt.busListenerInstalled = true
    yield* bus.listen((event) =>
      Effect.sync(() => {
        if (event.type === Plugin.Event.Updated.type) {
          rt.pluginUpdatedCount += 1
        }
      }),
    )
  })

function parseTags(raw: string | undefined): string[] {
  if (!raw) return []
  return raw.split(",").filter((item) => item.startsWith("pc-"))
}

function makeToolEvent(invoked: string[]) {
  return {
    tool: "pc-tool",
    codemode: false,
    sessionID: Session.ID.make("ses_pc_0"),
    agent: Agent.ID.make("pc-agent-0"),
    messageID: SessionMessage.ID.make("msg_pc_0"),
    id: Tool.CallID.make("pc-call-0"),
    input: { invoked },
  }
}

function makePluginGeneration(
  rt: DetailedRuntime,
  spec: { readonly id: DetailPluginID; readonly rev: string; readonly mode: PluginMode },
): Plugin.Generation {
  return {
    id: spec.id,
    revision: spec.rev,
    effect: (ctx) =>
      Effect.gen(function* () {
        const key = `${spec.id}:${spec.rev}`
        rt.pluginStartCounts.set(key, (rt.pluginStartCounts.get(key) ?? 0) + 1)
        if (spec.mode === "setup-fail") {
          return yield* Effect.die(new Error(`setup failed for ${key}`))
        }
        yield* ctx.command.transform((editor) => {
          editor.add({ name: `pc-cmd-${spec.id}`, execute: () => Effect.void })
          if (rt.pluginFailFlags.get(spec.id)) {
            throw new Error(`transform failed for ${spec.id}`)
          }
        })
        yield* ctx.shell.hook("create.before", (event) =>
          Effect.sync(() => {
            const tag = `pc-plug-${spec.id}`
            const prev = event.env.pc_d_order
            event.env.pc_d_order = prev ? `${prev},${tag}` : tag
          }),
        )
      }),
  }
}

const PLUGIN_PRESETS: ReadonlyArray<
  ReadonlyArray<{ readonly id: DetailPluginID; readonly rev: string; readonly mode: PluginMode }>
> = [
  [
    { id: "pc-p0", rev: "r1", mode: "ok" },
    { id: "pc-p1", rev: "r1", mode: "ok" },
  ],
  [
    { id: "pc-p0", rev: "r1", mode: "ok" },
    { id: "pc-p1", rev: "r1", mode: "ok" },
    { id: "pc-p2", rev: "r1", mode: "ok" },
  ],
  [
    { id: "pc-p0", rev: "r1", mode: "ok" },
    { id: "pc-p1", rev: "r2", mode: "setup-fail" },
    { id: "pc-p2", rev: "r1", mode: "ok" },
  ],
  [
    { id: "pc-p0", rev: "r1", mode: "ok" },
    { id: "pc-p1", rev: "r2", mode: "ok" },
  ],
  [{ id: "pc-p0", rev: "r2", mode: "setup-fail" }],
  [],
]

type DetailedReply =
  | {
      readonly op: "stateRegister"
      readonly stateID: DetailStateID
      readonly key: DetailTransformKey
      readonly tag: string
      readonly nested: boolean
      readonly registered: boolean
      readonly seq: number
    }
  | {
      readonly op: "stateDispose"
      readonly stateID: DetailStateID
      readonly key: DetailTransformKey
      readonly disposed: boolean
    }
  | { readonly op: "stateCloseParent"; readonly stateID: DetailStateID; readonly closed: boolean }
  | {
      readonly op: "stateBatchRegister"
      readonly stateID: DetailStateID
      readonly tag: string
      readonly added: ReadonlyArray<{ readonly key: DetailTransformKey; readonly seq: number }>
      readonly notifyDelta: number
    }
  | {
      readonly op: "stateCheckMemoAndInvalidate"
      readonly stateID: DetailStateID
      readonly memoRebuildsDelta: number
      readonly revBefore: number
      readonly revAfter: number
      readonly postInvalidateRebuildsDelta: number
    }
  | {
      readonly op: "stateGroupFailureTest"
      readonly stateID: DetailStateID
      readonly reportedFailureState: string | undefined
      readonly groupRemovedFromEntries: boolean
    }
  | {
      readonly op: "hookRegisterShell"
      readonly slot: DetailShellHook
      readonly registered: boolean
      readonly seq: number
    }
  | { readonly op: "hookDisposeShell"; readonly slot: DetailShellHook; readonly disposed: boolean }
  | {
      readonly op: "hookRegisterTool"
      readonly slot: DetailToolHook
      readonly shouldFail: boolean
      readonly registered: boolean
      readonly seq: number
    }
  | { readonly op: "hookDisposeTool"; readonly slot: DetailToolHook; readonly disposed: boolean }
  | {
      readonly op: "hookTriggerAll"
      readonly shellOrder: string[]
      readonly toolOk: boolean
      readonly toolInvoked: string[]
    }
  | {
      readonly op: "pluginActivate"
      readonly opSeq: number
      readonly list: ReadonlyArray<{
        readonly id: DetailPluginID
        readonly rev: string
        readonly status: "active" | "failed"
      }>
      readonly activeCommands: string[]
      readonly prefixRestarted: boolean
    }
  | {
      readonly op: "pluginTriggerTransformFailure"
      readonly opSeq: number
      readonly id: DetailPluginID
      readonly triggered: boolean
      readonly list: ReadonlyArray<{ readonly id: DetailPluginID; readonly status: "active" | "failed" }>
      readonly activeCommands: string[]
    }
  | {
      readonly op: "pluginHoldAndReadNonBlocking"
      readonly readCompletedWhileHeld: boolean
      readonly pluginCount: number
      readonly commandCount: number
    }
  | {
      readonly op: "configUpdate"
      readonly opSeq: number
      readonly mcpApps: boolean | null
      readonly envSecrets: boolean | null
      readonly ok: boolean
      readonly error?: string
      readonly observedMcpApps: boolean
      readonly observedEnvSecrets: boolean
    }
  | {
      readonly op: "flagResolveMatrix"
      readonly variant: 0 | 1 | 2
      readonly passed: boolean
      readonly detail?: string
    }

export const pluginConfigDetailedSlice: ModelSlice<
  PluginConfigApp,
  PluginConfigDetailedAction,
  PluginConfigDetailedState,
  PluginConfigDetailedSnap,
  "detailed"
> = {
  name: "plugin-config",
  tier: "detailed",
  deps: [eventBusSimpleSlice],
  state: () => ({
    nextTagNum: 1,
    stateTransforms: { s0: [], s1: [] },
    shellHooks: [],
    toolHooks: [],
    plugins: [],
    pluginOpSeq: 0,
    configMcpApps: undefined,
    configEnvSecrets: undefined,
    configOpSeq: 0,
    pluginUpdatedMinEvents: 0,
  }),
  choices: ({ state }) => {
    const out: Choice<PluginConfigDetailedAction>[] = []
    const tag = `d${state.nextTagNum}`

    for (const stateID of DETAIL_STATE_IDS) {
      const list = state.stateTransforms[stateID]
      for (const key of DETAIL_TRANSFORM_KEYS) {
        const active = list.some((item) => item.key === key)
        if (active) {
          out.push(choice({ op: "stateDispose", stateID, key }, 2))
        }
        if (!active) {
          out.push(choice({ op: "stateRegister", stateID, key, tag, nested: key === "pc-t1" || key === "pc-t2" }, 2))
        }
      }
      if (list.some((item) => item.nested)) {
        out.push(choice({ op: "stateCloseParent", stateID }, 2))
      }
      if (list.length === 0) {
        out.push(choice({ op: "stateBatchRegister", stateID, tag }, 2))
      }
    }

    out.push(choice({ op: "stateCheckMemoAndInvalidate", stateID: "s0" }, 2))
    out.push(choice({ op: "stateGroupFailureTest", stateID: "s1" }, 2))

    for (const slot of DETAIL_SHELL_HOOKS) {
      const active = state.shellHooks.some((item) => item.slot === slot)
      if (active) {
        out.push(choice({ op: "hookDisposeShell", slot }, 2))
      }
      if (!active) {
        out.push(choice({ op: "hookRegisterShell", slot }, 2))
      }
    }

    for (const slot of DETAIL_TOOL_HOOKS) {
      const active = state.toolHooks.some((item) => item.slot === slot)
      if (active) {
        out.push(choice({ op: "hookDisposeTool", slot }, 2))
      }
      if (!active) {
        out.push(
          choice({ op: "hookRegisterTool", slot, shouldFail: slot === "pc-th0" && state.nextTagNum % 2 === 0 }, 2),
        )
      }
    }
    out.push(choice({ op: "hookTriggerAll" }, 3))

    const preset = PLUGIN_PRESETS[state.nextTagNum % PLUGIN_PRESETS.length]!
    out.push(choice({ op: "pluginActivate", specs: preset }, 3))
    for (const p of state.plugins) {
      if (p.status === "active") {
        out.push(choice({ op: "pluginTriggerTransformFailure", id: p.id }, 2))
      }
    }
    out.push(choice({ op: "pluginHoldAndReadNonBlocking" }, 2))

    const configFlip = state.nextTagNum % 3
    if (configFlip === 0) {
      out.push(choice({ op: "configUpdate", mcpApps: true, envSecrets: true }, 2))
    }
    if (configFlip === 1) {
      out.push(choice({ op: "configUpdate", mcpApps: false, envSecrets: null }, 2))
    }
    if (configFlip === 2) {
      out.push(choice({ op: "configUpdate", mcpApps: null, envSecrets: false }, 2))
    }

    const variant = (state.nextTagNum % 3) as 0 | 1 | 2
    out.push(choice({ op: "flagResolveMatrix", variant }, 2))

    return out
  },
  act: async (app, action): Promise<DetailedReply> => {
    if (action.op === "stateRegister") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          const managed = rt.states[action.stateID]
          if (managed.transforms.has(action.key)) {
            return { ...action, registered: false, seq: 0 }
          }
          if (action.nested && !managed.parentScope) {
            managed.parentScope = yield* Scope.make()
          }
          const scope =
            action.nested && managed.parentScope ? yield* Scope.fork(managed.parentScope) : yield* Scope.make()
          const item = `${action.key}:${action.tag}`
          const seq = ++rt.seq
          yield* managed.state
            .transform((editor) => {
              editor.add(item)
            })
            .pipe(Effect.provideService(Scope.Scope, scope))
          managed.transforms.set(action.key, { scope, nested: action.nested })
          return { ...action, registered: true, seq }
        }),
      )
    }

    if (action.op === "stateDispose") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          const managed = rt.states[action.stateID]
          const entry = managed.transforms.get(action.key)
          if (!entry) return { ...action, disposed: false }
          managed.transforms.delete(action.key)
          yield* Scope.close(entry.scope, Exit.void)
          return { ...action, disposed: true }
        }),
      )
    }

    if (action.op === "stateCloseParent") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          const managed = rt.states[action.stateID]
          const parent = managed.parentScope
          if (!parent) return { ...action, closed: false }
          managed.parentScope = undefined
          for (const [k, entry] of managed.transforms) {
            if (entry.nested) managed.transforms.delete(k)
          }
          yield* Scope.close(parent, Exit.void)
          return { ...action, closed: true }
        }),
      )
    }

    if (action.op === "stateBatchRegister") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          const managed = rt.states[action.stateID]
          const beforeNotifies = managed.notifies
          const added: Array<{ readonly key: DetailTransformKey; readonly seq: number }> = []
          yield* State.batch(
            Effect.gen(function* () {
              for (const key of ["pc-t0", "pc-t1"] as const) {
                if (managed.transforms.has(key)) continue
                const scope = yield* Scope.make()
                const seq = ++rt.seq
                const item = `${key}:${action.tag}`
                yield* managed.state
                  .transform((editor) => {
                    editor.add(item)
                  })
                  .pipe(Effect.provideService(Scope.Scope, scope))
                managed.transforms.set(key, { scope, nested: false })
                added.push({ key, seq })
              }
            }),
          )
          return {
            op: "stateBatchRegister" as const,
            stateID: action.stateID,
            tag: action.tag,
            added,
            notifyDelta: managed.notifies - beforeNotifies,
          }
        }),
      )
    }

    if (action.op === "stateCheckMemoAndInvalidate") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          const managed = rt.states[action.stateID]
          managed.state.get()
          const rebuildsBeforeMemo = managed.rebuilds
          managed.state.get()
          managed.state.get()
          const memoRebuildsDelta = managed.rebuilds - rebuildsBeforeMemo
          const revBefore = managed.state.revision()
          managed.state.invalidate()
          const revAfter = managed.state.revision()
          const rebuildsBeforePost = managed.rebuilds
          managed.state.get()
          const postInvalidateRebuildsDelta = managed.rebuilds - rebuildsBeforePost
          return {
            op: "stateCheckMemoAndInvalidate" as const,
            stateID: action.stateID,
            memoRebuildsDelta,
            revBefore,
            revAfter,
            postInvalidateRebuildsDelta,
          }
        }),
      )
    }

    if (action.op === "stateGroupFailureTest") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          const managed = rt.states[action.stateID]
          let reportedState: string | undefined
          let shouldThrow = false
          const scope = yield* Scope.make()
          const grouped = State.group((failure) => {
            reportedState = failure.state
          })
          yield* managed.state
            .transform((editor) => {
              editor.add("pc-grouped-ephemeral")
              if (shouldThrow) throw new Error("pc-grouped-boom")
            })
            .pipe(grouped, Effect.provideService(Scope.Scope, scope))
          shouldThrow = true
          managed.state.invalidate()
          const after = managed.state.get()
          yield* Scope.close(scope, Exit.void)
          return {
            op: "stateGroupFailureTest" as const,
            stateID: action.stateID,
            reportedFailureState: reportedState,
            groupRemovedFromEntries: !after.entries.includes("pc-grouped-ephemeral"),
          }
        }),
      )
    }

    if (action.op === "hookRegisterShell") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          if (rt.shellHooks.has(action.slot)) return { ...action, registered: false, seq: 0 }
          const scope = yield* Scope.make()
          const seq = ++rt.seq
          yield* hooks
            .register("shell", "create.before", (event) =>
              Effect.sync(() => {
                const prev = event.env.pc_d_order
                event.env.pc_d_order = prev ? `${prev},${action.slot}` : action.slot
              }),
            )
            .pipe(Effect.provideService(Scope.Scope, scope))
          rt.shellHooks.set(action.slot, scope)
          return { ...action, registered: true, seq }
        }),
      )
    }

    if (action.op === "hookDisposeShell") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          const scope = rt.shellHooks.get(action.slot)
          if (!scope) return { ...action, disposed: false }
          rt.shellHooks.delete(action.slot)
          yield* Scope.close(scope, Exit.void)
          return { ...action, disposed: true }
        }),
      )
    }

    if (action.op === "hookRegisterTool") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          if (rt.toolHooks.has(action.slot)) return { ...action, registered: false, seq: 0 }
          const scope = yield* Scope.make()
          const seq = ++rt.seq
          yield* hooks
            .register("tool", "execute.before", (event) => {
              const payload = event.input as { invoked: string[] }
              payload.invoked.push(action.slot)
              if (action.shouldFail) {
                return Effect.fail(new Tool.Error({ message: `hook-fail:${action.slot}` }))
              }
              return Effect.void
            })
            .pipe(Effect.provideService(Scope.Scope, scope))
          rt.toolHooks.set(action.slot, { scope, shouldFail: action.shouldFail })
          return { ...action, registered: true, seq }
        }),
      )
    }

    if (action.op === "hookDisposeTool") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          const entry = rt.toolHooks.get(action.slot)
          if (!entry) return { ...action, disposed: false }
          rt.toolHooks.delete(action.slot)
          yield* Scope.close(entry.scope, Exit.void)
          return { ...action, disposed: true }
        }),
      )
    }

    if (action.op === "hookTriggerAll") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const shellEvent = yield* hooks.trigger("shell", "create.before", {
            command: "pc-d-trigger",
            cwd: ".",
            timeout: 1000,
            shell: "sh",
            env: {},
          })
          const invoked: string[] = []
          const toolExit = yield* hooks.trigger("tool", "execute.before", makeToolEvent(invoked)).pipe(Effect.exit)
          return {
            op: "hookTriggerAll" as const,
            shellOrder: parseTags(shellEvent.env.pc_d_order),
            toolOk: Exit.isSuccess(toolExit),
            toolInvoked: invoked,
          }
        }),
      )
    }

    if (action.op === "pluginActivate") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const hooks = yield* PluginHooks.Service
          const commands = yield* Command.Service
          const bus = yield* Bus.Service
          const rt = getRuntime(hooks)
          yield* ensureBusListener(bus, rt)

          // Clear runtime transform fail flags for plugins whose revision is changing or re-activating
          for (const spec of action.specs) {
            rt.pluginFailFlags.delete(spec.id)
          }

          const firstSpec = action.specs[0]
          const firstKey = firstSpec ? `${firstSpec.id}:${firstSpec.rev}` : undefined
          const beforeFirstStarts = firstKey ? (rt.pluginStartCounts.get(firstKey) ?? 0) : 0
          const existingFirst = (yield* plugins.list())[0]
          const sameLeading =
            firstSpec !== undefined &&
            existingFirst !== undefined &&
            existingFirst.id === firstSpec.id &&
            existingFirst.state.status === "active" &&
            rt.lastLeadingPlugin?.id === firstSpec.id &&
            rt.lastLeadingPlugin?.rev === firstSpec.rev

          const gens = action.specs.map((spec) => makePluginGeneration(rt, spec))
          yield* plugins.activate(gens)
          yield* plugins.awaitActivation
          const opSeq = ++rt.seq
          rt.lastLeadingPlugin = firstSpec ? { id: firstSpec.id, rev: firstSpec.rev } : undefined

          const afterFirstStarts = firstKey ? (rt.pluginStartCounts.get(firstKey) ?? 0) : 0
          const list = yield* plugins.list()
          const cmds = yield* commands.list()
          const specById = new Map(action.specs.map((s) => [s.id, s]))

          return {
            op: "pluginActivate" as const,
            opSeq,
            list: list
              .filter((item) => specById.has(item.id as DetailPluginID))
              .map((item) => ({
                id: item.id as DetailPluginID,
                rev: specById.get(item.id as DetailPluginID)?.rev ?? "r1",
                status: item.state.status === "active" ? ("active" as const) : ("failed" as const),
              })),
            activeCommands: cmds.map((c) => c.name).filter((name) => name.startsWith("pc-cmd-")),
            prefixRestarted: sameLeading && afterFirstStarts > beforeFirstStarts,
          }
        }),
      )
    }

    if (action.op === "pluginTriggerTransformFailure") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const hooks = yield* PluginHooks.Service
          const commands = yield* Command.Service
          const bus = yield* Bus.Service
          const rt = getRuntime(hooks)
          yield* ensureBusListener(bus, rt)

          const current = yield* plugins.list()
          const target = current.find((p) => p.id === action.id && p.state.status === "active")
          if (!target) {
            const cmds = yield* commands.list()
            return {
              op: "pluginTriggerTransformFailure" as const,
              opSeq: ++rt.seq,
              id: action.id,
              triggered: false,
              list: current.map((item) => ({
                id: item.id as DetailPluginID,
                status: item.state.status === "active" ? ("active" as const) : ("failed" as const),
              })),
              activeCommands: cmds.map((c) => c.name).filter((name) => name.startsWith("pc-cmd-")),
            }
          }

          rt.pluginFailFlags.set(action.id, true)
          yield* commands.reload()
          yield* plugins.awaitActivation
          // Allow the forked disabled-plugin scope finalizer to finish removing its hooks
          yield* Effect.yieldNow
          const opSeq = ++rt.seq
          const after = yield* plugins.list()
          const cmds = yield* commands.list()
          return {
            op: "pluginTriggerTransformFailure" as const,
            opSeq,
            id: action.id,
            triggered: true,
            list: after.map((item) => ({
              id: item.id as DetailPluginID,
              status: item.state.status === "active" ? ("active" as const) : ("failed" as const),
            })),
            activeCommands: cmds.map((c) => c.name).filter((name) => name.startsWith("pc-cmd-")),
          }
        }),
      )
    }

    if (action.op === "pluginHoldAndReadNonBlocking") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const hooks = yield* PluginHooks.Service
          const commands = yield* Command.Service
          const release = yield* plugins.hold()
          const result = yield* Effect.gen(function* () {
            const list = yield* plugins.list()
            const cmds = yield* commands.list()
            yield* hooks.trigger("shell", "create.before", {
              command: "pc-held-probe",
              cwd: ".",
              timeout: 1000,
              shell: "sh",
              env: {},
            })
            return {
              op: "pluginHoldAndReadNonBlocking" as const,
              readCompletedWhileHeld: true,
              pluginCount: list.length,
              commandCount: cmds.length,
            }
          }).pipe(Effect.ensuring(release))
          yield* plugins.awaitActivation
          return result
        }),
      )
    }

    if (action.op === "configUpdate") {
      return app.runPluginConfig(
        Effect.gen(function* () {
          const config = yield* Config.Service
          const flag = yield* Flag.Service
          const hooks = yield* PluginHooks.Service
          const rt = getRuntime(hooks)
          if (!config.update) {
            return {
              op: "configUpdate" as const,
              opSeq: ++rt.seq,
              mcpApps: action.mcpApps,
              envSecrets: action.envSecrets,
              ok: true,
              observedMcpApps: yield* flag.enabled("mcp_apps"),
              observedEnvSecrets: yield* flag.enabled("env_secrets"),
            }
          }
          const exit = yield* config
            .update({
              experimental: {
                mcp_apps: action.mcpApps,
                env_secrets: action.envSecrets,
              },
            })
            .pipe(Effect.exit)
          const opSeq = ++rt.seq
          const observedMcpApps = yield* flag.enabled("mcp_apps")
          const observedEnvSecrets = yield* flag.enabled("env_secrets")
          return {
            op: "configUpdate" as const,
            opSeq,
            mcpApps: action.mcpApps,
            envSecrets: action.envSecrets,
            ok: Exit.isSuccess(exit),
            error: Exit.isFailure(exit) ? String(exit.cause) : undefined,
            observedMcpApps,
            observedEnvSecrets,
          }
        }),
      )
    }

    // flagResolveMatrix: test Config.parseInline + Flag.resolve layering & overrides
    const doc = (exp: ConstructorParameters<typeof ConfigExperimental.Info>[0]) =>
      new Document({ type: "document", info: new Info({ experimental: new ConfigExperimental.Info(exp) }) })

    if (action.variant === 0) {
      const resolved = Flag.resolve({
        entries: [doc({ mcp_apps: false })],
        channel: "latest",
        overrides: "all,-mcp_apps,env_secrets",
      })
      const ok =
        resolved.mcp_apps.enabled === false &&
        resolved.mcp_apps.source === "env" &&
        resolved.full_codemode.enabled === true &&
        resolved.full_codemode.source === "env" &&
        resolved.env_secrets.enabled === true &&
        resolved.env_secrets.source === "env" &&
        resolved.todo.enabled === false &&
        resolved.todo.source === "default" &&
        resolved.opencode_api.enabled === false &&
        resolved.opencode_api.source === "default"
      return { op: "flagResolveMatrix", variant: 0, passed: ok }
    }

    if (action.variant === 1) {
      const parsed = Config.parseInline(`{ "experimental": { "all_flags": true, "mcp_apps": false } }`)
      if (Option.isNone(parsed)) {
        return { op: "flagResolveMatrix", variant: 1, passed: false, detail: "parseInline returned none" }
      }
      const layered = [parsed.value, doc({ subagent_depth: 2 })]
      const resolved = Flag.resolve({ entries: layered, channel: "latest", overrides: undefined })
      const ok =
        resolved.full_codemode.enabled === true &&
        resolved.full_codemode.source === "config" &&
        resolved.mcp_apps.enabled === true &&
        resolved.mcp_apps.source === "config" &&
        resolved.todo.enabled === false
      return { op: "flagResolveMatrix", variant: 1, passed: ok }
    }

    const devResolved = Flag.resolve({
      entries: [doc({ all_flags: true }), doc({ all_flags: false })],
      channel: "dev",
      overrides: "-opencode_api",
    })
    const ok =
      devResolved.opencode_api.enabled === false &&
      devResolved.opencode_api.source === "env" &&
      devResolved.full_codemode.enabled === true &&
      devResolved.full_codemode.source === "default"
    return { op: "flagResolveMatrix", variant: 2, passed: ok }
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as DetailedReply
    state.nextTagNum += 1

    if (r.op === "stateRegister") {
      if (r.registered) {
        const list = state.stateTransforms[r.stateID].filter((item) => item.key !== r.key)
        list.push({ key: r.key, tag: r.tag, nested: r.nested, seq: r.seq })
        list.sort((a, b) => a.seq - b.seq)
        state.stateTransforms[r.stateID] = list
      }
      emit("state-register", { stateID: r.stateID, key: r.key, nested: r.nested })
      return
    }

    if (r.op === "stateDispose") {
      state.stateTransforms[r.stateID] = state.stateTransforms[r.stateID].filter((item) => item.key !== r.key)
      emit("state-dispose", { stateID: r.stateID, key: r.key })
      return
    }

    if (r.op === "stateCloseParent") {
      if (r.closed) {
        state.stateTransforms[r.stateID] = state.stateTransforms[r.stateID].filter((item) => !item.nested)
      }
      emit("state-close-parent", { stateID: r.stateID, closed: r.closed })
      return
    }

    if (r.op === "stateBatchRegister") {
      if (r.added.length > 0) {
        assert(
          r.notifyDelta === 1,
          "plugin-config.batch-coalesces-notify",
          JSON.stringify({
            stateID: r.stateID,
            added: r.added.length,
            notifyDelta: r.notifyDelta,
          }),
        )
        const list = [...state.stateTransforms[r.stateID]]
        for (const item of r.added) {
          list.push({ key: item.key, tag: r.tag, nested: false, seq: item.seq })
        }
        list.sort((a, b) => a.seq - b.seq)
        state.stateTransforms[r.stateID] = list
      }
      emit("state-batch-register", { stateID: r.stateID, count: r.added.length })
      return
    }

    if (r.op === "stateCheckMemoAndInvalidate") {
      assert(
        r.memoRebuildsDelta === 0,
        "plugin-config.state-memoized-clean-read",
        JSON.stringify({
          stateID: r.stateID,
          memoRebuildsDelta: r.memoRebuildsDelta,
        }),
      )
      assert(
        r.revAfter > r.revBefore,
        "plugin-config.state-invalidate-bumps-revision",
        JSON.stringify({
          stateID: r.stateID,
          revBefore: r.revBefore,
          revAfter: r.revAfter,
        }),
      )
      assert(
        r.postInvalidateRebuildsDelta === 1,
        "plugin-config.state-rebuilds-once-after-invalidate",
        JSON.stringify({
          stateID: r.stateID,
          postInvalidateRebuildsDelta: r.postInvalidateRebuildsDelta,
        }),
      )
      emit("state-memo-invalidate", { stateID: r.stateID })
      return
    }

    if (r.op === "stateGroupFailureTest") {
      assert(
        r.reportedFailureState === `pc-detail-${r.stateID}`,
        "plugin-config.state-group-reports-failure",
        JSON.stringify({ reportedFailureState: r.reportedFailureState }),
      )
      assert(
        r.groupRemovedFromEntries,
        "plugin-config.state-group-detaches-on-throw",
        JSON.stringify({ stateID: r.stateID }),
      )
      emit("state-group-failure", { stateID: r.stateID })
      return
    }

    if (r.op === "hookRegisterShell") {
      if (r.registered) {
        const list = state.shellHooks.filter((item) => item.slot !== r.slot)
        list.push({ slot: r.slot, seq: r.seq })
        list.sort((a, b) => a.seq - b.seq)
        state.shellHooks = list
      }
      emit("hook-register-shell", { slot: r.slot })
      return
    }

    if (r.op === "hookDisposeShell") {
      state.shellHooks = state.shellHooks.filter((item) => item.slot !== r.slot)
      emit("hook-dispose-shell", { slot: r.slot })
      return
    }

    if (r.op === "hookRegisterTool") {
      if (r.registered) {
        const list = state.toolHooks.filter((item) => item.slot !== r.slot)
        list.push({ slot: r.slot, shouldFail: r.shouldFail, seq: r.seq })
        list.sort((a, b) => a.seq - b.seq)
        state.toolHooks = list
      }
      emit("hook-register-tool", { slot: r.slot, shouldFail: r.shouldFail })
      return
    }

    if (r.op === "hookDisposeTool") {
      state.toolHooks = state.toolHooks.filter((item) => item.slot !== r.slot)
      emit("hook-dispose-tool", { slot: r.slot })
      return
    }

    if (r.op === "hookTriggerAll") {
      emit("hook-trigger-all", { shellCount: r.shellOrder.length, toolOk: r.toolOk })
      return
    }

    if (r.op === "pluginActivate") {
      assert(!r.prefixRestarted, "plugin-config.plugin-prefix-not-restarted", JSON.stringify({ list: r.list }))
      if (r.opSeq >= state.pluginOpSeq) {
        state.pluginOpSeq = r.opSeq
        const prevSerialized = JSON.stringify(state.plugins.map((p) => [p.id, p.status]))
        state.plugins = r.list.map((item) => ({
          id: item.id,
          rev: item.rev,
          status: item.status,
          hasActiveEffects: r.activeCommands.includes(`pc-cmd-${item.id}`),
        }))
        const nextSerialized = JSON.stringify(state.plugins.map((p) => [p.id, p.status]))
        if (prevSerialized !== nextSerialized) {
          state.pluginUpdatedMinEvents += 1
        }
      }
      emit("plugin-activate", { count: r.list.length })
      return
    }

    if (r.op === "pluginTriggerTransformFailure") {
      if (r.triggered && r.opSeq >= state.pluginOpSeq) {
        state.pluginOpSeq = r.opSeq
        const target = r.list.find((item) => item.id === r.id)
        assert(
          target?.status === "failed",
          "plugin-config.plugin-transform-fail-disables",
          JSON.stringify({
            id: r.id,
            target,
          }),
        )
        assert(
          !r.activeCommands.includes(`pc-cmd-${r.id}`),
          "plugin-config.plugin-transform-fail-removes-command",
          JSON.stringify({ id: r.id, activeCommands: r.activeCommands }),
        )
        state.plugins = r.list.map((item) => {
          const prev = state.plugins.find((p) => p.id === item.id)
          return {
            id: item.id,
            rev: prev?.rev ?? "r1",
            status: item.status,
            hasActiveEffects: r.activeCommands.includes(`pc-cmd-${item.id}`),
          }
        })
        state.pluginUpdatedMinEvents += 1
      }
      emit("plugin-transform-failure", { id: r.id, triggered: r.triggered })
      return
    }

    if (r.op === "pluginHoldAndReadNonBlocking") {
      assert(r.readCompletedWhileHeld, "plugin-config.reads-never-block-on-hold", JSON.stringify({}))
      emit("plugin-hold-non-blocking", { pluginCount: r.pluginCount })
      return
    }

    if (r.op === "configUpdate") {
      assert(
        r.ok,
        "plugin-config.config-update-succeeds",
        JSON.stringify({
          mcpApps: r.mcpApps,
          envSecrets: r.envSecrets,
          error: r.error,
        }),
      )
      if (r.opSeq >= state.configOpSeq) {
        state.configOpSeq = r.opSeq
        state.configMcpApps = r.mcpApps === null ? undefined : r.mcpApps
        state.configEnvSecrets = r.envSecrets === null ? undefined : r.envSecrets
      }
      assert(
        r.observedMcpApps === (r.mcpApps === true),
        "plugin-config.config-update-reflects-mcp-apps",
        JSON.stringify({ expected: r.mcpApps === true, observed: r.observedMcpApps }),
      )
      assert(
        r.observedEnvSecrets === (r.envSecrets === true),
        "plugin-config.config-update-reflects-env-secrets",
        JSON.stringify({ expected: r.envSecrets === true, observed: r.observedEnvSecrets }),
      )
      emit("config-update", { mcpApps: r.mcpApps, envSecrets: r.envSecrets })
      return
    }

    assert(r.passed, "plugin-config.flag-resolve-matrix", JSON.stringify({ variant: r.variant, detail: r.detail }))
    emit("flag-resolve-matrix", { variant: r.variant })
  },
  observe: (app) =>
    app.runPluginConfig(
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        const plugins = yield* Plugin.Service
        const commands = yield* Command.Service
        const config = yield* Config.Service
        const flag = yield* Flag.Service
        const appInfo = yield* App.Service
        const bus = yield* Bus.Service
        const rt = getRuntime(hooks)
        yield* ensureBusListener(bus, rt)

        const shellEvent = yield* hooks.trigger("shell", "create.before", {
          command: "pc-d-observe",
          cwd: ".",
          timeout: 1000,
          shell: "sh",
          env: {},
        })

        const invoked: string[] = []
        const toolExit = yield* hooks.trigger("tool", "execute.before", makeToolEvent(invoked)).pipe(Effect.exit)

        const pluginList = (yield* plugins.list()).map((item) => ({
          id: String(item.id),
          status: item.state.status === "active" ? ("active" as const) : ("failed" as const),
        }))
        const commandNames = (yield* commands.list())
          .map((c) => c.name)
          .filter((name) => name.startsWith("pc-cmd-"))
          .sort()

        const entries = yield* config.entries()
        const resolved = Flag.resolve({ entries, channel: appInfo.channel, overrides: undefined })
        const mcpApps = yield* flag.enabled("mcp_apps")
        const envSecrets = yield* flag.enabled("env_secrets")

        return {
          stateEntries: {
            s0: [...rt.states.s0.state.get().entries],
            s1: [...rt.states.s1.state.get().entries],
          },
          shellProbeOrder: parseTags(shellEvent.env.pc_d_order),
          toolProbe: {
            ok: Exit.isSuccess(toolExit),
            invoked,
            errorMessage: Exit.isFailure(toolExit) ? String(toolExit.cause) : undefined,
          },
          pluginList,
          commandNames,
          pluginUpdatedCount: rt.pluginUpdatedCount,
          flagObserved: { mcp_apps: mcpApps, env_secrets: envSecrets },
          flagExpected: { mcp_apps: resolved.mcp_apps.enabled, env_secrets: resolved.env_secrets.enabled },
        }
      }),
    ),
  check: ({ state, snap }) => {
    // 1. State replay order for both independent instances
    for (const stateID of DETAIL_STATE_IDS) {
      const expected = state.stateTransforms[stateID].map((item) => `${item.key}:${item.tag}`)
      assert(
        JSON.stringify(snap.stateEntries[stateID]) === JSON.stringify(expected),
        "plugin-config.detail-state-replay-order",
        JSON.stringify({ stateID, observed: snap.stateEntries[stateID], expected }),
      )
    }

    // 2. Shell hooks: direct hooks appear in registration order; active-effect plugins appear; disposed ones never appear
    const directShell = snap.shellProbeOrder.filter((tag) => tag.startsWith("pc-sh"))
    const expectedDirectShell = state.shellHooks.map((item) => item.slot)
    assert(
      JSON.stringify(directShell) === JSON.stringify(expectedDirectShell),
      "plugin-config.detail-shell-hook-order",
      JSON.stringify({ observed: directShell, expected: expectedDirectShell }),
    )

    const pluginShell = snap.shellProbeOrder.filter((tag) => tag.startsWith("pc-plug-")).sort()
    const expectedPluginShell = state.plugins
      .filter((p) => p.hasActiveEffects)
      .map((p) => `pc-plug-${p.id}`)
      .sort()
    assert(
      JSON.stringify(pluginShell) === JSON.stringify(expectedPluginShell),
      "plugin-config.detail-plugin-hooks-match-active",
      JSON.stringify({ observed: pluginShell, expected: expectedPluginShell }),
    )

    // 3. Tool hooks: short-circuit on first failing hook, otherwise invoke all in registration order
    const expectedToolInvoked: string[] = []
    let expectedToolOk = true
    for (const hook of state.toolHooks) {
      expectedToolInvoked.push(hook.slot)
      if (hook.shouldFail) {
        expectedToolOk = false
        break
      }
    }
    assert(
      snap.toolProbe.ok === expectedToolOk,
      "plugin-config.detail-tool-hook-outcome",
      JSON.stringify({
        observed: snap.toolProbe.ok,
        expected: expectedToolOk,
      }),
    )
    assert(
      JSON.stringify(snap.toolProbe.invoked) === JSON.stringify(expectedToolInvoked),
      "plugin-config.detail-tool-hook-shortcircuit-order",
      JSON.stringify({ observed: snap.toolProbe.invoked, expected: expectedToolInvoked }),
    )

    // 4. Plugin inventory and commands
    const expectedPlugins = state.plugins.map((p) => ({ id: p.id, status: p.status }))
    assert(
      JSON.stringify(snap.pluginList) === JSON.stringify(expectedPlugins),
      "plugin-config.detail-plugin-inventory-matches",
      JSON.stringify({ observed: snap.pluginList, expected: expectedPlugins }),
    )
    const expectedCommands = state.plugins
      .filter((p) => p.hasActiveEffects)
      .map((p) => `pc-cmd-${p.id}`)
      .sort()
    assert(
      JSON.stringify(snap.commandNames) === JSON.stringify(expectedCommands),
      "plugin-config.detail-plugin-commands-match",
      JSON.stringify({ observed: snap.commandNames, expected: expectedCommands }),
    )

    // 5. Plugin.Event.Updated published on inventory transitions
    assert(
      snap.pluginUpdatedCount >= state.pluginUpdatedMinEvents,
      "plugin-config.detail-plugin-updated-events",
      JSON.stringify({ observed: snap.pluginUpdatedCount, expectedMin: state.pluginUpdatedMinEvents }),
    )

    // 6. Durable Config & Flag resolution (survives restarts!)
    assert(
      JSON.stringify(snap.flagObserved) === JSON.stringify(snap.flagExpected),
      "plugin-config.detail-flags-match-resolve",
      JSON.stringify({ observed: snap.flagObserved, expected: snap.flagExpected }),
    )
    assert(
      snap.flagObserved.mcp_apps === (state.configMcpApps === true),
      "plugin-config.detail-config-mcp-apps-durable",
      JSON.stringify({ observed: snap.flagObserved.mcp_apps, expected: state.configMcpApps === true }),
    )
    assert(
      snap.flagObserved.env_secrets === (state.configEnvSecrets === true),
      "plugin-config.detail-config-env-secrets-durable",
      JSON.stringify({ observed: snap.flagObserved.env_secrets, expected: state.configEnvSecrets === true }),
    )
  },
  onRestart: (state) => {
    // Ephemeral in-memory state, hooks, and active plugin registrations reset across restart,
    // while durable Config (opencode.jsonc on disk) and EventBus durable state remain intact!
    state.stateTransforms = { s0: [], s1: [] }
    state.shellHooks = []
    state.toolHooks = []
    state.plugins = []
    state.pluginOpSeq = 0
    state.configOpSeq = 0
    state.pluginUpdatedMinEvents = 0
  },
}
