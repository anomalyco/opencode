export * as Integration from "./integration.js"

import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import {
  Cause,
  Clock,
  Context,
  Deferred,
  Duration,
  Effect,
  Equal,
  Exit,
  Fiber,
  Layer,
  Queue,
  Schema,
  Scope,
  Semaphore,
  Stream,
  SynchronizedRef,
  Types,
} from "effect"
import { Integration } from "@opencode/schema/integration"
import { Credential } from "./credential.js"
import { State } from "./state.js"
import { Bus } from "./bus.js"
import { providerAccess } from "./integration/access.js"
import { IntegrationConnection } from "./integration/connection.js"
import { AppProcess } from "@opencode/util/process"
import { ChildProcess } from "effect/process"
import { Form } from "./form.js"

export const ID = Integration.ID
export type ID = Integration.ID

export const MethodID = Integration.MethodID
export type MethodID = Integration.MethodID

export const AttemptID = Integration.AttemptID
export type AttemptID = typeof AttemptID.Type

export const OAuthMethod = Integration.OAuthMethod
export type OAuthMethod = Integration.OAuthMethod

export const CommandMethod = Integration.CommandMethod
export type CommandMethod = Integration.CommandMethod

export const KeyMethod = Integration.KeyMethod
export type KeyMethod = Integration.KeyMethod

export const ExternalMethod = Integration.ExternalMethod
export type ExternalMethod = Integration.ExternalMethod

export const EnvMethod = Integration.EnvMethod
export type EnvMethod = Integration.EnvMethod

export const Method = Integration.Method
export type Method = Integration.Method

export const Info = Integration.Info
export type Info = Integration.Info

export type OAuthAuthorization = {
  readonly url: string
  readonly instructions: string
  /** A note shown while the user signs in, such as terms that apply. */
  readonly notice?: string
  readonly expiresAt?: number
} & (
  | {
      readonly mode: "auto"
      readonly callback: Effect.Effect<Credential.OAuth, unknown>
      /** Hands `callback` the redirect URL a user pasted, for when the browser cannot reach this machine. */
      readonly submit?: (redirect: string) => Effect.Effect<void, unknown>
    }
  | {
      readonly mode: "code"
      readonly callback: (code: string) => Effect.Effect<Credential.OAuth, unknown>
    }
)

export interface OAuthImplementation {
  readonly integrationID: ID
  readonly method: OAuthMethod
  /**
   * A sign-in shared with other integrations, such as a company identity several providers use. Its credentials are
   * stored once under `integrationID` here, and every integration offering it lists them as its connections.
   */
  readonly identity?: {
    readonly integrationID: ID
    readonly name: string
    /** A problem with a saved sign-in, such as one the identity provider refused, shown on its connection. */
    readonly status?: (credential: Credential.Value) => IntegrationConnection.Status | undefined
    /** Reported on each integration that offers this sign-in while it has none, before the first and after a sign-out. */
    readonly required?: IntegrationConnection.Status
  }
  readonly authorize: (answer: Form.Answer) => Effect.Effect<OAuthAuthorization, unknown, Scope.Scope>
  readonly refresh?: (credential: Credential.OAuth) => Effect.Effect<Credential.OAuth, unknown>
  /** Signs the credential out remotely before it is removed; a failure is logged and removal continues. */
  readonly revoke?: (credential: Credential.OAuth) => Effect.Effect<void, unknown>
  readonly label?: (credential: Credential.OAuth) => string | undefined
}

export interface KeyImplementation {
  readonly integrationID: ID
  readonly method: KeyMethod
}

export interface ExternalImplementation {
  readonly integrationID: ID
  readonly method: ExternalMethod
}

export interface CommandImplementation {
  readonly integrationID: ID
  readonly method: CommandMethod
}

export interface EnvImplementation {
  readonly integrationID: ID
  readonly method: EnvMethod
}

export type Implementation =
  | OAuthImplementation
  | CommandImplementation
  | KeyImplementation
  | ExternalImplementation
  | EnvImplementation

export const Attempt = Integration.Attempt
export type Attempt = Integration.Attempt

export const AttemptStatus = Integration.AttemptStatus
export type AttemptStatus = typeof AttemptStatus.Type

export const CommandAttempt = Integration.CommandAttempt
export type CommandAttempt = Integration.CommandAttempt

export const CommandAttemptStatus = Integration.CommandAttemptStatus
export type CommandAttemptStatus = Integration.CommandAttemptStatus

export class CodeRequiredError extends Schema.TaggedError<CodeRequiredError>()("Integration.CodeRequired", {
  attemptID: AttemptID,
}) {}

export class AuthorizationError extends Schema.TaggedError<AuthorizationError>()("Integration.Authorization", {
  cause: Schema.Defect(),
}) {
  override get message() {
    const cause = this.cause
    if (cause instanceof Error && cause.message) return cause.message
    return "Authorization failed"
  }
}

export class AttemptNotFoundError extends Schema.TaggedError<AttemptNotFoundError>()("Integration.AttemptNotFound", {
  integrationID: ID,
  attemptID: AttemptID,
}) {}

export type Error = CodeRequiredError | AuthorizationError | AttemptNotFoundError

export { Event } from "@opencode/schema/integration"

export const Ref = Integration.Ref
export type Ref = Integration.Ref

type Entry = {
  ref: Types.DeepMutable<Ref>
  methods: Method[]
  implementations: Map<MethodID, OAuthImplementation>
}

type Data = {
  validated: boolean
  integrations: Map<ID, Entry>
  /** Integrations whose provider sends an identity's token instead of a credential of their own; see offered. */
  identities: Set<ID>
}

export type Editor = {
  list: () => readonly Types.DeepMutable<Ref>[]
  get: (id: ID) => Types.DeepMutable<Ref> | undefined
  update: (id: ID, update: (integration: Types.DeepMutable<Ref>) => void) => void
  remove: (id: ID) => void
  /** Marks an integration whose provider sends an identity's token, so it offers only the identity's sign-in, if any. */
  identity: (id: ID) => void
  method: {
    list: (integrationID: ID) => readonly Method[]
    /** Adds or replaces a method; `first` puts a new one ahead of the integration's other methods. */
    update: (implementation: Implementation, options?: { readonly first?: boolean }) => void
    remove: (integrationID: ID, method: Method) => void
  }
}

export interface Interface extends State.Transformable<Editor> {
  /** Revision of integration definitions; credential values remain owned by Credential. */
  readonly revision: () => number
  /** Registers a scoped transform over the integration registry. */
  /** Returns one integration with its methods and current connections. */
  readonly get: (id: ID) => Effect.Effect<Info | undefined>
  /** Returns all integrations with their methods and current connections. */
  readonly list: () => Effect.Effect<Info[]>
  readonly connection: {
    /** Returns the active connection for one integration. */
    readonly active: (id: ID) => Effect.Effect<IntegrationConnection.Info | undefined>
    /** Resolves a connection into credential material or an external credential-source reference. */
    readonly resolve: (
      connection: IntegrationConnection.Info,
    ) => Effect.Effect<Credential.Value | undefined, AuthorizationError>
    /** Runs a key method and stores the resulting credential. */
    readonly key: (input: {
      /** Integration receiving the credential. */
      readonly integrationID: ID
      /** Secret entered by the user. */
      readonly key: string
      /** Values collected from the method's form fields. */
      readonly answer?: Form.Answer
      /** User-facing label for the stored credential. */
      readonly label?: string
    }) => Effect.Effect<void, AuthorizationError>
    /** Runs an external method and stores a reference configured by its form answers. */
    readonly external: (input: {
      /** Integration receiving the credential. */
      readonly integrationID: ID
      /** External method that defines the form and credential source. */
      readonly methodID: MethodID
      /** Values collected from the method's form fields. */
      readonly answer?: Form.Answer
      /** User-facing label for the stored credential. */
      readonly label?: string
    }) => Effect.Effect<void, AuthorizationError>
    /** Selects a stored credential as the active integration connection. */
    readonly activate: (credentialID: Credential.ID) => Effect.Effect<void>
    /** Removes a stored credential connection. */
    readonly remove: (credentialID: Credential.ID) => Effect.Effect<void>
    /** Reports or clears a runtime problem with a connection; `get` and `list` project it onto the connection. */
    readonly status: (input: {
      readonly integrationID: ID
      readonly connection: IntegrationConnection.Info
      readonly status: IntegrationConnection.Status | undefined
    }) => Effect.Effect<void>
  }
  readonly oauth: {
    /** Starts a stateful OAuth attempt. */
    readonly connect: (input: {
      readonly integrationID: ID
      readonly methodID: MethodID
      readonly answer?: Form.Answer
      readonly label?: string
    }) => Effect.Effect<Attempt, AuthorizationError>
    /** Returns the current state of an OAuth attempt. */
    readonly status: (input: {
      readonly integrationID: ID
      readonly attemptID: AttemptID
    }) => Effect.Effect<AttemptStatus, AttemptNotFoundError>
    /** Completes the attempt and stores its credential. */
    readonly complete: (input: {
      readonly integrationID: ID
      readonly attemptID: AttemptID
      readonly code?: string
    }) => Effect.Effect<void, CodeRequiredError | AuthorizationError | AttemptNotFoundError>
    /** Cancels an attempt and releases its resources. */
    readonly cancel: (input: { readonly integrationID: ID; readonly attemptID: AttemptID }) => Effect.Effect<void>
  }
  readonly command: {
    readonly connect: (input: {
      readonly integrationID: ID
      readonly methodID: MethodID
      readonly label?: string
    }) => Effect.Effect<CommandAttempt, AuthorizationError>
    readonly status: (input: {
      readonly integrationID: ID
      readonly attemptID: AttemptID
    }) => Effect.Effect<CommandAttemptStatus, AttemptNotFoundError>
    readonly cancel: (input: { readonly integrationID: ID; readonly attemptID: AttemptID }) => Effect.Effect<void>
  }
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Integration") {}

const attemptLifetime = Duration.toMillis(Duration.minutes(10))
const terminalRetention = Duration.toMillis(Duration.minutes(1))
const scrubInterval = Duration.seconds(30)

type AttemptTime = { created: number; expires: number }
type PendingAttempt = {
  status: "pending"
  completing: boolean
  persisting: boolean
  authorization: OAuthAuthorization
  integrationID: ID
  methodID: MethodID
  label?: string
  scope: Scope.Closeable
  time: AttemptTime
}
type TerminalAttempt = {
  status: "complete" | "failed" | "expired"
  integrationID: ID
  message?: string
  removeAt: number
  time: AttemptTime
}
type AttemptEntry = PendingAttempt | TerminalAttempt

type PendingCommandAttempt = {
  status: "pending"
  integrationID: ID
  label?: string
  message?: string
  persisting: boolean
  scope: Scope.Closeable
  time: AttemptTime
}
type CommandAttemptEntry = PendingCommandAttempt | TerminalAttempt

type AttemptRef<Pending> = SynchronizedRef.SynchronizedRef<Map<AttemptID, Pending | TerminalAttempt>>

interface OAuthSlot {
  readonly attemptID: AttemptID
  readonly supersede: Effect.Effect<void>
}

interface OAuthCoordinatorInterface {
  readonly withLock: <A, E, R>(key: string, effect: Effect.Effect<A, E, R>) => Effect.Effect<A, E, R>
  readonly supersede: (key: string) => Effect.Effect<void>
  readonly register: (key: string, slot: OAuthSlot) => void
  readonly unregister: (key: string, attemptID: AttemptID) => void
}

class OAuthCoordinator extends Context.Service<OAuthCoordinator, OAuthCoordinatorInterface>()(
  "@opencode/Integration/OAuthCoordinator",
) {}

// Coordinates pending OAuth attempts across Locations in the same server process so starting a new
// sign-in for the same method releases any fixed loopback listener held by an abandoned attempt.
const oauthCoordinatorNode = makeGlobalNode({
  service: OAuthCoordinator,
  layer: Layer.sync(OAuthCoordinator, () => {
    const locks = new Map<string, { readonly lock: Semaphore.Semaphore; count: number }>()
    const active = new Map<string, OAuthSlot>()

    const withLock: OAuthCoordinatorInterface["withLock"] = (key, effect) =>
      Effect.acquireUseRelease(
        Effect.sync(() => {
          const entry = locks.get(key) ?? { lock: Semaphore.makeUnsafe(1), count: 0 }
          entry.count++
          locks.set(key, entry)
          return entry
        }),
        (entry) => entry.lock.withPermit(effect),
        (entry) =>
          Effect.sync(() => {
            entry.count--
            if (entry.count === 0 && locks.get(key) === entry) locks.delete(key)
          }),
      )

    return OAuthCoordinator.of({
      withLock,
      supersede: (key) =>
        Effect.suspend(() => {
          const previous = active.get(key)
          return previous ? previous.supersede : Effect.void
        }),
      register: (key, slot) => {
        active.set(key, slot)
      },
      unregister: (key, attemptID) => {
        if (active.get(key)?.attemptID === attemptID) active.delete(key)
      },
    })
  }),
  deps: [],
})

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const credentials = yield* Credential.Service
    const bus = yield* Bus.Service
    const processes = yield* AppProcess.Service
    const coordinator = yield* OAuthCoordinator
    const scope = yield* Scope.Scope
    const attempts = SynchronizedRef.makeUnsafe(new Map<AttemptID, AttemptEntry>())
    const commandAttempts = SynchronizedRef.makeUnsafe(new Map<AttemptID, CommandAttemptEntry>())
    // Runtime-only: statuses describe the current process's view of a connection and are not persisted.
    const statuses = new Map<string, IntegrationConnection.Status>()
    const statusKey = (integrationID: ID, connection: IntegrationConnection.Info) =>
      `${integrationID}:${IntegrationConnection.key(connection)}`
    const state = State.create<Data, Editor>({
      name: "integration",
      initial: () => ({ validated: false, integrations: new Map<ID, Entry>(), identities: new Set<ID>() }),
      editor: (editor) => {
        const ensure = (id: ID): Entry => {
          const current = editor.integrations.get(id) ?? {
            ref: { id, name: id },
            methods: [],
            implementations: new Map(),
          }
          if (!editor.integrations.has(id)) editor.integrations.set(id, current)
          return current
        }
        return {
          list: () => Array.from(editor.integrations.values(), (entry) => entry.ref),
          get: (id) => editor.integrations.get(id)?.ref,
          update: (id, update) => {
            const current = ensure(id)
            update(current.ref)
            current.ref.id = id
          },
          remove: (id) => editor.integrations.delete(id),
          identity: (id) => editor.identities.add(id),
          method: {
            list: (integrationID) => editor.integrations.get(integrationID)?.methods ?? [],
            update: (implementation, options) => {
              const current = ensure(implementation.integrationID)
              const index = current.methods.findIndex((method) => sameMethod(method, implementation.method))
              if (index === -1 && options?.first) current.methods.unshift(implementation.method)
              else if (index === -1) current.methods.push(implementation.method)
              else current.methods[index] = implementation.method
              if ("authorize" in implementation) {
                current.implementations.set(implementation.method.id, implementation)
              }
            },
            remove: (integrationID, method) => {
              const current = editor.integrations.get(integrationID)
              if (!current) return
              const index = current.methods.findIndex((candidate) => sameMethod(candidate, method))
              if (index !== -1) current.methods.splice(index, 1)
              if (method.type === "oauth") current.implementations.delete(method.id)
            },
          },
        }
      },
      notify: State.changes(
        (data) => {
          const entries = Array.from(data.integrations.values(), (entry) =>
            project(data, entry, resolveConnections(entry, [], [])),
          )
          data.validated = true
          return entries.sort((a, b) => a.name.localeCompare(b.name))
        },
        () => bus.publish(Integration.Event.Updated, {}).pipe(Effect.asVoid),
      ),
    })

    const sorted = new WeakMap<Map<ID, Entry>, Entry[]>()
    const sortedEntries = () => {
      const integrations = state.get().integrations
      const cached = sorted.get(integrations)
      if (cached) return cached
      const entries = Array.from(integrations.values()).toSorted((a, b) => a.ref.name.localeCompare(b.ref.name))
      sorted.set(integrations, entries)
      return entries
    }

    const createCredential = Effect.fnUntraced(function* (input: Parameters<Credential.Interface["create"]>[0]) {
      if (input.label !== undefined) return yield* credentials.create(input)
      const name = state.get().integrations.get(input.integrationID)?.ref.name ?? input.integrationID
      const labels = new Set((yield* credentials.list(input.integrationID)).map((credential) => credential.label))
      const label =
        Array.from({ length: labels.size + 1 }, (_, index) => (index === 0 ? name : `${name} ${index + 1}`)).find(
          (candidate) => !labels.has(candidate),
        ) ?? name
      return yield* credentials.create({ ...input, label })
    })

    // The shared sign-ins an integration's methods offer; see OAuthImplementation.identity.
    const sharedSignIns = (entry: Entry | undefined) =>
      Array.from(entry?.implementations.values() ?? []).flatMap((implementation) =>
        implementation.identity ? [implementation.identity] : [],
      )

    // The method that made a credential: its own integration's, or the shared sign-in whose credentials live there.
    const implementationFor = (integrationID: ID, methodID: MethodID) =>
      state.get().integrations.get(integrationID)?.implementations.get(methodID) ??
      Array.from(state.get().integrations.values())
        .flatMap((entry) => Array.from(entry.implementations.values()))
        .find((implementation) => implementation.identity?.integrationID === integrationID)

    const savedFor = Effect.fnUntraced(function* (id: ID, entry: Entry | undefined) {
      const own = yield* credentials.list(id)
      const shared = yield* Effect.forEach(sharedSignIns(entry), (identity) =>
        credentials.list(identity.integrationID).pipe(Effect.map((saved) => ({ identity, saved }))),
      )
      return { own, shared }
    })

    // A shared sign-in's credentials come first: whoever uses it signs in through it.
    const resolveConnections = (
      entry: Entry | undefined,
      saved: readonly Credential.Info[],
      shared: ReadonlyArray<{
        readonly identity: NonNullable<OAuthImplementation["identity"]>
        readonly saved: readonly Credential.Info[]
      }>,
    ) => {
      const credential = (item: Credential.Info) => ({
        type: "credential" as const,
        id: item.id,
        label: item.label,
        method: item.value.type,
      })
      const connections: IntegrationConnection.Info[] = []
      for (const group of shared) {
        // Run status callbacks in storage order, then put the active account first within each identity.
        const items = group.saved.map((item) => {
          const status = group.identity.status?.(item.value)
          return {
            ...credential(item),
            ...(status ? { status } : {}),
            experimental: { identity: group.identity.name },
          }
        })
        for (let i = items.length - 1; i >= 0; i--) connections.push(items[i])
      }
      for (let i = saved.length - 1; i >= 0; i--) connections.push(credential(saved[i]))
      if (!entry) return connections
      for (const method of entry.methods) {
        if (method.type !== "env") continue
        for (const name of method.names.filter((name) => process.env[name])) connections.push({ type: "env", name })
      }
      return connections
    }

    const project = (data: Data, entry: Entry, connections: IntegrationConnection.Info[]): Info => {
      // A shared sign-in's credentials are listed with the identity's name, so none listed means nobody signed in.
      const required = sharedSignIns(entry).find(
        (identity) =>
          identity.required !== undefined &&
          !connections.some(
            (connection) => connection.type === "credential" && connection.experimental?.identity === identity.name,
          ),
      )?.required
      return Info.make({
        id: entry.ref.id,
        name: entry.ref.name,
        ...(entry.ref.metadata === undefined ? {} : { metadata: entry.ref.metadata }),
        methods: offered(data, entry),
        connections: connections.map((connection) => {
          const status = statuses.get(statusKey(entry.ref.id, connection))
          return status ? { ...connection, status } : connection
        }),
        ...(required ? { experimental: { status: required } } : {}),
      })
    }

    // An integration whose provider sends an identity's token offers only the identity's shared sign-in, or nothing for
    // a command identity, which needs none: whatever its other methods saved would go unused. Connections made with
    // them stay listed, so they can still be removed.
    const offered = (data: Data, entry: Entry) => {
      const shared = entry.methods.filter(
        (method) => method.type === "oauth" && entry.implementations.get(method.id)?.identity,
      )
      return shared.length || data.identities.has(entry.ref.id) ? shared : entry.methods
    }

    const authorize = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
      effect.pipe(Effect.mapError((cause) => new AuthorizationError({ cause })))

    const close = (attemptScope: Scope.Closeable) =>
      Scope.close(attemptScope, Exit.void).pipe(Effect.forkIn(scope, { startImmediately: true }), Effect.asVoid)

    const message = (cause: Cause.Cause<unknown>) => {
      const error = Cause.squash(cause)
      return error instanceof Error ? error.message : String(error)
    }

    // Claims a pending attempt for settlement. A failed exit records the failure and closes the attempt.
    const claim = Effect.fnUntraced(function* <Pending extends PendingAttempt | PendingCommandAttempt>(
      ref: AttemptRef<Pending>,
      attemptID: AttemptID,
      exit: Exit.Exit<unknown, unknown>,
    ) {
      const now = yield* Clock.currentTimeMillis
      const attempt = yield* SynchronizedRef.modify(ref, (current) => {
        const match = current.get(attemptID)
        if (!match || match.status !== "pending" || match.persisting) return [undefined, current]
        const next: Pending | TerminalAttempt = Exit.isSuccess(exit)
          ? { ...match, persisting: true }
          : {
              status: "failed",
              integrationID: match.integrationID,
              message: message(exit.cause),
              time: match.time,
              removeAt: now + terminalRetention,
            }
        return [match, new Map(current).set(attemptID, next)]
      })
      if (attempt && Exit.isFailure(exit)) yield* close(attempt.scope)
      return attempt
    })

    const record = Effect.fnUntraced(function* <Pending extends PendingAttempt | PendingCommandAttempt>(
      ref: AttemptRef<Pending>,
      attemptID: AttemptID,
      attempt: Pending,
      persistence: Exit.Exit<void, unknown>,
    ) {
      const settledAt = yield* Clock.currentTimeMillis
      const terminal: TerminalAttempt = Exit.isSuccess(persistence)
        ? {
            status: "complete",
            integrationID: attempt.integrationID,
            time: attempt.time,
            removeAt: settledAt + terminalRetention,
          }
        : {
            status: "failed",
            integrationID: attempt.integrationID,
            message: message(persistence.cause),
            time: attempt.time,
            removeAt: settledAt + terminalRetention,
          }
      yield* SynchronizedRef.update(ref, (current) => new Map(current).set(attemptID, terminal))
    })

    const settle = Effect.fnUntraced(function* (attemptID: AttemptID, exit: Exit.Exit<Credential.OAuth, unknown>) {
      const attempt = yield* claim(attempts, attemptID, exit)
      if (!attempt || Exit.isFailure(exit)) return
      yield* Effect.gen(function* () {
        const persistence = yield* Effect.gen(function* () {
          const implementation = state
            .get()
            .integrations.get(attempt.integrationID)
            ?.implementations.get(attempt.methodID)
          const shared = implementation?.identity?.integrationID
          const integrationID = shared ?? attempt.integrationID
          // A shared sign-in has one account: signing in again replaces it. Any sign-in replaces the accounts a refused
          // refresh left unusable (see Credential.invalidated), and takes the name of the one it replaces.
          const previous = (yield* credentials.list(integrationID)).filter(
            (credential) => shared !== undefined || Credential.isInvalidated(credential.value),
          )
          const created = yield* createCredential({
            integrationID,
            label:
              attempt.label ??
              implementation?.label?.(exit.value) ??
              previous.find((credential) => Credential.isInvalidated(credential.value))?.label,
            value: exit.value,
          })
          yield* Effect.forEach(
            previous.filter((credential) => credential.id !== created.id),
            (credential) => credentials.remove(credential.id),
            { discard: true },
          )
        }).pipe(Effect.exit)
        // Persisting attempts cannot be cancelled, expired, or claimed again.
        yield* record(attempts, attemptID, attempt, persistence)
        yield* persistence
      }).pipe(Effect.ensuring(close(attempt.scope)))
    }, Effect.uninterruptible)

    const settleCommand = Effect.fnUntraced(function* (attemptID: AttemptID, exit: Exit.Exit<string, unknown>) {
      const attempt = yield* claim(commandAttempts, attemptID, exit)
      if (!attempt || Exit.isFailure(exit)) return
      const persistence = yield* createCredential({
        integrationID: attempt.integrationID,
        label: attempt.label,
        value: Credential.Key.make({ type: "key", key: exit.value }),
      }).pipe(Effect.asVoid, Effect.exit)
      yield* record(commandAttempts, attemptID, attempt, persistence)
      yield* close(attempt.scope)
    }, Effect.uninterruptible)

    const scrub = Effect.fnUntraced(function* <Pending extends PendingAttempt | PendingCommandAttempt>(
      ref: AttemptRef<Pending>,
      expire: (attemptID: AttemptID, attempt: Pending) => Effect.Effect<void>,
    ) {
      const now = yield* Clock.currentTimeMillis
      const expired = yield* SynchronizedRef.modify(ref, (current) => {
        const next = new Map(current)
        const closed: [AttemptID, Pending][] = []
        for (const [id, attempt] of current) {
          if (attempt.status === "pending" && !attempt.persisting && attempt.time.expires <= now) {
            closed.push([id, attempt])
            next.set(id, {
              status: "expired",
              integrationID: attempt.integrationID,
              time: attempt.time,
              removeAt: now + terminalRetention,
            })
            continue
          }
          if (attempt.status !== "pending" && attempt.removeAt <= now) next.delete(id)
        }
        return [closed, next]
      })
      yield* Effect.forEach(expired, ([id, attempt]) => expire(id, attempt), { discard: true })
    })

    const cancel = Effect.fnUntraced(function* <Pending extends PendingAttempt | PendingCommandAttempt>(
      ref: AttemptRef<Pending>,
      input: { readonly integrationID: ID; readonly attemptID: AttemptID },
      before: Effect.Effect<void> = Effect.void,
    ) {
      const attempt = yield* SynchronizedRef.modify(ref, (current) => {
        const match = current.get(input.attemptID)
        if (!match || match.integrationID !== input.integrationID || match.status !== "pending" || match.persisting)
          return [undefined, current]
        const next = new Map(current)
        next.delete(input.attemptID)
        return [match, next]
      })
      if (!attempt) return
      yield* before
      yield* Scope.close(attempt.scope, Exit.void)
    })

    // Arm each scrubber timer only while its map has entries so idle Locations keep no timers pending.
    const startScrubber = Effect.fnUntraced(function* <Pending extends PendingAttempt | PendingCommandAttempt>(
      ref: AttemptRef<Pending>,
      expire: (attemptID: AttemptID, attempt: Pending) => Effect.Effect<void>,
    ) {
      const wake = yield* Queue.sliding<void>(1)
      yield* Effect.gen(function* () {
        while (true) {
          yield* Queue.clear(wake)
          if ((yield* SynchronizedRef.get(ref)).size === 0) {
            yield* Queue.take(wake)
            continue
          }
          yield* Effect.sleep(scrubInterval)
          yield* scrub(ref, expire)
        }
      }).pipe(Effect.forkIn(scope, { startImmediately: true }))
      return () => Queue.offerUnsafe(wake, undefined)
    })

    const wakeOAuth = yield* startScrubber(attempts, (attemptID, attempt) =>
      Effect.logInfo("integration oauth attempt closed", {
        integrationID: attempt.integrationID,
        attemptID,
        reason: "expired",
      }).pipe(Effect.andThen(close(attempt.scope))),
    )
    const wakeCommand = yield* startScrubber(commandAttempts, (_, attempt) => close(attempt.scope))

    const supersedeOAuth = Effect.fnUntraced(function* (
      integrationID: ID,
      attemptID: AttemptID,
      attemptScope: Scope.Closeable,
      closed: Deferred.Deferred<void>,
    ) {
      const outcome = yield* Effect.uninterruptible(
        Effect.gen(function* () {
          const now = yield* Clock.currentTimeMillis
          const outcome = yield* SynchronizedRef.modify(attempts, (current) => {
            const match = current.get(attemptID)
            if (!match || match.status !== "pending") return ["closed" as const, current]
            if (match.persisting) return ["persisting" as const, current]
            return [
              "superseded" as const,
              new Map(current).set(attemptID, {
                status: "failed",
                integrationID: match.integrationID,
                message: "Replaced by a newer sign-in attempt",
                time: match.time,
                removeAt: now + terminalRetention,
              }),
            ]
          })
          if (outcome !== "superseded") return outcome
          wakeOAuth()
          yield* Effect.logInfo("integration oauth attempt closed", {
            integrationID,
            attemptID,
            reason: "superseded",
          })
          yield* Scope.close(attemptScope, Exit.void)
          return outcome
        }),
      )
      if (outcome === "closed") yield* Scope.close(attemptScope, Exit.void)
      yield* Deferred.await(closed)
    })

    const connectOAuth = Effect.fn("Integration.oauth.connect")(function* (input: {
      readonly integrationID: ID
      readonly methodID: MethodID
      readonly answer?: Form.Answer
      readonly label?: string
    }) {
      const method = state.get().integrations.get(input.integrationID)?.implementations.get(input.methodID)
      if (!method) {
        return yield* Effect.die(new Error(`OAuth method not found: ${input.integrationID}/${input.methodID}`))
      }
      const answer = input.answer ?? {}
      const invalid = answerError(method.method.form, answer)
      if (invalid) return yield* new AuthorizationError({ cause: new Error(invalid) })
      const attemptKey = `${method.identity?.integrationID ?? input.integrationID}:${input.methodID}`
      return yield* coordinator.withLock(
        attemptKey,
        Effect.gen(function* () {
          yield* coordinator.supersede(attemptKey)
          const id = AttemptID.create()
          const attemptScope = yield* Scope.fork(scope)
          const closed = Deferred.makeUnsafe<void>()
          // Registered first so LIFO finalization runs this last, after listeners and fibers have closed.
          yield* Scope.addFinalizer(
            attemptScope,
            Effect.sync(() => {
              coordinator.unregister(attemptKey, id)
              Deferred.doneUnsafe(closed, Exit.void)
            }),
          )
          const authorization = yield* authorize(method.authorize(answer)).pipe(
            Scope.provide(attemptScope),
            Effect.onExit((exit) => (Exit.isFailure(exit) ? Scope.close(attemptScope, exit) : Effect.void)),
          )
          const created = yield* Clock.currentTimeMillis
          const time = { created, expires: authorization.expiresAt ?? created + attemptLifetime }
          yield* SynchronizedRef.update(attempts, (current) =>
            new Map(current).set(id, {
              status: "pending",
              completing: authorization.mode === "auto",
              persisting: false,
              authorization,
              integrationID: input.integrationID,
              methodID: input.methodID,
              label: input.label,
              scope: attemptScope,
              time,
            }),
          )
          coordinator.register(attemptKey, {
            attemptID: id,
            supersede: supersedeOAuth(input.integrationID, id, attemptScope, closed),
          })
          wakeOAuth()
          if (authorization.mode === "auto") {
            yield* authorization.callback.pipe(
              Effect.exit,
              Effect.flatMap((exit) => settle(id, exit)),
              Effect.forkIn(attemptScope, { startImmediately: true }),
            )
          }
          return new Attempt({
            attemptID: id,
            url: authorization.url,
            instructions: authorization.instructions,
            ...(authorization.notice ? { notice: authorization.notice } : {}),
            mode: authorization.mode,
            ...(authorization.mode === "auto" && authorization.submit ? { paste: true } : {}),
            time,
          })
        }),
      )
    })

    const connectCommand = Effect.fn("Integration.command.connect")(function* (input: {
      readonly integrationID: ID
      readonly methodID: MethodID
      readonly label?: string
    }) {
      const method = state
        .get()
        .integrations.get(input.integrationID)
        ?.methods.find((method) => method.type === "command" && method.id === input.methodID)
      if (!method || method.type !== "command" || !method.command[0]) {
        return yield* Effect.die(new Error(`Command method not found: ${input.integrationID}/${input.methodID}`))
      }

      const attemptScope = yield* Scope.fork(scope)
      const attemptID = AttemptID.create()
      const created = yield* Clock.currentTimeMillis
      const time = { created, expires: created + attemptLifetime }
      yield* SynchronizedRef.update(commandAttempts, (current) =>
        new Map(current).set(attemptID, {
          status: "pending",
          integrationID: input.integrationID,
          label: input.label,
          persisting: false,
          scope: attemptScope,
          time,
        }),
      )
      wakeCommand()

      yield* Effect.gen(function* () {
        const handle = yield* processes.spawn(
          ChildProcess.make(method.command[0], method.command.slice(1), {
            extendEnv: true,
            stdin: "ignore",
          }),
        )
        const stdout = yield* AppProcess.collectStream(handle.stdout, undefined).pipe(Effect.forkScoped)
        yield* handle.stderr.pipe(
          Stream.decodeText,
          Stream.tap((chunk) =>
            SynchronizedRef.update(commandAttempts, (current) => {
              const attempt = current.get(attemptID)
              if (!attempt || attempt.status !== "pending") return current
              const message = (attempt.message ?? "") + chunk
              return new Map(current).set(attemptID, { ...attempt, message })
            }),
          ),
          Stream.runDrain,
        )
        const exitCode = yield* handle.exitCode
        if (exitCode !== 0) {
          const attempt = (yield* SynchronizedRef.get(commandAttempts)).get(attemptID)
          return yield* Effect.fail(new Error(attempt?.message?.trim() || `Authentication command exited ${exitCode}`))
        }
        const credential = (yield* Fiber.join(stdout)).buffer.toString("utf8").trim()
        if (!credential) return yield* Effect.fail(new Error("Authentication command returned no credential"))
        return credential
      }).pipe(
        Scope.provide(attemptScope),
        Effect.exit,
        Effect.flatMap((exit) => settleCommand(attemptID, exit)),
        Effect.forkIn(attemptScope, { startImmediately: true }),
      )

      return CommandAttempt.make({ attemptID, time })
    })

    const list = <A>(select: (data: Data, entry: Entry, connections: IntegrationConnection.Info[]) => A) =>
      Effect.gen(function* () {
        const saved = Map.groupBy(yield* credentials.all(), (credential) => credential.integrationID)
        return sortedEntries().map((entry) => {
          const shared = entry.implementations.size
            ? sharedSignIns(entry).map((identity) => ({ identity, saved: saved.get(identity.integrationID) ?? [] }))
            : []
          const connections = resolveConnections(entry, saved.get(entry.ref.id) ?? [], shared)
          return select(state.get(), entry, connections)
        })
      })

    const service = Service.of({
      transform: state.transform,
      reload: state.reload,
      revision: state.revision,
      get: Effect.fn("Integration.get")(function* (id) {
        const entry = state.get().integrations.get(id)
        if (!entry) return undefined
        const saved = yield* savedFor(id, entry)
        return project(state.get(), entry, resolveConnections(entry, saved.own, saved.shared))
      }),
      list: Effect.fn("Integration.list")(() => list(project)),
      connection: {
        active: Effect.fn("Integration.connection.active")(function* (id) {
          const entry = state.get().integrations.get(id)
          const saved = yield* savedFor(id, entry)
          return resolveConnections(entry, saved.own, saved.shared)[0]
        }),
        resolve: Effect.fn("Integration.connection.resolve")(function* (connection) {
          if (connection.type === "env") {
            const key = process.env[connection.name]
            return key ? Credential.Key.make({ type: "key", key }) : undefined
          }
          const credential = yield* credentials.get(connection.id)
          if (!credential) return undefined
          if (credential.value.type !== "oauth") return credential.value
          const refresh = implementationFor(credential.integrationID, credential.value.methodID)?.refresh
          if (!refresh || !Credential.expiring(credential.value, yield* Clock.currentTimeMillis))
            return credential.value
          return yield* authorize(credentials.refresh(credential.id, { stale: Credential.expiring, refresh }))
        }),
        key: Effect.fn("Integration.connection.key")(function* (input) {
          const method = state
            .get()
            .integrations.get(input.integrationID)
            ?.methods.find((method) => method.type === "key")
          if (!method) return yield* Effect.die(new Error(`Key method not found: ${input.integrationID}`))
          const answer = input.answer ?? {}
          const invalid = answerError(method.form, answer, "Key")
          if (invalid) return yield* new AuthorizationError({ cause: new Error(invalid) })
          yield* createCredential({
            integrationID: input.integrationID,
            label: input.label,
            value: Credential.Key.make({
              type: "key",
              key: input.key,
              ...(Object.keys(answer).length > 0 ? { metadata: answer } : {}),
            }),
          })
        }),
        external: Effect.fn("Integration.connection.external")(function* (input) {
          const method = state
            .get()
            .integrations.get(input.integrationID)
            ?.methods.find((method) => method.type === "external" && method.id === input.methodID)
          if (method?.type !== "external")
            return yield* new AuthorizationError({ cause: new Error(`External method not found: ${input.methodID}`) })
          const answer = input.answer ?? {}
          const invalid = answerError(method.form, answer, "External")
          if (invalid) return yield* new AuthorizationError({ cause: new Error(invalid) })
          yield* createCredential({
            integrationID: input.integrationID,
            label: input.label,
            value: Credential.External.make({
              type: "external",
              methodID: method.id,
              ...(Object.keys(answer).length > 0 ? { metadata: answer } : {}),
            }),
          })
        }),
        activate: Effect.fn("Integration.connection.activate")((credentialID) => credentials.activate(credentialID)),
        remove: Effect.fn("Integration.connection.remove")(function* (credentialID) {
          const credential = yield* credentials.get(credentialID)
          const value = credential?.value
          const revoke =
            credential && value?.type === "oauth"
              ? implementationFor(credential.integrationID, value.methodID)?.revoke
              : undefined
          if (credential && value?.type === "oauth" && revoke)
            yield* revoke(value).pipe(
              Effect.catchCause((cause) =>
                Effect.logWarning("remote sign-out was not confirmed; removing the local credential", {
                  integrationID: credential.integrationID,
                  cause,
                }),
              ),
            )
          yield* credentials.remove(credentialID)
        }),
        status: Effect.fn("Integration.connection.status")(function* (input) {
          const key = statusKey(input.integrationID, input.connection)
          if (Equal.equals(statuses.get(key), input.status)) return
          if (input.status) statuses.set(key, input.status)
          if (!input.status) statuses.delete(key)
          yield* bus.publish(Integration.Event.Updated, {})
        }),
      },
      oauth: {
        connect: connectOAuth,
        status: Effect.fn("Integration.oauth.status")(function* (input) {
          const attempt = (yield* SynchronizedRef.get(attempts)).get(input.attemptID)
          if (!attempt || attempt.integrationID !== input.integrationID) return yield* new AttemptNotFoundError(input)
          if (attempt.status === "failed") {
            return { status: attempt.status, message: attempt.message ?? "Authorization failed", time: attempt.time }
          }
          return { status: attempt.status, time: attempt.time }
        }),
        complete: Effect.fn("Integration.oauth.complete")(function* (input) {
          const attempt = yield* SynchronizedRef.modify(attempts, (current) => {
            const match = current.get(input.attemptID)
            if (!match || match.integrationID !== input.integrationID) return [undefined, current]
            if (match.status !== "pending" || match.completing) return [match, current]
            if (match.authorization.mode === "code" && input.code === undefined) return [match, current]
            return [match, new Map(current).set(input.attemptID, { ...match, completing: true })]
          })
          if (!attempt) return yield* new AttemptNotFoundError(input)
          if (attempt.status !== "pending") return
          // The attempt still settles through its callback; clients keep polling status for the result.
          if (attempt.authorization.mode === "auto" && attempt.authorization.submit && input.code !== undefined)
            return yield* authorize(attempt.authorization.submit(input.code))
          if (attempt.authorization.mode === "code" && input.code === undefined) {
            return yield* new CodeRequiredError({ attemptID: input.attemptID })
          }
          if (attempt.completing)
            return yield* Effect.die(new Error(`OAuth attempt already completing: ${input.attemptID}`))
          const callback =
            attempt.authorization.mode === "auto"
              ? attempt.authorization.callback
              : attempt.authorization.callback(input.code as string)
          const exit = yield* authorize(callback).pipe(Effect.exit)
          yield* settle(input.attemptID, exit)
          if (Exit.isFailure(exit)) return yield* exit
        }),
        cancel: Effect.fn("Integration.oauth.cancel")((input) =>
          cancel(
            attempts,
            input,
            Effect.logInfo("integration oauth attempt closed", {
              integrationID: input.integrationID,
              attemptID: input.attemptID,
              reason: "cancelled",
            }),
          ),
        ),
      },
      command: {
        connect: connectCommand,
        status: Effect.fn("Integration.command.status")(function* (input) {
          const attempt = (yield* SynchronizedRef.get(commandAttempts)).get(input.attemptID)
          if (!attempt || attempt.integrationID !== input.integrationID) return yield* new AttemptNotFoundError(input)
          if (attempt.status === "pending") {
            return {
              status: attempt.status,
              ...(attempt.message ? { message: attempt.message } : {}),
              time: attempt.time,
            }
          }
          if (attempt.status === "failed") {
            return { status: attempt.status, message: attempt.message ?? "Authentication failed", time: attempt.time }
          }
          return { status: attempt.status, time: attempt.time }
        }),
        cancel: Effect.fn("Integration.command.cancel")((input) => cancel(commandAttempts, input)),
      },
    })
    providerAccess.set(
      service,
      list((data, entry, connections) => {
        // Batched reads can precede validation. Connections and shared sign-ins can add live status data.
        if (!data.validated || connections.length || entry.implementations.size)
          return project(data, entry, connections)
        return { id: entry.ref.id, name: entry.ref.name, connections }
      }),
    )
    return service
  }),
)

const sameMethod = (a: Method, b: Method) => a.type === b.type && (!("id" in a) || !("id" in b) || a.id === b.id)

// Methods without a form reject answers when named; OAuth ignores answers it has no form for.
const answerError = (form: ReadonlyArray<Form.Field> | undefined, answer: Form.Answer, method?: string) => {
  if (form) return Form.validateFields(form) ?? Form.validateAnswer(form, answer)
  if (method && Object.keys(answer).length > 0) return `${method} method does not accept a form answer`
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Credential.node, Bus.node, AppProcess.node, oauthCoordinatorNode],
})
