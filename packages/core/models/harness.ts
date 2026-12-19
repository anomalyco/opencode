// Shared runtime harness for OpenCode core Tear models.
// One private migrated SQLite database per trial that outlives simulated restarts,
// a deterministic wall clock, isolated temp directories, and a serialized restart lock.
import { mkdirSync } from "node:fs"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { Global } from "@opencode/util/global"
import { Clock, Context, Effect, Exit, Layer, ManagedRuntime, Scope } from "effect"
import { TestDatabase } from "../test/lib/database"

export interface PersistentDb {
  readonly context: Context.Context<Database.Service>
  readonly layer: Layer.Layer<Database.Service>
  readonly replacement: ReturnType<typeof Database.node.replace>
  readonly close: () => Promise<void>
}

export async function openPersistentDb(): Promise<PersistentDb> {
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

const liveClock = Clock.Clock.defaultValue()

export function makeDeterministicClock(startMs = 1_700_000_000_000): Clock.Clock {
  let now = startMs
  const tick = () => ++now
  return {
    currentTimeMillisUnsafe: tick,
    currentTimeMillis: Effect.sync(tick),
    currentTimeNanosUnsafe: () => BigInt(tick()) * 1_000_000n,
    currentTimeNanos: Effect.sync(() => BigInt(tick()) * 1_000_000n),
    monotonicTimeNanosUnsafe: () => liveClock.monotonicTimeNanosUnsafe(),
    monotonicTimeNanos: liveClock.monotonicTimeNanos,
    sleep: (duration) => liveClock.sleep(duration),
  }
}

export interface CoreAppCtx {
  readonly db: PersistentDb
  readonly home: string
  readonly dataDir: string
  readonly dir: (name: string) => string
  readonly clock: Clock.Clock
  readonly generation: number
  readonly globalReplacement: ReturnType<typeof Global.node.replace>
}

export interface CoreApp<S> {
  readonly run: <A, E>(effect: Effect.Effect<A, E, S>) => Promise<A>
  readonly restart: () => Promise<void>
  readonly close: () => Promise<void>
  readonly dir: (name: string) => string
  readonly nextId: (prefix: string) => string
  readonly home: string
  readonly dataDir: string
  readonly generation: number
}

export function baseReplacements(ctx: CoreAppCtx) {
  return [ctx.db.replacement, ctx.globalReplacement, Bus.node.replace(Bus.configured({ persist: true }))]
}

export interface OpenCoreAppOptions<S> {
  readonly prefix: string
  readonly buildLayer: (ctx: CoreAppCtx) => Layer.Layer<S>
  readonly afterStart?: (app: CoreApp<S>) => Promise<void>
  readonly beforeStop?: (app: CoreApp<S>) => Promise<void>
}

export async function openCoreApp<S>(options: OpenCoreAppOptions<S>): Promise<CoreApp<S>> {
  const db = await openPersistentDb()
  const home = await mkdtemp(path.join(tmpdir(), `opencode-model-${options.prefix}-`))
  const dataDir = path.join(home, "data")
  const dir = (name: string) => {
    const full = path.join(home, name)
    mkdirSync(full, { recursive: true })
    return full
  }
  const globalReplacement = Global.node.replace(
    Global.layerWith({
      home,
      data: dataDir,
      config: path.join(home, "config"),
      cache: path.join(home, "cache"),
      state: path.join(home, "state"),
      tmp: path.join(home, "tmp"),
      bin: path.join(home, "bin"),
      log: path.join(home, "log"),
      repos: path.join(home, "repos"),
    }),
  )
  const clock = makeDeterministicClock()
  const inFlight = new Set<Promise<unknown>>()
  let runtime: ManagedRuntime.ManagedRuntime<S, never> | undefined
  let restarting: Promise<void> | undefined
  let generation = 0
  let seq = 0

  const start = async () => {
    generation += 1
    const layer = options
      .buildLayer({ db, home, dataDir, dir, clock, generation, globalReplacement })
      .pipe(Layer.provideMerge(Layer.succeed(Clock.Clock, clock)))
    runtime = ManagedRuntime.make(layer as Layer.Layer<S>)
    if (options.afterStart) await options.afterStart(app)
  }

  const app: CoreApp<S> = {
    get home() {
      return home
    },
    get dataDir() {
      return dataDir
    },
    get generation() {
      return generation
    },
    dir,
    nextId: (prefix) => `${prefix}_${++seq}`,
    async run(effect) {
      while (restarting) await restarting
      if (!runtime) throw new Error(`CoreApp(${options.prefix}) is closed`)
      const promise = runtime.runPromise(effect)
      inFlight.add(promise)
      try {
        return await promise
      } finally {
        inFlight.delete(promise)
      }
    },
    async restart() {
      while (restarting) await restarting
      const task = (async () => {
        if (inFlight.size > 0) await Promise.allSettled([...inFlight])
        if (options.beforeStop && runtime) await options.beforeStop(app)
        const current = runtime
        runtime = undefined
        if (current) await current.dispose()
        await start()
      })()
      restarting = task
      try {
        await task
      } finally {
        if (restarting === task) restarting = undefined
      }
    },
    async close() {
      if (options.beforeStop && runtime) await options.beforeStop(app)
      const current = runtime
      runtime = undefined
      if (current) await current.dispose()
      await db.close()
      await rm(home, { recursive: true, force: true })
    },
  }

  await start()
  return app
}
