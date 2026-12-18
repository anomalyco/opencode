import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { App } from "@opencode/core/app"
import { Config } from "@opencode/core/config"
import { Flag } from "@opencode/core/flag"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { State } from "@opencode/core/state"
import { Effect, Exit, Scope } from "effect"
import type { ModelSlice } from "../compose"
import { eventBusSimpleSlice } from "../event-bus/simple"
import type { PluginConfigApp } from "./app"

export const PC_TRANSFORM_KEYS = ["pc-t0", "pc-t1", "pc-t2"] as const
export type SimpleTransformKey = (typeof PC_TRANSFORM_KEYS)[number]

export const PC_HOOK_SLOTS = ["pc-h0", "pc-h1"] as const
export type SimpleHookSlot = (typeof PC_HOOK_SLOTS)[number]

export const PC_FLAG_KEYS = ["mcp_apps", "env_secrets"] as const
export type SimpleFlagKey = (typeof PC_FLAG_KEYS)[number]

export type PluginConfigSimpleAction =
  | { readonly op: "registerTransform"; readonly key: SimpleTransformKey; readonly tag: string }
  | { readonly op: "disposeTransform"; readonly key: SimpleTransformKey }
  | { readonly op: "registerHook"; readonly slot: SimpleHookSlot }
  | { readonly op: "disposeHook"; readonly slot: SimpleHookSlot }
  | { readonly op: "triggerAndRead" }

interface ActiveTransformRecord {
  readonly key: SimpleTransformKey
  readonly tag: string
}

export interface PluginConfigSimpleState {
  nextTagNum: number
  activeTransforms: ActiveTransformRecord[]
  activeHooks: SimpleHookSlot[]
  lastTriggeredOrder: SimpleHookSlot[] | undefined
}

export interface PluginConfigSimpleSnap {
  readonly stateEntries: string[]
  readonly hasShellHook: boolean
  readonly probeHookOrder: SimpleHookSlot[]
  readonly flagObserved: Record<SimpleFlagKey, boolean>
  readonly flagExpected: Record<SimpleFlagKey, boolean>
}

interface ScopedHandle {
  readonly scope: Scope.Closeable
  readonly reg: State.Registration
}

interface SimpleRuntimeHandles {
  readonly state: State.Interface<{ entries: string[] }, { add: (item: string) => void }>
  readonly transforms: Map<SimpleTransformKey, ScopedHandle>
  readonly hooks: Map<SimpleHookSlot, ScopedHandle>
}

const runtimeHandles = new WeakMap<PluginHooks.Interface, SimpleRuntimeHandles>()

function getHandles(hooks: PluginHooks.Interface): SimpleRuntimeHandles {
  const existing = runtimeHandles.get(hooks)
  if (existing) return existing
  const state = State.create<{ entries: string[] }, { add: (item: string) => void }>({
    name: "pc-simple-state",
    initial: () => ({ entries: [] }),
    editor: (value) => ({
      add: (item: string) => {
        value.entries.push(item)
      },
    }),
  })
  const handles: SimpleRuntimeHandles = {
    state,
    transforms: new Map(),
    hooks: new Map(),
  }
  runtimeHandles.set(hooks, handles)
  return handles
}

function parseOrder(raw: string | undefined): SimpleHookSlot[] {
  if (!raw) return []
  return raw.split(",").filter((item): item is SimpleHookSlot => item === "pc-h0" || item === "pc-h1")
}

type SimpleReply =
  | {
      readonly op: "registerTransform"
      readonly key: SimpleTransformKey
      readonly tag: string
      readonly registered: boolean
    }
  | { readonly op: "disposeTransform"; readonly key: SimpleTransformKey; readonly disposed: boolean }
  | { readonly op: "registerHook"; readonly slot: SimpleHookSlot; readonly registered: boolean }
  | { readonly op: "disposeHook"; readonly slot: SimpleHookSlot; readonly disposed: boolean }
  | {
      readonly op: "triggerAndRead"
      readonly entries: string[]
      readonly hookOrder: SimpleHookSlot[]
      readonly flagObserved: Record<SimpleFlagKey, boolean>
      readonly flagExpected: Record<SimpleFlagKey, boolean>
    }

export const pluginConfigSimpleSlice: ModelSlice<
  PluginConfigApp,
  PluginConfigSimpleAction,
  PluginConfigSimpleState,
  PluginConfigSimpleSnap,
  "simple"
> = {
  name: "plugin-config",
  tier: "simple",
  deps: [eventBusSimpleSlice],
  state: () => ({
    nextTagNum: 1,
    activeTransforms: [],
    activeHooks: [],
    lastTriggeredOrder: undefined,
  }),
  choices: ({ state }) => {
    const out: Choice<PluginConfigSimpleAction>[] = []
    const tag = `v${state.nextTagNum}`
    for (const key of PC_TRANSFORM_KEYS) {
      const active = state.activeTransforms.some((item) => item.key === key)
      if (active) {
        out.push(choice({ op: "disposeTransform", key }, 2))
      }
      if (!active) {
        out.push(choice({ op: "registerTransform", key, tag }, 3))
      }
    }
    for (const slot of PC_HOOK_SLOTS) {
      const active = state.activeHooks.includes(slot)
      if (active) {
        out.push(choice({ op: "disposeHook", slot }, 2))
      }
      if (!active) {
        out.push(choice({ op: "registerHook", slot }, 3))
      }
    }
    out.push(choice({ op: "triggerAndRead" }, 3))
    return out
  },
  act: async (app, action): Promise<SimpleReply> => {
    if (action.op === "registerTransform") {
      const registered = await app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const handles = getHandles(hooks)
          if (handles.transforms.has(action.key)) return false
          const scope = yield* Scope.make()
          const item = `${action.key}:${action.tag}`
          const reg = yield* handles.state
            .transform((editor) => {
              editor.add(item)
            })
            .pipe(Effect.provideService(Scope.Scope, scope))
          handles.transforms.set(action.key, { scope, reg })
          return true
        }),
      )
      return { op: "registerTransform", key: action.key, tag: action.tag, registered }
    }
    if (action.op === "disposeTransform") {
      const disposed = await app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const handles = getHandles(hooks)
          const entry = handles.transforms.get(action.key)
          if (!entry) return false
          handles.transforms.delete(action.key)
          yield* Scope.close(entry.scope, Exit.void)
          return true
        }),
      )
      return { op: "disposeTransform", key: action.key, disposed }
    }
    if (action.op === "registerHook") {
      const registered = await app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const handles = getHandles(hooks)
          if (handles.hooks.has(action.slot)) return false
          const scope = yield* Scope.make()
          const reg = yield* hooks
            .register("shell", "create.before", (event) =>
              Effect.sync(() => {
                const prev = event.env.pc_order
                event.env.pc_order = prev ? `${prev},${action.slot}` : action.slot
              }),
            )
            .pipe(Effect.provideService(Scope.Scope, scope))
          handles.hooks.set(action.slot, { scope, reg })
          return true
        }),
      )
      return { op: "registerHook", slot: action.slot, registered }
    }
    if (action.op === "disposeHook") {
      const disposed = await app.runPluginConfig(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const handles = getHandles(hooks)
          const entry = handles.hooks.get(action.slot)
          if (!entry) return false
          handles.hooks.delete(action.slot)
          yield* Scope.close(entry.scope, Exit.void)
          return true
        }),
      )
      return { op: "disposeHook", slot: action.slot, disposed }
    }
    return app.runPluginConfig(
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        const config = yield* Config.Service
        const flag = yield* Flag.Service
        const appInfo = yield* App.Service
        const handles = getHandles(hooks)
        const event = yield* hooks.trigger("shell", "create.before", {
          command: "pc-probe",
          cwd: ".",
          timeout: 1000,
          shell: "sh",
          env: {},
        })
        const entries = yield* config.entries()
        const resolved = Flag.resolve({ entries, channel: appInfo.channel, overrides: undefined })
        const mcpApps = yield* flag.enabled("mcp_apps")
        const envSecrets = yield* flag.enabled("env_secrets")
        return {
          op: "triggerAndRead" as const,
          entries: [...handles.state.get().entries],
          hookOrder: parseOrder(event.env.pc_order),
          flagObserved: { mcp_apps: mcpApps, env_secrets: envSecrets },
          flagExpected: { mcp_apps: resolved.mcp_apps.enabled, env_secrets: resolved.env_secrets.enabled },
        }
      }),
    )
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as SimpleReply
    state.nextTagNum += 1
    if (r.op === "registerTransform") {
      if (r.registered) {
        state.activeTransforms.push({ key: r.key, tag: r.tag })
      }
      emit("register-transform", { key: r.key, registered: r.registered })
      return
    }
    if (r.op === "disposeTransform") {
      state.activeTransforms = state.activeTransforms.filter((item) => item.key !== r.key)
      emit("dispose-transform", { key: r.key, disposed: r.disposed })
      return
    }
    if (r.op === "registerHook") {
      if (r.registered && !state.activeHooks.includes(r.slot)) {
        state.activeHooks.push(r.slot)
      }
      emit("register-hook", { slot: r.slot, registered: r.registered })
      return
    }
    if (r.op === "disposeHook") {
      state.activeHooks = state.activeHooks.filter((slot) => slot !== r.slot)
      emit("dispose-hook", { slot: r.slot, disposed: r.disposed })
      return
    }
    state.lastTriggeredOrder = r.hookOrder
    const expectedEntries = state.activeTransforms.map((item) => `${item.key}:${item.tag}`)
    assert(
      JSON.stringify(r.entries) === JSON.stringify(expectedEntries),
      "plugin-config.reply-state-matches",
      JSON.stringify({ observed: r.entries, expected: expectedEntries }),
    )
    assert(
      JSON.stringify(r.hookOrder) === JSON.stringify(state.activeHooks),
      "plugin-config.reply-hooks-order",
      JSON.stringify({ observed: r.hookOrder, expected: state.activeHooks }),
    )
    assert(
      JSON.stringify(r.flagObserved) === JSON.stringify(r.flagExpected),
      "plugin-config.reply-flags-match",
      JSON.stringify({ observed: r.flagObserved, expected: r.flagExpected }),
    )
    emit("trigger-and-read", { hooks: r.hookOrder.length, transforms: r.entries.length })
  },
  observe: (app) =>
    app.runPluginConfig(
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        const config = yield* Config.Service
        const flag = yield* Flag.Service
        const appInfo = yield* App.Service
        const handles = getHandles(hooks)
        const hasShellHook = yield* hooks.has("shell", "create.before")
        const probe = yield* hooks.trigger("shell", "create.before", {
          command: "pc-observe",
          cwd: ".",
          timeout: 1000,
          shell: "sh",
          env: {},
        })
        const entries = yield* config.entries()
        const resolved = Flag.resolve({ entries, channel: appInfo.channel, overrides: undefined })
        const mcpApps = yield* flag.enabled("mcp_apps")
        const envSecrets = yield* flag.enabled("env_secrets")
        return {
          stateEntries: [...handles.state.get().entries],
          hasShellHook,
          probeHookOrder: parseOrder(probe.env.pc_order),
          flagObserved: { mcp_apps: mcpApps, env_secrets: envSecrets },
          flagExpected: { mcp_apps: resolved.mcp_apps.enabled, env_secrets: resolved.env_secrets.enabled },
        }
      }),
    ),
  check: ({ state, snap }) => {
    const expectedEntries = state.activeTransforms.map((item) => `${item.key}:${item.tag}`)
    assert(
      JSON.stringify(snap.stateEntries) === JSON.stringify(expectedEntries),
      "plugin-config.state-replay-order",
      JSON.stringify({ observed: snap.stateEntries, expected: expectedEntries }),
    )
    assert(
      JSON.stringify(snap.probeHookOrder) === JSON.stringify(state.activeHooks),
      "plugin-config.hook-order-and-disposal",
      JSON.stringify({ observed: snap.probeHookOrder, expected: state.activeHooks }),
    )
    if (state.activeHooks.length > 0) {
      assert(snap.hasShellHook, "plugin-config.hook-has-active", JSON.stringify({ activeHooks: state.activeHooks }))
    }
    assert(
      JSON.stringify(snap.flagObserved) === JSON.stringify(snap.flagExpected),
      "plugin-config.flag-matches-resolve",
      JSON.stringify({ observed: snap.flagObserved, expected: snap.flagExpected }),
    )
  },
  onRestart: (state) => {
    state.activeTransforms = []
    state.activeHooks = []
    state.lastTriggeredOrder = undefined
  },
}
