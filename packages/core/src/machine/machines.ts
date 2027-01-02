export * as Machines from "./machines.js"

import { Info, Name, Status } from "@opencode/schema/machine"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { and, eq, isNotNull } from "drizzle-orm"
import { Context, Effect, Layer, Schema, Semaphore } from "effect"
import { Database } from "../database/database.js"
import { Devices } from "../device/devices.js"
import { DeviceTable } from "../device/sql.js"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import { Environment } from "../environment/index.js"
import { NotFound } from "../environment/path.js"
import { Machine } from "./index.js"

export { Info, Name, NotFound, Status }

export class InvalidName extends Schema.TaggedError<InvalidName>()("Machines.InvalidName", {
  name: Schema.String,
}) {
  override get message() {
    return `${JSON.stringify(this.name)} is not a machine name. Use lowercase letters, digits and hyphens, starting with a letter, 2 to 63 characters, and not "local".`
  }
}

export class UnknownKey extends Schema.TaggedError<UnknownKey>()("Machines.UnknownKey", {}) {
  override get message() {
    return "No machine has that key."
  }
}

export interface RelayPolicy {
  readonly chunkBytes: number
  readonly permits: number | undefined
}

export interface TransferPolicy {
  readonly relayed: () => boolean
  readonly chunkBytes: () => number
  readonly gateRead: <A, E, R>(effect: Effect.Effect<A, E, R>) => Effect.Effect<A, E, R>
  readonly gateWrite: <A, E, R>(effect: Effect.Effect<A, E, R>) => Effect.Effect<A, E, R>
}

/**
 * Throughput and concurrency policy for chunked transfers routed through this home:
 * - Direct links stay unthrottled at 4 MiB chunks.
 * - Relayed links use 256 KiB chunks and 4 home-global bulk permits per direction.
 */
export const relayPolicy = (relayed: boolean): RelayPolicy =>
  relayed ? { chunkBytes: 256 * 1024, permits: 4 } : { chunkBytes: 4 * 1024 * 1024, permits: undefined }

export interface Interface {
  readonly list: () => Effect.Effect<ReadonlyArray<Info>>
  /** The machine's environment, connected or not: calls on an offline machine fail with `NotSent`. */
  readonly get: (id: Environment.ID) => Effect.Effect<Environment.Interface, NotFound>
  /** Whether file paths on `id` ignore case by default, from its newest hello; `undefined` when unknown or before any hello. */
  readonly caseInsensitive: (id: Environment.ID) => boolean | undefined
  /** Number of currently running processes tracked on worker `id`, or 0 when offline/unknown. */
  readonly runningProcesses: (id: Environment.ID) => number
  /**
   * Chunk sizing and home-global bulk gating for a transfer involving `source` and/or `target`.
   * Re-evaluates live path state on every call so mid-transfer route changes take effect.
   */
  readonly transferPolicy: (input: {
    readonly source?: Environment.ID
    readonly target?: Environment.ID
  }) => TransferPolicy
  /**
   * Serves one worker's connection as the machine `id` until it is lost or replaced. `id` is the one the link's handshake
   * proved, never one the worker named, and a connection that proved a key the machine no longer wears is refused.
   */
  readonly connect: (id: Environment.ID, connection: Machine.Connection) => Effect.Effect<void, NotFound | UnknownKey>
  /** Records why the machine's worker was refused, until it next connects. */
  readonly refuse: (id: Environment.ID, reason: Machine.Refusal) => Effect.Effect<void>
  /** Succeeds while the machine's worker is connected, otherwise fails with `NotSent` saying why it is not. */
  readonly ready: (id: Environment.ID) => Effect.Effect<void, NotFound | Machine.NotSent>
  /** The machine a paired worker's key belongs to, for its next connection. */
  readonly identify: (key: Uint8Array) => Effect.Effect<Environment.ID, UnknownKey>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Machines") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const database = yield* Database.Service
    const db = database.db
    const devices = yield* Devices.Service
    const locks = KeyedMutex.makeUnsafe<Environment.ID>()
    // Live runtime handles only, created lazily per known worker_name: running processes must survive reconnects.
    const instances = new Map<Environment.ID, Machine.Interface>()
    // Home-global gates per direction for relayed bulk transfers so parallel uploads or downloads over the shared
    // home relay connection do not stack bufferbloat onto idle bystander workers (separate per direction so a
    // relayed->relayed copy cannot self-contend).
    const relayPermits = relayPolicy(true).permits
    const relayReadGate = relayPermits === undefined ? undefined : Semaphore.makeUnsafe(relayPermits)
    const relayWriteGate = relayPermits === undefined ? undefined : Semaphore.makeUnsafe(relayPermits)

    const findWorker = (id: Environment.ID) =>
      db
        .select({
          id: DeviceTable.id,
          worker_name: DeviceTable.worker_name,
          worker_key: DeviceTable.worker_key,
        })
        .from(DeviceTable)
        .where(eq(DeviceTable.worker_name, id))
        .get()
        .pipe(Effect.orDie)

    const instanceFor = (id: Environment.ID) => {
      const existing = instances.get(id)
      if (existing) return existing
      const created = Machine.make(id)
      instances.set(id, created)
      return created
    }

    const requireWorker = (id: Environment.ID) =>
      Effect.gen(function* () {
        const row = yield* findWorker(id)
        if (!row) return yield* new NotFound({ machine: id })
        return { row, machine: instanceFor(id) }
      })

    const isRelayed = (id: Environment.ID) => {
      const current = instances.get(id)?.status()
      return (
        current?._tag === "Connected" &&
        current.connection?.type === "p2p" &&
        current.connection.route?.path === "relayed"
      )
    }

    const status = (current: Machine.Status | undefined): Status => {
      if (current?._tag === "Connected") {
        const online = {
          type: "online",
          os: current.hello.os,
          arch: current.hello.arch,
          ...(current.hello.version === undefined ? {} : { version: current.hello.version }),
        } as const
        return current.connection ? { ...online, connection: current.connection } : online
      }
      if (current?._tag === "Refused") return { type: "incompatible", reason: current.reason }
      return { type: "offline" }
    }

    const evictWorker = (id: Environment.ID) =>
      locks.withLock(id)(
        Effect.sync(() => {
          const machine = instances.get(id)
          if (!machine) return
          instances.delete(id)
          machine.close(new NotFound({ machine: id }))
        }).pipe(Effect.uninterruptible),
      )

    const disconnectWorker = (id: Environment.ID) =>
      locks.withLock(id)(
        Effect.sync(() => {
          instances.get(id)?.disconnect(new Machine.Unknown({ machine: id }))
        }).pipe(Effect.uninterruptible),
      )

    const unsubRevoke = devices.onRevoke((event) => {
      if (event.kind === "worker") {
        const id = Environment.ID.make(event.id)
        return event.replaced ? disconnectWorker(id) : evictWorker(id)
      }
      if (event.kind === "client" && event.workerId) {
        return evictWorker(Environment.ID.make(event.workerId))
      }
    })
    yield* Effect.addFinalizer(() => Effect.sync(unsubRevoke))

    return Service.of({
      list: Effect.fn("Machines.list")(function* () {
        const rows = yield* db
          .select({ worker_name: DeviceTable.worker_name })
          .from(DeviceTable)
          .where(isNotNull(DeviceTable.worker_name))
          .all()
          .pipe(Effect.orDie)
        return rows
          .flatMap((row) => (row.worker_name === null ? [] : [row.worker_name]))
          .sort((left, right) => left.localeCompare(right))
          .map((id) => ({ id, status: status(instances.get(id)?.status()) }))
      }),
      get: Effect.fn("Machines.get")(function* (id) {
        return (yield* requireWorker(id)).machine.environment
      }),
      caseInsensitive: (id) => instances.get(id)?.caseInsensitive(),
      runningProcesses: (id) => instances.get(id)?.runningProcesses() ?? 0,
      transferPolicy: (input) => {
        const gate =
          (id: Environment.ID | undefined, semaphore: Semaphore.Semaphore | undefined) =>
          <A, E, R>(effect: Effect.Effect<A, E, R>): Effect.Effect<A, E, R> =>
            id === undefined || semaphore === undefined
              ? effect
              : Effect.suspend(() =>
                  isRelayed(id) ? semaphore.withPermits(1)(effect).pipe(Effect.tap(() => Effect.yieldNow)) : effect,
                )
        const relayed = () => [input.source, input.target].some((id) => id !== undefined && isRelayed(id))
        return {
          relayed,
          chunkBytes: () => relayPolicy(relayed()).chunkBytes,
          gateRead: gate(input.source, relayReadGate),
          gateWrite: gate(input.target, relayWriteGate),
        }
      },
      connect: Effect.fn("Machines.connect")(function* (id, connection) {
        const found = yield* requireWorker(id)
        // The handshake proved a worker key. A key replaced since then proves a worker that is no longer this machine,
        // even when it got past the handshake before the replacement.
        if (connection.key !== undefined && found.row.worker_key !== connection.key) return yield* new UnknownKey()
        yield* found.machine.connect(connection)
      }),
      refuse: Effect.fn("Machines.refuse")(function* (id, reason) {
        const row = yield* findWorker(id)
        if (!row) return
        instanceFor(id).refuse(reason)
      }),
      ready: Effect.fn("Machines.ready")(function* (id) {
        const found = yield* requireWorker(id)
        yield* found.machine.connected
      }),
      identify: Effect.fn("Machines.identify")(function* (key) {
        const encoded = Buffer.from(key).toString("base64url")
        const row = yield* db
          .select({ worker_name: DeviceTable.worker_name })
          .from(DeviceTable)
          .where(and(eq(DeviceTable.worker_key, encoded), isNotNull(DeviceTable.worker_name)))
          .get()
          .pipe(Effect.orDie)
        if (!row?.worker_name) return yield* new UnknownKey()
        return row.worker_name
      }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node, Devices.node] })
