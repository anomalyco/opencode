export * as Machines from "./machines.js"

import { Info, type InviteReach, Name, Status } from "@opencode/schema/machine"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { createHash, randomBytes } from "node:crypto"
import { eq } from "drizzle-orm"
import { Cause, Clock, Context, Effect, Exit, Fiber, Layer, Option, Schema, Scope, Semaphore } from "effect"
import { Database } from "../database/database.js"
import { isUniqueViolation } from "../database/errors.js"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import { EnvironmentHost } from "../environment/host.js"
import { Environment } from "../environment/index.js"
import { NotFound } from "../environment/path.js"
import { KV } from "../kv.js"
import { Identity } from "./identity.js"
import { Machine } from "./index.js"
import { Join } from "./join.js"
import { LocalForward } from "./local-forward.js"
import { MachineTable } from "./sql.js"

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

export class AlreadyPaired extends Schema.TaggedError<AlreadyPaired>()("Machines.AlreadyPaired", {
  machine: Environment.ID,
}) {
  override get message() {
    return `${JSON.stringify(this.machine)} is already paired. Use replace to pair it again.`
  }
}

export class JoinTooLong extends Schema.TaggedError<JoinTooLong>()("Machines.JoinTooLong", {
  length: Schema.Int,
}) {
  override get message() {
    return `Join string is ${this.length} characters, exceeding the ${Join.MAX_LENGTH}-character limit.`
  }
}

/** One failure for every rejected join, saying nothing about which step rejected it. */
export class InvalidJoin extends Schema.TaggedError<InvalidJoin>()("Machines.InvalidJoin", {}) {
  override get message() {
    return "That join string is not valid."
  }
}

export class UnknownKey extends Schema.TaggedError<UnknownKey>()("Machines.UnknownKey", {}) {
  override get message() {
    return "No machine has that key."
  }
}

export interface InviteOptions {
  readonly reach: ReadonlyArray<InviteReach>
  /** Pairs the machine again, replacing the key its current worker holds. */
  readonly replace?: boolean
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
 * - Direct Iroh and WebSocket links stay unthrottled at 4 MiB chunks.
 * - Default n0 public relays (~95 KB/s) use 64 KiB chunks (64 KiB * 4/3 base64 ≈ 85 KB ≈ 0.9s, saturating 95 KB/s
 *   up to ~690ms RTT while keeping control messages interleavable) and 1 home-global bulk permit per direction.
 * - Custom Iroh relays use 256 KiB chunks and 4 home-global bulk permits per direction.
 */
export const relayPolicy = (relayed: boolean, mode: RelayMode): RelayPolicy => {
  if (!relayed) return { chunkBytes: 4 * 1024 * 1024, permits: undefined }
  if (mode === "custom") return { chunkBytes: 256 * 1024, permits: 4 }
  return { chunkBytes: 64 * 1024, permits: 1 }
}

export type PeerError = NotFound | Machine.PeerFailed | Machine.NotSent | Machine.Unknown

/** This server already has `MAX_LOCAL_FORWARDS` forwards of its own. */
export class TooManyForwards extends Schema.TaggedError<TooManyForwards>()("Machines.TooManyForwards", {}) {
  override get message() {
    return `This server already forwards ${MAX_LOCAL_FORWARDS} ports; end one with machine.unforward first.`
  }
}

export type ForwardError =
  | PeerError
  | Machine.ForwardUnsupported
  | Machine.ChannelsUnannounced
  | LocalForward.ListenFailed
  | TooManyForwards

export type UpdateError =
  | NotFound
  | Machine.InvalidVersion
  | Machine.UpdateFailed
  | Machine.UpdateTimeout
  | Machine.NotSent
  | Machine.Unknown

export interface Interface {
  /** Makes the machine known for good, returning its validated ID. Its live state is whatever its next connection reports. */
  readonly add: (name: string) => Effect.Effect<Environment.ID, InvalidName | AlreadyExists>
  /**
   * Forgets the machine and ends it, failing what waits on it as `NotFound` and its processes at once. False when there
   * was no such machine.
   */
  readonly remove: (id: Environment.ID) => Effect.Effect<boolean>
  readonly list: () => Effect.Effect<ReadonlyArray<Info>>
  /** The machine's environment, connected or not: calls on an offline machine fail with `NotSent`. */
  readonly get: (id: Environment.ID) => Effect.Effect<Environment.Interface, NotFound>
  /** Whether file paths on `id` ignore case by default, from its newest hello; `undefined` when unknown or before any hello. */
  readonly caseInsensitive: (id: Environment.ID) => boolean | undefined
  /** Records whether this home's Iroh endpoint uses n0's public relays or custom relay servers. */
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
  /** Prints one join string for this machine, good once and for five minutes. A second invite replaces the first. */
  readonly invite: (
    id: Environment.ID,
    options: InviteOptions,
  ) => Effect.Effect<string, NotFound | AlreadyPaired | JoinTooLong | Identity.InvalidKey>
  /** Pairs the machine holding the secret's join string with `key` and returns its id. The secret is spent either way. */
  readonly join: (input: {
    readonly secret: Uint8Array
    readonly key: Uint8Array
  }) => Effect.Effect<Environment.ID, InvalidJoin>
  /** The machine a paired worker's key belongs to, for its next connection. */
  readonly identify: (key: Uint8Array) => Effect.Effect<Environment.ID, UnknownKey>
  /**
   * Copies one file from one machine to another over a peer link between their workers, which it opens when there is
   * none. The receiving worker writes only the path the home named, and only a file the sender presents its token for.
   */
  readonly copy: (from: File, to: File) => Effect.Effect<void, PeerError>
  /**
   * Maps `from`'s loopback port to `to`'s, returning the forward's id: over the two machines' peer link, or, when `from`
   * is this server (`Environment.localID`), from a listener on this server's loopback over `to`'s link, until `to` goes
   * offline, is removed, or reconnects with a worker that cannot take forwards.
   */
  readonly forward: (from: Port, to: Port) => Effect.Effect<string, ForwardError>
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
const KEY_BYTES = 32
/** How long a printed join string stays good. */
export const INVITE_TTL = 5 * 60 * 1000
/** The most forwards this server listens for at once. */
export const MAX_LOCAL_FORWARDS = 32
/** How long removing a machine waits for the machine that stays to close their link: the removal is already done. */
const PEER_CLOSE_WAIT = "5 seconds"
/** Where a pending join string waits in KV, one entry per machine: `machine.invite:<id>`. */
const INVITE_PREFIX = "machine.invite:"
const inviteKey = (id: Environment.ID) => `${INVITE_PREFIX}${id}`
/** What the home remembers about one printed join string: only the secret's hash, never the secret. */
const Invitation = Schema.Struct({
  hash: Schema.String,
  expires: Schema.Finite,
  replace: Schema.Boolean,
})
const decodeInvitation = Schema.decodeUnknownOption(Invitation)
const digest = (secret: Uint8Array) => createHash("sha256").update(secret).digest("base64url")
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
    const db = (yield* Database.Service).db
    const host = yield* EnvironmentHost.Service
    const identity = yield* Identity.Service
    const kv = yield* KV.Service
    // The work under each name's lock is uninterruptible, so an interruption, such as a dropped connection mid-join,
    // never leaves a row written without memory updated to match; waiting for the lock stays interruptible.
    const locks = KeyedMutex.makeUnsafe<Environment.ID>()
    // Known names are read once per process; a machine another process adds or removes in the shared database shows up
    // here on restart, as with process-local session execution until clustering. Live connections stay in the dialling process.
    const rows = yield* db
      .select({ id: MachineTable.id, key: MachineTable.key })
      .from(MachineTable)
      .all()
      .pipe(Effect.orDie)
    // One instance per known id for the life of the process: its running processes must survive reconnects.
    const instances = new Map<Environment.ID, Machine.Interface>(rows.map((row) => [row.id, Machine.make(row.id)]))
    // Keys are the one durable part of pairing, read here and written by `join`, so `identify` answers from memory.
    const keys = new Map<Environment.ID, string>(
      rows.flatMap((row) => (row.key === null ? [] : [[row.id, row.key] as const])),
    )
    // Pending invitations live in KV, not memory: a Durable Object evicted or a server restarted between printing a
    // join string and receiving its worker must still honour it. One entry per name, holding only the secret's hash.
    // This lock serializes inviting, redeeming, and removing one name's entry; `locks` still serializes the pairing
    // itself, so an invite can land mid-join, as it always could, without either join string being spent twice.
    const inviteLocks = KeyedMutex.makeUnsafe<Environment.ID>()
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
    // A forward between two machines lives on their workers, revoked by its token; one from this server lives here, and
    // `close` stops its listener.
    const forwards = new Map<
      string,
      | { readonly from: Machine.Interface; readonly to: Machine.Interface; readonly token: string }
      | { readonly to: Machine.Interface; readonly close: Effect.Effect<void> }
    >()
    let localForwards = 0
    const scope = yield* Effect.scope

    const isRelayed = (id: Environment.ID) => {
      const current = instances.get(id)?.status()
      return (
        current?._tag === "Connected" &&
        current.connection?.type === "iroh" &&
        current.connection.route?.path === "relayed"
      )
    }

    const status = (id: Environment.ID, current: Machine.Status): Status => {
      if (current._tag === "Connected") {
        const online = {
          type: "online",
          os: current.hello.os,
          arch: current.hello.arch,
          ...(current.hello.version === undefined ? {} : { version: current.hello.version }),
        } as const
        return current.connection ? { ...online, connection: current.connection } : online
      }
      if (current._tag === "Refused") return { type: "incompatible", reason: current.reason }
      return keys.has(id) ? { type: "offline" } : { type: "unpaired" }
    }

    const revoke = (machine: Machine.Interface, grant: string) =>
      machine.peer({ type: "peer-revoke", token: grant }).pipe(Effect.timeout(PEER_CLOSE_WAIT), Effect.ignore)

    const paired = (id: Environment.ID) =>
      Effect.gen(function* () {
        const machine = instances.get(id)
        if (!machine) return yield* new NotFound({ machine: id })
        const key = keys.get(id)
        if (!key) return yield* new Machine.PeerFailed({ machine: id, reason: "not paired" })
        return { machine, key }
      })

    /** Whether both ends of `shared` are still the machines, wearing the keys, that its link was made for. */
    const unchanged = (shared: SharedLink) =>
      instances.get(shared.fromID) === shared.from &&
      instances.get(shared.toID) === shared.to &&
      keys.get(shared.fromID) === shared.fromKey &&
      keys.get(shared.toID) === shared.toKey

    /** The error for a link whose ends changed while it was being made: a removed machine, or one paired again. */
    const changed = (shared: SharedLink) => {
      const missing = [shared.fromID, shared.toID].find((id) => !instances.has(id))
      if (missing) return new NotFound({ machine: missing })
      const repaired =
        instances.get(shared.fromID) !== shared.from || keys.get(shared.fromID) !== shared.fromKey
          ? shared.fromID
          : shared.toID
      return new Machine.PeerFailed({ machine: repaired, reason: "the machine was paired again while linking" })
    }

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
              // Any worker reply is final (including `ok: false` from a worker built without Iroh); keep the link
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

    // Listens on this server for the life of a scope of its own, which `machine.unforward` closes, or the machine's going
    // offline (lost or removed) does, or its connection being replaced by one that cannot take forwards. Each connection
    // opens its channel on the machine's connection at the time, so the listener outlives a link replaced by another.
    const forwardLocal = (port: number, to: Port) =>
      Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          if (!host.available || !Number.isInteger(port) || port < 1 || port > 65_535)
            return yield* new LocalForward.ListenFailed({
              host: LocalForward.HOSTS[0],
              port,
              reason: host.available ? "ports run from 1 to 65535" : "this server has no local network",
            })
          const machine = instances.get(to.machine)
          if (!machine) return yield* new NotFound({ machine: to.machine })
          yield* restore(machine.forwardable)
          if (localForwards >= MAX_LOCAL_FORWARDS) return yield* new TooManyForwards()
          localForwards++
          const own = yield* Scope.fork(scope)
          yield* Scope.addFinalizer(
            own,
            Effect.sync(() => localForwards--),
          )
          const open = () =>
            machine
              .forward(to.port)
              .pipe(
                Effect.tapError((error) =>
                  Effect.logWarning(
                    `Forward from local:${port} to ${to.machine}:${to.port} could not open a connection: ${error.message}`,
                  ),
                ),
              )
          yield* restore(LocalForward.listen(port, open)).pipe(
            Scope.provide(own),
            Effect.onError(() => Scope.close(own, Exit.void)),
          )
          const id = crypto.randomUUID()
          // Each time the connection changes, the new one must still take forwards; an offline machine, or one now
          // served by an older worker, ends the forward.
          const offline = yield* Effect.forkIn(
            Effect.forever(machine.detached.pipe(Effect.andThen(machine.forwardable))).pipe(
              Effect.ignore,
              Effect.andThen(Effect.sync(() => forwards.delete(id))),
              Effect.andThen(Scope.close(own, Exit.void)),
            ),
            scope,
          )
          forwards.set(id, {
            to: machine,
            close: Fiber.interrupt(offline).pipe(Effect.andThen(Scope.close(own, Exit.void))),
          })
          return id
        }),
      )

    const forgetForwards = (machine: Machine.Interface | undefined) => {
      if (!machine) return
      // A forward from this server needs nothing more: the machine going offline closes it.
      forwards.forEach((forward, key) => {
        if (forward.to === machine || ("from" in forward && forward.from === machine)) forwards.delete(key)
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

    // The machine a secret's hash was printed for, if any. Only a first look: the entry is read again, under the name's
    // invitation lock, before it is spent. Corrupt entries are ignored, and expired ones are forgotten now rather than
    // waiting for a redemption that can only fail. Every removal re-reads the entry under its lock, so a fresh invite
    // for the same name is never deleted by a stale scan.
    const findInvitation = (hash: string) =>
      Effect.gen(function* () {
        const now = yield* Clock.currentTimeMillis
        let after: string | undefined
        for (;;) {
          const page = yield* kv.scan({ prefix: INVITE_PREFIX, limit: 1000, after })
          for (const entry of page.entries) {
            const invitation = decodeInvitation(entry.value)
            if (Option.isNone(invitation)) continue
            const id = Environment.ID.make(entry.key.slice(INVITE_PREFIX.length))
            if (invitation.value.expires <= now) {
              yield* inviteLocks.withLock(id)(
                Effect.gen(function* () {
                  const current = decodeInvitation(yield* kv.get(inviteKey(id)))
                  if (Option.isSome(current) && current.value.expires <= now) yield* kv.remove(inviteKey(id))
                }).pipe(Effect.uninterruptible),
              )
              continue
            }
            if (invitation.value.hash === hash) return id
          }
          if (page.next === undefined) return undefined
          after = page.next
        }
      })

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
            if (!unchanged(shared)) {
              yield* endPair(shared, next)
              return yield* changed(shared)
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
            if (instances.has(id)) return yield* new AlreadyExists({ machine: id })
            const inserted = yield* db
              .insert(MachineTable)
              .values({ id, time_created: yield* Clock.currentTimeMillis })
              .onConflictDoNothing()
              .returning({ id: MachineTable.id })
              .get()
              .pipe(Effect.orDie)
            // A row another process wrote is still a known machine, so it is taken into memory either way.
            instances.set(id, Machine.make(id))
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
              const machine = instances.get(id)
              if (!machine) return false
              yield* db.delete(MachineTable).where(eq(MachineTable.id, id)).run().pipe(Effect.orDie)
              // Forget the machine before its join string, so an invite that still saw it is cleaned up by the delete
              // below instead of leaving a join string for a name that no longer exists.
              keys.delete(id)
              instances.delete(id)
              endedLinks.delete(machine)
              machine.close(new NotFound({ machine: id }))
              yield* inviteLocks.withLock(id)(kv.remove(inviteKey(id)))
              forgetForwards(machine)
              // Record before leaving the uninterruptible block so an interrupt cannot drop revocation of peer links.
              closing.push(...recordEndedLinks(takeLinks(id)))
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
        return [...instances]
          .sort(([left], [right]) => left.localeCompare(right))
          .map(([id, machine]) => ({ id, status: status(id, machine.status()) }))
      }),
      get: Effect.fn("Machines.get")(function* (id) {
        const machine = instances.get(id)
        if (!machine) return yield* new NotFound({ machine: id })
        return machine.environment
      }),
      caseInsensitive: (id) => instances.get(id)?.caseInsensitive(),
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
        const machine = instances.get(id)
        if (!machine) return yield* new NotFound({ machine: id })
        // The handshake proved a worker key. A key replaced since then proves a worker that is no longer this machine,
        // even when it got past the handshake before the replacement.
        if (connection.key !== undefined && keys.get(id) !== connection.key) return yield* new UnknownKey()
        // A worker that was away through a close this home made may still hold the link (including a link that was
        // still pending when it disconnected, so absent from `hello.links`): replay every unanswered close and
        // forget each once the worker answers.
        const pending = endedLinks.get(machine)
        yield* machine.connect(connection, {
          closeLinks: pending ? [...pending] : [],
          linkClosed: (link) => forgetEndedLink(machine, link),
        })
      }),
      refuse: Effect.fn("Machines.refuse")(function* (id, reason) {
        instances.get(id)?.refuse(reason)
      }),
      ready: Effect.fn("Machines.ready")(function* (id) {
        const machine = instances.get(id)
        if (!machine) return yield* new NotFound({ machine: id })
        yield* machine.connected
      }),
      invite: Effect.fn("Machines.invite")(function* (id, options) {
        // The yields come first, so only the checks and the `set` below hold the name's invitation lock.
        const home = yield* identity.publicKey()
        const now = yield* Clock.currentTimeMillis
        const secret = randomBytes(SECRET_BYTES)
        const expires = now + INVITE_TTL
        const join = Join.encode({ v: 1, home, secret, expires, reach: options.reach })
        yield* inviteLocks.withLock(id)(
          Effect.gen(function* () {
            if (!instances.has(id)) return yield* new NotFound({ machine: id })
            if (keys.has(id) && !options.replace) return yield* new AlreadyPaired({ machine: id })
            if (join.length > Join.MAX_LENGTH) return yield* new JoinTooLong({ length: join.length })
            yield* kv.set(inviteKey(id), { hash: digest(secret), expires, replace: options.replace === true })
          }).pipe(Effect.uninterruptible),
        )
        return join
      }),
      join: Effect.fn("Machines.join")(function* (input) {
        // Only an Ed25519 public key is ever stored as a machine's key. The secret is not spent on a malformed call.
        if (input.key.length !== KEY_BYTES) return yield* new InvalidJoin()
        const hash = digest(input.secret)
        const id = yield* findInvitation(hash)
        if (id === undefined) return yield* new InvalidJoin()
        const key = Buffer.from(input.key).toString("base64url")
        const closing: Array<EndingLink> = []
        yield* locks
          .withLock(id)(
            Effect.gen(function* () {
              const invitation = yield* inviteLocks.withLock(id)(
                Effect.gen(function* () {
                  const stored = decodeInvitation(yield* kv.get(inviteKey(id)))
                  // Read again under the name's invitation lock: an invite or removal since the scan invalidates this.
                  if (Option.isNone(stored) || stored.value.hash !== hash) return yield* new InvalidJoin()
                  // Spent on the try, not on success: one join string pairs one worker, whatever happens next.
                  yield* kv.remove(inviteKey(id))
                  return stored.value
                }).pipe(Effect.uninterruptible),
              )
              const now = yield* Clock.currentTimeMillis
              if (now >= invitation.expires) return yield* new InvalidJoin()
              if (keys.has(id) && !invitation.replace) return yield* new InvalidJoin()
              if ([...keys].some(([other, stored]) => stored === key && other !== id)) return yield* new InvalidJoin()
              const written = yield* db
                .update(MachineTable)
                .set({ key })
                .where(eq(MachineTable.id, id))
                .returning({ id: MachineTable.id })
                .get()
                // Two names writing one key at the same instant are refused by the unique index, as any other join is.
                .pipe(
                  Effect.catchIf(isUniqueViolation, () => Effect.succeed(undefined)),
                  Effect.orDie,
                )
              if (!written) return yield* new InvalidJoin()
              const previous = keys.get(id)
              keys.set(id, key)
              // A replaced key is another worker: the one the old key proved is disconnected, and nothing it held survives
              // into the machine the new key pairs. An unchanged key is the same worker re-pairing itself, left alone.
              if (previous === undefined || previous === key) return
              const machine = instances.get(id)
              machine?.disconnect(new Machine.Unknown({ machine: id }))
              forgetForwards(machine)
              // Record before leaving the uninterruptible block so an interrupt cannot drop revocation of peer links.
              closing.push(...recordEndedLinks(takeLinks(id)))
            }).pipe(Effect.uninterruptible),
          )
          .pipe(Effect.ensuring(Effect.suspend(() => endLinks(closing))))
        return id
      }),
      identify: Effect.fn("Machines.identify")(function* (key) {
        const encoded = Buffer.from(key).toString("base64url")
        const paired = [...keys].find(([, stored]) => stored === encoded)
        if (!paired) return yield* new UnknownKey()
        return paired[0]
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
        if (from.machine === Environment.localID) return yield* forwardLocal(from.port, to)
        const shared = yield* link(from.machine, to.machine)
        const grant = token()
        const stillMine = yield* Effect.gen(function* () {
          yield* shared.to.peer({ type: "peer-allow", link: shared.id, token: grant, port: to.port })
          yield* shared.from.peer({ type: "peer-forward", link: shared.id, token: grant, port: from.port })
          return unchanged(shared)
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
        if (!stillMine) {
          yield* Effect.all(
            [shared.to, shared.from].map((machine) => revoke(machine, grant)),
            { concurrency: "unbounded", discard: true },
          )
          yield* endPair(shared, shared.id)
          return yield* changed(shared)
        }
        const id = crypto.randomUUID()
        forwards.set(id, { from: shared.from, to: shared.to, token: grant })
        return id
      }),
      unforward: Effect.fn("Machines.unforward")(function* (id) {
        const forward = forwards.get(id)
        if (!forward) return false
        forwards.delete(id)
        if ("close" in forward) {
          yield* forward.close
          return true
        }
        yield* Effect.all(
          [forward.from, forward.to].map((side) => revoke(side, forward.token)),
          { concurrency: "unbounded" },
        )
        return true
      }),
      update: Effect.fn("Machines.update")(function* (id, options) {
        const machine = instances.get(id)
        if (!machine) return yield* new NotFound({ machine: id })
        return yield* machine.update(options)
      }),
    })
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [Database.node, EnvironmentHost.node, Identity.node, KV.node],
})
