export * as Machines from "./machines.js"

import { Info, Name, Status } from "@opencode/schema/machine"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { randomBytes } from "node:crypto"
import { and, eq, isNotNull } from "drizzle-orm"
import { Cause, Clock, Context, Effect, Layer, Option, Schema, Semaphore } from "effect"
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

export class AlreadyExists extends Schema.TaggedError<AlreadyExists>()("Machines.AlreadyExists", {
  machine: Environment.ID,
}) {
  override get message() {
    return `${JSON.stringify(this.machine)} is already a machine.`
  }
}

export class UnknownKey extends Schema.TaggedError<UnknownKey>()("Machines.UnknownKey", {}) {
  override get message() {
    return "No machine has that key."
  }
}

/** A file on a machine, at an absolute path. */
export interface File {
  readonly machine: Environment.ID
  readonly path: string
}

/** A port on a machine's loopback. */
export interface Port {
  readonly machine: Environment.ID
  readonly port: number
}

export type RelayMode = "public" | "custom"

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
 * - Direct blood-p2p and WebSocket links stay unthrottled at 4 MiB chunks.
 * - Default n0 public relays (~95 KB/s) use 64 KiB chunks (64 KiB * 4/3 base64 ≈ 85 KB ≈ 0.9s, saturating 95 KB/s
 *   up to ~690ms RTT while keeping control messages interleavable) and 1 home-global bulk permit per direction.
 * - Custom blood-p2p relays use 256 KiB chunks and 4 home-global bulk permits per direction.
 */
export const relayPolicy = (relayed: boolean, mode: RelayMode): RelayPolicy => {
  if (!relayed) return { chunkBytes: 4 * 1024 * 1024, permits: undefined }
  if (mode === "custom") return { chunkBytes: 256 * 1024, permits: 4 }
  return { chunkBytes: 64 * 1024, permits: 1 }
}

export type PeerError = NotFound | Machine.PeerFailed | Machine.NotSent | Machine.Unknown

export type UpdateError =
  | NotFound
  | Machine.InvalidVersion
  | Machine.UpdateFailed
  | Machine.UpdateTimeout
  | Machine.NotSent
  | Machine.Unknown

export interface Interface {
  /** Makes an unpaired worker machine known in the `device` table, returning its validated ID. */
  readonly add: (name: string) => Effect.Effect<Environment.ID, InvalidName | AlreadyExists>
  /**
   * Forgets the machine (or unlinks it from a paired client row) and ends its live runtime, failing what waits on it
   * as `NotFound` and its processes at once. False when there was no such machine.
   */
  readonly remove: (id: Environment.ID) => Effect.Effect<boolean>
  readonly list: () => Effect.Effect<ReadonlyArray<Info>>
  /** The machine's environment, connected or not: calls on an offline machine fail with `NotSent`. */
  readonly get: (id: Environment.ID) => Effect.Effect<Environment.Interface, NotFound>
  /** Whether file paths on `id` ignore case by default, from its newest hello; `undefined` when unknown or before any hello. */
  readonly caseInsensitive: (id: Environment.ID) => boolean | undefined
  /** Number of currently running processes tracked on worker `id`, or 0 when offline/unknown. */
  readonly runningProcesses: (id: Environment.ID) => number
  /** Records whether this home's P2P endpoint uses public relays or custom relay servers. */
  readonly configureRelays: (mode: RelayMode) => void
  /**
   * Chunk sizing and home-global bulk write gating for a transfer involving `source` and/or `target`.
   * Both methods re-evaluate live path state and relay mode on every call so mid-transfer route changes take effect.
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
  /**
   * Copies one file from one machine to another over a peer link between their workers, which it opens when there is
   * none. The receiving worker writes only the path the home named, and only a file the sender presents its token for.
   */
  readonly copy: (from: File, to: File) => Effect.Effect<void, PeerError>
  /** Maps `from`'s loopback port to `to`'s over their peer link, returning the forward's id. */
  readonly forward: (from: Port, to: Port) => Effect.Effect<string, PeerError>
  /** Ends a forward. False when there was no such forward. */
  readonly unforward: (id: string) => Effect.Effect<boolean>
  /**
   * Asks the machine's worker to update itself to `options.version` (`Machine.WORKER_VERSION` when absent) from its
   * own update source, and returns its first answer.
   */
  readonly update: (
    id: Environment.ID,
    options?: Machine.UpdateOptions,
  ) => Effect.Effect<Machine.UpdateResult, UpdateError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Machines") {}

const SECRET_BYTES = 32
/** How long removing a machine waits for the machine that stays to close their link: the removal is already done. */
const PEER_CLOSE_WAIT = "5 seconds"
const token = () => randomBytes(SECRET_BYTES).toString("base64url")

/** One peer link this home made between two machines, and the keys they wore when it was made. */
interface SharedLink {
  readonly id: Machine.PeerLink
  readonly fromID: Environment.ID
  readonly toID: Environment.ID
  readonly from: Machine.Interface
  readonly to: Machine.Interface
  readonly fromKey: string
  readonly toKey: string
}

/** A link another machine keeps, as the machine that has to be told it is over. */
interface EndingLink {
  readonly id: Environment.ID
  readonly machine: Machine.Interface
  readonly link: Machine.PeerLink
}

/** Whether a failed call lost its answer: the worker may still be doing what it was asked, as with a transfer's send. */
const lostAnswer = (cause: Cause.Cause<PeerError>) =>
  Option.match(Cause.findErrorOption(cause), {
    onNone: () => false,
    onSome: (error) => error._tag === "Machine.Unknown",
  })

/** Whether a forward that failed may have left its listener up: the connection was lost, or the call was interrupted. */
const maybeListening = (cause: Cause.Cause<PeerError>) => Cause.hasInterrupts(cause) || lostAnswer(cause)

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const database = yield* Database.Service
    const db = database.db
    const devices = yield* Devices.Service
    // The work under each name's lock is uninterruptible so an interruption never leaves a row removed without
    // tearing down its live runtime handle; waiting for the lock stays interruptible.
    const locks = KeyedMutex.makeUnsafe<Environment.ID>()
    // Live runtime handles only, created lazily per known worker_name: running processes must survive reconnects.
    const instances = new Map<Environment.ID, Machine.Interface>()
    // The peer link between two machines, by the pair. It counts only while both workers report it up.
    const links = new Map<string, Machine.PeerLink>()
    // Links this home ended on purpose per surviving machine, whose worker may have been away through the close.
    // A restart or a wake starts with none, so a live link it never ended is left alone when its worker reconnects.
    const endedLinks = new Map<Machine.Interface, Set<Machine.PeerLink>>()
    const linking = KeyedMutex.makeUnsafe<string>()
    // Home-global gates per direction for relayed bulk transfers so parallel uploads or downloads over the shared
    // home relay connection do not stack bufferbloat onto idle bystander workers (separate per direction so a
    // relayed->relayed copy cannot self-contend).
    const makeBulkGate = (mode: RelayMode) => {
      const permits = relayPolicy(true, mode).permits
      return permits === undefined ? undefined : Semaphore.makeUnsafe(permits)
    }
    const relayReadGates: Record<RelayMode, Semaphore.Semaphore | undefined> = {
      public: makeBulkGate("public"),
      custom: makeBulkGate("custom"),
    }
    const relayWriteGates: Record<RelayMode, Semaphore.Semaphore | undefined> = {
      public: makeBulkGate("public"),
      custom: makeBulkGate("custom"),
    }
    let relayMode: RelayMode = "public"
    const forwards = new Map<
      string,
      { readonly from: Machine.Interface; readonly to: Machine.Interface; readonly token: string }
    >()

    const findWorker = (id: Environment.ID) =>
      db
        .select({
          id: DeviceTable.id,
          worker_name: DeviceTable.worker_name,
          worker_key: DeviceTable.worker_key,
          client_key: DeviceTable.client_key,
          token_hash: DeviceTable.token_hash,
          legacy: DeviceTable.legacy,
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
        current.connection?.type === "blood-p2p" &&
        current.connection.route?.path === "relayed"
      )
    }

    const status = (workerKey: string | null, current: Machine.Status | undefined): Status => {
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
      return workerKey !== null ? { type: "offline" } : { type: "unpaired" }
    }

    const revoke = (machine: Machine.Interface, grant: string) =>
      machine.peer({ type: "peer-revoke", token: grant }).pipe(Effect.timeout(PEER_CLOSE_WAIT), Effect.ignore)

    const paired = (id: Environment.ID) =>
      Effect.gen(function* () {
        const found = yield* requireWorker(id)
        if (!found.row.worker_key) return yield* new Machine.PeerFailed({ machine: id, reason: "not paired" })
        return { machine: found.machine, key: found.row.worker_key }
      })

    /** Checks whether both ends of `shared` are still the same instances wearing the same keys; returns the error if not. */
    const checkChanged = (shared: SharedLink) =>
      Effect.gen(function* () {
        const fromRow = yield* findWorker(shared.fromID)
        if (!fromRow) return new NotFound({ machine: shared.fromID })
        const toRow = yield* findWorker(shared.toID)
        if (!toRow) return new NotFound({ machine: shared.toID })
        if (instances.get(shared.fromID) !== shared.from || fromRow.worker_key !== shared.fromKey) {
          return new Machine.PeerFailed({ machine: shared.fromID, reason: "the machine was paired again while linking" })
        }
        if (instances.get(shared.toID) !== shared.to || toRow.worker_key !== shared.toKey) {
          return new Machine.PeerFailed({ machine: shared.toID, reason: "the machine was paired again while linking" })
        }
        return undefined
      })

    /** Forgets a close this home was still waiting to deliver to `machine`, once its worker reports the link over. */
    const forgetEndedLink = (machine: Machine.Interface, link: Machine.PeerLink) => {
      const pending = endedLinks.get(machine)
      if (!pending) return
      pending.delete(link)
      if (pending.size === 0) endedLinks.delete(machine)
    }

    /** Records links whose peers must still be told they are over, skipping machines already removed. */
    const recordEndedLinks = (ending: ReadonlyArray<EndingLink>) => {
      const live: Array<EndingLink> = []
      for (const item of ending) {
        if (instances.get(item.id) !== item.machine) continue
        live.push(item)
        const pending = endedLinks.get(item.machine) ?? new Set<Machine.PeerLink>()
        pending.add(item.link)
        endedLinks.set(item.machine, pending)
      }
      return live
    }

    /**
     * Tells the machines keeping these links that they are over. Best effort, and bounded: a machine that is away learns
     * it on its next reconnect until its worker acknowledges the close.
     */
    const endLinks = (ending: ReadonlyArray<EndingLink>) =>
      Effect.suspend(() => {
        const live = recordEndedLinks(ending)
        if (live.length === 0) return Effect.void
        return Effect.all(
          live.map((item) =>
            item.machine.peer({ type: "peer-close", link: item.link }).pipe(
              // Any worker reply is final (including `ok: false` from a worker without P2P); keep the link
              // queued for reconnect only when the worker never answered (`NotSent`, `Unknown`, or timeout).
              Effect.catchTag("Machine.PeerFailed", () => Effect.void),
              Effect.tap(() => Effect.sync(() => forgetEndedLink(item.machine, item.link))),
              Effect.timeout(PEER_CLOSE_WAIT),
              Effect.ignore,
            ),
          ),
          { concurrency: "unbounded", discard: true },
        )
      }).pipe(Effect.uninterruptible)

    const endPair = (ends: Pick<SharedLink, "fromID" | "toID" | "from" | "to">, link: Machine.PeerLink) =>
      endLinks([
        { id: ends.fromID, machine: ends.from, link },
        { id: ends.toID, machine: ends.to, link },
      ])

    const forgetForwards = (machine: Machine.Interface | undefined) => {
      if (!machine) return
      forwards.forEach((forward, key) => {
        if (forward.from === machine || forward.to === machine) forwards.delete(key)
      })
    }

    /** The links `id` had, each with the machine that stays on it, taken out of the map so none is reused meanwhile. */
    const takeLinks = (id: Environment.ID) =>
      [...links].flatMap(([pair, link]): ReadonlyArray<EndingLink> => {
        const ends = pair.split(" ")
        if (!ends.includes(id)) return []
        links.delete(pair)
        return ends.flatMap((end) => {
          const other = Environment.ID.make(end)
          const machine = other === id ? undefined : instances.get(other)
          return machine ? [{ id: other, machine, link }] : []
        })
      })

    const dropInstance = (id: Environment.ID): ReadonlyArray<EndingLink> => {
      const machine = instances.get(id)
      if (machine) {
        instances.delete(id)
        endedLinks.delete(machine)
        machine.close(new NotFound({ machine: id }))
        forgetForwards(machine)
      }
      return recordEndedLinks(takeLinks(id))
    }

    const evictWorker = (id: Environment.ID) => {
      const closing: Array<EndingLink> = []
      return locks
        .withLock(id)(Effect.sync(() => closing.push(...dropInstance(id))).pipe(Effect.uninterruptible))
        .pipe(Effect.ensuring(Effect.suspend(() => endLinks(closing))), Effect.asVoid)
    }

    const disconnectWorker = (id: Environment.ID) => {
      const closing: Array<EndingLink> = []
      return locks
        .withLock(id)(
          Effect.sync(() => {
            const machine = instances.get(id)
            machine?.disconnect(new Machine.Unknown({ machine: id }))
            forgetForwards(machine)
            closing.push(...recordEndedLinks(takeLinks(id)))
          }).pipe(Effect.uninterruptible),
        )
        .pipe(Effect.ensuring(Effect.suspend(() => endLinks(closing))), Effect.asVoid)
    }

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

    // The link `from` dials and `to` accepts, reused while both still have it.
    const link = (fromID: Environment.ID, toID: Environment.ID) =>
      Effect.gen(function* () {
        if (fromID === toID)
          return yield* new Machine.PeerFailed({ machine: fromID, reason: "both ends are on the same machine" })
        const from = yield* paired(fromID)
        const to = yield* paired(toID)
        const pair = [fromID, toID].toSorted().join(" ")
        const ends = { fromID, toID, from: from.machine, to: to.machine, fromKey: from.key, toKey: to.key }
        return yield* linking.withLock(pair)(
          Effect.gen(function* () {
            const current = links.get(pair)
            if (current && from.machine.links().has(current) && to.machine.links().has(current))
              return { ...ends, id: current } satisfies SharedLink
            if (current) yield* endPair(ends, current)
            links.delete(pair)
            const next = Machine.PeerLink.make(crypto.randomUUID())
            yield* Effect.all(
              [
                to.machine.peer({ type: "peer-accept", link: next, key: from.key }),
                from.machine.peer({ type: "peer-connect", link: next, key: to.key }),
              ],
              { concurrency: "unbounded" },
            ).pipe(Effect.onError(() => endPair(ends, next)))
            const shared: SharedLink = { ...ends, id: next }
            // A removal or re-pair while the workers were being linked leaves a link nothing tracks: close it on
            // whichever of them is still there instead of keeping a zombie for a worker that no longer belongs here.
            const drift = yield* checkChanged(shared)
            if (drift) {
              yield* endPair(shared, next)
              return yield* drift
            }
            links.set(pair, next)
            return shared
          }),
        )
      })

    return Service.of({
      add: Effect.fn("Machines.add")(function* (name) {
        if (!Schema.is(Name)(name)) return yield* new InvalidName({ name })
        const id = Environment.ID.make(name)
        yield* locks.withLock(id)(
          Effect.gen(function* () {
            const inserted = yield* db
              .insert(DeviceTable)
              .values({
                id: Devices.generateDeviceId(),
                worker_name: id,
                time_created: yield* Clock.currentTimeMillis,
              })
              .onConflictDoNothing()
              .returning({ id: DeviceTable.id })
              .get()
              .pipe(Effect.orDie)
            instanceFor(id)
            if (!inserted) return yield* new AlreadyExists({ machine: id })
          }).pipe(Effect.uninterruptible),
        )
        return id
      }),
      remove: Effect.fn("Machines.remove")(function* (id) {
        const closing: Array<EndingLink> = []
        return yield* locks
          .withLock(id)(
            Effect.gen(function* () {
              const row = yield* findWorker(id)
              if (!row) {
                closing.push(...dropInstance(id))
                return false
              }
              const isClient = !row.legacy && (row.client_key !== null || row.token_hash !== null)
              if (isClient) {
                yield* db
                  .update(DeviceTable)
                  .set({ worker_name: null, worker_key: null })
                  .where(eq(DeviceTable.id, row.id))
                  .run()
                  .pipe(Effect.orDie)
              } else {
                yield* db.delete(DeviceTable).where(eq(DeviceTable.id, row.id)).run().pipe(Effect.orDie)
              }
              // Record before leaving the uninterruptible block so an interrupt cannot drop revocation of peer links.
              closing.push(...dropInstance(id))
              return true
            }).pipe(Effect.uninterruptible),
          )
          .pipe(
            // A peer link outlives the home's connection to either worker, so the machine that stays closes it: the
            // removed worker keeps no way into it, and the forwards and transfers on the link end with it.
            Effect.ensuring(Effect.suspend(() => endLinks(closing))),
          )
      }),
      list: Effect.fn("Machines.list")(function* () {
        const rows = yield* db
          .select({ worker_name: DeviceTable.worker_name, worker_key: DeviceTable.worker_key })
          .from(DeviceTable)
          .where(isNotNull(DeviceTable.worker_name))
          .all()
          .pipe(Effect.orDie)
        return rows
          .flatMap((row) => (row.worker_name === null ? [] : [{ id: row.worker_name, key: row.worker_key }]))
          .sort((left, right) => left.id.localeCompare(right.id))
          .map((row) => ({ id: row.id, status: status(row.key, instances.get(row.id)?.status()) }))
      }),
      get: Effect.fn("Machines.get")(function* (id) {
        return (yield* requireWorker(id)).machine.environment
      }),
      caseInsensitive: (id) => instances.get(id)?.caseInsensitive(),
      runningProcesses: (id) => instances.get(id)?.runningProcesses() ?? 0,
      configureRelays: (mode) => {
        relayMode = mode
      },
      transferPolicy: (input) => {
        const gate =
          (id: Environment.ID | undefined, gates: Record<RelayMode, Semaphore.Semaphore | undefined>) =>
          <A, E, R>(effect: Effect.Effect<A, E, R>): Effect.Effect<A, E, R> =>
            id === undefined
              ? effect
              : Effect.suspend(() => {
                  const semaphore = isRelayed(id) ? gates[relayMode] : undefined
                  return semaphore ? semaphore.withPermits(1)(effect).pipe(Effect.tap(() => Effect.yieldNow)) : effect
                })
        const relayed = () => [input.source, input.target].some((id) => id !== undefined && isRelayed(id))
        return {
          relayed,
          chunkBytes: () => relayPolicy(relayed(), relayMode).chunkBytes,
          gateRead: gate(input.source, relayReadGates),
          gateWrite: gate(input.target, relayWriteGates),
        }
      },
      connect: Effect.fn("Machines.connect")(function* (id, connection) {
        const found = yield* requireWorker(id)
        // The handshake proved a worker key. A key replaced since then proves a worker that is no longer this machine,
        // even when it got past the handshake before the replacement.
        if (connection.key !== undefined && found.row.worker_key !== connection.key) return yield* new UnknownKey()
        // A worker that was away through a close this home made may still hold the link (including a link that was
        // still pending when it disconnected, so absent from `hello.links`): replay every unanswered close and
        // forget each once the worker answers.
        const pending = endedLinks.get(found.machine)
        yield* found.machine.connect(connection, {
          closeLinks: pending ? [...pending] : [],
          linkClosed: (link) => forgetEndedLink(found.machine, link),
        })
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
      copy: Effect.fn("Machines.copy")(function* (from, to) {
        const shared = yield* link(from.machine, to.machine)
        const grant = token()
        yield* Effect.all(
          [
            shared.to.peer({ type: "peer-receive", link: shared.id, token: grant, path: to.path }),
            shared.from.peer({ type: "peer-send", link: shared.id, token: grant, path: from.path }),
          ],
          { concurrency: "unbounded" },
        ).pipe(
          // A lost answer is no failure: the transfer goes on between the workers. Any other way the grants fail to be
          // handed over, including an interrupted call, revokes the receive so it does not outlive the send meant for it.
          Effect.onError((cause) => (lostAnswer(cause) ? Effect.void : revoke(shared.to, grant))),
        )
      }),
      forward: Effect.fn("Machines.forward")(function* (from, to) {
        const shared = yield* link(from.machine, to.machine)
        const grant = token()
        const drift = yield* Effect.gen(function* () {
          yield* shared.to.peer({ type: "peer-allow", link: shared.id, token: grant, port: to.port })
          yield* shared.from.peer({ type: "peer-forward", link: shared.id, token: grant, port: from.port })
          return yield* checkChanged(shared)
        }).pipe(
          // A listener may already be up on either worker when the connection is lost or the call is interrupted, so
          // both ends are revoked: the grant on the far side, and the listener on the near one.
          Effect.onError((cause) =>
            Effect.all(
              (maybeListening(cause) ? [shared.to, shared.from] : [shared.to]).map((machine) => revoke(machine, grant)),
              { concurrency: "unbounded", discard: true },
            ),
          ),
        )
        // The listen was granted to a worker that no longer belongs here: nothing records a forward onto it, and a
        // listener it managed to start is taken back.
        if (drift) {
          yield* Effect.all(
            [shared.to, shared.from].map((machine) => revoke(machine, grant)),
            { concurrency: "unbounded", discard: true },
          )
          yield* endPair(shared, shared.id)
          return yield* drift
        }
        const id = crypto.randomUUID()
        forwards.set(id, { from: shared.from, to: shared.to, token: grant })
        return id
      }),
      unforward: Effect.fn("Machines.unforward")(function* (id) {
        const forward = forwards.get(id)
        if (!forward) return false
        forwards.delete(id)
        yield* Effect.all(
          [forward.from, forward.to].map((side) => revoke(side, forward.token)),
          { concurrency: "unbounded" },
        )
        return true
      }),
      update: Effect.fn("Machines.update")(function* (id, options) {
        const found = yield* requireWorker(id)
        return yield* found.machine.update(options)
      }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node, Devices.node] })