import { expect } from "bun:test"
import { Database } from "@opencode/core/database/database"
import { Devices, DeviceTable } from "@opencode/core/device/index"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { KV } from "@opencode/core/kv"
import { Identity } from "@opencode/core/machine/identity"
import { Machines } from "@opencode/core/machine/machines"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { eq } from "drizzle-orm"
import { Machine } from "@opencode/schema/machine"
import { randomBytes } from "node:crypto"
import { mkdir, writeFile } from "node:fs/promises"
import path from "node:path"
import { Duration, Effect, Exit, Schema } from "effect"
import { TestClock } from "effect/testing"
import { tmpdirScoped } from "../fixture/tmpdir"
import { it } from "../lib/effect"

const tempGlobal = (directory: string) =>
  Global.node.replace(
    Global.layerWith({
      data: directory,
      cache: directory,
      config: directory,
      state: directory,
      tmp: directory,
      bin: directory,
      log: directory,
      repos: directory,
    }),
  )

const buildFileLayers = (directory: string) =>
  AppNodeBuilder.build(LayerNode.group([Database.node, Devices.node, Machines.node, Identity.node, KV.node]), [
    tempGlobal(directory),
    Database.node.replace(Database.configured({ path: path.join(directory, "opencode.db") })),
  ])

const buildMemoryLayers = (directory: string) =>
  AppNodeBuilder.build(LayerNode.group([Database.node, Devices.node, Machines.node, Identity.node, KV.node]), [
    tempGlobal(directory),
  ])

it.effect("creates, verifies, throttles last_seen, and removes token clients", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const { db } = yield* Database.Service

      const { device, token } = yield* devices.createTokenClient({
        name: "My Phone",
        platform: "ios",
      })
      expect(device.id.startsWith("dev_")).toBe(true)
      expect(token.startsWith("ocdev_")).toBe(true)
      expect(device.role).toBe("client")
      expect(device.name).toBe("My Phone")
      expect(device.platform).toBe("ios")
      expect(device.key).toBeNull()
      expect(device.tokenHash).toBe(Devices.hashToken(token))

      // Valid token verifies and returns device; bad token returns undefined.
      const verified = yield* devices.verifyClientToken(token)
      expect(verified?.id).toBe(device.id)
      expect(yield* devices.verifyClientToken("ocdev_invalid")).toBeUndefined()
      expect(yield* devices.verifyClientToken("not-a-device-token")).toBeUndefined()

      // Advance clock by 30s (< 60s throttle): in-memory lastSeen updates, DB write is throttled.
      const initialCreated = device.timeCreated
      yield* TestClock.adjust(Duration.seconds(30))
      const after30 = yield* devices.verifyClientToken(token)
      expect(after30?.timeLastSeen).toBe(initialCreated + 30_000)

      const rowAt30 = yield* db
        .select()
        .from(DeviceTable)
        .where(eq(DeviceTable.id, device.id))
        .get()
        .pipe(Effect.orDie)
      expect(rowAt30?.time_last_seen).toBe(initialCreated)

      // Advance another 31s (>= 60s total): SQLite time_last_seen is persisted.
      yield* TestClock.adjust(Duration.seconds(31))
      const after61 = yield* devices.verifyClientToken(token)
      expect(after61?.timeLastSeen).toBe(initialCreated + 61_000)

      const rowAt61 = yield* db
        .select()
        .from(DeviceTable)
        .where(eq(DeviceTable.id, device.id))
        .get()
        .pipe(Effect.orDie)
      expect(rowAt61?.time_last_seen).toBe(initialCreated + 61_000)

      // Removal deletes from DB + cache and fires revocation hooks.
      const revokedEvents: Devices.RevocationEvent[] = []
      const unsub = devices.onRevoke((ev) => {
        revokedEvents.push(ev)
      })
      const removed = yield* devices.remove(device.id)
      unsub()

      expect(removed).toBe(true)
      expect(revokedEvents).toEqual([
        { id: device.id, kind: "client", key: null, tokenHash: device.tokenHash },
      ])
      expect(yield* devices.verifyClientToken(token)).toBeUndefined()
      expect(yield* devices.getClient(device.id)).toBeUndefined()
      expect(yield* devices.remove(device.id)).toBe(false)
    }).pipe(Effect.provide(buildMemoryLayers(dir.path)))
  }),
)

it.effect("enforces key uniqueness across clients and workers and supports idempotent re-enroll", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const { db } = yield* Database.Service

      // Rejects invalid key lengths and invalid roles.
      const badKeyExit = yield* devices
        .enrollP2pDevice({ key: new Uint8Array(16), role: "client" })
        .pipe(Effect.exit)
      expect(Exit.isFailure(badKeyExit)).toBe(true)

      for (const badRole of ["admin", "desktop"]) {
        const badRoleExit = yield* devices
          .enrollP2pDevice({ key: randomBytes(32), role: badRole })
          .pipe(Effect.exit)
        expect(Exit.isFailure(badRoleExit)).toBe(true)
      }

      // Enroll a P2P client.
      const clientKey = new Uint8Array(randomBytes(32))
      const enrolled1 = yield* devices.enrollP2pDevice({
        key: clientKey,
        role: "client",
        name: "MacBook Pro",
        platform: "darwin",
      })
      expect(enrolled1.alreadyEnrolled).toBe(false)
      expect(enrolled1.id.startsWith("dev_")).toBe(true)
      expect(enrolled1.assignedName).toBe("MacBook Pro")
      expect(enrolled1.role).toBe("client")

      // Lookup by raw Uint8Array and base64url string.
      const byRaw = yield* devices.lookupByKey(clientKey)
      const byStr = yield* devices.lookupByKey(Devices.encodePublicKey(clientKey))
      expect(byRaw?.id).toBe(enrolled1.id)
      expect(byStr?.id).toBe(enrolled1.id)

      // Idempotent retry with the same client key returns the existing device without error.
      const retried = yield* devices.enrollP2pDevice({
        key: clientKey,
        role: "client",
        name: "Different Name",
        platform: "darwin",
      })
      expect(retried.alreadyEnrolled).toBe(true)
      expect(retried.id).toBe(enrolled1.id)
      expect(retried.assignedName).toBe("MacBook Pro")

      // Reusing a client's key to enroll as a worker fails with KeyAlreadyPaired.
      const crossRoleExit = yield* devices
        .enrollP2pDevice({
          key: clientKey,
          role: "worker",
          name: "gpu-box",
        })
        .pipe(Effect.exit)
      expect(Exit.isFailure(crossRoleExit)).toBe(true)

      // Enroll a worker directly into the unified device table.
      const workerKey = new Uint8Array(randomBytes(32))
      const workerKeyB64 = Devices.encodePublicKey(workerKey)
      const workerEnrolled = yield* devices.enrollP2pDevice({
        key: workerKey,
        role: "worker",
        name: "gpu-1",
        platform: "linux",
      })
      expect(workerEnrolled.id.startsWith("dev_")).toBe(true)
      expect(workerEnrolled).toEqual({
        id: workerEnrolled.id,
        assignedName: "gpu-1",
        role: "worker",
        alreadyEnrolled: false,
      })

      // Worker idempotent retry returns the same worker.
      const workerRetry = yield* devices.enrollP2pDevice({
        key: workerKey,
        role: "worker",
        name: "gpu-1",
      })
      expect(workerRetry).toEqual({
        id: workerEnrolled.id,
        assignedName: "gpu-1",
        role: "worker",
        alreadyEnrolled: true,
      })

      // Worker retry with mismatched fixedWorkerName fails with KeyAlreadyPaired.
      const fixedMismatch = yield* devices
        .enrollP2pDevice({
          key: workerKey,
          role: "worker",
          fixedWorkerName: "gpu-2",
        })
        .pipe(Effect.exit)
      expect(Exit.isFailure(fixedMismatch)).toBe(true)

      // Reusing a worker's key to enroll as a client fails with KeyAlreadyPaired.
      const workerAsClient = yield* devices
        .enrollP2pDevice({
          key: workerKey,
          role: "client",
        })
        .pipe(Effect.exit)
      expect(Exit.isFailure(workerAsClient)).toBe(true)

      // Removing a worker by worker_name removes from DeviceTable and fires revocation hooks.
      const events: Devices.RevocationEvent[] = []
      devices.onRevoke((ev) => {
        events.push(ev)
      })
      expect(yield* devices.remove("gpu-1")).toBe(true)
      expect(events).toEqual([{ id: "gpu-1", kind: "worker", key: workerKeyB64 }])

      // Removing a standalone worker by its dev_* primary key also works.
      const workerKey2 = new Uint8Array(randomBytes(32))
      yield* devices.enrollP2pDevice({ key: workerKey2, role: "worker", fixedWorkerName: "gpu-2" })
      const workerRow = yield* db
        .select()
        .from(DeviceTable)
        .where(eq(DeviceTable.worker_name, Environment.ID.make("gpu-2")))
        .get()
        .pipe(Effect.orDie)
      expect(workerRow?.id.startsWith("dev_")).toBe(true)
      expect(yield* devices.getClient(workerRow!.id)).toBeUndefined()
      expect(yield* devices.remove(workerRow!.id)).toBe(true)
      expect(events.at(-1)).toEqual({ id: "gpu-2", kind: "worker", key: Devices.encodePublicKey(workerKey2) })
    }).pipe(Effect.provide(buildMemoryLayers(dir.path)))
  }),
)

it.effect("persists legacy tokens, deny-lists them, and reloads caches across restarts", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    let legacyId = ""
    let activeLegacyId = ""
    let clientId = ""
    let clientToken = ""
    const revokedHash = Devices.hashToken("legacy-token-1")
    const activeHash = Devices.hashToken("legacy-token-2")

    // Session 1: create client + legacy tokens, revoke one legacy token.
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const { db } = yield* Database.Service

      const created = yield* devices.createTokenClient({ name: "Desktop", platform: "darwin" })
      clientId = created.device.id
      clientToken = created.token

      const l1 = yield* devices.recordLegacyToken(revokedHash, "OpenCode-iOS/1.0")
      yield* TestClock.adjust(Duration.seconds(1))
      const l2 = yield* devices.recordLegacyToken(activeHash, "OpenCode-Android/1.0")
      legacyId = l1.id
      activeLegacyId = l2.id
      expect(l1.id.startsWith("old_")).toBe(true)
      expect(yield* devices.isLegacyTokenRevoked(revokedHash)).toBe(false)

      // Throttled last_seen update on legacy token.
      yield* TestClock.adjust(Duration.seconds(65))
      const l2Updated = yield* devices.recordLegacyToken(activeHash)
      expect(l2Updated.lastSeen).toBeGreaterThan(l2.firstSeen)
      const persistedL2 = yield* db
        .select()
        .from(DeviceTable)
        .where(eq(DeviceTable.id, activeLegacyId))
        .get()
        .pipe(Effect.orDie)
      expect(persistedL2?.time_last_seen).toBe(l2Updated.lastSeen)

      yield* devices.enrollP2pDevice({
        key: new Uint8Array(randomBytes(32)),
        role: "worker",
        fixedWorkerName: "gpu",
        platform: "linux",
      })

      // List includes workers (with dev_* id + workerName), clients, and active legacy tokens with `current` marker.
      const beforeRevoke = yield* devices.list({ currentDeviceId: clientId })
      const gpuRow = beforeRevoke[0]!
      expect(gpuRow.id).toMatch(/^dev_/)
      expect(
        beforeRevoke.map((d) => ({
          id: d.id,
          workerName: d.workerName,
          capability: d.capability,
          legacy: d.legacy,
          current: d.current,
        })),
      ).toEqual([
        { id: gpuRow.id, workerName: "gpu", capability: "worker", legacy: undefined, current: false },
        { id: clientId, workerName: undefined, capability: "client", legacy: undefined, current: true },
        { id: activeLegacyId, workerName: undefined, capability: "client", legacy: true, current: false },
        { id: legacyId, workerName: undefined, capability: "client", legacy: true, current: false },
      ])

      // Revoke legacy token 1 via `remove`.
      const hooks: Devices.RevocationEvent[] = []
      devices.onRevoke((ev) => {
        hooks.push(ev)
      })
      expect(yield* devices.remove(legacyId)).toBe(true)
      expect(yield* devices.isLegacyTokenRevoked(revokedHash)).toBe(true)
      expect(yield* devices.isLegacyTokenRevoked(activeHash)).toBe(false)
      expect(hooks).toEqual([{ id: legacyId, kind: "legacy", tokenHash: revokedHash }])

      // Second revoke is idempotent (returns false).
      expect(yield* devices.remove(legacyId)).toBe(false)

      // Revoked legacy token disappears from list.
      const afterRevoke = yield* devices.list()
      expect(afterRevoke.map((d) => d.workerName ?? d.id)).toEqual(["gpu", clientId, activeLegacyId])
    }).pipe(Effect.provide(buildFileLayers(dir.path)))

    // Session 2: fresh Devices layer over the same SQLite DB restores all rows + deny-list.
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      expect((yield* devices.verifyClientToken(clientToken))?.id).toBe(clientId)
      expect(yield* devices.isLegacyTokenRevoked(revokedHash)).toBe(true)
      expect(yield* devices.isLegacyTokenRevoked(activeHash)).toBe(false)
      const list = yield* devices.list()
      expect(list.map((d) => d.workerName ?? d.id)).toEqual(["gpu", clientId, activeLegacyId])
    }).pipe(Effect.provide(buildFileLayers(dir.path)))
  }),
)

it.effect("stores client and worker as separate rows, isolates key lookups, and removes by id or worker_name", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const machines = yield* Machines.Service

      const clientKey = new Uint8Array(randomBytes(32))
      const workerKey = new Uint8Array(randomBytes(32))
      const workerKey2 = new Uint8Array(randomBytes(32))

      const desktop = yield* devices.enrollP2pDevice({
        key: clientKey,
        role: "client",
        name: "Mac Studio",
        platform: "darwin/arm64",
      })
      const worker = yield* devices.enrollP2pDevice({
        key: workerKey,
        role: "worker",
        name: "Mac Studio",
        platform: "darwin/arm64",
      })
      expect(worker.assignedName).toBe("mac-studio")

      // Client lookup ignores worker keys; worker identify ignores client keys.
      expect((yield* devices.lookupByKey(clientKey))?.id).toBe(desktop.id)
      expect(yield* devices.lookupByKey(workerKey)).toBeUndefined()
      expect(yield* machines.identify(workerKey)).toBe(Environment.ID.make("mac-studio"))
      expect(Exit.isFailure(yield* machines.identify(clientKey).pipe(Effect.exit))).toBe(true)

      // Both appear as separate rows with distinct dev_* IDs.
      const list = yield* devices.list()
      expect(list).toHaveLength(2)
      const workerRow = list.find((d) => d.capability === "worker")!
      const clientRow = list.find((d) => d.capability === "client")!
      expect(workerRow.id).toMatch(/^dev_/)
      expect(workerRow.id).not.toBe(desktop.id)
      expect(workerRow.workerName).toBe("mac-studio")
      expect(clientRow.id).toBe(desktop.id)
      expect(clientRow.workerName).toBeUndefined()

      // Removing a worker by worker_name leaves the client intact.
      const revoked: Devices.RevocationEvent[] = []
      devices.onRevoke((ev) => {
        revoked.push(ev)
      })
      expect(yield* devices.remove("mac-studio")).toBe(true)
      expect(revoked).toEqual([{ id: "mac-studio", kind: "worker", key: Devices.encodePublicKey(workerKey) }])
      expect((yield* devices.getClient(desktop.id))?.id).toBe(desktop.id)
      expect(yield* machines.list()).toEqual([])

      // Removing a worker by its dev_* id also works and fires revocation with worker_name.
      revoked.length = 0
      yield* devices.enrollP2pDevice({ key: workerKey2, role: "worker", fixedWorkerName: "gpu-box" })
      const gpuRow = (yield* devices.list()).find((d) => d.workerName === "gpu-box")!
      expect(yield* devices.remove(gpuRow.id)).toBe(true)
      expect(revoked).toEqual([{ id: "gpu-box", kind: "worker", key: Devices.encodePublicKey(workerKey2) }])
      expect(yield* machines.list()).toEqual([])
    }).pipe(Effect.provide(buildMemoryLayers(dir.path)))
  }),
)

it.live("scopes Identity home key to the database and only migrates legacy home-key into default opencode.db", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    const legacySeed = new Uint8Array(randomBytes(32))
    const legacyDir = path.join(dir.path, "machine")
    yield* Effect.promise(async () => {
      await mkdir(legacyDir, { recursive: true, mode: 0o700 })
      await writeFile(path.join(legacyDir, "home-key"), legacySeed, { mode: 0o600 })
    })

    const buildForDb = (dbPath: string) =>
      AppNodeBuilder.build(LayerNode.group([Database.node, KV.node, Identity.node]), [
        tempGlobal(dir.path),
        Database.node.replace(Database.configured({ path: dbPath })),
      ])

    const defaultSeed = yield* Identity.Service.use((id) => id.seed()).pipe(
      Effect.provide(buildForDb(path.join(dir.path, "opencode.db"))),
    )
    expect(defaultSeed).toEqual(legacySeed)

    const devDb = path.join(dir.path, "opencode-local.db")
    const devSeed1 = yield* Identity.Service.use((id) => id.seed()).pipe(Effect.provide(buildForDb(devDb)))
    const devSeed2 = yield* Identity.Service.use((id) => id.seed()).pipe(Effect.provide(buildForDb(devDb)))
    expect(devSeed1).not.toEqual(legacySeed)
    expect(devSeed2).toEqual(devSeed1)

    const memSeed = yield* Identity.Service.use((id) => id.seed()).pipe(Effect.provide(buildForDb(":memory:")))
    expect(memSeed).not.toEqual(legacySeed)
    expect(memSeed).not.toEqual(devSeed1)
  }),
)

it.effect("allows bindClientKey rotation only with allowRotate and rejects keys owned by other devices", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const a = yield* devices.createTokenClient({ name: "Phone" })
      const b = yield* devices.createTokenClient({ name: "Tablet" })
      const k1 = new Uint8Array(randomBytes(32))
      const k2 = new Uint8Array(randomBytes(32))
      const k3 = new Uint8Array(randomBytes(32))

      const first = yield* devices.bindClientKey({ deviceId: a.device.id, key: k1 })
      expect(first.alreadyBound).toBe(false)
      expect(first.replacedKey).toBeNull()

      expect(Exit.isFailure(yield* devices.bindClientKey({ deviceId: a.device.id, key: k2 }).pipe(Effect.exit))).toBe(
        true,
      )

      const rotated = yield* devices.bindClientKey({ deviceId: a.device.id, key: k2, allowRotate: true })
      expect(rotated.alreadyBound).toBe(false)
      expect(rotated.replacedKey).toBe(Devices.encodePublicKey(k1))
      expect(yield* devices.lookupByKey(k1)).toBeUndefined()
      expect((yield* devices.lookupByKey(k2))?.id).toBe(a.device.id)

      yield* devices.bindClientKey({ deviceId: b.device.id, key: k3 })
      expect(
        Exit.isFailure(
          yield* devices.bindClientKey({ deviceId: a.device.id, key: k3, allowRotate: true }).pipe(Effect.exit),
        ),
      ).toBe(true)

      // Machine.RelayUrl accepts only wss:// and ws://.
      const isRelay = Schema.is(Machine.RelayUrl)
      expect(isRelay("wss://p2p.anoma.ly/ws")).toBe(true)
      expect(isRelay("ws://127.0.0.1:8080/ws")).toBe(true)
      expect(isRelay("https://p2p.anoma.ly/ws")).toBe(false)
      expect(isRelay("http://127.0.0.1:8080/ws")).toBe(false)
    }).pipe(Effect.provide(buildMemoryLayers(dir.path)))
  }),
)

it.effect("upgrades a legacy old_* row in place and keeps a revoked tombstone on remove", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const { db } = yield* Database.Service
      const tokenHash = Devices.hashToken("legacy-upgrade-token")
      const legacy = yield* devices.recordLegacyToken(tokenHash, "OpenCode-iOS/1.0")
      expect(legacy.id.startsWith("old_")).toBe(true)

      const k1 = new Uint8Array(randomBytes(32))
      const k2 = new Uint8Array(randomBytes(32))
      const other = yield* devices.createTokenClient({ name: "Other" })
      const otherKey = new Uint8Array(randomBytes(32))
      yield* devices.bindClientKey({ deviceId: other.device.id, key: otherKey })

      // Rejects a key owned by another device without upgrading the legacy row.
      const conflict = yield* devices
        .bindClientKey({ deviceId: legacy.id, key: otherKey, allowRotate: true })
        .pipe(Effect.exit)
      expect(Exit.isFailure(conflict)).toBe(true)
      expect((yield* devices.list()).find((d) => d.id === legacy.id)?.legacy).toBe(true)

      // Upgrades the existing old_* row in place.
      const upgraded = yield* devices.bindClientKey({
        deviceId: legacy.id,
        key: k1,
        name: "Phone",
        platform: "ios",
        allowRotate: true,
      })
      expect(upgraded.id).toBe(legacy.id)
      expect(upgraded.alreadyBound).toBe(false)
      expect(upgraded.replacedKey).toBeNull()
      expect(upgraded.device.tokenHash).toBe(tokenHash)
      expect(upgraded.device.name).toBe("Phone")
      expect(upgraded.device.platform).toBe("ios")
      expect((yield* devices.lookupByKey(k1))?.id).toBe(legacy.id)
      expect((yield* devices.getClient(legacy.id))?.key).toBe(Devices.encodePublicKey(k1))

      // HTTP fallback via recordLegacyToken reuses the upgraded row without duplicating or flipping legacy back.
      yield* TestClock.adjust(Duration.seconds(65))
      const seen = yield* devices.recordLegacyToken(tokenHash, "OpenCode-iOS/2.0")
      expect(seen.id).toBe(legacy.id)
      const listed = yield* devices.list({ currentDeviceId: seen.id })
      expect(listed.length).toBe(2)
      const entry = listed.find((d) => d.id === legacy.id)!
      expect(entry.legacy).toBeUndefined()
      expect(entry.hasClientKey).toBe(true)
      expect(entry.name).toBe("Phone")
      expect(entry.platform).toBe("ios")
      expect(entry.current).toBe(true)

      // Idempotent retry and rotation.
      const retry = yield* devices.bindClientKey({ deviceId: legacy.id, key: k1, allowRotate: true })
      expect(retry.alreadyBound).toBe(true)
      const rotated = yield* devices.bindClientKey({ deviceId: legacy.id, key: k2, allowRotate: true })
      expect(rotated.replacedKey).toBe(Devices.encodePublicKey(k1))
      expect(yield* devices.lookupByKey(k1)).toBeUndefined()
      expect((yield* devices.lookupByKey(k2))?.id).toBe(legacy.id)

      // Removing leaves a revoked tombstone (key cleared) and fires onRevoke with both id and tokenHash.
      const hooks: Devices.RevocationEvent[] = []
      devices.onRevoke((ev) => {
        hooks.push(ev)
      })
      expect(yield* devices.remove(legacy.id)).toBe(true)
      expect(hooks).toEqual([
        { id: legacy.id, kind: "client", key: Devices.encodePublicKey(k2), tokenHash },
      ])
      expect(yield* devices.isLegacyTokenRevoked(tokenHash)).toBe(true)
      expect(yield* devices.lookupByKey(k2)).toBeUndefined()
      expect(yield* devices.getClient(legacy.id)).toBeUndefined()
      expect((yield* devices.list()).some((d) => d.id === legacy.id)).toBe(false)
      expect(yield* devices.remove(legacy.id)).toBe(false)

      const tombstone = yield* db
        .select()
        .from(DeviceTable)
        .where(eq(DeviceTable.id, legacy.id))
        .get()
        .pipe(Effect.orDie)
      expect(tombstone?.key).toBeNull()
      expect(tombstone?.token_hash).toBe(tokenHash)
      expect(tombstone?.legacy).toBe(true)
      expect(tombstone?.time_revoked).not.toBeNull()

      // Cannot bind a key onto a revoked tombstone, and the freed key can be re-paired.
      expect(
        Exit.isFailure(
          yield* devices.bindClientKey({ deviceId: legacy.id, key: k2, allowRotate: true }).pipe(Effect.exit),
        ),
      ).toBe(true)
      const repaired = yield* devices.enrollP2pDevice({ key: k2, role: "client", name: "Re-paired" })
      expect(repaired.alreadyEnrolled).toBe(false)
      expect(repaired.id).not.toBe(legacy.id)
    }).pipe(Effect.provide(buildMemoryLayers(dir.path)))
  }),
)