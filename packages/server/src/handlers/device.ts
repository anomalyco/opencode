import { App } from "@opencode/core/app"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Devices } from "@opencode/core/device"
import { BrowserTunnelGateway } from "@opencode/core/experimental/browser-tunnel/index"
import { Environment } from "@opencode/core/environment/index"
import { EnvironmentPath } from "@opencode/core/environment/path"
import { Environments } from "@opencode/core/environments"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { describeRefusal, NotSent } from "@opencode/core/machine/driver"
import { Identity } from "@opencode/core/machine/identity"
import { Join } from "@opencode/core/machine/join"
import { Machines } from "@opencode/core/machine/machines"
import { CloseReason, type CloseReasonCode, P2p } from "@opencode/core/machine/p2p"
import {
  DEFAULT_RELAY_URL,
  type TokenLookupKey,
  type TokenPairId,
  type TokenPairTable,
} from "@opencode/core/machine/p2p-binding"
import { PushList } from "@opencode/core/push/list"
import { AbsolutePath } from "@opencode/core/schema"
import { Workspace } from "@opencode/core/workspace"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import {
  ConflictError,
  FileNotFoundError,
  ForbiddenError,
  InvalidRequestError,
  ServiceUnavailableError,
  UnauthorizedError,
} from "@opencode/protocol/errors"
import {
  DEVICE_FILE_READ_PATH,
  DEVICE_FILE_TICKET_QUERY,
  DeviceNotFoundError,
  PairingNotFoundError,
} from "@opencode/protocol/groups/device"
import { Event as ConfigEvent, type Entry } from "@opencode/schema/config"
import type { Device } from "@opencode/schema/device"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Option, Schedule, Schema, Scope, Semaphore, Stream } from "effect"
import type { HttpServerRequest } from "effect/http"
import { HttpApiSchema } from "effect/http-api"
import { ServerAuth } from "../auth"
import { ContentHeaders } from "../content-headers"
import {
  authorizedRequest,
  isPrincipalRevoked,
  resolvePrincipal,
} from "../middleware/authorization"
import { ServerPairing } from "../pairing"
import { RemoteAccess } from "../remote-access"
import { DeviceStreamTracker } from "../stream-tracker"
import { serveFile } from "./fs"

const RESUME = Schedule.max([Schedule.spaced("500 millis"), Schedule.during("15 seconds")])
const READ_IN_FLIGHT = globalThis.navigator?.userAgent === "Cloudflare-Workers" ? 4 * 1024 * 1024 : undefined

function extractDeviceRelays(entries: ReadonlyArray<Entry>): ReadonlyArray<string> | false | undefined {
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i]
    if (entry?.type !== "document") continue
    const relays = entry.info.experimental?.device_relays
    if (relays !== undefined) return relays
  }
  return undefined
}

const readInlineConfigEntries = (content?: string): ReadonlyArray<Entry> => {
  if (content === undefined) return []
  const document = Config.parseInline(content)
  return Option.isSome(document) ? [document.value] : []
}

const readBaseConfigEntries = (inlineContent?: string) =>
  Effect.gen(function* () {
    const global = yield* Global.Service
    const locations = yield* LocationServiceMap.Service
    const fs = Option.getOrUndefined(yield* Effect.serviceOption(FSUtil.Service))
    const ref = Location.Ref.make({ directory: AbsolutePath.make(global.config) })
    const inline = readInlineConfigEntries(inlineContent)
    return Effect.gen(function* () {
      // If the config Location is already booted, read its live entries; otherwise avoid booting the
      // cold Location (which initializes ModelsDev and plugins) just to read a server-level flag.
      if (yield* locations.has(ref)) {
        if (locations.configEntries) {
          return yield* locations.configEntries(ref).pipe(Effect.orElseSucceed(() => inline))
        }
        return yield* Config.Service.use((config) => config.entries()).pipe(
          Effect.provide(locations.get(ref)),
          Effect.orElseSucceed(() => inline),
        )
      }
      if (inline.length > 0) return inline
      const envContent = process.env.OPENCODE_CONFIG_CONTENT
      if (envContent) {
        const parsed = readInlineConfigEntries(envContent)
        if (parsed.length > 0) return parsed
      }
      if (fs) {
        for (const filename of ["opencode.jsonc", "opencode.json"]) {
          const text = yield* fs
            .readFileStringSafe(`${global.config}/${filename}`)
            .pipe(Effect.orElseSucceed(() => undefined))
          if (text !== undefined) {
            const parsed = readInlineConfigEntries(text)
            if (parsed.length > 0) return parsed
          }
        }
      }
      return [] as ReadonlyArray<Entry>
    })
  })

const baseConfigDevicesEnabled = Effect.gen(function* () {
  const app = yield* App.Service
  const readEntries = yield* readBaseConfigEntries()
  return Effect.gen(function* () {
    const entries = yield* readEntries
    const overrides = yield* Flag.Overrides
    return Flag.resolve({ entries, channel: app.channel, overrides }).devices.enabled
  })
})

const baseConfigDeviceRelays = Effect.gen(function* () {
  const readEntries = yield* readBaseConfigEntries()
  return Effect.map(readEntries, extractDeviceRelays)
})

/** Server-level `devices` flag provider. */
export namespace DevicesFlag {
  export interface Interface {
    readonly enabled: Effect.Effect<boolean>
    readonly relays?: Effect.Effect<ReadonlyArray<string> | false | undefined>
  }

  export class Service extends Context.Service<Service, Interface>()("@opencode/DevicesFlag") {}

  export const configured = (inlineContent?: string) =>
    makeGlobalNode({
      service: Service,
      layer: Layer.effect(
        Service,
        Effect.gen(function* () {
          const app = yield* App.Service
          const readEntries = yield* readBaseConfigEntries(inlineContent)
          return Service.of({
            enabled: Effect.gen(function* () {
              const entries = yield* readEntries
              const overrides = yield* Flag.Overrides
              return Flag.resolve({ entries, channel: app.channel, overrides }).devices.enabled
            }),
            relays: Effect.map(readEntries, extractDeviceRelays),
          })
        }),
      ),
      deps: [App.node, FSUtil.node, Global.node, LocationServiceMap.node],
    })

  export const node = configured()

  export const inline = (content?: string) =>
    makeGlobalNode({
      service: Service,
      layer: Layer.effect(
        Service,
        Effect.gen(function* () {
          const app = yield* App.Service
          const document = content !== undefined ? Config.parseInline(content) : Option.none()
          const entries = Option.isSome(document) ? [document.value] : []
          const relays = Option.isSome(document) ? document.value.info.experimental?.device_relays : undefined
          return Service.of({
            enabled: Effect.map(
              Flag.Overrides,
              (overrides) => Flag.resolve({ entries, channel: app.channel, overrides }).devices.enabled,
            ),
            relays: Effect.succeed(relays),
          })
        }),
      ),
      deps: [App.node],
    })
}

/** Whether the `devices` flag is on in the server's base configuration. */
export const devicesEnabled = Effect.gen(function* () {
  const flag = Option.getOrUndefined(yield* Effect.serviceOption(DevicesFlag.Service))
  if (flag) return flag.enabled
  return yield* baseConfigDevicesEnabled
})

const deviceRelays = Effect.gen(function* () {
  const flag = Option.getOrUndefined(yield* Effect.serviceOption(DevicesFlag.Service))
  if (flag?.relays) return flag.relays
  return yield* baseConfigDeviceRelays
})

function slugifyWorkerName(proposed: string | null): string {
  const raw = (proposed ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .replace(/-{2,}/g, "-")
  let base = raw.length >= 2 && /^[a-z]/.test(raw) ? raw.slice(0, 63) : raw.length > 0 ? `w-${raw}`.slice(0, 63) : "worker"
  base = base.replace(/-+$/, "")
  if (base.length < 2 || base === "local" || Workspace.isID(base) || !Schema.is(Machines.Name)(base)) {
    base = "worker"
  }
  return base
}

function deduplicateWorkerName(base: string, existing: ReadonlySet<string>): string {
  if (!existing.has(base) && base !== "local" && !Workspace.isID(base) && Schema.is(Machines.Name)(base)) return base
  for (let i = 2; i < 10_000; i++) {
    const suffix = `-${i}`
    const candidate = `${base.slice(0, 63 - suffix.length).replace(/-+$/, "")}${suffix}`
    if (!existing.has(candidate) && candidate !== "local" && !Workspace.isID(candidate) && Schema.is(Machines.Name)(candidate)) {
      return candidate
    }
  }
  return `${base.slice(0, 50)}-${crypto.randomUUID().slice(0, 8)}`
}

interface ActiveP2pPairing {
  readonly pairId: TokenPairId
  readonly invitationId: string
  readonly lookupKey: TokenLookupKey
  seq: number
  readonly workerOnly: boolean
  readonly workerName?: string
}

function pairIdKey(id: TokenPairId) {
  return `${id.slot}:${id.gen}`
}

/**
 * Coordinates the server's optional `blood-p2p` listener (`P2p.listen`) with `Devices`, `Machines`,
 * `ServerPairing`, and `DeviceStreamTracker`.
 *
 * `P2p.listen` is ONLY bound when `ServerProcess.start` calls `attach(...)` — never in `createEmbeddedRoutes`
 * or `ServerFetch`. Revocation hooks (`Devices.onRevoke -> DeviceStreamTracker.revoke`) are always active.
 */
export namespace DeviceP2p {
  export interface AttachOptions {
    readonly emitConnection: (socket: P2p.PeerHttpSocket) => void
    readonly isServerReady: () => boolean
  }

  export interface Interface {
    readonly isAvailable: () => boolean
    readonly relays: () => ReadonlyArray<string>
    readonly activeConnections: (deviceId: string) => number
    readonly ensureBound: () => Effect.Effect<void>
    readonly revokeDevice: (deviceId: string) => Effect.Effect<void>
    readonly registerPairing: (input: {
      readonly id: string
      readonly code: string
      readonly workerOnly: boolean
      readonly workerName?: string
      readonly waitForPublish?: boolean
    }) => Effect.Effect<ServerPairing.PublishHook>
    readonly attach: (options: AttachOptions) => Effect.Effect<void, never, Scope.Scope>
    readonly shutdown: () => Effect.Effect<void>
  }

  export class Service extends Context.Service<Service, Interface>()("@opencode/DeviceP2p") {}

  export const node = makeGlobalNode({
    service: Service,
    layer: Layer.effect(
      Service,
      Effect.gen(function* () {
        const devices = yield* Devices.Service
        const machines = yield* Machines.Service
        const identity = yield* Identity.Service
        const pairing = yield* ServerPairing.Service
        const streamTracker = yield* DeviceStreamTracker.Service
        const browserTunnel = Option.getOrUndefined(yield* Effect.serviceOption(BrowserTunnelGateway.Service))
        const pushList = Option.getOrUndefined(yield* Effect.serviceOption(PushList.Service))
        const bus = yield* Bus.Service
        const enabled = yield* devicesEnabled
        const relaysConfig = yield* deviceRelays
        const policyDenied = yield* RemoteAccess.make

        let handle: P2p.EndpointHandle | undefined
        let pairTable: TokenPairTable | undefined
        let configuredRelays: ReadonlyArray<string> | false | undefined
        let canBind = false
        let ensureBound: Effect.Effect<void> | undefined
        const bindLock = Semaphore.makeUnsafe(1)
        const byPairId = new Map<string, ActiveP2pPairing>()
        const byInvitationId = new Map<string, ActiveP2pPairing>()

        const clearPairingEntries = () => {
          for (const entry of byPairId.values()) {
            try {
              entry.lookupKey.wipe()
            } catch {
              // Ignore wipe failures during cleanup.
            }
          }
          byPairId.clear()
          byInvitationId.clear()
        }

        const finishPairing = (invitationId: string, status: "used" | "closed") =>
          Effect.sync(() => {
            const active = byInvitationId.get(invitationId)
            if (!active) return
            byInvitationId.delete(invitationId)
            byPairId.delete(pairIdKey(active.pairId))
            if (pairTable) {
              try {
                pairTable.cancel(active.pairId)
              } catch {
                // Ignore already-claimed/cancelled slots.
              }
            }
            active.seq += 1
            const seedCopy = new Uint8Array(active.lookupKey.lookupSeed)
            try {
              active.lookupKey.wipe()
            } catch {
              // Ignore wipe errors.
            }
            if (!handle) {
              seedCopy.fill(0)
              return
            }
            Effect.runFork(
              handle.pairPublish(seedCopy, active.seq, status, 300).pipe(
                Effect.ensuring(Effect.sync(() => seedCopy.fill(0))),
                Effect.ignore,
              ),
            )
          })

        const unsubRevoke = devices.onRevoke((event) =>
          Effect.gen(function* () {
            if (event.id !== ServerAuth.PASSWORD_PRINCIPAL_ID) streamTracker.revoke(event.id)
            streamTracker.revoke(DeviceStreamTracker.workerPrincipalId(event.id))
            if (event.tokenHash) streamTracker.revoke(event.tokenHash)
            if (event.workerId) {
              if (event.workerId !== ServerAuth.PASSWORD_PRINCIPAL_ID) streamTracker.revoke(event.workerId)
              streamTracker.revoke(DeviceStreamTracker.workerPrincipalId(event.workerId))
            }
            if (browserTunnel) {
              if (event.id !== ServerAuth.PASSWORD_PRINCIPAL_ID) yield* browserTunnel.revokePrincipal(event.id)
              if (event.tokenHash) yield* browserTunnel.revokePrincipal(event.tokenHash)
              if (event.workerId && event.workerId !== ServerAuth.PASSWORD_PRINCIPAL_ID) {
                yield* browserTunnel.revokePrincipal(event.workerId)
              }
            }
            if (pushList) {
              yield* pushList.removeByPrincipal(event.id)
              if (event.tokenHash) yield* pushList.removeByPrincipal(event.tokenHash)
              if (event.workerId) yield* pushList.removeByPrincipal(event.workerId)
            }
            if (handle) {
              yield* handle.revokeDevice(event.id)
              if (event.workerId) yield* handle.revokeDevice(event.workerId)
            }
          }),
        )

        const unbindEndpoint = (mode: "policy" | "shutdown") =>
          bindLock.withPermits(1)(
            Effect.gen(function* () {
              const current = handle
              const table = pairTable
              handle = undefined
              pairTable = undefined
              clearPairingEntries()
              if (table) {
                try {
                  table.wipe()
                } catch {
                  // Ignore double-free on shutdown.
                }
              }
              if (current) {
                yield* mode === "policy" ? current.onPolicyDeny() : current.shutdown()
              }
            }),
          )

        const shutdown = Effect.fn("DeviceP2p.shutdown")(function* () {
          canBind = false
          ensureBound = undefined
          yield* unbindEndpoint("shutdown")
        })

        yield* Effect.addFinalizer(() =>
          Effect.sync(unsubRevoke).pipe(Effect.andThen(shutdown())),
        )

        const currentRelays = (): ReadonlyArray<string> => {
          if (configuredRelays === false) return []
          if (Array.isArray(configuredRelays)) return configuredRelays
          if (handle) {
            const liveUrls = handle.endpoint.signal.urls
            return liveUrls.length > 0 ? liveUrls : [DEFAULT_RELAY_URL]
          }
          return [DEFAULT_RELAY_URL]
        }

        const attach = Effect.fn("DeviceP2p.attach")(function* (options: AttachOptions) {
          const testing = yield* P2p.Testing
          const scope = yield* Scope.Scope
          const runPromise = Effect.runPromiseWith(yield* Effect.context<never>())

          const bindIfAllowed = Effect.gen(function* () {
            if (handle) return
            if (!(yield* enabled)) return
            if ((yield* policyDenied) !== undefined) return

            const binding = yield* Effect.promise(() => testing.load())
            if (!binding) {
              canBind = false
              return
            }

            configuredRelays = yield* relaysConfig

            const table = new binding.pair.TokenPairTable(ServerPairing.MAX_ACTIVE_CODES)
            pairTable = table

            const p2pServices = Context.empty().pipe(
              Context.add(Identity.Service, identity),
              Context.add(Machines.Service, machines),
              Context.add(P2p.Testing, testing),
            )

            const bound = yield* P2p.listen({
              relays: configuredRelays,
              isEnabled: () => Effect.runPromise(enabled),
              isPolicyAllowed: () => Effect.runPromise(policyDenied.pipe(Effect.map((m) => m === undefined))),
              isServerReady: options.isServerReady,
              pairTable: table,
              emitConnection: options.emitConnection,
              lookupDevice: async (peerKey) => {
                const client = await Effect.runPromise(devices.lookupByKey(peerKey))
                if (client) {
                  return {
                    id: client.id,
                    role: client.role,
                    key: client.key ?? Devices.encodePublicKey(peerKey),
                    name: client.name,
                    platform: client.platform,
                  }
                }
                const workerId = await Effect.runPromise(
                  machines.identify(peerKey).pipe(Effect.orElseSucceed(() => undefined)),
                )
                if (workerId) {
                  return {
                    id: workerId,
                    role: "worker",
                    key: Devices.encodePublicKey(peerKey),
                    name: workerId,
                    platform: null,
                  }
                }
                return undefined
              },
              onEnroll: async ({ pairId, req }) => {
                const key = pairIdKey(pairId)
                const entry = byPairId.get(key)
                if (!entry) return { ok: false, reason: CloseReason.Aborted }

                const closeInvitation = async (reason: ServerPairing.CloseReason) => {
                  await runPromise(pairing.cancel(entry.invitationId, reason))
                  await runPromise(finishPairing(entry.invitationId, "closed"))
                }

                if (entry.workerOnly && req.role !== "worker") {
                  await closeInvitation("cancelled")
                  return { ok: false, reason: CloseReason.WrongRole }
                }

                const checkAllowed = async (): Promise<CloseReasonCode | undefined> => {
                  if ((await runPromise(policyDenied)) !== undefined) return CloseReason.PolicyDenied
                  if (!(await runPromise(enabled))) return CloseReason.Transient
                  if (!handle) return CloseReason.Aborted
                  return undefined
                }

                const claimId = await runPromise(pairing.reserveP2p(entry.invitationId))
                if (!claimId) {
                  return { ok: false, reason: CloseReason.Aborted }
                }

                const preDenied = await checkAllowed()
                if (preDenied !== undefined) {
                  await closeInvitation(preDenied === CloseReason.PolicyDenied ? "policy" : "cancelled")
                  return { ok: false, reason: preDenied }
                }

                let createdWorkerId: Environment.ID | undefined
                const enrolled = await runPromise(
                  devices
                    .enrollP2pDevice({
                      key: req.ed25519Pub,
                      role: req.role,
                      name: req.name,
                      platform: req.platform,
                      ...(entry.workerName !== undefined ? { fixedWorkerName: entry.workerName } : {}),
                      lookupWorkerByKey: (keyB64) =>
                        machines.identify(Buffer.from(keyB64, "base64url")).pipe(
                          Effect.map((id) => ({ id, name: id })),
                          Effect.orElseSucceed(() => undefined),
                        ),
                      enrollWorker: (input) =>
                        Effect.gen(function* () {
                          const existingList = yield* machines.list()
                          const existingNames = new Set(existingList.map((m) => m.id as string))
                          const chosenName =
                            input.fixedWorkerName ??
                            deduplicateWorkerName(slugifyWorkerName(input.proposedName), existingNames)
                          const id = yield* machines.add(chosenName).pipe(
                            Effect.tap((added) =>
                              Effect.sync(() => {
                                createdWorkerId = added
                              }),
                            ),
                            Effect.catchTag("Machines.AlreadyExists", (e) => Effect.succeed(e.machine)),
                            Effect.orDie,
                          )
                          const joinStr = yield* machines.invite(id, { reach: [] }).pipe(Effect.orDie)
                          const decoded = Option.getOrUndefined(Join.decode(joinStr))
                          if (!decoded) return yield* Effect.die(new Error("Failed to decode internal worker invite"))
                          yield* machines.join({ secret: decoded.secret, key: input.key }).pipe(Effect.orDie)
                          return { id, assignedName: id }
                        }).pipe(
                          Effect.onError(() =>
                            createdWorkerId !== undefined
                              ? machines.remove(createdWorkerId).pipe(Effect.ignore)
                              : Effect.void,
                          ),
                        ),
                    })
                    .pipe(
                      Effect.match({
                        onFailure: (err) => ({ ok: false as const, err }),
                        onSuccess: (res) => ({ ok: true as const, res }),
                      }),
                      Effect.catchCause(() => Effect.succeed({ ok: false as const, err: undefined })),
                    ),
                )

                if (!enrolled.ok) {
                  await closeInvitation("cancelled")
                  const err = enrolled.err
                  const reason =
                    err?._tag === "Devices.InvalidRole"
                      ? CloseReason.WrongRole
                      : err?._tag === "Devices.KeyAlreadyPaired"
                        ? CloseReason.IdentityMismatch
                        : CloseReason.Aborted
                  return { ok: false, reason }
                }

                const res = enrolled.res
                let rolledBack = false
                const rollbackEnrollment = async () => {
                  if (rolledBack) return
                  rolledBack = true
                  if (res.alreadyEnrolled) return
                  await runPromise(
                    devices
                      .remove(res.id, {
                        removeWorker: (workerId) => machines.remove(Environment.ID.make(workerId)),
                      })
                      .pipe(Effect.ignore),
                  )
                }

                const postDenied = await checkAllowed()
                const currentHandle = handle
                if (postDenied !== undefined || !currentHandle) {
                  await rollbackEnrollment()
                  await closeInvitation(postDenied === CloseReason.PolicyDenied ? "policy" : "cancelled")
                  return { ok: false, reason: postDenied ?? CloseReason.Aborted }
                }

                if (!(await runPromise(pairing.get(entry.invitationId)))) {
                  await rollbackEnrollment()
                  await runPromise(finishPairing(entry.invitationId, "closed"))
                  return { ok: false, reason: CloseReason.Aborted }
                }

                return {
                  ok: true,
                  resp: {
                    serverPub: currentHandle.publicKey,
                    deviceId: res.id,
                    assignedName: res.assignedName,
                    relayUrls: [...currentRelays()],
                  },
                  commit: async () => {
                    const commitDenied = await checkAllowed()
                    if (commitDenied !== undefined) {
                      await rollbackEnrollment()
                      await closeInvitation(commitDenied === CloseReason.PolicyDenied ? "policy" : "cancelled")
                      return false
                    }
                    const consumed = await runPromise(
                      pairing.consumeP2p(
                        entry.invitationId,
                        {
                          id: res.id,
                          name: res.assignedName,
                          role: res.role,
                        },
                        claimId,
                      ),
                    )
                    if (!consumed) {
                      await rollbackEnrollment()
                      await runPromise(finishPairing(entry.invitationId, "closed"))
                      return false
                    }
                    await runPromise(finishPairing(entry.invitationId, "used"))
                    return true
                  },
                  rollback: async () => {
                    await rollbackEnrollment()
                    await closeInvitation("cancelled")
                  },
                }
              },
            }).pipe(
              Effect.provide(p2pServices),
              Scope.provide(scope),
              Effect.catchCause((cause) =>
                Effect.logWarning("blood-p2p listener could not bind; P2P pairing unavailable", { cause }).pipe(
                  Effect.as(undefined),
                ),
              ),
            )

            if (!bound) {
              try {
                table.wipe()
              } catch {
                // Ignore cleanup failure.
              }
              if (pairTable === table) pairTable = undefined
              return
            }

            // Re-check after async bind so a concurrent disable/deny cannot leave an orphan endpoint.
            const deniedAfterBind = (yield* policyDenied) !== undefined
            if (deniedAfterBind || !(yield* enabled)) {
              try {
                table.wipe()
              } catch {
                // Ignore cleanup failure.
              }
              if (pairTable === table) pairTable = undefined
              yield* deniedAfterBind ? bound.onPolicyDeny() : bound.shutdown()
              return
            }

            handle = bound
          })

          const bindSerialized = bindLock.withPermits(1)(bindIfAllowed)
          ensureBound = bindSerialized

          const hasPairedP2pDevices = Effect.gen(function* () {
            const pairedMachines = yield* machines.list().pipe(Effect.orElseSucceed(() => []))
            if (pairedMachines.length > 0) return true
            const pairedDevices = yield* devices.list().pipe(Effect.orElseSucceed(() => []))
            return pairedDevices.some((device) => device.kind !== "legacy")
          })

          // Check the `devices` flag before calling `testing.load()` so compiled builds do not extract
          // the native blood-p2p shared library when `devices` is disabled.
          canBind = false
          const isOn = yield* enabled
          if (isOn) {
            const initialBinding = yield* Effect.promise(() => testing.load())
            canBind = initialBinding !== undefined
            if (canBind) {
              configuredRelays = yield* relaysConfig
              // Bind eagerly only when this server already has paired P2P workers/clients; otherwise bind lazily
              // on the first pairing code so unused servers don't create state files or hold idle relay sockets.
              if (yield* hasPairedP2pDevices) {
                yield* bindSerialized
              }
            }
          }

          // Watch live config changes for managed policy (`experimental.server.pair: deny`),
          // enabling `devices` after startup, and relay updates.
          yield* bus.subscribe(ConfigEvent.Updated).pipe(
            Stream.runForEach(() =>
              Effect.gen(function* () {
                const denied = yield* policyDenied
                if (denied !== undefined) {
                  canBind = false
                  yield* pairing.cancelAll("policy")
                  streamTracker.revokeAllPaired()
                  if (browserTunnel) {
                    yield* browserTunnel.revokeMatching(
                      (id) => id !== undefined && id !== ServerAuth.PASSWORD_PRINCIPAL_ID,
                    )
                  }
                  yield* unbindEndpoint("policy")
                  return
                }
                const nowEnabled = yield* enabled
                if (!nowEnabled) {
                  canBind = false
                  yield* pairing.cancelAll("cancelled")
                  streamTracker.revokeMatching(DeviceStreamTracker.isDevicePrincipal)
                  if (browserTunnel) {
                    yield* browserTunnel.revokeMatching(
                      (id) => id !== undefined && DeviceStreamTracker.isDevicePrincipal(id),
                    )
                  }
                  yield* unbindEndpoint("shutdown")
                  return
                }
                const nextRelays = yield* relaysConfig
                configuredRelays = nextRelays
                const available = handle !== undefined || (yield* Effect.promise(() => testing.load())) !== undefined
                canBind = available
                if (handle && Array.isArray(nextRelays)) {
                  yield* handle.updateRelays(nextRelays)
                }
                if (!handle && canBind && (yield* hasPairedP2pDevices)) {
                  yield* bindSerialized
                }
              }).pipe(Effect.ignore),
            ),
            Effect.forkIn(scope),
          )
        })

        const registerPairing = Effect.fn("DeviceP2p.registerPairing")(function* (input: {
          readonly id: string
          readonly code: string
          readonly workerOnly: boolean
          readonly workerName?: string
          readonly waitForPublish?: boolean
        }): Effect.fn.Return<ServerPairing.PublishHook> {
          if (!handle && ensureBound) {
            yield* ensureBound
          }
          const current = handle
          const table = pairTable
          if (!current || !table) return {}

          const lookupKey = yield* Effect.promise(() => current.binding.pair.deriveTokenLookupKey(input.code))
          const inserted = yield* Effect.promise(() => table.insert(lookupKey))
          const pairId = inserted.id

          const entry: ActiveP2pPairing = {
            pairId,
            invitationId: input.id,
            lookupKey,
            seq: 1,
            workerOnly: input.workerOnly,
            ...(input.workerName !== undefined ? { workerName: input.workerName } : {}),
          }
          byPairId.set(pairIdKey(pairId), entry)
          byInvitationId.set(input.id, entry)

          const openSeed = new Uint8Array(lookupKey.lookupSeed)
          if (input.waitForPublish) {
            yield* current.pairPublish(openSeed, entry.seq, "open", 300, { timeoutMs: 2_500 }).pipe(
              Effect.ensuring(Effect.sync(() => openSeed.fill(0))),
              Effect.ignore,
            )
          } else {
            Effect.runFork(
              current.pairPublish(openSeed, entry.seq, "open", 300).pipe(
                Effect.ensuring(Effect.sync(() => openSeed.fill(0))),
                Effect.ignore,
              ),
            )
          }

          return {
            onUsed: () => finishPairing(input.id, "used"),
            onClose: () => finishPairing(input.id, "closed"),
          }
        })

        return Service.of({
          isAvailable: () => handle !== undefined || canBind,
          relays: currentRelays,
          activeConnections: (deviceId) => handle?.activeConnections(deviceId) ?? 0,
          ensureBound: () => (!handle && ensureBound ? ensureBound : Effect.void),
          revokeDevice: (deviceId) => (handle ? handle.revokeDevice(deviceId) : Effect.void),
          registerPairing,
          attach,
          shutdown,
        })
      }),
    ),
    deps: [
      App.node,
      Devices.node,
      Machines.node,
      Identity.node,
      ServerPairing.node,
      DeviceStreamTracker.node,
      BrowserTunnelGateway.node,
      PushList.node,
      Bus.node,
      DevicesFlag.node,
      Global.node,
      LocationServiceMap.node,
    ],
  })
}

/**
 * `device.*` and `pair.*` HTTP routes in the `server.experimental` group.
 * Every route requires the `devices` flag (returning 403 when off, matching `handlers/machine.ts`).
 */
export const makeDevice = Effect.gen(function* () {
  const enabled = yield* devicesEnabled
  const devices = yield* Devices.Service
  const machines = yield* Machines.Service
  const identity = yield* Identity.Service
  const environments = yield* Environments.Service
  const pairing = yield* ServerPairing.Service
  const streamTracker = yield* DeviceStreamTracker.Service
  const p2p = yield* DeviceP2p.Service
  const auth = yield* ServerAuth.Config
  const denied = yield* RemoteAccess.make

  const requireEnabled = Effect.gen(function* () {
    if (yield* enabled) return
    return yield* new ForbiddenError({ message: "Devices are disabled; enable experimental.devices" })
  })

  const requireAllowed = Effect.gen(function* () {
    const message = yield* denied
    if (message !== undefined) return yield* new ForbiddenError({ message })
  })

  const requirePairedClientPrincipal = Effect.fnUntraced(function* (
    request: HttpServerRequest.HttpServerRequest,
  ) {
    yield* requireEnabled
    yield* requireAllowed
    const principal = yield* resolvePrincipal(request, auth, devices)
    if (principal?.kind === "p2p_client" || principal?.kind === "client_token") {
      return principal
    }
    return yield* new ForbiddenError({
      message: "Worker self-registration requires a paired client device (P2P client or ocdev_ device token).",
    })
  })

  const offline = (device: string, error?: NotSent) =>
    new ServiceUnavailableError({
      message:
        error?.offline._tag === "Refused"
          ? `device ${device} is offline: ${describeRefusal(error.offline.reason)}`
          : `device ${device} is offline`,
      service: device,
    })

  const unavailable = (workspace: string, cause?: unknown) =>
    new ServiceUnavailableError({
      message: `workspace ${workspace} is unavailable${cause instanceof Error && cause.message ? `: ${cause.message}` : ""}`,
      service: workspace,
    })

  const parse = Effect.fnUntraced(function* (text: string) {
    yield* requireEnabled
    const parsed = EnvironmentPath.parse(text)
    if (
      !parsed ||
      !(Workspace.isID(parsed.environment) || Schema.is(Machines.Name)(parsed.environment)) ||
      text.includes("\u0000")
    )
      return yield* new InvalidRequestError({
        message: `Not a device path: ${JSON.stringify(text)}. Write <device>:/… or <device>:~/…`,
        field: "path",
      })
    return { device: parsed.environment, written: parsed.path }
  })

  const workerEnvironment = Effect.fnUntraced(function* (device: Environment.ID) {
    yield* machines.ready(device).pipe(
      Effect.catchTags({
        "Machines.NotFound": (error) => Effect.fail(new DeviceNotFoundError({ device, message: error.message })),
        "Machine.NotSent": (error) => Effect.fail(offline(device, error)),
      }),
    )
    return yield* machines
      .get(device)
      .pipe(
        Effect.catchTag("Machines.NotFound", (error) =>
          Effect.fail(new DeviceNotFoundError({ device, message: error.message })),
        ),
      )
  })

  const workspaceEnvironment = (workspace: Environment.ID) =>
    environments
      .lookup(workspace)
      .pipe(Effect.mapError((error) => new DeviceNotFoundError({ device: workspace, message: error.message })))

  const locate = Effect.fnUntraced(function* (text: string) {
    const parsed = yield* parse(text)
    const workspace = Workspace.isID(parsed.device)
    const environment = workspace
      ? yield* workspaceEnvironment(parsed.device)
      : yield* workerEnvironment(parsed.device)
    const absolute = yield* EnvironmentPath.resolvePrefixed({
      machine: parsed.device,
      written: parsed.written,
      text,
      rules: environment.path,
      home: environment.home?.pipe(
        Effect.mapError((cause) => (workspace ? unavailable(parsed.device, cause) : offline(parsed.device))),
      ),
      rejectWindowsShare: true,
    }).pipe(
      Effect.catchTags({
        "Machine.WindowsShareNotAllowed": (error) =>
          Effect.fail(new InvalidRequestError({ message: error.message, field: "path" })),
        "Machine.NotAbsolute": (error) =>
          Effect.fail(new InvalidRequestError({ message: error.message, field: "path" })),
      }),
    )
    return { device: parsed.device, environment, absolute }
  })

  const fileErrors = <A>(
    effect: Effect.Effect<A, Environment.NotFound | Environment.WrongKind | Environment.Failed>,
    device: string,
    text: string,
    kind: string,
  ) =>
    effect.pipe(
      Effect.catchTags({
        "Environment.NotFound": () =>
          Effect.fail(new FileNotFoundError({ path: text, message: `${kind} not found: ${text}` })),
        "Environment.WrongKind": () =>
          Effect.fail(new FileNotFoundError({ path: text, message: `${kind} not found: ${text}` })),
        "Environment.Failed": (error) => {
          if (error.cause instanceof WorkspaceDriver.Error || error.cause instanceof WorkspaceDriver.ProviderNotFound)
            return Effect.fail(unavailable(device, error.cause))
          if (error.cause instanceof Workspace.NotFound)
            return Effect.fail(new DeviceNotFoundError({ device, message: error.cause.message }))
          if (error.transient || error.cause instanceof NotSent)
            return Effect.fail(offline(device, error.cause instanceof NotSent ? error.cause : undefined))
          const reason = error.cause instanceof Error ? error.cause.message : String(error.cause)
          const message = `${device} could not serve ${text}: ${reason}`
          return Effect.fail(
            /EACCES|EPERM|permission denied|access is denied/i.test(reason)
              ? new ForbiddenError({ message })
              : new ConflictError({ message, resource: text }),
          )
        },
      }),
    )

  return {
    list: Effect.fn("DeviceHandler.list")(function* (request: HttpServerRequest.HttpServerRequest) {
      yield* requireEnabled
      const principal = yield* resolvePrincipal(request, auth, devices)
      let currentDeviceId: string | undefined
      if (principal?.kind === "client_token" || principal?.kind === "p2p_client") {
        currentDeviceId = principal.deviceId
      } else if (principal?.kind === "legacy_session") {
        const legacy = yield* devices.recordLegacyToken(principal.tokenHash, request.headers["user-agent"])
        currentDeviceId = legacy.id
      }

      const workerList = yield* machines.list()
      const workerById = new Map(workerList.map((w) => [w.id as string, w]))
      const workerSummaries = workerList.map((w) => ({
        id: w.id as string,
        name: w.id as string,
        platform: w.status.type === "online" ? `${w.status.os}/${w.status.arch}` : null,
      }))

      const unified = yield* devices.list(workerSummaries, { currentDeviceId })

      const data: Device.Info[] = unified.map((item) => {
        let status: Device.Status
        if (item.kind === "worker") {
          const worker = workerById.get(item.id)
          status = worker ? worker.status : { type: "offline" }
        } else if (item.kind === "client") {
          const client = devices.getClient(item.id)
          const linkedWorker = item.workerId ? workerById.get(item.workerId) : undefined
          const p2pActive = p2p.activeConnections(item.id) > 0
          const trackedActive = streamTracker.activeCount(item.id) > 0
          if (linkedWorker?.status.type === "online") {
            status = linkedWorker.status
          } else if (p2pActive) {
            status = { type: "online", connection: { type: "p2p" } }
          } else if (trackedActive || item.current === true) {
            status = { type: "online", connection: { type: client?.key ? "p2p" : "http" } }
          } else if (linkedWorker?.status.type === "incompatible") {
            status = linkedWorker.status
          } else {
            status = { type: "offline" }
          }
        } else {
          const legacy = devices.getLegacyToken(item.id)
          const trackedActive =
            streamTracker.activeCount(item.id) > 0 ||
            (legacy !== undefined && streamTracker.activeCount(legacy.tokenHash) > 0)
          status = trackedActive || item.current === true ? { type: "online", connection: { type: "http" } } : { type: "offline" }
        }

        const workerTargetId = item.kind === "worker" ? item.id : (item.workerId ?? undefined)
        const runningProcesses =
          workerTargetId !== undefined ? machines.runningProcesses(Environment.ID.make(workerTargetId)) : undefined

        return {
          id: item.id,
          name: item.name,
          role: item.role,
          kind: item.kind,
          capabilities: [...item.capabilities],
          ...(item.workerId !== undefined && item.workerId !== null ? { workerId: item.workerId } : {}),
          platform: item.platform,
          pairedAt: item.pairedAt > 0 ? item.pairedAt : null,
          lastSeen: item.lastSeen > 0 ? item.lastSeen : null,
          current: item.current === true,
          ...(runningProcesses !== undefined && runningProcesses > 0 ? { runningProcesses } : {}),
          status,
        }
      })

      return { data }
    }),

    remove: Effect.fn("DeviceHandler.remove")(function* (id: string) {
      yield* requireEnabled
      const removed = yield* devices.remove(id, {
        removeWorker: (workerId) => machines.remove(Environment.ID.make(workerId)),
      })
      if (!removed) {
        return yield* new DeviceNotFoundError({ device: id, message: `No device with id ${JSON.stringify(id)}.` })
      }
      return HttpApiSchema.NoContent.make()
    }),

    add: Effect.fn("DeviceHandler.add")(function* (payload: Device.AddPayload) {
      yield* requireEnabled
      yield* requireAllowed
      if (!Schema.is(Machines.Name)(payload.name)) {
        return yield* new InvalidRequestError({
          message: new Machines.InvalidName({ name: payload.name }).message,
          kind: "invalid_name",
          field: "name",
        })
      }
      const existing = yield* machines.list()
      if (existing.some((m) => m.id === payload.name)) {
        return yield* new ConflictError({
          message: `Device ${JSON.stringify(payload.name)} already exists. Remove it first to pair it again.`,
          resource: payload.name,
        })
      }

      // Issue the worker-only pairing token invitation; if P2P is bound, register in TokenPairTable & publish rendezvous record.
      let hook: ServerPairing.PublishHook = {}
      const issued = yield* pairing.issueToken({
        workerName: payload.name,
        publishHook: {
          onUsed: (dev, ctx) => hook.onUsed?.(dev, ctx),
          onClose: (reason, ctx) => hook.onClose?.(reason, ctx),
        },
      })
      if (p2p.isAvailable()) {
        hook = yield* p2p.registerPairing({
          id: issued.id,
          code: issued.code,
          workerOnly: true,
          workerName: payload.name,
          waitForPublish: true,
        })
      }
      return { data: { id: issued.id, code: issued.code, expires_in: issued.expires_in } }
    }),

    registerSelfWorker: Effect.fn("DeviceHandler.registerSelfWorker")(function* (
      payload: Device.RegisterSelfWorkerPayload,
      request: HttpServerRequest.HttpServerRequest,
    ) {
      const principal = yield* requirePairedClientPrincipal(request)
      const keyBytes = Devices.decodePublicKey(payload.key)
      if (!keyBytes) {
        return yield* new InvalidRequestError({
          message: "Invalid worker public key: expected a 32-byte Ed25519 key encoded as base64url or hex.",
          kind: "invalid_key",
          field: "key",
        })
      }

      const linked = yield* devices
        .linkWorker({
          deviceId: principal.deviceId,
          key: keyBytes,
          name: payload.name,
          platform: payload.platform,
          lookupWorkerByKey: (keyB64) =>
            machines.identify(Buffer.from(keyB64, "base64url")).pipe(
              Effect.map((id) => ({ id, name: id })),
              Effect.orElseSucceed(() => undefined),
            ),
          enrollWorker: (input) =>
            Effect.gen(function* () {
              let targetId: Environment.ID
              if (input.existingWorkerId !== null) {
                targetId = Environment.ID.make(input.existingWorkerId)
              } else {
                const existingList = yield* machines.list()
                const existingNames = new Set(existingList.map((m) => m.id as string))
                const chosenName = deduplicateWorkerName(slugifyWorkerName(input.proposedName), existingNames)
                targetId = yield* machines.add(chosenName).pipe(
                  Effect.catchTag("Machines.AlreadyExists", (e) => Effect.succeed(e.machine)),
                  Effect.orDie,
                )
              }

              const joinStr = yield* machines
                .invite(targetId, { reach: [], replace: input.existingWorkerId !== null })
                .pipe(
                  Effect.catchTag("Machines.NotFound", () =>
                    machines.add(targetId).pipe(
                      Effect.catchTag("Machines.AlreadyExists", (e) => Effect.succeed(e.machine)),
                      Effect.flatMap((addedId) => machines.invite(addedId, { reach: [] })),
                    ),
                  ),
                  Effect.orDie,
                )
              const decoded = Option.getOrUndefined(Join.decode(joinStr))
              if (!decoded) return yield* Effect.die(new Error("Failed to decode internal worker invite"))
              yield* machines.join({ secret: decoded.secret, key: input.key }).pipe(Effect.orDie)
              return { id: targetId, assignedName: targetId }
            }),
        })
        .pipe(
          Effect.catchTags({
            "Devices.InvalidKey": (err) =>
              Effect.fail(new InvalidRequestError({ message: err.message, kind: "invalid_key", field: "key" })),
            "Devices.ClientNotFound": (err) => Effect.fail(new ForbiddenError({ message: err.message })),
            "Devices.KeyAlreadyPaired": (err) =>
              Effect.fail(new ConflictError({ message: err.message, resource: err.existingId })),
          }),
        )

      if (linked.replacedWorkerId !== null) {
        yield* p2p.revokeDevice(linked.replacedWorkerId)
      }

      if (p2p.isAvailable()) {
        yield* p2p.ensureBound()
      }

      const serverPub = Devices.encodePublicKey(
        yield* identity.publicKey().pipe(
          Effect.mapError(
            (err) =>
              new ServiceUnavailableError({
                message: err.message,
                service: "identity",
              }),
          ),
        ),
      )

      return {
        data: {
          id: linked.id,
          assignedName: linked.assignedName,
          workerId: linked.workerId,
          serverPub,
          relayUrls: [...p2p.relays()],
        },
      }
    }),

    removeSelfWorker: Effect.fn("DeviceHandler.removeSelfWorker")(function* (
      request: HttpServerRequest.HttpServerRequest,
    ) {
      const principal = yield* requirePairedClientPrincipal(request)
      yield* devices
        .unlinkWorker(principal.deviceId, {
          removeWorker: (workerId) => machines.remove(Environment.ID.make(workerId)),
        })
        .pipe(Effect.catchTag("Devices.ClientNotFound", (err) => Effect.fail(new ForbiddenError({ message: err.message }))))
      return HttpApiSchema.NoContent.make()
    }),

    update: Effect.fn("DeviceHandler.update")(function* (id: string, payload: Device.UpdatePayload) {
      yield* requireEnabled
      const client = devices.getClient(id) ?? devices.getClientByWorkerId(id)
      const targetId = client?.workerId ?? id
      const responseId = client?.id ?? targetId
      const result = yield* machines.update(Environment.ID.make(targetId), payload).pipe(
        Effect.catchTags({
          "Machines.NotFound": (error) =>
            Effect.fail(new DeviceNotFoundError({ device: responseId, message: error.message })),
          "Machine.InvalidVersion": (error) =>
            Effect.fail(new InvalidRequestError({ message: error.message, kind: "invalid_version", field: "version" })),
          "Machine.NotSent": (error) =>
            Effect.fail(
              new ServiceUnavailableError({
                message:
                  error.offline._tag === "Refused"
                    ? `${responseId} is offline: ${describeRefusal(error.offline.reason)}`
                    : `${responseId} is offline; its worker updates once it reconnects and is asked again.`,
                service: responseId,
              }),
            ),
          "Machine.Unknown": () =>
            Effect.fail(
              new ServiceUnavailableError({
                message: `Lost connection to ${responseId}; the update may or may not have started.`,
                service: responseId,
              }),
            ),
          "Machine.UpdateTimeout": (error) =>
            Effect.fail(new ServiceUnavailableError({ message: error.message, service: responseId })),
          "Machine.UpdateFailed": (error) =>
            Effect.fail(new ConflictError({ message: error.message, resource: responseId })),
        }),
      )
      return { data: { device: responseId, ...result } }
    }),

    pairCancel: Effect.fn("DeviceHandler.pairCancel")(function* (id: string) {
      yield* requireEnabled
      const cancelled = yield* pairing.cancel(id, "cancelled")
      if (!cancelled) {
        return yield* new PairingNotFoundError({ id, message: `No pending pairing invitation ${JSON.stringify(id)}.` })
      }
      return HttpApiSchema.NoContent.make()
    }),

    pairStatus: Effect.fn("DeviceHandler.pairStatus")(function* (id: string) {
      yield* requireEnabled
      const st = yield* pairing.status(id)
      if (st === undefined) {
        return yield* new PairingNotFoundError({ id, message: `Unknown pairing invitation ${JSON.stringify(id)}.` })
      }
      const deviceSummary: Device.Summary | undefined =
        st.state === "paired" && st.device
          ? {
              id: st.device.id,
              name: st.device.name ?? null,
              role: st.device.role,
              kind: st.device.role === "worker" ? "worker" : "client",
              platform: devices.getClient(st.device.id)?.platform ?? null,
            }
          : undefined
      return {
        data: {
          id,
          status: st.state,
          ...(deviceSummary !== undefined ? { device: deviceSummary } : {}),
        },
      }
    }),

    fileTicket: Effect.fn("DeviceHandler.fileTicket")(function* (
      text: string,
      request: HttpServerRequest.HttpServerRequest,
    ) {
      yield* parse(text)
      if (!ServerAuth.required(auth)) {
        return { data: { url: `${DEVICE_FILE_READ_PATH}?${new URLSearchParams({ path: text })}` } }
      }
      const principal = yield* resolvePrincipal(request, auth, devices)
      const pid = principal ? ServerAuth.principalId(principal) : ServerAuth.PASSWORD_PRINCIPAL_ID
      const issued = ServerAuth.issuePrincipalFileTicket(auth, text, pid)
      if (!issued) {
        return { data: { url: `${DEVICE_FILE_READ_PATH}?${new URLSearchParams({ path: text })}` } }
      }
      const query = new URLSearchParams({ path: text, [DEVICE_FILE_TICKET_QUERY]: issued.ticket })
      return { data: { url: `${DEVICE_FILE_READ_PATH}?${query}`, expires: issued.expires } }
    }),

    fileRead: Effect.fn("DeviceHandler.fileRead")(function* (
      text: string,
      request: HttpServerRequest.HttpServerRequest,
      ticket: string | undefined,
    ) {
      if (ServerAuth.required(auth)) {
        if (ticket) {
          const decoded = ServerAuth.decodePrincipalFileTicket(ticket, text, auth)
          if (decoded) {
            if (isPrincipalRevoked(decoded.principalId, devices)) {
              return yield* new UnauthorizedError({ message: "File ticket is invalid, expired or for another path" })
            }
            if (decoded.principalId !== ServerAuth.PASSWORD_PRINCIPAL_ID) {
              yield* requireAllowed
            }
          } else if (!ServerAuth.verifyFileTicket(ticket, text, auth)) {
            return yield* new UnauthorizedError({ message: "File ticket is invalid, expired or for another path" })
          }
        } else if (!(yield* authorizedRequest(request, auth, devices))) {
          return yield* new UnauthorizedError({ message: "Authentication required" })
        }
      }
      const file = yield* locate(text)
      const probe = yield* fileErrors(
        file.environment.files.read(file.absolute, { offset: 0, length: 1 }),
        file.device,
        text,
        "File",
      )
      const name = file.environment.path.basename(file.absolute)
      const mime = FSUtil.mimeType(name)
      return serveFile(
        request,
        {
          mime,
          size: probe.info.size,
          mtime: probe.info.mtimeMs > 0 ? Option.some(new Date(probe.info.mtimeMs)) : Option.none(),
          stream: (options) =>
            Environment.readAhead(
              options,
              (offset, length) =>
                file.environment.files.read(file.absolute, { offset, length }).pipe(
                  Effect.retry({
                    while: (error) => error._tag === "Environment.Failed" && error.transient === true,
                    schedule: RESUME,
                  }),
                  Effect.flatMap((result) =>
                    result.info.size === probe.info.size && result.info.mtimeMs === probe.info.mtimeMs
                      ? Effect.succeed(result.bytes)
                      : Effect.die(new Error(`${text} changed while it was read`)),
                  ),
                ),
              READ_IN_FLIGHT,
            ).pipe(Stream.orDie),
        },
        ContentHeaders.download({ path: name, mime }),
      )
    }),

    fileList: Effect.fn("DeviceHandler.fileList")(function* (text: string) {
      const file = yield* locate(text)
      const rules = file.environment.path
      const items = yield* fileErrors(
        file.environment.files.list(file.absolute).pipe(
          Effect.flatMap((items) =>
            Effect.forEach(
              items,
              (item) =>
                item.type !== "symlink"
                  ? Effect.succeed(item)
                  : file.environment.files.read(rules.join(file.absolute, item.name), { offset: 0, length: 0 }).pipe(
                      Effect.map((result) => ({ name: item.name, type: result.info.type })),
                      Effect.catchTag("Environment.WrongKind", (error) =>
                        Effect.succeed({ name: item.name, type: error.actual }),
                      ),
                      Effect.catchIf(
                        (error) =>
                          error._tag === "Environment.NotFound" || !(error.transient || error.cause instanceof NotSent),
                        () => Effect.succeed(undefined),
                      ),
                    ),
              { concurrency: 8 },
            ),
          ),
        ),
        file.device,
        text,
        "Directory",
      )
      return {
        data: items
          .flatMap((item) =>
            item?.type === "file" || item?.type === "directory"
              ? [
                  {
                    path: EnvironmentPath.resource(file.device, rules.join(file.absolute, item.name), rules),
                    type: item.type,
                  },
                ]
              : [],
          )
          .sort((a, b) => (a.type === b.type ? a.path.localeCompare(b.path) : a.type === "directory" ? -1 : 1)),
      }
    }),
  }
})