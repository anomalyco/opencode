import { mkdir, mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { App } from "@opencode/core/app"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Command } from "@opencode/core/command"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { AbsolutePath } from "@opencode/core/schema"
import { Global } from "@opencode/util/global"
import { Clock, Effect, Layer, ManagedRuntime } from "effect"
import { location } from "../../test/fixture/location"
import { makePluginTestLayer } from "../../test/plugin/fixture"
import { openPersistentDatabase, type PersistentDatabase } from "../compose"
import type { EventBusApp } from "../event-bus/app"

export type PluginConfigServices =
  | Database.Service
  | Bus.Service
  | BlobStore.Service
  | Plugin.Service
  | PluginHooks.Service
  | Config.Service
  | Flag.Service
  | Command.Service
  | App.Service

export interface PluginConfigApp extends EventBusApp {
  readonly runPluginConfig: <A, E>(effect: Effect.Effect<A, E, PluginConfigServices>) => Promise<A>
  readonly configDir?: string
}

const liveClock = Clock.Clock.defaultValue()

function makeDeterministicClock(startMs: number): Clock.Clock {
  let now = startMs
  return {
    currentTimeMillisUnsafe: () => {
      now += 1
      return now
    },
    currentTimeMillis: Effect.sync(() => {
      now += 1
      return now
    }),
    currentTimeNanosUnsafe: () => {
      now += 1
      return BigInt(now) * 1_000_000n
    },
    currentTimeNanos: Effect.sync(() => {
      now += 1
      return BigInt(now) * 1_000_000n
    }),
    monotonicTimeNanosUnsafe: () => liveClock.monotonicTimeNanosUnsafe(),
    monotonicTimeNanos: liveClock.monotonicTimeNanos,
    sleep: (duration) => liveClock.sleep(duration),
  }
}

export class PluginConfigHandle implements PluginConfigApp {
  private runtime: ManagedRuntime.ManagedRuntime<PluginConfigServices, never> | undefined
  private restarting: Promise<void> | undefined
  private readonly inFlight = new Set<Promise<unknown>>()
  readonly blobDataDir: string
  readonly configDir: string
  private readonly projectDir: string

  private constructor(
    private readonly db: PersistentDatabase,
    private readonly tempDir: string,
  ) {
    this.blobDataDir = path.join(tempDir, "data")
    this.configDir = path.join(tempDir, "config")
    this.projectDir = path.join(tempDir, "project")
  }

  static async open(): Promise<PluginConfigHandle> {
    const db = await openPersistentDatabase()
    const tempDir = await mkdtemp(path.join(tmpdir(), "opencode-plugin-config-"))
    await mkdir(path.join(tempDir, "project"), { recursive: true })
    await mkdir(path.join(tempDir, "config"), { recursive: true })
    await mkdir(path.join(tempDir, "home"), { recursive: true })
    const handle = new PluginConfigHandle(db, tempDir)
    handle.start()
    return handle
  }

  private start() {
    const ref = Location.Ref.make({ directory: AbsolutePath.make(this.projectDir) })
    const layer = makePluginTestLayer(undefined, undefined, [
      this.db.replacement,
      Bus.node.replace(Bus.configured({ persist: true })),
      Global.node.replace(
        Global.layerWith({
          home: path.join(this.tempDir, "home"),
          data: this.blobDataDir,
          config: this.configDir,
          cache: path.join(this.tempDir, "cache"),
          state: path.join(this.tempDir, "state"),
          tmp: path.join(this.tempDir, "tmp"),
          bin: path.join(this.tempDir, "bin"),
          log: path.join(this.tempDir, "log"),
          repos: path.join(this.tempDir, "repos"),
        }),
      ),
      Location.node.replace(Layer.succeed(Location.Service, Location.Service.of(location(ref)))),
      Watcher.node.replace(Watcher.testLayer),
      App.node.replace(App.layer({ channel: "latest" })),
      Config.node.replace(Config.configured({ project: false, system: false, claude: false })),
    ]).pipe(
      Layer.provide(Layer.succeed(Flag.Overrides, undefined)),
      Layer.provideMerge(Layer.succeed(Clock.Clock, makeDeterministicClock(1_700_000_000_000))),
    )
    this.runtime = ManagedRuntime.make(layer as Layer.Layer<PluginConfigServices>)
  }

  private current(): ManagedRuntime.ManagedRuntime<PluginConfigServices, never> {
    if (!this.runtime) throw new Error("PluginConfigHandle is closed")
    return this.runtime
  }

  private async runOnCurrent<A, E>(effect: Effect.Effect<A, E, PluginConfigServices>): Promise<A> {
    while (this.restarting) await this.restarting
    const promise = this.current().runPromise(effect)
    this.inFlight.add(promise)
    try {
      return await promise
    } finally {
      this.inFlight.delete(promise)
    }
  }

  runEventBus<A, E>(effect: Effect.Effect<A, E, Database.Service | Bus.Service>): Promise<A> {
    return this.runOnCurrent(effect)
  }

  runBlobStore<A, E>(effect: Effect.Effect<A, E, Database.Service | BlobStore.Service>): Promise<A> {
    return this.runOnCurrent(effect)
  }

  runPluginConfig<A, E>(effect: Effect.Effect<A, E, PluginConfigServices>): Promise<A> {
    return this.runOnCurrent(effect)
  }

  async restart(): Promise<void> {
    while (this.restarting) await this.restarting
    const task = (async () => {
      if (this.inFlight.size > 0) {
        await Promise.allSettled([...this.inFlight])
      }
      const current = this.runtime
      this.runtime = undefined
      if (current) await current.dispose()
      this.start()
    })()
    this.restarting = task
    try {
      await task
    } finally {
      if (this.restarting === task) this.restarting = undefined
    }
  }

  async close(): Promise<void> {
    const current = this.runtime
    this.runtime = undefined
    if (current) await current.dispose()
    await this.db.close()
    await rm(this.tempDir, { recursive: true, force: true })
  }
}

export function openPluginConfigApp(): Promise<PluginConfigHandle> {
  return PluginConfigHandle.open()
}
