export * as Machines from "./machines.js"

import { Info, type InviteReach, Name, Status } from "@opencode/schema/machine"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { createHash, randomBytes } from "node:crypto"
import { eq } from "drizzle-orm"
import { Clock, Context, Effect, Layer, Option, Result, Schema } from "effect"
import { Database } from "../database/database.js"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import { Environment } from "../environment/index.js"
import { NotFound } from "../environment/path.js"
import { KV } from "../kv.js"
import { Identity } from "./identity.js"
import { Machine } from "./index.js"
import { Join } from "./join.js"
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

export type PeerError = NotFound | Machine.PeerFailed | Machine.NotSent | Machine.Unknown

/** Why the server itself cannot be one end of a peer link. */
export const LOCAL_PEER_REASON = "the server itself is not a machine peer"

/** How a caller retries cleanup of a forward by id. */
const cleanupHint = (id: string) => `machine.unforward with id ${id}`

/**
 * A forward the home cannot confirm: a machine or key that changed, an unconfirmed revoke, or creation that never
 * returned. The id and whether creation is still in flight are values, so a caller can retry cleanup without reading
 * the message.
 */
export class ForwardUnknown extends Machine.Unknown {
  readonly forwardID: string
  readonly pending: boolean

  constructor(input: { machine: Environment.ID; forwardID: string; pending?: boolean }) {
    super({ machine: input.machine })
    this.forwardID = input.forwardID
    this.pending = input.pending ?? false
  }

  override get message() {
    if (this.pending)
      return `Forward creation may still be in progress. Cleanup was requested but cannot be confirmed; check the original workers. ID: ${this.forwardID}.`
    return `The forward's outcome is unknown. Use ${cleanupHint(this.forwardID)} to request cleanup, or with force to forget the record.`
  }
}

/** A stored forward record this home cannot read. Only `force` can forget it. */
export class ForwardRecordInvalid extends Schema.TaggedError<ForwardRecordInvalid>()("Machines.ForwardRecordInvalid", {
  forwardID: Schema.String,
}) {
  override get message() {
    return `The stored forward ${this.forwardID} cannot be read. Use machine.unforward with force to forget it.`
  }
}

export type UpdateError =
  NotFound | Machine.InvalidVersion | Machine.UpdateFailed | Machine.UpdateTimeout | Machine.NotSent | Machine.Unknown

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
  /**
   * Serves one worker's connection as the machine `id` until it is lost or replaced. `id` is the one the link's handshake
   * proved, never one the worker named.
   */
  readonly connect: (id: Environment.ID, connection: Machine.Connection) => Effect.Effect<void, NotFound>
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
  /** Maps `from`'s loopback port to `to`'s over their peer link, returning the forward's id. */
  readonly forward: (from: Port, to: Port) => Effect.Effect<string, PeerError>
  /**
   * Ends a forward. False when there was no such forward; an unconfirmed revoke keeps the id for another attempt.
   * `force` forgets the record without contacting the workers, for cleanup this home can no longer confirm.
   */
  readonly unforward: (
    id: string,
    options?: { readonly force?: boolean },
  ) => Effect.Effect<boolean, Machine.Unknown | ForwardRecordInvalid>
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
const FORWARD_PREFIX = "machine.forward:"
const forwardKey = (id: string) => `${FORWARD_PREFIX}${id}`
const pairKey = (from: Environment.ID, to: Environment.ID) => [from, to].toSorted().join(" ")
const Forward = Schema.Struct({
  from: Environment.ID,
  to: Environment.ID,
  fromKey: Schema.String,
  toKey: Schema.String,
  grant: Schema.String,
  link: Schema.optionalKey(Machine.PeerLink),
  // Records written before this field existed are still cleanable: an absent flag means creation returned.
  pending: Schema.Boolean.pipe(Schema.withDecodingDefaultKey(Effect.succeed(false))),
})
const decodeForward = Schema.decodeUnknownOption(Forward)

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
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
    const linking = KeyedMutex.makeUnsafe<string>()
    // Every entry under `prefix`, one page at a time, until `visit` returns a value. Returning `Option.none()` continues.
    const scan = <A>(prefix: string, visit: (entry: KV.Entry) => Effect.Effect<Option.Option<A>>) => {
      const page = (after?: string): Effect.Effect<A | undefined> =>
        Effect.gen(function* () {
          const result = yield* kv.scan({ prefix, limit: 1000, after })
          for (const entry of result.entries) {
            const found = yield* visit(entry)
            if (Option.isSome(found)) return found.value
          }
          if (result.next === undefined) return undefined
          return yield* page(result.next)
        })
      return page()
    }

    // A forward belongs to one peer link. Replacing that link ends its grants and listeners, so records for the
    // old link are no longer recoverable work. Records from a crashed home stay until a replacement link is opened.
    const dropStaleForwards = (fromID: Environment.ID, toID: Environment.ID, link: Machine.PeerLink) =>
      scan(FORWARD_PREFIX, (entry) =>
        Effect.gen(function* () {
          const forward = decodeForward(entry.value)
          if (
            Option.isSome(forward) &&
            pairKey(forward.value.from, forward.value.to) === pairKey(fromID, toID) &&
            forward.value.link !== link
          )
            yield* kv.remove(entry.key)
          return Option.none()
        }),
      )

    // A crash can occur before the caller receives the ID. Report records without exposing their grant tokens.
    yield* scan(FORWARD_PREFIX, (entry) =>
      Effect.logWarning(
        `Forward may still be active; use ${cleanupHint(entry.key.slice(FORWARD_PREFIX.length))} to request cleanup, or force to forget it.`,
      ).pipe(Effect.as(Option.none())),
    )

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
      machine.peer({ type: "peer-revoke", token: grant }).pipe(Effect.ignore)

    const paired = (id: Environment.ID) =>
      Effect.gen(function* () {
        const machine = instances.get(id)
        if (!machine) return yield* new NotFound({ machine: id })
        const key = keys.get(id)
        if (!key) return yield* new Machine.PeerFailed({ machine: id, reason: "not paired" })
        return { machine, key }
      })

    // The machine a secret's hash was printed for, if any. Only a first look: the entry is read again, under the name's
    // invitation lock, before it is spent. Corrupt entries are ignored, and expired ones are forgotten now rather than
    // waiting for a redemption that can only fail. Every removal re-reads the entry under its lock, so a fresh invite
    // for the same name is never deleted by a stale scan.
    const findInvitation = (hash: string) =>
      Effect.gen(function* () {
        const now = yield* Clock.currentTimeMillis
        return yield* scan(INVITE_PREFIX, (entry) =>
          Effect.gen(function* () {
            const invitation = decodeInvitation(entry.value)
            if (Option.isNone(invitation)) return Option.none()
            const id = Environment.ID.make(entry.key.slice(INVITE_PREFIX.length))
            if (invitation.value.expires <= now) {
              yield* inviteLocks.withLock(id)(
                Effect.gen(function* () {
                  const current = decodeInvitation(yield* kv.get(inviteKey(id)))
                  if (Option.isSome(current) && current.value.expires <= now) yield* kv.remove(inviteKey(id))
                }).pipe(Effect.uninterruptible),
              )
              return Option.none()
            }
            if (invitation.value.hash === hash) return Option.some(id)
            return Option.none()
          }),
        )
      })

    // The link `from` dials and `to` accepts, reused while both still have it.
    const link = (fromID: Environment.ID, toID: Environment.ID) =>
      Effect.gen(function* () {
        if (fromID === toID)
          return yield* new Machine.PeerFailed({ machine: fromID, reason: "both ends are on the same machine" })
        if (fromID === Environment.localID || toID === Environment.localID)
          return yield* new Machine.PeerFailed({
            machine: fromID === Environment.localID ? fromID : toID,
            reason: LOCAL_PEER_REASON,
          })
        const from = yield* paired(fromID)
        const to = yield* paired(toID)
        const pair = pairKey(fromID, toID)
        const id = yield* linking.withLock(pair)(
          Effect.gen(function* () {
            const current = links.get(pair)
            if (current && from.machine.links().has(current) && to.machine.links().has(current)) return current
            if (current)
              yield* Effect.all(
                [from, to].map((side) => side.machine.peer({ type: "peer-close", link: current }).pipe(Effect.ignore)),
                { concurrency: "unbounded" },
              )
            links.delete(pair)
            const next = Machine.PeerLink.make(crypto.randomUUID())
            yield* Effect.all(
              [
                to.machine.peer({ type: "peer-accept", link: next, key: from.key }),
                from.machine.peer({ type: "peer-connect", link: next, key: to.key }),
              ],
              { concurrency: "unbounded" },
            ).pipe(
              Effect.onError(() =>
                Effect.all(
                  [from, to].map((side) => side.machine.peer({ type: "peer-close", link: next }).pipe(Effect.ignore)),
                  { concurrency: "unbounded" },
                ),
              ),
            )
            links.set(pair, next)
            yield* dropStaleForwards(fromID, toID, next)
            return next
          }),
        )
        return { id, from: from.machine, to: to.machine, fromKey: from.key, toKey: to.key }
      })

    const unforward = Effect.fn("Machines.unforward")(function* (id: string, options?: { readonly force?: boolean }) {
      const key = forwardKey(id)
      const value = yield* kv.get(key)
      if (value === undefined) return false
      // The escape hatch for a record this home can no longer act on: the machine is gone, its key changed, or the
      // record is unreadable. It forgets the record only, so the caller has to check the workers.
      if (options?.force) {
        yield* kv.remove(key)
        return true
      }
      const decoded = decodeForward(value)
      if (Option.isNone(decoded)) return yield* new ForwardRecordInvalid({ forwardID: id })
      const forward = decoded.value
      // Revoke whichever ends are still the workers this record was made with. A removed machine or a replaced key is
      // skipped, because its grant must never go to the replacement, while the other end is still revoked.
      const ends = [
        { id: forward.from, key: forward.fromKey },
        { id: forward.to, key: forward.toKey },
      ]
      const paired = ends.flatMap((end) => {
        const machine = instances.get(end.id)
        return machine && keys.get(end.id) === end.key ? [{ id: end.id, machine }] : []
      })
      const skipped = ends.find((end) => !paired.some((side) => side.id === end.id))
      const results = yield* Effect.all(
        paired.map((side) => side.machine.peer({ type: "peer-revoke", token: forward.grant }).pipe(Effect.result)),
        { concurrency: "unbounded" },
      )
      const failure = results.find(Result.isFailure)
      if (failure) return yield* new ForwardUnknown({ machine: failure.failure.machine, forwardID: id })
      if (skipped) return yield* new ForwardUnknown({ machine: skipped.id, forwardID: id })
      const link = forward.link
      const live =
        link === undefined ||
        (links.get(pairKey(forward.from, forward.to)) === link &&
          paired.every((side) => side.machine.links().has(link)))
      if (forward.pending && live)
        return yield* new ForwardUnknown({ machine: forward.from, forwardID: id, pending: true })
      yield* kv.remove(key)
      return true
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
        const removed = yield* locks.withLock(id)(
          Effect.gen(function* () {
            const machine = instances.get(id)
            if (!machine) return false
            yield* db.delete(MachineTable).where(eq(MachineTable.id, id)).run().pipe(Effect.orDie)
            // Forget the machine before its join string, so an invite that still saw it is cleaned up by the delete
            // below instead of leaving a join string for a name that no longer exists.
            keys.delete(id)
            instances.delete(id)
            machine.close(new NotFound({ machine: id }))
            yield* inviteLocks.withLock(id)(kv.remove(inviteKey(id)))
            return true
          }).pipe(Effect.uninterruptible),
        )
        if (!removed) return false
        // A peer link outlives the home's connection to either worker, so the machine that stays closes it: the removed
        // worker keeps no way into it, and the forwards and transfers on the link end with it.
        const closing = [...links].flatMap(([pair, link]) => {
          const ends = pair.split(" ")
          if (!ends.includes(id)) return []
          links.delete(pair)
          return ends.flatMap((end) => {
            const other = end === id ? undefined : instances.get(Environment.ID.make(end))
            return other
              ? [other.peer({ type: "peer-close", link }).pipe(Effect.timeout(PEER_CLOSE_WAIT), Effect.ignore)]
              : []
          })
        })
        yield* Effect.all(closing, { concurrency: "unbounded", discard: true })
        return true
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
      connect: Effect.fn("Machines.connect")(function* (id, connection) {
        const machine = instances.get(id)
        if (!machine) return yield* new NotFound({ machine: id })
        yield* machine.connect(connection)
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
        yield* locks.withLock(id)(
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
              // The unique index turns two names writing one key at the same instant into a defect here; the link
              // (next change) must turn every failure into one refusal.
              .pipe(Effect.orDie)
            if (!written) return yield* new InvalidJoin()
            keys.set(id, key)
          }).pipe(Effect.uninterruptible),
        )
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
          // A lost answer is no failure: the transfer goes on between the workers.
        ).pipe(
          Effect.tapError((error) => (error._tag === "Machine.PeerFailed" ? revoke(shared.to, grant) : Effect.void)),
        )
      }),
      forward: Effect.fn("Machines.forward")(function* (from, to) {
        const shared = yield* link(from.machine, to.machine)
        const grant = token()
        const id = crypto.randomUUID()
        const record = {
          from: from.machine,
          to: to.machine,
          fromKey: shared.fromKey,
          toKey: shared.toKey,
          grant,
          link: shared.id,
        }
        const recover = (error: Machine.PeerFailed | Machine.NotSent | Machine.Unknown) =>
          new ForwardUnknown({ machine: error.machine, forwardID: id })
        return yield* Effect.uninterruptibleMask((restore) =>
          Effect.gen(function* () {
            yield* kv.set(forwardKey(id), { ...record, pending: true })
            yield* restore(
              Effect.gen(function* () {
                yield* shared.to.peer({ type: "peer-allow", link: shared.id, token: grant, port: to.port }).pipe(
                  Effect.catch(
                    (error): Effect.Effect<never, Machine.PeerFailed | Machine.NotSent | Machine.Unknown> => {
                      // Nothing reached the worker, so no grant or listener can exist for this forward.
                      if (error instanceof Machine.PeerFailed || error instanceof Machine.NotSent) {
                        return kv.remove(forwardKey(id)).pipe(Effect.andThen(Effect.fail(error)))
                      }
                      return Effect.fail(recover(error))
                    },
                  ),
                )
                yield* shared.from.peer({ type: "peer-forward", link: shared.id, token: grant, port: from.port }).pipe(
                  Effect.catch((error): Effect.Effect<never, Machine.PeerFailed | Machine.Unknown> => {
                    // The allow reached the other worker, so a forward that was not sent can still need cleanup.
                    if (!(error instanceof Machine.PeerFailed)) return Effect.fail(recover(error))
                    return kv.set(forwardKey(id), { ...record, pending: false }).pipe(
                      Effect.andThen(shared.to.peer({ type: "peer-revoke", token: grant })),
                      Effect.tap(() => kv.remove(forwardKey(id))),
                      Effect.mapError(recover),
                      Effect.flatMap(() => Effect.fail(error)),
                    )
                  }),
                )
              }),
            ).pipe(
              Effect.onInterrupt(() =>
                unforward(id).pipe(
                  Effect.catch(() => Effect.logWarning(`Forward cleanup is unconfirmed; use ${cleanupHint(id)}.`)),
                  Effect.asVoid,
                ),
              ),
            )
            yield* kv.set(forwardKey(id), { ...record, pending: false })
            return id
          }),
        )
      }),
      unforward,
      update: Effect.fn("Machines.update")(function* (id, options) {
        const machine = instances.get(id)
        if (!machine) return yield* new NotFound({ machine: id })
        return yield* machine.update(options)
      }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node, Identity.node, KV.node] })
