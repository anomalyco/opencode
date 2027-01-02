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
import { Identity } from "../machine/identity.js"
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

export interface PeerDevice {
  readonly id: string
  readonly role: DeviceCapability
  readonly key: string
  readonly name: string | null
  readonly platform: string | null
}

export interface ClientDevice {
  readonly id: string
  readonly name: string | null
  readonly role: "client"
  readonly platform: string | null
  readonly key: string | null
  readonly tokenHash: string | null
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
  readonly workerName?: string
  readonly capability: DeviceCapability
  readonly legacy?: true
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


export interface BindClientKeyInput {
  readonly deviceId: string
  readonly key: Uint8Array
  readonly name?: string | null
  readonly platform?: string | null
  /** Allow replacing an existing `client_key` on the same device (e.g. an authenticated `client_token` rotating after restore). */
  readonly allowRotate?: boolean
}

export interface BindClientKeyResult {
  readonly id: string
  readonly device: ClientDevice
  readonly alreadyBound: boolean
  readonly replacedKey: string | null
}

export type BindClientKeyError = InvalidKey | ClientNotFound | KeyAlreadyPaired

export interface Interface {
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
   * Binds (or, with `allowRotate`, rotates) a 32-byte Ed25519 P2P client public key onto an existing paired client
   * device (`dev_*`), preserving its `token_hash` so HTTP fallback and single-row revocation both keep working.
   * Idempotent when already bound to the same key; fails with `KeyAlreadyPaired` if the key is claimed by another
   * client or worker, or if the device is already bound to a different key and `allowRotate` is not set.
   */
  readonly bindClientKey: (input: BindClientKeyInput) => Effect.Effect<BindClientKeyResult, BindClientKeyError>
  /** Verifies an `ocdev_*` bearer token against SQLite and throttles `time_last_seen` DB writes to 60s. */
  readonly verifyClientToken: (token: string) => Effect.Effect<ClientDevice | undefined>
  /** Looks up a P2P client device by raw 32-byte Ed25519 public key (or base64url string). */
  readonly lookupByKey: (pubKey: Uint8Array | string) => Effect.Effect<ClientDevice | undefined>
  /** Looks up a paired P2P client or worker by its 32-byte hashed blood-p2p v2 `peer_id`. */
  readonly lookupByPeerId: (peerId: Uint8Array) => Effect.Effect<PeerDevice | undefined>
  /** Records or updates a seen legacy password-derived token hash (`old_*`). */
  readonly recordLegacyToken: (tokenHash: string, userAgent?: string | null) => Effect.Effect<LegacyTokenDevice>
  /** Checks whether a legacy password-derived token hash has been revoked. */
  readonly isLegacyTokenRevoked: (tokenHash: string) => Effect.Effect<boolean>
  /** Marks a legacy token (`old_*`) revoked in SQLite and fires revocation hooks. */
  readonly revokeLegacyToken: (id: string) => Effect.Effect<boolean>
  /** Returns the device list across workers, clients, and active legacy tokens (one row per capability). */
  readonly list: (options?: { readonly currentDeviceId?: string }) => Effect.Effect<ReadonlyArray<DeviceListItem>>
  /**
   * Removes a device by `dev_*` ID or `worker_name`, or revokes a legacy token (`old_*`),
   * and invokes all registered revocation hooks.
   */
  readonly remove: (id: string) => Effect.Effect<boolean>
  /** Registers a hook invoked whenever any device or legacy token is removed/revoked. */
  readonly onRevoke: (hook: RevocationHook) => () => void
  /** Looks up a client device by its `dev_*` ID. */
  readonly getClient: (id: string) => Effect.Effect<ClientDevice | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Devices") {}

export function hashToken(token: string): string {
  return createHash("sha256").update(token, "utf8").digest("hex")
}

export function encodePublicKey(key: Uint8Array): string {
  return Buffer.from(key).toString("base64url")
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
  return !row.legacy && row.capability === "client" && row.time_revoked === null
}

function hasLegacyToken(row: DeviceRow): boolean {
  return row.legacy || row.id.startsWith(LEGACY_ID_PREFIX)
}

function rowToClient(row: DeviceRow): ClientDevice {
  return {
    id: row.id,
    name: row.name,
    role: "client",
    platform: row.platform,
    key: row.key,
    tokenHash: row.token_hash,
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
            .where(eq(DeviceTable.id, id))
            .get()
            .pipe(Effect.orDie)
          if (!row || !hasLegacyToken(row) || row.time_revoked !== null) return undefined
          const now = yield* Clock.currentTimeMillis
          // Keep a revoked tombstone with key cleared so stateless HMAC legacy tokens stay rejected
          // while freeing the Ed25519 key for future re-pairing.
          yield* db
            .update(DeviceTable)
            .set({ key: null, legacy: true, time_revoked: now })
            .where(eq(DeviceTable.id, id))
            .run()
            .pipe(Effect.orDie)
          lastSeenPersisted.delete(row.id)
          return row
        }).pipe(Effect.uninterruptible),
      )

    return Service.of({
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
                capability: "client",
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
            const existing = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.key, keyBase64Url))
              .get()
              .pipe(Effect.orDie)
            if (existing) {
              if (existing.capability === "client") {
                if (input.role === "client") {
                  const device = rowToClient(existing)
                  return {
                    id: device.id,
                    assignedName: device.name ?? "Client",
                    role: "client",
                    alreadyEnrolled: true,
                    device,
                  } satisfies EnrollP2pDeviceResult
                }
                return yield* new KeyAlreadyPaired({ existingId: existing.id, existingRole: "client" })
              }
              const existingWorkerId = existing.worker_name ?? existing.id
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
                  .where(and(eq(DeviceTable.capability, "worker"), eq(DeviceTable.worker_name, workerName)))
                  .get()
                  .pipe(Effect.orDie)
                if (byName) {
                  if (byName.key !== null) {
                    return yield* new KeyAlreadyPaired({ existingId: workerName, existingRole: "worker" })
                  }
                  const updated = yield* db
                    .update(DeviceTable)
                    .set({
                      key: keyBase64Url,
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
                    capability: "worker",
                    worker_name: workerName,
                    platform,
                    key: keyBase64Url,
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
                  capability: "worker",
                  worker_name: workerName,
                  platform,
                  key: keyBase64Url,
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
                capability: "client",
                platform,
                key: keyBase64Url,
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
                .where(eq(DeviceTable.key, keyBase64Url))
                .get()
                .pipe(Effect.orDie)
              if (raced && raced.capability === "client") {
                const device = rowToClient(raced)
                return {
                  id: device.id,
                  assignedName: device.name ?? "Client",
                  role: "client",
                  alreadyEnrolled: true,
                  device,
                } satisfies EnrollP2pDeviceResult
              }
              return yield* new KeyAlreadyPaired({
                existingId: raced ? (raced.worker_name ?? raced.id) : id,
                existingRole: raced?.capability ?? "client",
              })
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
            if (!row || row.capability !== "client" || row.time_revoked !== null) {
              return yield* new ClientNotFound({ id: input.deviceId })
            }
            const client = rowToClient(row)

            const nextName = client.name ?? normalizeOptionalString(input.name)
            const nextPlatform = normalizeOptionalString(input.platform) ?? client.platform

            if (client.key === keyBase64Url) {
              if (!row.legacy && nextName === client.name && nextPlatform === client.platform) {
                return { id: client.id, device: client, alreadyBound: true, replacedKey: null } satisfies BindClientKeyResult
              }
              const updatedRow = yield* db
                .update(DeviceTable)
                .set({ legacy: false, name: nextName, platform: nextPlatform })
                .where(eq(DeviceTable.id, client.id))
                .returning()
                .get()
                .pipe(Effect.orDie)
              const updated = updatedRow ? rowToClient(updatedRow) : { ...client, name: nextName, platform: nextPlatform }
              return { id: updated.id, device: updated, alreadyBound: true, replacedKey: null } satisfies BindClientKeyResult
            }

            if (client.key !== null && !input.allowRotate) {
              return yield* new KeyAlreadyPaired({ existingId: client.id, existingRole: "client" })
            }

            const existing = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.key, keyBase64Url))
              .get()
              .pipe(Effect.orDie)
            if (existing && existing.id !== client.id) {
              return yield* new KeyAlreadyPaired({
                existingId: existing.capability === "worker" ? (existing.worker_name ?? existing.id) : existing.id,
                existingRole: existing.capability,
              })
            }

            const updatedRow = yield* db
              .update(DeviceTable)
              .set({ key: keyBase64Url, legacy: false, name: nextName, platform: nextPlatform })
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
                .where(eq(DeviceTable.key, keyBase64Url))
                .get()
                .pipe(Effect.orDie)
              return yield* new KeyAlreadyPaired({
                existingId: raced ? (raced.capability === "worker" ? (raced.worker_name ?? raced.id) : raced.id) : client.id,
                existingRole: raced?.capability ?? "client",
              })
            }

            const updated = rowToClient(updatedRow)
            return {
              id: updated.id,
              device: updated,
              alreadyBound: false,
              replacedKey: client.key,
            } satisfies BindClientKeyResult
          }).pipe(Effect.uninterruptible),
        )
      }),

      verifyClientToken: Effect.fn("Devices.verifyClientToken")(function* (token) {
        if (!token.startsWith(TOKEN_PREFIX) || token.length <= TOKEN_PREFIX.length) return undefined
        const hash = hashToken(token)
        const row = yield* db
          .select()
          .from(DeviceTable)
          .where(
            and(
              eq(DeviceTable.token_hash, hash),
              eq(DeviceTable.capability, "client"),
              eq(DeviceTable.legacy, false),
            ),
          )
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
          .where(
            and(eq(DeviceTable.key, encoded), eq(DeviceTable.capability, "client"), eq(DeviceTable.legacy, false)),
          )
          .get()
          .pipe(Effect.orDie)
        if (!row) return undefined
        return yield* touchClientLastSeen(rowToClient(row))
      }),

      lookupByPeerId: Effect.fn("Devices.lookupByPeerId")(function* (peerId) {
        if (peerId.byteLength !== KEY_BYTES) return undefined
        const rows = yield* db
          .select()
          .from(DeviceTable)
          .where(and(isNotNull(DeviceTable.key), eq(DeviceTable.legacy, false)))
          .all()
          .pipe(Effect.orDie)
        for (const row of rows) {
          if (row.key === null || row.time_revoked !== null) continue
          const raw = Buffer.from(row.key, "base64url")
          if (raw.byteLength !== KEY_BYTES) continue
          if (!timingSafeEqual(Identity.peerId(raw), peerId)) continue
          if (row.capability === "client") {
            const client = yield* touchClientLastSeen(rowToClient(row))
            return {
              id: client.id,
              role: "client",
              key: row.key,
              name: client.name,
              platform: client.platform,
            } satisfies PeerDevice
          }
          if (row.worker_name === null) return undefined
          return {
            id: row.worker_name,
            role: "worker",
            key: row.key,
            name: row.worker_name,
            platform: row.platform,
          } satisfies PeerDevice
        }
        return undefined
      }),

      recordLegacyToken: Effect.fn("Devices.recordLegacyToken")(function* (tokenHash, userAgent) {
        const now = yield* Clock.currentTimeMillis
        const normalizedUa = normalizeOptionalString(userAgent)

        return yield* lock.withPermits(1)(
          Effect.gen(function* () {
            // Match by token_hash regardless of `legacy` so an upgraded `old_*` row is reused
            // on HTTP fallback without creating a duplicate or flipping `legacy` back to true.
            const existing = yield* db
              .select()
              .from(DeviceTable)
              .where(eq(DeviceTable.token_hash, tokenHash))
              .get()
              .pipe(Effect.orDie)
            if (existing) {
              if (existing.time_revoked !== null) return rowToLegacy(existing)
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
                capability: "client",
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
              .where(eq(DeviceTable.token_hash, tokenHash))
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

      isLegacyTokenRevoked: Effect.fn("Devices.isLegacyTokenRevoked")(function* (tokenHash: string) {
        const row = yield* db
          .select({ time_revoked: DeviceTable.time_revoked })
          .from(DeviceTable)
          .where(eq(DeviceTable.token_hash, tokenHash))
          .get()
          .pipe(Effect.orDie)
        return row !== undefined && row.time_revoked !== null
      }),

      revokeLegacyToken: Effect.fn("Devices.revokeLegacyToken")(function* (id) {
        const revoked = yield* revokeLegacyInternal(id)
        if (!revoked) return false
        yield* fireRevocationHooks(
          revoked.legacy
            ? { id: revoked.id, kind: "legacy", tokenHash: revoked.token_hash ?? "" }
            : { id: revoked.id, kind: "client", key: revoked.key, tokenHash: revoked.token_hash },
        )
        return true
      }),

      list: Effect.fn("Devices.list")(function* (options) {
        const currentId = options?.currentDeviceId
        const rows = yield* db.select().from(DeviceTable).all().pipe(Effect.orDie)

        const workers = rows
          .filter(
            (row): row is DeviceRow & { worker_name: Environment.ID } =>
              !row.legacy && row.capability === "worker" && row.worker_name !== null,
          )
          .sort((a, b) => a.worker_name.localeCompare(b.worker_name))
          .map(
            (row): DeviceListItem => ({
              id: row.id,
              name: row.name ?? row.worker_name,
              workerName: row.worker_name,
              capability: "worker",
              platform: row.platform,
              pairedAt: row.time_created,
              lastSeen: row.time_last_seen ?? row.time_created,
              ...(currentId !== undefined ? { current: row.id === currentId || row.worker_name === currentId } : {}),
            }),
          )

        const clients = rows
          .filter(isClientRow)
          .sort((a, b) => b.time_created - a.time_created || a.id.localeCompare(b.id))
          .map(
            (row): DeviceListItem => ({
              id: row.id,
              name: row.name,
              capability: "client",
              ...(row.key !== null ? { hasClientKey: true } : {}),
              ...(row.token_hash !== null ? { tokenHash: row.token_hash } : {}),
              platform: row.platform,
              pairedAt: row.time_created,
              lastSeen: row.time_last_seen ?? row.time_created,
              ...(currentId !== undefined ? { current: row.id === currentId } : {}),
            }),
          )

        const legacy = rows
          .filter((row) => row.legacy && row.time_revoked === null)
          .sort((a, b) => b.time_created - a.time_created || a.id.localeCompare(b.id))
          .map(
            (row): DeviceListItem => ({
              id: row.id,
              name: null,
              capability: "client",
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
              if (hasLegacyToken(byId)) {
                if (byId.time_revoked !== null) return undefined
                const now = yield* Clock.currentTimeMillis
                // Keep a revoked tombstone with key cleared so stateless HMAC legacy tokens stay rejected
                // (including after an `old_*` row was upgraded to P2P) and the key can be re-paired later.
                yield* db
                  .update(DeviceTable)
                  .set({ key: null, legacy: true, time_revoked: now })
                  .where(eq(DeviceTable.id, byId.id))
                  .run()
                  .pipe(Effect.orDie)
                lastSeenPersisted.delete(byId.id)
                if (byId.legacy) {
                  return { id: byId.id, kind: "legacy", tokenHash: byId.token_hash }
                }
                return { id: byId.id, kind: "client", key: byId.key, tokenHash: byId.token_hash }
              }
              yield* db.delete(DeviceTable).where(eq(DeviceTable.id, byId.id)).run().pipe(Effect.orDie)
              lastSeenPersisted.delete(byId.id)
              if (byId.capability === "client") {
                return {
                  id: byId.id,
                  kind: "client",
                  key: byId.key,
                  tokenHash: byId.token_hash,
                }
              }
              return { id: byId.worker_name ?? byId.id, kind: "worker", key: byId.key }
            }

            const byWorker = yield* db
              .select()
              .from(DeviceTable)
              .where(and(eq(DeviceTable.capability, "worker"), eq(DeviceTable.worker_name, Environment.ID.make(id))))
              .get()
              .pipe(Effect.orDie)
            if (!byWorker) return undefined

            yield* db.delete(DeviceTable).where(eq(DeviceTable.id, byWorker.id)).run().pipe(Effect.orDie)
            lastSeenPersisted.delete(byWorker.id)
            return { id, kind: "worker", key: byWorker.key }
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

      getClient: Effect.fn("Devices.getClient")(function* (id) {
        const row = yield* db.select().from(DeviceTable).where(eq(DeviceTable.id, id)).get().pipe(Effect.orDie)
        return row && isClientRow(row) ? rowToClient(row) : undefined
      }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })