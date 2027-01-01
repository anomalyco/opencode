export * as Devices from "./devices.js"

import { createHash, randomBytes, timingSafeEqual } from "node:crypto"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { eq } from "drizzle-orm"
import { Clock, Context, Effect, Layer, Schema, Semaphore } from "effect"
import { Database } from "../database/database.js"
import { isUniqueViolation } from "../database/errors.js"
import { MachineTable } from "../machine/sql.js"
import { DeviceClientTable, DeviceLegacyTokenTable } from "./sql.js"

const KEY_BYTES = 32
const TOKEN_RANDOM_BYTES = 32
const ID_RANDOM_BYTES = 12
const TOKEN_PREFIX = "ocdev_"
const CLIENT_ID_PREFIX = "dev_"
const LEGACY_ID_PREFIX = "old_"
export const LAST_SEEN_THROTTLE_MS = 60_000

export type DeviceKind = "worker" | "client" | "legacy"
export type DeviceCapability = "client" | "worker"

export interface ClientDevice {
  readonly id: string
  readonly name: string | null
  readonly role: string
  readonly platform: string | null
  readonly key: string | null
  readonly tokenHash: string | null
  readonly workerId: string | null
  readonly workerKey: string | null
  readonly timeCreated: number
  readonly timeLastSeen: number
}

export interface LegacyTokenDevice {
  readonly id: string
  readonly tokenHash: string
  readonly userAgent: string | null
  readonly firstSeen: number
  readonly lastSeen: number
  readonly revokedAt: number | null
}

export interface WorkerSummary {
  readonly id: string
  readonly name?: string | null
  readonly platform?: string | null
  readonly pairedAt?: number | null
  readonly lastSeen?: number | null
}

export interface DeviceListItem {
  readonly id: string
  readonly name: string | null
  readonly role: string
  readonly kind: DeviceKind
  readonly capabilities: ReadonlyArray<DeviceCapability>
  readonly workerId?: string | null
  readonly platform: string | null
  readonly pairedAt: number
  readonly lastSeen: number
  readonly current?: boolean
}

export interface RevocationEvent {
  readonly id: string
  readonly kind: DeviceKind
  readonly key?: string | null
  readonly tokenHash?: string | null
  readonly workerId?: string | null
  readonly workerKey?: string | null
}

export type RevocationHook = (event: RevocationEvent) => Effect.Effect<void> | Promise<void> | void

export interface CreateTokenClientInput {
  readonly name?: string | null
  readonly platform?: string | null
  readonly userAgent?: string | null
}

export interface WorkerEnrollInput {
  readonly key: Uint8Array
  readonly keyBase64Url: string
  readonly proposedName: string | null
  readonly fixedWorkerName?: string
  readonly platform: string | null
}

export interface EnrollP2pDeviceInput {
  readonly key: Uint8Array
  readonly role: string
  readonly name?: string | null
  readonly platform?: string | null
  readonly fixedWorkerName?: string
  /** Callback to persist a newly enrolled worker (e.g. into `Machines`). Required when `role === "worker"`. */
  readonly enrollWorker?: (
    input: WorkerEnrollInput,
  ) => Effect.Effect<{ readonly id: string; readonly assignedName: string }>
  /** Optional lookup for an already-enrolled worker by base64url Ed25519 key (falls back to `MachineTable`). */
  readonly lookupWorkerByKey?: (
    keyBase64Url: string,
  ) => Effect.Effect<{ readonly id: string; readonly name: string } | undefined>
}

export interface EnrollP2pDeviceResult {
  readonly id: string
  readonly assignedName: string
  readonly role: string
  readonly alreadyEnrolled: boolean
  readonly device?: ClientDevice
}

export class InvalidKey extends Schema.TaggedError<InvalidKey>()("Devices.InvalidKey", {
  length: Schema.Int,
}) {
  override get message() {
    return `Expected a ${KEY_BYTES}-byte Ed25519 public key, received ${this.length} bytes.`
  }
}

export class InvalidRole extends Schema.TaggedError<InvalidRole>()("Devices.InvalidRole", {
  role: Schema.String,
}) {
  override get message() {
    return `Unsupported device role ${JSON.stringify(this.role)}.`
  }
}

export class KeyAlreadyPaired extends Schema.TaggedError<KeyAlreadyPaired>()("Devices.KeyAlreadyPaired", {
  existingId: Schema.String,
  existingRole: Schema.String,
}) {
  override get message() {
    return `Key is already paired as ${this.existingRole} ${JSON.stringify(this.existingId)}.`
  }
}

export class WorkerEnrollNotConfigured extends Schema.TaggedError<WorkerEnrollNotConfigured>()(
  "Devices.WorkerEnrollNotConfigured",
  {},
) {
  override get message() {
    return "Worker enrollment callback is not configured."
  }
}

export class ClientNotFound extends Schema.TaggedError<ClientNotFound>()("Devices.ClientNotFound", {
  id: Schema.String,
}) {
  override get message() {
    return `No paired client device with id ${JSON.stringify(this.id)}.`
  }
}

export type EnrollError = InvalidKey | InvalidRole | KeyAlreadyPaired | WorkerEnrollNotConfigured

export interface LinkWorkerEnrollInput {
  readonly key: Uint8Array
  readonly keyBase64Url: string
  readonly existingWorkerId: string | null
  readonly proposedName: string | null
  readonly platform: string | null
}

export interface LinkWorkerInput {
  readonly deviceId: string
  readonly key: Uint8Array
  readonly name?: string | null
  readonly platform?: string | null
  /** Persists or replaces the backing `Machines` worker entry for this device. */
  readonly enrollWorker: (
    input: LinkWorkerEnrollInput,
  ) => Effect.Effect<{ readonly id: string; readonly assignedName: string }>
  /** Optional lookup for an already-enrolled worker by base64url Ed25519 key (falls back to `MachineTable`). */
  readonly lookupWorkerByKey?: (
    keyBase64Url: string,
  ) => Effect.Effect<{ readonly id: string; readonly name: string } | undefined>
}

export interface LinkWorkerResult {
  readonly id: string
  readonly workerId: string
  readonly assignedName: string
  readonly device: ClientDevice
  readonly alreadyLinked: boolean
  readonly replacedWorkerId: string | null
  readonly replacedWorkerKey: string | null
}

export interface UnlinkWorkerResult {
  readonly unlinked: boolean
  readonly workerId: string | null
  readonly workerKey: string | null
  readonly device?: ClientDevice
}

export type LinkWorkerError = InvalidKey | ClientNotFound | KeyAlreadyPaired

export interface Interface {
  /** Whether the in-memory caches finished loading at boot (callers return 503 while false). */
  readonly ready: () => boolean
  /** Creates a new token-authenticated client device (`dev_*`) and returns its one-time `ocdev_*` token. */
  readonly createTokenClient: (
    input?: CreateTokenClientInput,
  ) => Effect.Effect<{ readonly device: ClientDevice; readonly token: string }>
  /**
   * Enrolls a P2P device by raw 32-byte Ed25519 public key.
   * Enforces key uniqueness across clients and workers and supports idempotent retries for the same key & role.
   */
  readonly enrollP2pDevice: (input: EnrollP2pDeviceInput) => Effect.Effect<EnrollP2pDeviceResult, EnrollError>
  /**
   * Links or replaces a 32-byte Ed25519 worker key on an existing paired client device (`dev_*`).
   * Idempotent when called with the same key for the same device; rejects keys already claimed by another device.
   */
  readonly linkWorker: (input: LinkWorkerInput) => Effect.Effect<LinkWorkerResult, LinkWorkerError>
  /**
   * Unlinks and removes the worker key from an existing paired client device (`dev_*`) without removing the client.
   * Fires revocation hooks for the worker ID so active `opencode-link/1` connections close immediately.
   */
  readonly unlinkWorker: (
    deviceId: string,
    options?: { readonly removeWorker?: (workerId: string) => Effect.Effect<boolean> },
  ) => Effect.Effect<UnlinkWorkerResult, ClientNotFound>
  /** Verifies an `ocdev_*` bearer token against the in-memory cache and throttles `time_last_seen` DB writes to 60s. */
  readonly verifyClientToken: (token: string) => Effect.Effect<ClientDevice | undefined>
  /** Looks up a P2P client device by raw 32-byte Ed25519 public key (or base64url string). */
  readonly lookupByKey: (pubKey: Uint8Array | string) => Effect.Effect<ClientDevice | undefined>
  /** Records or updates a seen legacy password-derived token hash (`old_*`). */
  readonly recordLegacyToken: (tokenHash: string, userAgent?: string | null) => Effect.Effect<LegacyTokenDevice>
  /** Checks whether a legacy password-derived token hash has been revoked. */
  readonly isLegacyTokenRevoked: (tokenHash: string) => boolean
  /** Marks a legacy token (`old_*`) revoked in SQLite + cache and fires revocation hooks. */
  readonly revokeLegacyToken: (id: string) => Effect.Effect<boolean>
  /** Returns the unified device list across workers, clients, and active legacy tokens. */
  readonly list: (
    workers?: ReadonlyArray<WorkerSummary>,
    options?: { readonly currentDeviceId?: string },
  ) => Effect.Effect<ReadonlyArray<DeviceListItem>>
  /**
   * Removes a client (`dev_*`), revokes a legacy token (`old_*`), or removes a worker,
   * updating SQLite + caches and invoking all registered revocation hooks.
   */
  readonly remove: (
    id: string,
    options?: { readonly removeWorker?: (id: string) => Effect.Effect<boolean> },
  ) => Effect.Effect<boolean>
  /** Registers a hook invoked whenever any device or legacy token is removed/revoked. Returns an unsubscribe fn. */
  readonly onRevoke: (hook: RevocationHook) => () => void
  /** Looks up a client device by its `dev_*` ID from cache. */
  readonly getClient: (id: string) => ClientDevice | undefined
  /** Looks up a client device by its linked `workerId` from cache. */
  readonly getClientByWorkerId: (workerId: string) => ClientDevice | undefined
  /** Looks up a legacy token record by its `old_*` ID from cache. */
  readonly getLegacyToken: (id: string) => LegacyTokenDevice | undefined
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Devices") {}

export function hashToken(token: string): string {
  return createHash("sha256").update(token, "utf8").digest("hex")
}

export function encodePublicKey(key: Uint8Array): string {
  return Buffer.from(key).toString("base64url")
}

export function isClientRole(role: string): boolean {
  return role === "client" || role === "desktop"
}

/**
 * Decodes a 32-byte Ed25519 public key from either 64-char hex or canonical base64url (43 chars, optional single `=`).
 * Returns `undefined` for malformed or wrong-length encodings.
 */
export function decodePublicKey(input: string): Uint8Array | undefined {
  const trimmed = input.trim()
  if (/^[0-9a-fA-F]{64}$/.test(trimmed)) {
    const bytes = Buffer.from(trimmed, "hex")
    return bytes.byteLength === KEY_BYTES ? new Uint8Array(bytes) : undefined
  }
  const unpadded = trimmed.endsWith("=") && trimmed.length === 44 ? trimmed.slice(0, -1) : trimmed
  if (/^[A-Za-z0-9_-]{43}$/.test(unpadded)) {
    const bytes = Buffer.from(unpadded, "base64url")
    if (bytes.byteLength === KEY_BYTES && bytes.toString("base64url") === unpadded) {
      return new Uint8Array(bytes)
    }
  }
  return undefined
}

function generateClientId(): string {
  return `${CLIENT_ID_PREFIX}${randomBytes(ID_RANDOM_BYTES).toString("base64url")}`
}

function generateLegacyId(): string {
  return `${LEGACY_ID_PREFIX}${randomBytes(ID_RANDOM_BYTES).toString("base64url")}`
}

function generateClientToken(): string {
  return `${TOKEN_PREFIX}${randomBytes(TOKEN_RANDOM_BYTES).toString("base64url")}`
}

function normalizeOptionalString(value: string | null | undefined): string | null {
  if (value === undefined || value === null) return null
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : null
}

function safeHexEqual(a: string, b: string): boolean {
  if (a.length !== b.length || (a.length & 1) !== 0) return false
  const bufA = Buffer.from(a, "hex")
  const bufB = Buffer.from(b, "hex")
  if (bufA.byteLength !== bufB.byteLength) return false
  return timingSafeEqual(bufA, bufB)
}

function rowToClient(row: typeof DeviceClientTable.$inferSelect): ClientDevice {
  return {
    id: row.id,
    name: row.name,
    role: row.role,
    platform: row.platform,
    key: row.key,
    tokenHash: row.token_hash,
    workerId: row.worker_id ?? null,
    workerKey: row.worker_key ?? null,
    timeCreated: row.time_created,
    timeLastSeen: row.time_last_seen,
  }
}

function rowToLegacy(row: typeof DeviceLegacyTokenTable.$inferSelect): LegacyTokenDevice {
  return {
    id: row.id,
    tokenHash: row.token_hash,
    userAgent: row.user_agent,
    firstSeen: row.first_seen,
    lastSeen: row.last_seen,
    revokedAt: row.revoked_at,
  }
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    const lock = Semaphore.makeUnsafe(1)
    let isReady = false

    const clientRows = yield* db.select().from(DeviceClientTable).all().pipe(Effect.orDie)
    const legacyRows = yield* db.select().from(DeviceLegacyTokenTable).all().pipe(Effect.orDie)

    const byId = new Map<string, ClientDevice>()
    const byTokenHash = new Map<string, ClientDevice>()
    const byKey = new Map<string, ClientDevice>()
    const byWorkerId = new Map<string, ClientDevice>()
    const byWorkerKey = new Map<string, ClientDevice>()
    const legacySeen = new Map<string, LegacyTokenDevice>()
    const legacyById = new Map<string, LegacyTokenDevice>()
    const legacyRevoked = new Set<string>()
    const lastSeenPersisted = new Map<string, number>()
    const revocationHooks = new Set<RevocationHook>()

    const storeClient = (device: ClientDevice) => {
      const previous = byId.get(device.id)
      if (previous) {
        if (previous.tokenHash !== null && previous.tokenHash !== device.tokenHash) {
          byTokenHash.delete(previous.tokenHash)
        }
        if (previous.key !== null && previous.key !== device.key) {
          byKey.delete(previous.key)
        }
        if (previous.workerId !== null && previous.workerId !== device.workerId) {
          byWorkerId.delete(previous.workerId)
        }
        if (previous.workerKey !== null && previous.workerKey !== device.workerKey) {
          byWorkerKey.delete(previous.workerKey)
        }
      }
      byId.set(device.id, device)
      if (device.tokenHash !== null) byTokenHash.set(device.tokenHash, device)
      if (device.key !== null) byKey.set(device.key, device)
      if (device.workerId !== null) byWorkerId.set(device.workerId, device)
      if (device.workerKey !== null) byWorkerKey.set(device.workerKey, device)
    }

    for (const row of clientRows) {
      const device = rowToClient(row)
      storeClient(device)
      lastSeenPersisted.set(device.id, device.timeLastSeen)
    }

    for (const row of legacyRows) {
      const legacy = rowToLegacy(row)
      legacySeen.set(legacy.tokenHash, legacy)
      legacyById.set(legacy.id, legacy)
      if (legacy.revokedAt !== null) legacyRevoked.add(legacy.tokenHash)
      lastSeenPersisted.set(legacy.id, legacy.lastSeen)
    }

    isReady = true

    const touchClientLastSeen = (device: ClientDevice) =>
      Effect.gen(function* () {
        const now = yield* Clock.currentTimeMillis
        const updated: ClientDevice = { ...device, timeLastSeen: now }
        storeClient(updated)
        const lastWritten = lastSeenPersisted.get(device.id) ?? 0
        if (now - lastWritten >= LAST_SEEN_THROTTLE_MS) {
          lastSeenPersisted.set(device.id, now)
          yield* db
            .update(DeviceClientTable)
            .set({ time_last_seen: now })
            .where(eq(DeviceClientTable.id, device.id))
            .run()
            .pipe(Effect.orDie)
        }
        return updated
      })

    const fireRevocationHooks = (event: RevocationEvent) =>
      Effect.forEach(
        [...revocationHooks],
        (hook) =>
          Effect.tryPromise(async () => {
            const out = hook(event)
            if (Effect.isEffect(out)) {
              await Effect.runPromise(out)
              return
            }
            await out
          }).pipe(
            Effect.catchCause((cause) => Effect.logWarning("Devices revocation hook failed", { id: event.id, cause })),
          ),
        { concurrency: "unbounded", discard: true },
      )

    const findWorkerByKey = (
      keyBase64Url: string,
      override?: EnrollP2pDeviceInput["lookupWorkerByKey"],
    ): Effect.Effect<{ readonly id: string; readonly name: string } | undefined> =>
      Effect.gen(function* () {
        if (override) {
          const hit = yield* override(keyBase64Url)
          if (hit) return hit
        }
        const row = yield* db
          .select({ id: MachineTable.id })
          .from(MachineTable)
          .where(eq(MachineTable.key, keyBase64Url))
          .get()
          .pipe(Effect.orDie)
        if (!row) return undefined
        return { id: row.id, name: row.id }
      })

    const revokeLegacyInternal = (id: string) =>
      lock.withPermits(1)(
        Effect.gen(function* () {
          const existing = legacyById.get(id)
          if (!existing || existing.revokedAt !== null) return undefined
          const now = yield* Clock.currentTimeMillis
          yield* db
            .update(DeviceLegacyTokenTable)
            .set({ revoked_at: now })
            .where(eq(DeviceLegacyTokenTable.id, id))
            .run()
            .pipe(Effect.orDie)
          const revoked: LegacyTokenDevice = { ...existing, revokedAt: now }
          legacyById.set(id, revoked)
          legacySeen.set(existing.tokenHash, revoked)
          legacyRevoked.add(existing.tokenHash)
          return revoked
        }).pipe(Effect.uninterruptible),
      )

    return Service.of({
      ready: () => isReady,

      createTokenClient: Effect.fn("Devices.createTokenClient")(function* (input) {
        const now = yield* Clock.currentTimeMillis
        const id = generateClientId()
        const token = generateClientToken()
        const tokenHash = hashToken(token)
        const name = normalizeOptionalString(input?.name)
        const platform = normalizeOptionalString(input?.platform) ?? normalizeOptionalString(input?.userAgent)

        const device: ClientDevice = {
          id,
          name,
          role: "client",
          platform,
          key: null,
          tokenHash,
          workerId: null,
          workerKey: null,
          timeCreated: now,
          timeLastSeen: now,
        }

        yield* lock.withPermits(1)(
          Effect.gen(function* () {
            yield* db
              .insert(DeviceClientTable)
              .values({
                id: device.id,
                name: device.name,
                role: device.role,
                platform: device.platform,
                key: device.key,
                token_hash: device.tokenHash,
                worker_id: device.workerId,
                worker_key: device.workerKey,
                time_created: device.timeCreated,
                time_last_seen: device.timeLastSeen,
              })
              .run()
              .pipe(Effect.orDie)
            storeClient(device)
            lastSeenPersisted.set(device.id, now)
          }).pipe(Effect.uninterruptible),
        )

        return { device, token }
      }),

      enrollP2pDevice: Effect.fn("Devices.enrollP2pDevice")(function* (input) {
        if (input.key.byteLength !== KEY_BYTES) {
          return yield* new InvalidKey({ length: input.key.byteLength })
        }
        if (!isClientRole(input.role) && input.role !== "worker") {
          return yield* new InvalidRole({ role: input.role })
        }
        const keyBase64Url = encodePublicKey(input.key)
        const defaultClientName = (role: string) => (role === "desktop" ? "Desktop" : "Client")

        return yield* lock.withPermits(1)(
          Effect.gen(function* () {
            // Check existing P2P clients first.
            const existingClient = byKey.get(keyBase64Url)
            if (existingClient) {
              if (existingClient.role === input.role) {
                return {
                  id: existingClient.id,
                  assignedName: existingClient.name ?? defaultClientName(existingClient.role),
                  role: existingClient.role,
                  alreadyEnrolled: true,
                  device: existingClient,
                } satisfies EnrollP2pDeviceResult
              }
              return yield* new KeyAlreadyPaired({
                existingId: existingClient.id,
                existingRole: existingClient.role,
              })
            }

            // Check existing linked worker keys on paired clients.
            const existingLinkedWorker = byWorkerKey.get(keyBase64Url)
            if (existingLinkedWorker && input.role !== "worker") {
              return yield* new KeyAlreadyPaired({
                existingId: existingLinkedWorker.workerId ?? existingLinkedWorker.id,
                existingRole: "worker",
              })
            }

            // Check existing workers across MachineTable (and optional callback).
            const existingWorker = yield* findWorkerByKey(keyBase64Url, input.lookupWorkerByKey)
            if (existingWorker) {
              if (input.role === "worker") {
                if (input.fixedWorkerName !== undefined && input.fixedWorkerName !== existingWorker.id) {
                  return yield* new KeyAlreadyPaired({
                    existingId: existingWorker.id,
                    existingRole: "worker",
                  })
                }
                return {
                  id: existingWorker.id,
                  assignedName: existingWorker.name,
                  role: "worker",
                  alreadyEnrolled: true,
                } satisfies EnrollP2pDeviceResult
              }
              return yield* new KeyAlreadyPaired({
                existingId: existingWorker.id,
                existingRole: "worker",
              })
            }

            if (input.role === "worker") {
              if (!input.enrollWorker) return yield* new WorkerEnrollNotConfigured()
              const enrolled = yield* input.enrollWorker({
                key: new Uint8Array(input.key),
                keyBase64Url,
                proposedName: normalizeOptionalString(input.name),
                ...(input.fixedWorkerName !== undefined ? { fixedWorkerName: input.fixedWorkerName } : {}),
                platform: normalizeOptionalString(input.platform),
              })
              return {
                id: enrolled.id,
                assignedName: enrolled.assignedName,
                role: "worker",
                alreadyEnrolled: false,
              } satisfies EnrollP2pDeviceResult
            }

            // New P2P client device (`"client"` or `"desktop"`).
            const now = yield* Clock.currentTimeMillis
            const id = generateClientId()
            const name = normalizeOptionalString(input.name)
            const platform = normalizeOptionalString(input.platform)
            const device: ClientDevice = {
              id,
              name,
              role: input.role,
              platform,
              key: keyBase64Url,
              tokenHash: null,
              workerId: null,
              workerKey: null,
              timeCreated: now,
              timeLastSeen: now,
            }

            const inserted = yield* db
              .insert(DeviceClientTable)
              .values({
                id: device.id,
                name: device.name,
                role: device.role,
                platform: device.platform,
                key: device.key,
                token_hash: device.tokenHash,
                worker_id: device.workerId,
                worker_key: device.workerKey,
                time_created: device.timeCreated,
                time_last_seen: device.timeLastSeen,
              })
              .returning({ id: DeviceClientTable.id })
              .get()
              .pipe(
                Effect.catchIf(isUniqueViolation, () => Effect.succeed(undefined)),
                Effect.orDie,
              )

            if (!inserted) {
              const raced = yield* db
                .select()
                .from(DeviceClientTable)
                .where(eq(DeviceClientTable.key, keyBase64Url))
                .get()
                .pipe(Effect.orDie)
              if (raced) {
                const cached = rowToClient(raced)
                storeClient(cached)
                if (cached.role === input.role) {
                  return {
                    id: cached.id,
                    assignedName: cached.name ?? defaultClientName(cached.role),
                    role: cached.role,
                    alreadyEnrolled: true,
                    device: cached,
                  } satisfies EnrollP2pDeviceResult
                }
                return yield* new KeyAlreadyPaired({ existingId: cached.id, existingRole: cached.role })
              }
              return yield* new KeyAlreadyPaired({ existingId: id, existingRole: input.role })
            }

            storeClient(device)
            lastSeenPersisted.set(device.id, now)
            return {
              id: device.id,
              assignedName: device.name ?? defaultClientName(device.role),
              role: device.role,
              alreadyEnrolled: false,
              device,
            } satisfies EnrollP2pDeviceResult
          }).pipe(Effect.uninterruptible),
        )
      }),

      linkWorker: Effect.fn("Devices.linkWorker")(function* (input) {
        if (input.key.byteLength !== KEY_BYTES) {
          return yield* new InvalidKey({ length: input.key.byteLength })
        }
        const keyBase64Url = encodePublicKey(input.key)

        return yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const client = byId.get(input.deviceId)
            if (!client) return yield* new ClientNotFound({ id: input.deviceId })

            // Reject if key is already claimed by any paired client (including this device's own client_key).
            const existingClient = byKey.get(keyBase64Url)
            if (existingClient) {
              return yield* new KeyAlreadyPaired({
                existingId: existingClient.id,
                existingRole: existingClient.role,
              })
            }

            // Reject if key is already linked as another client device's worker key.
            const existingLinked = byWorkerKey.get(keyBase64Url)
            if (existingLinked && existingLinked.id !== client.id) {
              return yield* new KeyAlreadyPaired({
                existingId: existingLinked.workerId ?? existingLinked.id,
                existingRole: "worker",
              })
            }

            // Reject if key is already claimed by another worker in MachineTable / Machines.
            const existingWorker = yield* findWorkerByKey(keyBase64Url, input.lookupWorkerByKey)
            if (existingWorker && existingWorker.id !== client.workerId) {
              return yield* new KeyAlreadyPaired({
                existingId: existingWorker.id,
                existingRole: "worker",
              })
            }

            const proposedName = normalizeOptionalString(input.name) ?? client.name
            const nextPlatform = normalizeOptionalString(input.platform) ?? client.platform

            // Idempotent retry: same worker key already linked to this client device.
            if (client.workerKey === keyBase64Url && client.workerId !== null) {
              const workerId = existingWorker
                ? existingWorker.id
                : (
                    yield* input.enrollWorker({
                      key: new Uint8Array(input.key),
                      keyBase64Url,
                      existingWorkerId: client.workerId,
                      proposedName,
                      platform: nextPlatform,
                    })
                  ).id
              let updated = client
              if (workerId !== client.workerId || nextPlatform !== client.platform) {
                yield* db
                  .update(DeviceClientTable)
                  .set({ worker_id: workerId, platform: nextPlatform })
                  .where(eq(DeviceClientTable.id, client.id))
                  .run()
                  .pipe(Effect.orDie)
                updated = { ...client, workerId, platform: nextPlatform }
                storeClient(updated)
              }
              return {
                id: updated.id,
                workerId: updated.workerId!,
                assignedName: updated.workerId!,
                device: updated,
                alreadyLinked: true,
                replacedWorkerId: null,
                replacedWorkerKey: null,
              } satisfies LinkWorkerResult
            }

            const previousWorkerId = client.workerId
            const previousWorkerKey = client.workerKey

            const enrolled = yield* input.enrollWorker({
              key: new Uint8Array(input.key),
              keyBase64Url,
              existingWorkerId: previousWorkerId,
              proposedName,
              platform: nextPlatform,
            })

            const updated: ClientDevice = {
              ...client,
              workerId: enrolled.id,
              workerKey: keyBase64Url,
              platform: nextPlatform,
            }

            yield* db
              .update(DeviceClientTable)
              .set({
                worker_id: updated.workerId,
                worker_key: updated.workerKey,
                platform: updated.platform,
              })
              .where(eq(DeviceClientTable.id, client.id))
              .run()
              .pipe(Effect.orDie)

            storeClient(updated)

            return {
              id: updated.id,
              workerId: enrolled.id,
              assignedName: enrolled.assignedName,
              device: updated,
              alreadyLinked: false,
              replacedWorkerId: previousWorkerId,
              replacedWorkerKey: previousWorkerKey,
            } satisfies LinkWorkerResult
          }).pipe(Effect.uninterruptible),
        )
      }),

      unlinkWorker: Effect.fn("Devices.unlinkWorker")(function* (deviceId, options) {
        const result = yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const client = byId.get(deviceId)
            if (!client) return yield* new ClientNotFound({ id: deviceId })
            if (client.workerId === null && client.workerKey === null) {
              return {
                unlinked: false,
                workerId: null,
                workerKey: null,
                device: client,
              } satisfies UnlinkWorkerResult
            }
            const workerId = client.workerId
            const workerKey = client.workerKey
            yield* db
              .update(DeviceClientTable)
              .set({ worker_id: null, worker_key: null })
              .where(eq(DeviceClientTable.id, client.id))
              .run()
              .pipe(Effect.orDie)
            const updated: ClientDevice = { ...client, workerId: null, workerKey: null }
            storeClient(updated)
            return {
              unlinked: true,
              workerId,
              workerKey,
              device: updated,
            } satisfies UnlinkWorkerResult
          }).pipe(Effect.uninterruptible),
        )

        if (!result.unlinked || result.workerId === null) {
          return result
        }

        if (options?.removeWorker) {
          yield* options.removeWorker(result.workerId)
        } else {
          yield* db
            .delete(MachineTable)
            .where(eq(MachineTable.id, result.workerId as typeof MachineTable.$inferSelect.id))
            .run()
            .pipe(Effect.orDie)
        }

        yield* fireRevocationHooks({
          id: result.workerId,
          kind: "worker",
          key: result.workerKey,
        })

        return result
      }),

      verifyClientToken: Effect.fn("Devices.verifyClientToken")(function* (token) {
        if (!token.startsWith(TOKEN_PREFIX) || token.length <= TOKEN_PREFIX.length) return undefined
        const hash = hashToken(token)
        const device = byTokenHash.get(hash)
        if (!device || device.tokenHash === null) return undefined
        if (!safeHexEqual(hash, device.tokenHash)) return undefined
        return yield* touchClientLastSeen(device)
      }),

      lookupByKey: Effect.fn("Devices.lookupByKey")(function* (pubKey) {
        let encoded: string
        if (typeof pubKey === "string") {
          if (pubKey.length === 0) return undefined
          encoded = pubKey
        } else {
          if (pubKey.byteLength !== KEY_BYTES) return undefined
          encoded = encodePublicKey(pubKey)
        }
        const device = byKey.get(encoded)
        if (!device) return undefined
        return yield* touchClientLastSeen(device)
      }),

      recordLegacyToken: Effect.fn("Devices.recordLegacyToken")(function* (tokenHash, userAgent) {
        const now = yield* Clock.currentTimeMillis
        const normalizedUa = normalizeOptionalString(userAgent)

        return yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const existing = legacySeen.get(tokenHash)
            if (existing) {
              const nextUa = existing.userAgent ?? normalizedUa
              const updated: LegacyTokenDevice = { ...existing, userAgent: nextUa, lastSeen: now }
              legacySeen.set(tokenHash, updated)
              legacyById.set(existing.id, updated)
              const lastWritten = lastSeenPersisted.get(existing.id) ?? 0
              if (now - lastWritten >= LAST_SEEN_THROTTLE_MS || nextUa !== existing.userAgent) {
                lastSeenPersisted.set(existing.id, now)
                yield* db
                  .update(DeviceLegacyTokenTable)
                  .set({ last_seen: now, user_agent: nextUa })
                  .where(eq(DeviceLegacyTokenTable.id, existing.id))
                  .run()
                  .pipe(Effect.orDie)
              }
              return updated
            }

            const record: LegacyTokenDevice = {
              id: generateLegacyId(),
              tokenHash,
              userAgent: normalizedUa,
              firstSeen: now,
              lastSeen: now,
              revokedAt: null,
            }

            yield* db
              .insert(DeviceLegacyTokenTable)
              .values({
                id: record.id,
                token_hash: record.tokenHash,
                user_agent: record.userAgent,
                first_seen: record.firstSeen,
                last_seen: record.lastSeen,
                revoked_at: record.revokedAt,
              })
              .onConflictDoNothing()
              .run()
              .pipe(Effect.orDie)

            const persisted = yield* db
              .select()
              .from(DeviceLegacyTokenTable)
              .where(eq(DeviceLegacyTokenTable.token_hash, tokenHash))
              .get()
              .pipe(Effect.orDie)

            const stored = persisted ? rowToLegacy(persisted) : record
            legacySeen.set(stored.tokenHash, stored)
            legacyById.set(stored.id, stored)
            if (stored.revokedAt !== null) legacyRevoked.add(stored.tokenHash)
            lastSeenPersisted.set(stored.id, stored.lastSeen)
            return stored
          }).pipe(Effect.uninterruptible),
        )
      }),

      isLegacyTokenRevoked: (tokenHash: string) => legacyRevoked.has(tokenHash),

      revokeLegacyToken: Effect.fn("Devices.revokeLegacyToken")(function* (id) {
        const revoked = yield* revokeLegacyInternal(id)
        if (!revoked) return false
        yield* fireRevocationHooks({ id: revoked.id, kind: "legacy", tokenHash: revoked.tokenHash })
        return true
      }),

      list: Effect.fn("Devices.list")(function* (workers = [], options) {
        const currentId = options?.currentDeviceId
        const items: DeviceListItem[] = []

        const workerById = new Map<string, WorkerSummary>()
        for (const w of workers) workerById.set(w.id, w)

        const linkedWorkerIds = new Set<string>()
        for (const c of byId.values()) {
          if (c.workerId !== null) linkedWorkerIds.add(c.workerId)
        }

        const sortedWorkers = [...workers]
          .filter((w) => !linkedWorkerIds.has(w.id))
          .sort((a, b) => a.id.localeCompare(b.id))
        for (const w of sortedWorkers) {
          const pairedAt = w.pairedAt ?? 0
          const lastSeen = w.lastSeen ?? pairedAt
          items.push({
            id: w.id,
            name: w.name ?? w.id,
            role: "worker",
            kind: "worker",
            capabilities: ["worker"],
            platform: w.platform ?? null,
            pairedAt,
            lastSeen,
            ...(currentId !== undefined ? { current: w.id === currentId } : {}),
          })
        }

        const sortedClients = [...byId.values()].sort(
          (a, b) => b.timeCreated - a.timeCreated || a.id.localeCompare(b.id),
        )
        for (const c of sortedClients) {
          const linkedWorker = c.workerId !== null ? workerById.get(c.workerId) : undefined
          const hasWorker = c.workerId !== null && c.workerKey !== null
          const capabilities: ReadonlyArray<DeviceCapability> = hasWorker ? ["client", "worker"] : ["client"]
          items.push({
            id: c.id,
            name: c.name,
            role: c.role,
            kind: "client",
            capabilities,
            ...(hasWorker ? { workerId: c.workerId } : {}),
            platform: c.platform ?? linkedWorker?.platform ?? null,
            pairedAt: c.timeCreated,
            lastSeen: Math.max(c.timeLastSeen, linkedWorker?.lastSeen ?? 0),
            ...(currentId !== undefined ? { current: c.id === currentId } : {}),
          })
        }

        const sortedLegacy = [...legacyById.values()]
          .filter((l) => l.revokedAt === null)
          .sort((a, b) => b.firstSeen - a.firstSeen || a.id.localeCompare(b.id))
        for (const l of sortedLegacy) {
          items.push({
            id: l.id,
            name: null,
            role: "client",
            kind: "legacy",
            capabilities: ["client"],
            platform: l.userAgent,
            pairedAt: l.firstSeen,
            lastSeen: l.lastSeen,
            ...(currentId !== undefined ? { current: l.id === currentId } : {}),
          })
        }

        return items
      }),

      remove: Effect.fn("Devices.remove")(function* (id, options) {
        // 1. Client device (`dev_*`) — atomically revokes both the client and any linked worker.
        const removedClient = yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const client = byId.get(id)
            if (!client) return undefined
            yield* db.delete(DeviceClientTable).where(eq(DeviceClientTable.id, id)).run().pipe(Effect.orDie)
            byId.delete(id)
            if (client.tokenHash !== null) byTokenHash.delete(client.tokenHash)
            if (client.key !== null) byKey.delete(client.key)
            if (client.workerId !== null) byWorkerId.delete(client.workerId)
            if (client.workerKey !== null) byWorkerKey.delete(client.workerKey)
            lastSeenPersisted.delete(id)
            return client
          }).pipe(Effect.uninterruptible),
        )
        if (removedClient) {
          if (removedClient.workerId !== null) {
            if (options?.removeWorker) {
              yield* options.removeWorker(removedClient.workerId)
            } else {
              yield* db
                .delete(MachineTable)
                .where(eq(MachineTable.id, removedClient.workerId as typeof MachineTable.$inferSelect.id))
                .run()
                .pipe(Effect.orDie)
            }
          }
          yield* fireRevocationHooks({
            id: removedClient.id,
            kind: "client",
            key: removedClient.key,
            tokenHash: removedClient.tokenHash,
            ...(removedClient.workerId !== null
              ? { workerId: removedClient.workerId, workerKey: removedClient.workerKey }
              : {}),
          })
          return true
        }

        // 2. Legacy token (`old_*`).
        if (legacyById.has(id)) {
          const revoked = yield* revokeLegacyInternal(id)
          if (!revoked) return false
          yield* fireRevocationHooks({ id: revoked.id, kind: "legacy", tokenHash: revoked.tokenHash })
          return true
        }

        // 3. Worker device (standalone, or linked to a client device — clear the parent link so nothing dangles).
        const linkedParent = yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const parent = byWorkerId.get(id)
            if (!parent) return undefined
            yield* db
              .update(DeviceClientTable)
              .set({ worker_id: null, worker_key: null })
              .where(eq(DeviceClientTable.id, parent.id))
              .run()
              .pipe(Effect.orDie)
            const updated: ClientDevice = { ...parent, workerId: null, workerKey: null }
            storeClient(updated)
            return parent
          }).pipe(Effect.uninterruptible),
        )

        const workerRow = yield* db
          .select({ id: MachineTable.id, key: MachineTable.key })
          .from(MachineTable)
          .where(eq(MachineTable.id, id as typeof MachineTable.$inferSelect.id))
          .get()
          .pipe(Effect.orDie)

        let removedWorker = false
        if (options?.removeWorker) {
          removedWorker = yield* options.removeWorker(id)
        } else if (workerRow) {
          const deleted = yield* db
            .delete(MachineTable)
            .where(eq(MachineTable.id, workerRow.id))
            .returning({ id: MachineTable.id })
            .get()
            .pipe(Effect.orDie)
          removedWorker = deleted !== undefined
        }

        if (!removedWorker && !linkedParent) return false
        yield* fireRevocationHooks({ id, kind: "worker", key: workerRow?.key ?? linkedParent?.workerKey ?? null })
        return true
      }),

      onRevoke: (hook) => {
        revocationHooks.add(hook)
        return () => {
          revocationHooks.delete(hook)
        }
      },

      getClient: (id) => byId.get(id),

      getClientByWorkerId: (workerId) => byWorkerId.get(workerId),

      getLegacyToken: (id) => legacyById.get(id),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })