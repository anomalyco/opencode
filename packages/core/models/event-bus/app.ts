import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Clock, Effect, Layer, ManagedRuntime } from "effect"
import { openPersistentDatabase, type PersistentDatabase, type RestartableApp } from "../compose"

export interface EventBusApp extends RestartableApp {
  readonly runEventBus: <A, E>(effect: Effect.Effect<A, E, Database.Service | Bus.Service>) => Promise<A>
  readonly runBlobStore?: <A, E>(effect: Effect.Effect<A, E, Database.Service | BlobStore.Service>) => Promise<A>
  readonly blobDataDir?: string
}

type Services = Database.Service | Bus.Service | BlobStore.Service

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

export class EventBusHandle implements EventBusApp {
  private runtime: ManagedRuntime.ManagedRuntime<Services, never> | undefined
  private restarting: Promise<void> | undefined
  private readonly inFlight = new Set<Promise<unknown>>()
  readonly blobDataDir: string

  private constructor(
    private readonly db: PersistentDatabase,
    private readonly tempDir: string,
  ) {
    this.blobDataDir = path.join(tempDir, "data")
  }

  static async open(): Promise<EventBusHandle> {
    const db = await openPersistentDatabase()
    const tempDir = await mkdtemp(path.join(tmpdir(), "opencode-event-bus-"))
    const handle = new EventBusHandle(db, tempDir)
    handle.start()
    return handle
  }

  private start() {
    const layer = AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, BlobStore.node, FSUtil.node]), [
      this.db.replacement,
      Bus.node.replace(Bus.configured({ persist: true })),
      Global.node.replace(
        Global.layerWith({
          data: this.blobDataDir,
          config: path.join(this.tempDir, "config"),
          cache: path.join(this.tempDir, "cache"),
          state: path.join(this.tempDir, "state"),
          tmp: path.join(this.tempDir, "tmp"),
          bin: path.join(this.tempDir, "bin"),
          log: path.join(this.tempDir, "log"),
          repos: path.join(this.tempDir, "repos"),
        }),
      ),
    ]).pipe(Layer.provideMerge(Layer.succeed(Clock.Clock, makeDeterministicClock(1_700_000_000_000))))
    this.runtime = ManagedRuntime.make(layer as Layer.Layer<Services>)
  }

  private current(): ManagedRuntime.ManagedRuntime<Services, never> {
    if (!this.runtime) throw new Error("EventBusHandle is closed")
    return this.runtime
  }

  private async runOnCurrent<A, E>(effect: Effect.Effect<A, E, Services>): Promise<A> {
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

export function openEventBusApp(): Promise<EventBusHandle> {
  return EventBusHandle.open()
}
