// Composable Tear model harness for OpenCode core.
//
// Each core system defines two reusable slices against the real code:
// - `tier: "simple"` — high-level contract, small action set, open-world-safe invariants.
// - `tier: "detailed"` — thorough contract covering edge cases, retries, races, and recovery.
//
// Dependencies MUST always be `tier: "simple"` slices. `resolveSlices` computes the deduplicated
// topological closure so diamond dependencies (e.g. two parents both depending on `event-bus`)
// are mounted and checked exactly once.
import {
  choice,
  g,
  generated,
  host,
  test,
  type Choice,
  type HostCtx,
  type HostScheduler,
  type Test,
} from "@anomaly/tear/mbt"
import { Database } from "@opencode/core/database/database"
import { Context, Effect, Exit, Layer, Scope } from "effect"
import { TestDatabase } from "../test/lib/database"

export interface RestartableApp {
  readonly restart?: () => Promise<void>
}

export interface SliceChoicesCtx<App, Snap, State> {
  readonly app: App
  readonly snap: Snap
  readonly state: State
  readonly step: number
  readonly allSnaps: Readonly<Record<string, unknown>>
}

export interface SliceReplyCtx<Act, Snap, State> {
  readonly state: State
  readonly action: Act
  readonly reply: unknown
  readonly snap: Snap
  readonly allSnaps: Readonly<Record<string, unknown>>
  readonly emit: (name: string, data?: unknown) => void
}

export interface SliceCheckCtx<App, Snap, State> {
  readonly state: State
  readonly snap: Snap
  readonly app: App
  readonly allSnaps: Readonly<Record<string, unknown>>
  readonly emit: (name: string, data?: unknown) => void
}

export type ModelTier = "simple" | "detailed"

export interface ModelSlice<App, Act, State, Snap, Tier extends ModelTier = ModelTier> {
  readonly name: string
  readonly tier: Tier
  /** Direct dependency slices. Must always be `tier: "simple"` slices. */
  readonly deps?: ReadonlyArray<AnySimpleSlice>
  /** Default relative weight applied to choices emitted by this slice when composed. */
  readonly weight?: number
  /** Initial JSON-serializable bookkeeping state (only what the real app cannot tell us). */
  readonly state: () => State
  /** Synchronous, read-only list of legal actions right now. */
  readonly choices: (ctx: SliceChoicesCtx<App, Snap, State>) => Choice<Act>[]
  /** Execute one action against the real app and return a JSON-serializable reply. */
  readonly act: (app: App, action: Act) => unknown | Promise<unknown>
  /** Optional reply handler to update slice state and assert reply invariants. */
  readonly reply?: (ctx: SliceReplyCtx<Act, Snap, State>) => void | Promise<void>
  /** Read a JSON-serializable snapshot of this subsystem's real state at quiet. */
  readonly observe: (app: App) => Snap | Promise<Snap>
  /** Read-only invariants checked at quiet after boot and every step. Must be open-world safe. */
  readonly check: (ctx: SliceCheckCtx<App, Snap, State>) => void | Promise<void>
  /** Called after a simulated process restart so the slice can reset ephemeral in-memory tracking. */
  readonly onRestart?: (state: State) => void
}

// Variance-erased views used only inside the generic composer.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type AnySimpleSlice = ModelSlice<any, any, any, any, "simple">
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type AnyModelSlice = ModelSlice<any, any, any, any, ModelTier>

export type ComposedAction =
  | { readonly slice: "__restart__"; readonly action: { readonly op: "restart" } }
  | { readonly slice: string; readonly action: unknown }

export interface ComposedState {
  readonly slices: Record<string, unknown>
}

export interface ComposedSnap {
  readonly slices: Record<string, unknown>
}

export interface ComposedReply {
  readonly value: unknown
  readonly restarted: boolean
}

/**
 * Returns the deduplicated topological order of `root` and its transitive simple dependencies
 * (dependencies first, `root` last). Rejects cycles and non-simple dependencies.
 */
export function resolveSlices(root: AnyModelSlice): AnyModelSlice[] {
  const ordered: AnyModelSlice[] = []
  const visited = new Map<string, AnyModelSlice>()
  const visiting = new Set<string>()

  function visit(slice: AnyModelSlice, isRoot: boolean) {
    if (!isRoot && slice.tier !== "simple") {
      throw new Error(`Dependency slice "${slice.name}" must be tier "simple", got "${slice.tier}"`)
    }
    if (visiting.has(slice.name)) {
      throw new Error(`Cycle detected in model slice dependencies at "${slice.name}"`)
    }
    const existing = visited.get(slice.name)
    if (existing) {
      if (isRoot && existing !== slice) {
        throw new Error(`Root slice "${slice.name}" collides with dependency "${existing.name}"`)
      }
      return
    }
    visiting.add(slice.name)
    for (const dep of slice.deps ?? []) {
      visit(dep, false)
    }
    visiting.delete(slice.name)
    visited.set(slice.name, slice)
    ordered.push(slice)
  }

  visit(root, true)
  return ordered
}

function wrapChoice(sliceName: string, item: Choice<unknown>, multiplier: number): Choice<ComposedAction> {
  const weight = Math.max(1, Math.round((item.weight ?? 1) * multiplier))
  if ("action" in item) {
    return choice<ComposedAction>({ slice: sliceName, action: item.action }, weight)
  }
  return generated<ComposedAction>(
    `${sliceName}.${item.name}`,
    g.object({ slice: sliceName, action: item.gen }),
    weight,
  )
}

function isRestartReply(value: unknown): boolean {
  if (typeof value !== "object" || value === null) return false
  return (value as { readonly restarted?: unknown }).restarted === true
}

export interface ComposeTestOptions<App extends RestartableApp> {
  readonly id: string
  readonly description?: string
  readonly slice: ModelSlice<App, never, never, never, ModelTier> | AnyModelSlice
  readonly open: (ctx: HostCtx) => App | Promise<App>
  readonly close: (app: App) => void | Promise<void>
  readonly scheduler?: (app: App) => HostScheduler | readonly HostScheduler[] | undefined
  readonly maxSteps?: number
  readonly concurrency?: number
  readonly bug?: string
  readonly allowPending?: boolean
  /** Multiplier applied to dependency slice choice weights (default 1). */
  readonly depWeight?: number
  /** Multiplier applied to the root slice choice weights (default 2). */
  readonly ownWeight?: number
  /** When positive and `app.restart` is defined, offers a coordinated process restart action. */
  readonly restartWeight?: number
  /** Optional cross-slice check run after all slice checks pass. */
  readonly crossCheck?: (ctx: {
    readonly app: App
    readonly state: Readonly<Record<string, unknown>>
    readonly snaps: Readonly<Record<string, unknown>>
    readonly emit: (name: string, data?: unknown) => void
  }) => void | Promise<void>
}

/** Builds a runnable `@anomaly/tear/mbt` test from a target slice and its simple dependencies. */
export function composeTest<App extends RestartableApp>(
  options: ComposeTestOptions<App>,
): Test<
  ComposedAction,
  ComposedState,
  Record<"app", ReturnType<typeof host<App, ComposedAction, ComposedReply, ComposedSnap>>>
> {
  const slices = resolveSlices(options.slice as AnyModelSlice)
  const byName = new Map(slices.map((s) => [s.name, s]))
  const depWeight = options.depWeight ?? 1
  const ownWeight = options.ownWeight ?? 2
  const restartWeight = options.restartWeight ?? 0

  const appHost = host<App, ComposedAction, ComposedReply, ComposedSnap>({
    open: (ctx) => options.open(ctx),
    close: (app) => options.close(app),
    ...(options.scheduler
      ? {
          scheduler: (app: App) => {
            const sched = options.scheduler?.(app)
            return sched as HostScheduler | HostScheduler[]
          },
        }
      : {}),
    act: async (app, composed) => {
      if (composed.slice === "__restart__") {
        if (!app.restart) return { value: { skipped: true }, restarted: false }
        await app.restart()
        return { value: { restarted: true }, restarted: true }
      }
      const slice = byName.get(composed.slice)
      if (!slice) throw new Error(`Unknown model slice "${composed.slice}"`)
      const value = await slice.act(app, composed.action)
      return { value, restarted: isRestartReply(value) }
    },
    observe: async (app) => {
      const snaps: Record<string, unknown> = {}
      for (const slice of slices) {
        snaps[slice.name] = await slice.observe(app)
      }
      return { slices: snaps }
    },
  })

  return test({
    id: options.id,
    description: options.description,
    maxSteps: options.maxSteps ?? (options.slice.tier === "simple" ? 16 : 28),
    concurrency: options.concurrency,
    bug: options.bug,
    allowPending: options.allowPending,
    hosts: { app: appHost },
    state: () => {
      const initial: Record<string, unknown> = {}
      for (const slice of slices) {
        initial[slice.name] = slice.state()
      }
      return { slices: initial }
    },
    choices: (w) => {
      const out: Choice<ComposedAction>[] = []
      const allSnaps = w.snapshots.app.slices
      for (const slice of slices) {
        const isRoot = slice.name === options.slice.name
        const mult = (slice.weight ?? 1) * (isRoot ? ownWeight : depWeight)
        const items = slice.choices({
          app: w.apps.app,
          snap: allSnaps[slice.name],
          state: w.state.slices[slice.name],
          step: w.step,
          allSnaps,
        })
        for (const item of items) {
          out.push(wrapChoice(slice.name, item, mult))
        }
      }
      if (restartWeight > 0 && w.step > 0 && w.apps.app.restart) {
        out.push(choice<ComposedAction>({ slice: "__restart__", action: { op: "restart" } }, restartWeight))
      }
      return out
    },
    act: (w, action) => {
      w.hosts.app.send(action)
    },
    reply: async (w, sent, rawReply) => {
      const action = sent.action
      const reply = rawReply as ComposedReply
      if (action.slice === "__restart__") {
        if (reply.restarted) {
          for (const slice of slices) {
            slice.onRestart?.(w.state.slices[slice.name])
          }
        }
        return
      }
      const slice = byName.get(action.slice)
      if (!slice) return
      if (slice.reply) {
        await slice.reply({
          state: w.state.slices[slice.name],
          action: action.action,
          reply: reply.value,
          snap: w.snapshots.app.slices[slice.name],
          allSnaps: w.snapshots.app.slices,
          emit: (name, data) => w.emit(`${slice.name}:${name}`, data),
        })
      }
      if (reply.restarted) {
        for (const s of slices) {
          s.onRestart?.(w.state.slices[s.name])
        }
      }
    },
    check: async (w) => {
      const allSnaps = w.snapshots.app.slices
      for (const slice of slices) {
        await slice.check({
          state: w.state.slices[slice.name],
          snap: allSnaps[slice.name],
          app: w.apps.app,
          allSnaps,
          emit: (name, data) => w.emit(`${slice.name}:${name}`, data),
        })
      }
      if (options.crossCheck) {
        await options.crossCheck({
          app: w.apps.app,
          state: w.state.slices,
          snaps: allSnaps,
          emit: (name, data) => w.emit(name, data),
        })
      }
    },
  })
}

export interface PersistentDatabase {
  readonly context: Context.Context<Database.Service>
  readonly layer: Layer.Layer<Database.Service>
  readonly replacement: ReturnType<typeof Database.node.replace>
  readonly close: () => Promise<void>
}

/**
 * Opens a private per-trial migrated SQLite database that outlives simulated process restarts.
 * Reuse `db.replacement` when rebuilding a `ManagedRuntime` after `restart()`.
 */
export async function openPersistentDatabase(): Promise<PersistentDatabase> {
  const scope = Effect.runSync(Scope.make())
  const context = await Effect.runPromise(Layer.buildWithScope(TestDatabase.layer, scope))
  const layer = Layer.succeedContext(context)
  return {
    context,
    layer,
    replacement: Database.node.replace(layer),
    close: () => Effect.runPromise(Scope.close(scope, Exit.void)),
  }
}
