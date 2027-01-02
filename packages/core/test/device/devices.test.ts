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
      expect(workerEnrolled).toEqual({
        id: "gpu-1",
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
        id: "gpu-1",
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

      // Unified list includes workers, clients, and active legacy tokens with `current` marker.
      const beforeRevoke = yield* devices.list({ currentDeviceId: clientId })
      expect(
        beforeRevoke.map((d) => ({ id: d.id, capabilities: d.capabilities, legacy: d.legacy, current: d.current })),
      ).toEqual([
        { id: "gpu", capabilities: ["worker"], legacy: undefined, current: false },
        { id: clientId, capabilities: ["client"], legacy: undefined, current: true },
        { id: activeLegacyId, capabilities: ["client"], legacy: true, current: false },
        { id: legacyId, capabilities: ["client"], legacy: true, current: false },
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
      expect(yield* devices.revokeLegacyToken(legacyId)).toBe(false)

      // Revoked legacy token disappears from unified list.
      const afterRevoke = yield* devices.list()
      expect(afterRevoke.map((d) => d.id)).toEqual(["gpu", clientId, activeLegacyId])
    }).pipe(Effect.provide(buildFileLayers(dir.path)))

    // Session 2: fresh Devices layer over the same SQLite DB restores all caches + deny-list.
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      expect((yield* devices.verifyClientToken(clientToken))?.id).toBe(clientId)
      expect(yield* devices.isLegacyTokenRevoked(revokedHash)).toBe(true)
      expect(yield* devices.isLegacyTokenRevoked(activeHash)).toBe(false)
      const list = yield* devices.list()
      expect(list.map((d) => d.id)).toEqual(["gpu", clientId, activeLegacyId])
    }).pipe(Effect.provide(buildFileLayers(dir.path)))
  }),
)

it.effect("enforces key conflicts on linkWorker and supports idempotent linking with real Machines", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const machines = yield* Machines.Service

      const clientKey = new Uint8Array(randomBytes(32))
      const otherClientKey = new Uint8Array(randomBytes(32))
      const workerKey = new Uint8Array(randomBytes(32))
      const standaloneWorkerKey = new Uint8Array(randomBytes(32))

      const desktop = yield* devices.enrollP2pDevice({
        key: clientKey,
        role: "client",
        name: "Mac Studio",
        platform: "darwin/arm64",
      })
      expect(desktop.role).toBe("client")
      const otherClient = yield* devices.enrollP2pDevice({ key: otherClientKey, role: "client", name: "Phone" })
      yield* devices.enrollP2pDevice({
        key: standaloneWorkerKey,
        role: "worker",
        name: "gpu-box",
        platform: "linux/x64",
      })

      // Own client key, another client's key, and an existing standalone worker's key are all rejected.
      for (const conflictKey of [clientKey, otherClientKey, standaloneWorkerKey]) {
        const exit = yield* devices
          .linkWorker({ deviceId: desktop.id, key: conflictKey })
          .pipe(Effect.exit)
        expect(Exit.isFailure(exit)).toBe(true)
      }

      const linked = yield* devices.linkWorker({
        deviceId: desktop.id,
        key: workerKey,
        name: "Mac Studio",
      })
      expect(linked.workerId).toBe("mac-studio")
      expect(linked.alreadyLinked).toBe(false)
      expect(yield* machines.identify(workerKey)).toBe(Environment.ID.make("mac-studio"))

      // Idempotent retry succeeds; another client cannot steal the linked worker key.
      const retried = yield* devices.linkWorker({
        deviceId: desktop.id,
        key: workerKey,
      })
      expect(retried.alreadyLinked).toBe(true)
      expect(retried.replacedWorkerId).toBeNull()

      const stealExit = yield* devices
        .linkWorker({ deviceId: otherClient.id, key: workerKey })
        .pipe(Effect.exit)
      expect(Exit.isFailure(stealExit)).toBe(true)
    }).pipe(Effect.provide(buildMemoryLayers(dir.path)))
  }),
)

it.effect("persists linked worker state across restart and folds into unified list", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    let desktopId = ""
    const clientKey = new Uint8Array(randomBytes(32))
    const workerKey = new Uint8Array(randomBytes(32))

    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const desktop = yield* devices.enrollP2pDevice({
        key: clientKey,
        role: "client",
        name: "Mac Studio",
        platform: "darwin/arm64",
      })
      desktopId = desktop.id
      yield* devices.linkWorker({
        deviceId: desktopId,
        key: workerKey,
        name: "Mac Studio",
      })
    }).pipe(Effect.provide(buildFileLayers(dir.path)))

    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const machines = yield* Machines.Service
      expect((yield* devices.getClient(desktopId))?.workerId).toBe("mac-studio")
      expect(yield* machines.identify(workerKey)).toBe(Environment.ID.make("mac-studio"))

      yield* devices.enrollP2pDevice({
        key: new Uint8Array(randomBytes(32)),
        role: "worker",
        fixedWorkerName: "gpu-box",
        platform: "linux/x64",
      })
      const list = yield* devices.list()
      expect(list.map((d) => d.id)).not.toContain("mac-studio")
      expect(list.find((d) => d.id === "gpu-box")?.capabilities).toEqual(["worker"])
      expect(list.find((d) => d.id === desktopId)).toMatchObject({
        id: desktopId,
        capabilities: ["client", "worker"],
        workerId: "mac-studio",
      })
    }).pipe(Effect.provide(buildFileLayers(dir.path)))
  }),
)

it.effect("rotates, unlinks, and atomically removes a dual-key device with real Machines", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    yield* Effect.gen(function* () {
      const devices = yield* Devices.Service
      const machines = yield* Machines.Service

      const clientKey = new Uint8Array(randomBytes(32))
      const workerKey1 = new Uint8Array(randomBytes(32))
      const workerKey2 = new Uint8Array(randomBytes(32))

      const desktop = yield* devices.enrollP2pDevice({ key: clientKey, role: "client", name: "Mac Studio" })
      yield* devices.linkWorker({
        deviceId: desktop.id,
        key: workerKey1,
        name: "Mac Studio",
      })

      // Rotating key replaces the backing Machines key while keeping workerId.
      const rotated = yield* devices.linkWorker({
        deviceId: desktop.id,
        key: workerKey2,
      })
      expect(rotated.replacedWorkerId).toBe("mac-studio")
      expect(rotated.replacedWorkerKey).toBe(Devices.encodePublicKey(workerKey1))
      expect(Exit.isFailure(yield* machines.identify(workerKey1).pipe(Effect.exit))).toBe(true)
      expect(yield* machines.identify(workerKey2)).toBe(Environment.ID.make("mac-studio"))

      // Unlinking removes only the worker and fires a worker-only revocation hook.
      const revoked: Devices.RevocationEvent[] = []
      devices.onRevoke((ev) => {
        revoked.push(ev)
      })
      const unlinked = yield* devices.unlinkWorker(desktop.id)
      expect(unlinked.unlinked).toBe(true)
      expect(revoked).toEqual([{ id: "mac-studio", kind: "worker", key: Devices.encodePublicKey(workerKey2) }])
      expect((yield* devices.getClient(desktop.id))?.workerId).toBeNull()
      expect(yield* machines.list()).toEqual([])

      // Re-link and atomically remove the unified device: removes both client and backing machine.
      revoked.length = 0
      yield* devices.linkWorker({
        deviceId: desktop.id,
        key: workerKey2,
        name: "Mac Studio",
      })
      expect(yield* devices.remove(desktop.id)).toBe(true)
      expect(revoked).toEqual([
        {
          id: desktop.id,
          kind: "client",
          key: Devices.encodePublicKey(clientKey),
          tokenHash: null,
          workerId: "mac-studio",
          workerKey: Devices.encodePublicKey(workerKey2),
        },
      ])
      expect(yield* devices.getClient(desktop.id)).toBeUndefined()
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