export * as Devices from "./devices.js"

import { createHash, randomBytes, timingSafeEqual } from "node:crypto"
import { Machine } from "@opencode/schema/machine"
import { Workspace } from "@opencode/schema/workspace"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { and, eq, isNotNull } from "drizzle-orm"
import { Clock, Context, Effect, Layer, Schema, Semaphore } from "effect"
import { Database } from "../database/database.js"
import { isUniqueViolation } from "../database/errors.js"
import { Environment } from "../environment/index.js"
import { DeviceTable } from "./sql.js"

const KEY_BYTES = 32
const TOKEN_RANDOM_BYTES = 32
const ID_RANDOM_BYTES = 12
const TOKEN_PREFIX = "ocdev_"
const DEVICE_ID_PREFIX = "dev_"
const LEGACY_ID_PREFIX = "old_"
export const LAST_SEEN_THROTTLE_MS = 60_000

const isMachineName = Schema.is(Machine.Name)
const isWorkspaceID = Schema.is(Workspace.ID)

export type DeviceCapability = "client" | "worker"

export interface ClientDevice {
  readonly id: string
  readonly name: string | null
  readonly role: "client"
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

export interface DeviceListItem {
  readonly id: string
  readonly name: string | null
  readonly capabilities: ReadonlyArray<DeviceCapability>
  readonly legacy?: true
  readonly workerId?: string | null
  readonly hasClientKey?: true
  readonly tokenHash?: string
  readonly platform: string | null
  readonly pairedAt: number
  readonly lastSeen: number
  readonly current?: boolean
}

export interface RevocationEvent {
  readonly id: string
  readonly kind: "worker" | "client" | "legacy"
  readonly key?: string | null
  readonly tokenHash?: string | null
  readonly workerId?: string | null
  readonly workerKey?: string | null
  /** True when a worker's key was rotated in place rather than removed. */
  readonly replaced?: boolean
}

export type RevocationHook = (event: RevocationEvent) => Effect.Effect<void> | Promise<void> | void

export interface CreateTokenClientInput {
  readonly name?: string | null
  readonly platform?: string | null
  readonly userAgent?: string | null
}

export interface EnrollP2pDeviceInput {
  readonly key: Uint8Array
  readonly role: string
  readonly name?: string | null
  readonly platform?: string | null
  readonly fixedWorkerName?: string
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

export class ClientNotFound extends Schema.TaggedError<ClientNotFound>()("Devices.ClientNotFound", {
  id: Schema.String,
}) {
  override get message() {
    return `No paired client device with id ${JSON.stringify(this.id)}.`
  }
}

export type EnrollError = InvalidKey | InvalidRole | KeyAlreadyPaired

export interface LinkWorkerInput {
  readonly deviceId: string
  readonly key: Uint8Array
  readonly name?: string | null
  readonly platform?: string | null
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

export interface BindClientKeyInput {
  readonly deviceId: string
  readonly key: Uint8Array
  readonly name?: string | null
  readonly platform?: string | null
}

export interface BindClientKeyResult {
  readonly id: string
  readonly device: ClientDevice
  readonly alreadyBound: boolean
}

export type BindClientKeyError = InvalidKey | ClientNotFound | KeyAlreadyPaired

export interface Interface {
  /** Whether the device registry is ready to serve queries (always true once constructed). */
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
   * Binds a 32-byte Ed25519 P2P client public key onto an existing paired client device (`dev_*`),
   * preserving its `token_hash` so HTTP fallback and single-row revocation both keep working.
   * Idempotent when already bound to the same key; fails with `KeyAlreadyPaired` if the device is
   * already bound to a different key or if the key is claimed by another client or worker.
   */
  readonly bindClientKey: (input: BindClientKeyInput) => Effect.Effect<BindClientKeyResult, BindClientKeyError>
  /**
   * Links or replaces a 32-byte Ed25519 worker key on an existing paired client device (`dev_*`) in a single row update.
   * Idempotent when called with the same key for the same device; rejects keys already claimed by another device.
   */
  readonly linkWorker: (input: LinkWorkerInput) => Effect.Effect<LinkWorkerResult, LinkWorkerError>
  /**
   * Unlinks and removes the worker key from an existing paired client device (`dev_*`) without removing the client.
   * Fires revocation hooks for the worker name so active `opencode-link/1` connections close immediately.
   */
  readonly unlinkWorker: (deviceId: string) => Effect.Effect<UnlinkWorkerResult, ClientNotFound>
  /** Verifies an `ocdev_*` bearer token against SQLite and throttles `time_last_seen` DB writes to 60s. */
  readonly verifyClientToken: (token: string) => Effect.Effect<ClientDevice | undefined>
  /** Looks up a P2P client device by raw 32-byte Ed25519 public key (or base64url string). */
  readonly lookupByKey: (pubKey: Uint8Array | string) => Effect.Effect<ClientDevice | undefined>
  /** Records or updates a seen legacy password-derived token hash (`old_*`). */
  readonly recordLegacyToken: (tokenHash: string, userAgent?: string | null) => Effect.Effect<LegacyTokenDevice>
  /** Checks whether a legacy password-derived token hash has been revoked. */
  readonly isLegacyTokenRevoked: (tokenHash: string) => boolean
  /** Marks a legacy token (`old_*`) revoked in SQLite and fires revocation hooks. */
  readonly revokeLegacyToken: (id: string) => Effect.Effect<boolean>
  /** Returns the unified device list across standalone workers, clients (including linked workers), and active legacy tokens. */
  readonly list: (options?: { readonly currentDeviceId?: string }) => Effect.Effect<ReadonlyArray<DeviceListItem>>
  /**
   * Removes a device by `dev_*` ID or `worker_name`, or revokes a legacy token (`old_*`),
   * and invokes all registered revocation hooks. Removing a linked client's `worker_name` unlinks only the worker;
   * removing its `dev_*` ID atomically deletes both client and worker.
   */
  readonly remove: (id: string) => Effect.Effect<boolean>
  /** Registers a hook invoked whenever any device or legacy token is removed/revoked (or a worker key is rotated). */
  readonly onRevoke: (hook: RevocationHook) => () => void
  /** Looks up a client device by its `dev_*` ID. */
  readonly getClient: (id: string) => ClientDevice | undefined
  /** Looks up a client device by its linked `worker_name`. */
  readonly getClientByWorkerId: (workerId: string) => ClientDevice | undefined
  /** Looks up a legacy token record by its `old_*` ID. */
  readonly getLegacyToken: (id: string) => LegacyTokenDevice | undefined
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Devices") {}

export function hashToken(token: string): string {
  return createHash("sha256").update(token, "utf8").digest("hex")
}

export function encodePublicKey(key: Uint8Array): string {
  return Buffer.from(key).toString("base64url")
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

export function generateDeviceId(): string {
  return `${DEVICE_ID_PREFIX}${randomBytes(ID_RANDOM_BYTES).toString("base64url")}`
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

function isValidWorkerName(name: string): boolean {
  return name !== "local" && !isWorkspaceID(name) && isMachineName(name)
}

function slugifyWorkerName(proposed: string | null): string {
  const raw = (proposed ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .replace(/-{2,}/g, "-")
  const prefixed =
    raw.length >= 2 && /^[a-z]/.test(raw) ? raw.slice(0, 63) : raw.length > 0 ? `w-${raw}`.slice(0, 63) : "worker"
  const base = prefixed.replace(/-+$/, "")
  return base.length >= 2 && isValidWorkerName(base) ? base : "worker"
}

function deduplicateWorkerName(base: string, existing: ReadonlySet<string>): string {
  if (!existing.has(base) && isValidWorkerName(base)) return base
  for (let i = 2; i < 10_000; i++) {
    const suffix = `-${i}`
    const candidate = `${base.slice(0, 63 - suffix.length).replace(/-+$/, "")}${suffix}`
    if (!existing.has(candidate) && isValidWorkerName(candidate)) return candidate
  }
  return `${base.slice(0, 50)}-${crypto.randomUUID().slice(0, 8)}`
}

function safeHexEqual(a: string, b: string): boolean {
  if (a.length !== b.length || (a.length & 1) !== 0) return false
  const bufA = Buffer.from(a, "hex")
  const bufB = Buffer.from(b, "hex")
  if (bufA.byteLength !== bufB.byteLength) return false
  return timingSafeEqual(bufA, bufB)
}

type DeviceRow = typeof DeviceTable.$inferSelect

function isClientRow(row: DeviceRow): boolean {
  return !row.legacy && (row.client_key !== null || row.token_hash !== null)
}

function rowToClient(row: DeviceRow): ClientDevice {
  return {
    id: row.id,
    name: row.name,
    role: "client",
    platform: row.platform,
    key: row.client_key,
    tokenHash: row.token_hash,
    workerId: row.worker_name ?? null,
    workerKey: row.worker_key ?? null,
    timeCreated: row.time_created,
    timeLastSeen: row.time_last_seen ?? row.time_created,
  }
}

function rowToLegacy(row: DeviceRow): LegacyTokenDevice {
  return {
    id: row.id,
    tokenHash: row.token_hash ?? "",
    userAgent: row.platform,
    firstSeen: row.time_created,
    lastSeen: row.time_last_seen ?? row.time_created,
    revokedAt: row.time_revoked,
  }
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const database = yield* Database.Service
    const db = database.db
    const lock = Semaphore.makeUnsafe(1)
    const lastSeenPersisted = new Map<string, number>()
    const revocationHooks = new Set<RevocationHook>()

    const existingWorkerNames = () =>
      db
        .select({ worker_name: DeviceTable.worker_name })
        .from(DeviceTable)
        .where(isNotNull(DeviceTable.worker_name))
        .all()
        .pipe(
          Effect.orDie,
          Effect.map((rows) => new Set(rows.flatMap((row) => (row.worker_name === null ? [] : [row.worker_name])))),
        )

    const touchClientLastSeen = (device: ClientDevice) =>
      Effect.gen(function* () {
        const now = yield* Clock.currentTimeMillis
        const lastWritten = lastSeenPersisted.get(device.id) ?? device.timeLastSeen
        if (now - lastWritten >= LAST_SEEN_THROTTLE_MS) {
          lastSeenPersisted.set(device.id, now)
          yield* db
            .update(DeviceTable)
            .set({ time_last_seen: now })
            .where(eq(DeviceTable.id, device.id))
            .run()
            .pipe(Effect.orDie)
        }
        return { ...device, timeLastSeen: now }
      })

    const fireRevocationHooks = (event: RevocationEvent) =>
      Effect.forEach(
        [...revocationHooks],
        (hook) =>
          Effect.suspend(() => {
            const out = hook(event)
            if (Effect.isEffect(out)) return out
            if (out instanceof Promise) return Effect.promise(() => out)
            return Effect.void
          }).pipe(
            Effect.catchCause((cause) => Effect.logWarning("Devices revocation hook failed", { id: event.id, cause })),
          ),
        { concurrency: "unbounded", discard: true },
      )

    const revokeLegacyInternal = (id: string) =>
      lock.withPermits(1)(
        Effect.gen(function* () {
          const row = yield* db
            .select()
            .from(DeviceTable)
            .where(and(eq(DeviceTable.id, id), eq(DeviceTable.legacy, true)))
            .get()
            .pipe(Effect.orDie)
          if (!row || row.time_revoked !== null) return undefined
          const now = yield* Clock.currentTimeMillis
          yield* db
            .update(DeviceTable)
            .set({ time_revoked: now })
            .where(eq(DeviceTable.id, id))
            .run()
            .pipe(Effect.orDie)
          return rowToLegacy({ ...row, time_revoked: now })
        }).pipe(Effect.uninterruptible),
      )

    return Service.of({
      ready: () => true,

      createTokenClient: Effect.fn("Devices.createTokenClient")(function* (input) {
        const now = yield* Clock.currentTimeMillis
        const id = generateDeviceId()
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
              .insert(DeviceTable)
              .values({
                id,
                name,
                platform,
                token_hash: tokenHash,
                time_created: now,
                time_last_seen: now,
              })
              .run()
              .pipe(Effect.orDie)
            lastSeenPersisted.set(id, now)
          }).pipe(Effect.uninterruptible),
        )

        return { device, token }
      }),

      enrollP2pDevice: Effect.fn("Devices.enrollP2pDevice")(function* (input) {
        if (input.key.byteLength !== KEY_BYTES) {
          return yield* new InvalidKey({ length: input.key.byteLength })
        }
        if (input.role !== "client" && input.role !== "worker") {
          return yield* new InvalidRole({ role: input.role })
        }
        const keyBase64Url = encodePublicKey(input.key)

        return yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const existingClient = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.client_key, keyBase64Url))
              .get()
              .pipe(Effect.orDie)
            if (existingClient) {
              if (input.role === "client") {
                const device = rowToClient(existingClient)
                return {
                  id: device.id,
                  assignedName: device.name ?? "Client",
                  role: "client",
                  alreadyEnrolled: true,
                  device,
                } satisfies EnrollP2pDeviceResult
              }
              return yield* new KeyAlreadyPaired({ existingId: existingClient.id, existingRole: "client" })
            }

            const existingWorker = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.worker_key, keyBase64Url))
              .get()
              .pipe(Effect.orDie)
            if (existingWorker) {
              const existingWorkerId = existingWorker.worker_name ?? existingWorker.id
              if (input.role === "worker") {
                if (input.fixedWorkerName !== undefined && input.fixedWorkerName !== existingWorkerId) {
                  return yield* new KeyAlreadyPaired({ existingId: existingWorkerId, existingRole: "worker" })
                }
                return {
                  id: existingWorkerId,
                  assignedName: existingWorkerId,
                  role: "worker",
                  alreadyEnrolled: true,
                } satisfies EnrollP2pDeviceResult
              }
              return yield* new KeyAlreadyPaired({ existingId: existingWorkerId, existingRole: "worker" })
            }

            const now = yield* Clock.currentTimeMillis
            const name = normalizeOptionalString(input.name)
            const platform = normalizeOptionalString(input.platform)

            if (input.role === "worker") {
              if (input.fixedWorkerName !== undefined) {
                const workerName = Environment.ID.make(input.fixedWorkerName)
                const byName = yield* db
                  .select()
                  .from(DeviceTable)
                  .where(eq(DeviceTable.worker_name, workerName))
                  .get()
                  .pipe(Effect.orDie)
                if (byName) {
                  if (byName.worker_key !== null) {
                    return yield* new KeyAlreadyPaired({ existingId: workerName, existingRole: "worker" })
                  }
                  const updated = yield* db
                    .update(DeviceTable)
                    .set({
                      worker_key: keyBase64Url,
                      platform: platform ?? byName.platform,
                      time_last_seen: now,
                    })
                    .where(eq(DeviceTable.id, byName.id))
                    .returning({ id: DeviceTable.id })
                    .get()
                    .pipe(
                      Effect.catchIf(isUniqueViolation, () => Effect.succeed(undefined)),
                      Effect.orDie,
                    )
                  if (!updated) {
                    return yield* new KeyAlreadyPaired({ existingId: workerName, existingRole: "worker" })
                  }
                  return {
                    id: workerName,
                    assignedName: workerName,
                    role: "worker",
                    alreadyEnrolled: false,
                  } satisfies EnrollP2pDeviceResult
                }
                const inserted = yield* db
                  .insert(DeviceTable)
                  .values({
                    id: generateDeviceId(),
                    name,
                    worker_name: workerName,
                    platform,
                    worker_key: keyBase64Url,
                    time_created: now,
                    time_last_seen: now,
                  })
                  .returning({ id: DeviceTable.id })
                  .get()
                  .pipe(
                    Effect.catchIf(isUniqueViolation, () => Effect.succeed(undefined)),
                    Effect.orDie,
                  )
                if (!inserted) {
                  return yield* new KeyAlreadyPaired({ existingId: workerName, existingRole: "worker" })
                }
                return {
                  id: workerName,
                  assignedName: workerName,
                  role: "worker",
                  alreadyEnrolled: false,
                } satisfies EnrollP2pDeviceResult
              }

              const names = yield* existingWorkerNames()
              const workerName = Environment.ID.make(deduplicateWorkerName(slugifyWorkerName(name), names))
              const inserted = yield* db
                .insert(DeviceTable)
                .values({
                  id: generateDeviceId(),
                  name,
                  worker_name: workerName,
                  platform,
                  worker_key: keyBase64Url,
                  time_created: now,
                  time_last_seen: now,
                })
                .returning({ id: DeviceTable.id })
                .get()
                .pipe(
                  Effect.catchIf(isUniqueViolation, () => Effect.succeed(undefined)),
                  Effect.orDie,
                )
              if (!inserted) {
                return yield* new KeyAlreadyPaired({ existingId: workerName, existingRole: "worker" })
              }
              return {
                id: workerName,
                assignedName: workerName,
                role: "worker",
                alreadyEnrolled: false,
              } satisfies EnrollP2pDeviceResult
            }

            const id = generateDeviceId()
            const inserted = yield* db
              .insert(DeviceTable)
              .values({
                id,
                name,
                platform,
                client_key: keyBase64Url,
                time_created: now,
                time_last_seen: now,
              })
              .returning()
              .get()
              .pipe(
                Effect.catchIf(isUniqueViolation, () => Effect.succeed(undefined)),
                Effect.orDie,
              )

            if (!inserted) {
              const raced = yield* db
                .select()
                .from(DeviceTable)
                .where(eq(DeviceTable.client_key, keyBase64Url))
                .get()
                .pipe(Effect.orDie)
              if (raced) {
                const device = rowToClient(raced)
                return {
                  id: device.id,
                  assignedName: device.name ?? "Client",
                  role: "client",
                  alreadyEnrolled: true,
                  device,
                } satisfies EnrollP2pDeviceResult
              }
              return yield* new KeyAlreadyPaired({ existingId: id, existingRole: "client" })
            }

            lastSeenPersisted.set(id, now)
            const device = rowToClient(inserted)
            return {
              id: device.id,
              assignedName: device.name ?? "Client",
              role: "client",
              alreadyEnrolled: false,
              device,
            } satisfies EnrollP2pDeviceResult
          }).pipe(Effect.uninterruptible),
        )
      }),

      bindClientKey: Effect.fn("Devices.bindClientKey")(function* (input) {
        if (input.key.byteLength !== KEY_BYTES) {
          return yield* new InvalidKey({ length: input.key.byteLength })
        }
        const keyBase64Url = encodePublicKey(input.key)

        return yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const row = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.id, input.deviceId))
              .get()
              .pipe(Effect.orDie)
            if (!row || !isClientRow(row)) return yield* new ClientNotFound({ id: input.deviceId })
            const client = rowToClient(row)

            const nextName = client.name ?? normalizeOptionalString(input.name)
            const nextPlatform = normalizeOptionalString(input.platform) ?? client.platform

            if (client.key === keyBase64Url) {
              if (nextName === client.name && nextPlatform === client.platform) {
                return { id: client.id, device: client, alreadyBound: true } satisfies BindClientKeyResult
              }
              const updatedRow = yield* db
                .update(DeviceTable)
                .set({ name: nextName, platform: nextPlatform })
                .where(eq(DeviceTable.id, client.id))
                .returning()
                .get()
                .pipe(Effect.orDie)
              const updated = updatedRow ? rowToClient(updatedRow) : { ...client, name: nextName, platform: nextPlatform }
              return { id: updated.id, device: updated, alreadyBound: true } satisfies BindClientKeyResult
            }

            if (client.key !== null) {
              return yield* new KeyAlreadyPaired({ existingId: client.id, existingRole: "client" })
            }

            const existingClient = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.client_key, keyBase64Url))
              .get()
              .pipe(Effect.orDie)
            if (existingClient && existingClient.id !== client.id) {
              return yield* new KeyAlreadyPaired({
                existingId: existingClient.id,
                existingRole: "client",
              })
            }

            const existingWorker = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.worker_key, keyBase64Url))
              .get()
              .pipe(Effect.orDie)
            if (existingWorker) {
              return yield* new KeyAlreadyPaired({
                existingId: existingWorker.worker_name ?? existingWorker.id,
                existingRole: "worker",
              })
            }

            const updatedRow = yield* db
              .update(DeviceTable)
              .set({ client_key: keyBase64Url, name: nextName, platform: nextPlatform })
              .where(eq(DeviceTable.id, client.id))
              .returning()
              .get()
              .pipe(
                Effect.catchIf(isUniqueViolation, () => Effect.succeed(undefined)),
                Effect.orDie,
              )

            if (!updatedRow) {
              const raced = yield* db
                .select()
                .from(DeviceTable)
                .where(eq(DeviceTable.client_key, keyBase64Url))
                .get()
                .pipe(Effect.orDie)
              return yield* new KeyAlreadyPaired({
                existingId: raced?.id ?? client.id,
                existingRole: "client",
              })
            }

            const updated = rowToClient(updatedRow)
            return { id: updated.id, device: updated, alreadyBound: false } satisfies BindClientKeyResult
          }).pipe(Effect.uninterruptible),
        )
      }),

      linkWorker: Effect.fn("Devices.linkWorker")(function* (input) {
        if (input.key.byteLength !== KEY_BYTES) {
          return yield* new InvalidKey({ length: input.key.byteLength })
        }
        const keyBase64Url = encodePublicKey(input.key)

        const result = yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const row = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.id, input.deviceId))
              .get()
              .pipe(Effect.orDie)
            if (!row || !isClientRow(row)) return yield* new ClientNotFound({ id: input.deviceId })

            // Reject if key is already claimed by any paired client (including this device's own client_key).
            const existingClient = yield* db
              .select({ id: DeviceTable.id })
              .from(DeviceTable)
              .where(eq(DeviceTable.client_key, keyBase64Url))
              .get()
              .pipe(Effect.orDie)
            if (existingClient) {
              return yield* new KeyAlreadyPaired({ existingId: existingClient.id, existingRole: "client" })
            }

            // Reject if key is already claimed by any other device's worker key.
            const existingWorker = yield* db
              .select({ id: DeviceTable.id, worker_name: DeviceTable.worker_name })
              .from(DeviceTable)
              .where(eq(DeviceTable.worker_key, keyBase64Url))
              .get()
              .pipe(Effect.orDie)
            if (existingWorker && existingWorker.id !== row.id) {
              return yield* new KeyAlreadyPaired({
                existingId: existingWorker.worker_name ?? existingWorker.id,
                existingRole: "worker",
              })
            }

            const proposedName = normalizeOptionalString(input.name) ?? row.name
            const nextPlatform = normalizeOptionalString(input.platform) ?? row.platform

            // Idempotent retry: same worker key already linked to this client device.
            if (row.worker_key === keyBase64Url && row.worker_name !== null) {
              const nextRow = nextPlatform !== row.platform ? { ...row, platform: nextPlatform } : row
              if (nextPlatform !== row.platform) {
                yield* db
                  .update(DeviceTable)
                  .set({ platform: nextPlatform })
                  .where(eq(DeviceTable.id, row.id))
                  .run()
                  .pipe(Effect.orDie)
              }
              return {
                id: row.id,
                workerId: row.worker_name,
                assignedName: row.worker_name,
                device: rowToClient(nextRow),
                alreadyLinked: true,
                replacedWorkerId: null,
                replacedWorkerKey: null,
              } satisfies LinkWorkerResult
            }

            const previousWorkerId = row.worker_name
            const previousWorkerKey = row.worker_key
            const workerName =
              previousWorkerId ??
              Environment.ID.make(deduplicateWorkerName(slugifyWorkerName(proposedName), yield* existingWorkerNames()))

            const updated = yield* db
              .update(DeviceTable)
              .set({
                worker_name: workerName,
                worker_key: keyBase64Url,
                platform: nextPlatform,
              })
              .where(eq(DeviceTable.id, row.id))
              .returning()
              .get()
              .pipe(
                Effect.catchIf(isUniqueViolation, () => Effect.succeed(undefined)),
                Effect.orDie,
              )
            if (!updated) {
              return yield* new KeyAlreadyPaired({ existingId: workerName, existingRole: "worker" })
            }

            return {
              id: updated.id,
              workerId: workerName,
              assignedName: workerName,
              device: rowToClient(updated),
              alreadyLinked: false,
              replacedWorkerId: previousWorkerId,
              replacedWorkerKey: previousWorkerKey,
            } satisfies LinkWorkerResult
          }).pipe(Effect.uninterruptible),
        )

        if (
          result.replacedWorkerId !== null &&
          result.replacedWorkerKey !== null &&
          result.replacedWorkerKey !== keyBase64Url
        ) {
          yield* fireRevocationHooks({
            id: result.replacedWorkerId,
            kind: "worker",
            key: result.replacedWorkerKey,
            replaced: true,
          })
        }

        return result
      }),

      unlinkWorker: Effect.fn("Devices.unlinkWorker")(function* (deviceId) {
        const result = yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const row = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.id, deviceId))
              .get()
              .pipe(Effect.orDie)
            if (!row || !isClientRow(row)) return yield* new ClientNotFound({ id: deviceId })
            if (row.worker_name === null && row.worker_key === null) {
              return {
                unlinked: false,
                workerId: null,
                workerKey: null,
                device: rowToClient(row),
              } satisfies UnlinkWorkerResult
            }
            yield* db
              .update(DeviceTable)
              .set({ worker_name: null, worker_key: null })
              .where(eq(DeviceTable.id, row.id))
              .run()
              .pipe(Effect.orDie)
            return {
              unlinked: true,
              workerId: row.worker_name,
              workerKey: row.worker_key,
              device: rowToClient({ ...row, worker_name: null, worker_key: null }),
            } satisfies UnlinkWorkerResult
          }).pipe(Effect.uninterruptible),
        )

        if (result.unlinked && result.workerId !== null) {
          yield* fireRevocationHooks({
            id: result.workerId,
            kind: "worker",
            key: result.workerKey,
          })
        }

        return result
      }),

      verifyClientToken: Effect.fn("Devices.verifyClientToken")(function* (token) {
        if (!token.startsWith(TOKEN_PREFIX) || token.length <= TOKEN_PREFIX.length) return undefined
        const hash = hashToken(token)
        const row = yield* db
          .select()
          .from(DeviceTable)
          .where(and(eq(DeviceTable.token_hash, hash), eq(DeviceTable.legacy, false)))
          .get()
          .pipe(Effect.orDie)
        if (!row || row.token_hash === null) return undefined
        if (!safeHexEqual(hash, row.token_hash)) return undefined
        return yield* touchClientLastSeen(rowToClient(row))
      }),

      lookupByKey: Effect.fn("Devices.lookupByKey")(function* (pubKey) {
        const encoded =
          typeof pubKey === "string"
            ? pubKey.length > 0
              ? pubKey
              : undefined
            : pubKey.byteLength === KEY_BYTES
              ? encodePublicKey(pubKey)
              : undefined
        if (encoded === undefined) return undefined
        const row = yield* db
          .select()
          .from(DeviceTable)
          .where(and(eq(DeviceTable.client_key, encoded), eq(DeviceTable.legacy, false)))
          .get()
          .pipe(Effect.orDie)
        if (!row) return undefined
        return yield* touchClientLastSeen(rowToClient(row))
      }),

      recordLegacyToken: Effect.fn("Devices.recordLegacyToken")(function* (tokenHash, userAgent) {
        const now = yield* Clock.currentTimeMillis
        const normalizedUa = normalizeOptionalString(userAgent)

        return yield* lock.withPermits(1)(
          Effect.gen(function* () {
            const existing = yield* db
              .select()
              .from(DeviceTable)
              .where(and(eq(DeviceTable.token_hash, tokenHash), eq(DeviceTable.legacy, true)))
              .get()
              .pipe(Effect.orDie)
            if (existing) {
              const nextUa = existing.platform ?? normalizedUa
              const lastWritten = lastSeenPersisted.get(existing.id) ?? existing.time_last_seen ?? existing.time_created
              if (now - lastWritten >= LAST_SEEN_THROTTLE_MS || nextUa !== existing.platform) {
                lastSeenPersisted.set(existing.id, now)
                yield* db
                  .update(DeviceTable)
                  .set({ time_last_seen: now, platform: nextUa })
                  .where(eq(DeviceTable.id, existing.id))
                  .run()
                  .pipe(Effect.orDie)
              }
              return rowToLegacy({ ...existing, platform: nextUa, time_last_seen: now })
            }

            const id = generateLegacyId()
            yield* db
              .insert(DeviceTable)
              .values({
                id,
                token_hash: tokenHash,
                platform: normalizedUa,
                legacy: true,
                time_created: now,
                time_last_seen: now,
              })
              .onConflictDoNothing()
              .run()
              .pipe(Effect.orDie)

            const persisted = yield* db
              .select()
              .from(DeviceTable)
              .where(and(eq(DeviceTable.token_hash, tokenHash), eq(DeviceTable.legacy, true)))
              .get()
              .pipe(Effect.orDie)

            const stored: LegacyTokenDevice = persisted
              ? rowToLegacy(persisted)
              : { id, tokenHash, userAgent: normalizedUa, firstSeen: now, lastSeen: now, revokedAt: null }
            lastSeenPersisted.set(stored.id, stored.lastSeen)
            return stored
          }).pipe(Effect.uninterruptible),
        )
      }),

      isLegacyTokenRevoked: (tokenHash: string) => {
        const row = Effect.runSync(
          db
            .select({ time_revoked: DeviceTable.time_revoked })
            .from(DeviceTable)
            .where(and(eq(DeviceTable.token_hash, tokenHash), eq(DeviceTable.legacy, true)))
            .get()
            .pipe(Effect.orDie),
        )
        return row !== undefined && row.time_revoked !== null
      },

      revokeLegacyToken: Effect.fn("Devices.revokeLegacyToken")(function* (id) {
        const revoked = yield* revokeLegacyInternal(id)
        if (!revoked) return false
        yield* fireRevocationHooks({ id: revoked.id, kind: "legacy", tokenHash: revoked.tokenHash })
        return true
      }),

      list: Effect.fn("Devices.list")(function* (options) {
        const currentId = options?.currentDeviceId
        const rows = yield* db.select().from(DeviceTable).all().pipe(Effect.orDie)

        const workers = rows
          .filter((row): row is DeviceRow & { worker_name: Environment.ID } =>
            !row.legacy && !isClientRow(row) && row.worker_name !== null,
          )
          .sort((a, b) => a.worker_name.localeCompare(b.worker_name))
          .map(
            (row): DeviceListItem => ({
              id: row.worker_name,
              name: row.name ?? row.worker_name,
              capabilities: ["worker"],
              workerId: row.worker_name,
              platform: row.platform,
              pairedAt: row.time_created,
              lastSeen: row.time_last_seen ?? row.time_created,
              ...(currentId !== undefined ? { current: row.worker_name === currentId || row.id === currentId } : {}),
            }),
          )

        const clients = rows
          .filter(isClientRow)
          .sort((a, b) => b.time_created - a.time_created || a.id.localeCompare(b.id))
          .map((row): DeviceListItem => {
            const hasWorker = row.worker_name !== null && row.worker_key !== null
            return {
              id: row.id,
              name: row.name,
              capabilities: hasWorker ? ["client", "worker"] : ["client"],
              ...(hasWorker ? { workerId: row.worker_name } : {}),
              ...(row.client_key !== null ? { hasClientKey: true } : {}),
              platform: row.platform,
              pairedAt: row.time_created,
              lastSeen: row.time_last_seen ?? row.time_created,
              ...(currentId !== undefined ? { current: row.id === currentId } : {}),
            }
          })

        const legacy = rows
          .filter((row) => row.legacy && row.time_revoked === null)
          .sort((a, b) => b.time_created - a.time_created || a.id.localeCompare(b.id))
          .map(
            (row): DeviceListItem => ({
              id: row.id,
              name: null,
              capabilities: ["client"],
              legacy: true,
              ...(row.token_hash !== null ? { tokenHash: row.token_hash } : {}),
              platform: row.platform,
              pairedAt: row.time_created,
              lastSeen: row.time_last_seen ?? row.time_created,
              ...(currentId !== undefined ? { current: row.id === currentId } : {}),
            }),
          )

        return [...workers, ...clients, ...legacy]
      }),

      remove: Effect.fn("Devices.remove")(function* (id) {
        const event = yield* lock.withPermits(1)(
          Effect.gen(function* (): Effect.fn.Return<RevocationEvent | undefined> {
            const byId = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.id, id))
              .get()
              .pipe(Effect.orDie)
            if (byId) {
              if (byId.legacy) {
                if (byId.time_revoked !== null) return undefined
                const now = yield* Clock.currentTimeMillis
                yield* db
                  .update(DeviceTable)
                  .set({ time_revoked: now })
                  .where(eq(DeviceTable.id, byId.id))
                  .run()
                  .pipe(Effect.orDie)
                return { id: byId.id, kind: "legacy", tokenHash: byId.token_hash }
              }
              yield* db.delete(DeviceTable).where(eq(DeviceTable.id, byId.id)).run().pipe(Effect.orDie)
              lastSeenPersisted.delete(byId.id)
              if (isClientRow(byId)) {
                return {
                  id: byId.id,
                  kind: "client",
                  key: byId.client_key,
                  tokenHash: byId.token_hash,
                  ...(byId.worker_name !== null ? { workerId: byId.worker_name, workerKey: byId.worker_key } : {}),
                }
              }
              return { id: byId.worker_name ?? byId.id, kind: "worker", key: byId.worker_key }
            }

            const byWorker = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.worker_name, Environment.ID.make(id)))
              .get()
              .pipe(Effect.orDie)
            if (!byWorker) return undefined

            if (isClientRow(byWorker)) {
              yield* db
                .update(DeviceTable)
                .set({ worker_name: null, worker_key: null })
                .where(eq(DeviceTable.id, byWorker.id))
                .run()
                .pipe(Effect.orDie)
              return { id, kind: "worker", key: byWorker.worker_key }
            }

            yield* db.delete(DeviceTable).where(eq(DeviceTable.id, byWorker.id)).run().pipe(Effect.orDie)
            lastSeenPersisted.delete(byWorker.id)
            return { id, kind: "worker", key: byWorker.worker_key }
          }).pipe(Effect.uninterruptible),
        )

        if (!event) return false
        yield* fireRevocationHooks(event)
        return true
      }),

      onRevoke: (hook) => {
        revocationHooks.add(hook)
        return () => {
          revocationHooks.delete(hook)
        }
      },

      getClient: (id) => {
        const row = Effect.runSync(
          db.select().from(DeviceTable).where(eq(DeviceTable.id, id)).get().pipe(Effect.orDie),
        )
        return row && isClientRow(row) ? rowToClient(row) : undefined
      },

      getClientByWorkerId: (workerId) => {
        const row = Effect.runSync(
          db
            .select()
            .from(DeviceTable)
            .where(eq(DeviceTable.worker_name, Environment.ID.make(workerId)))
            .get()
            .pipe(Effect.orDie),
        )
        return row && isClientRow(row) ? rowToClient(row) : undefined
      },

      getLegacyToken: (id) => {
        const row = Effect.runSync(
          db
            .select()
            .from(DeviceTable)
            .where(and(eq(DeviceTable.id, id), eq(DeviceTable.legacy, true)))
            .get()
            .pipe(Effect.orDie),
        )
        return row ? rowToLegacy(row) : undefined
      },
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })