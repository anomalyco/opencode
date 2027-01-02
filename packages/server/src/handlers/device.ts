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
import { Machines } from "@opencode/core/machine/machines"
import { CloseReason, type CloseReasonCode, P2p, SigAlg } from "@opencode/core/machine/p2p"
import { DEFAULT_RELAY_URL, type TokenPairTable } from "@opencode/core/machine/p2p-binding"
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
import type { Machine } from "@opencode/schema/machine"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Context, Effect, Fiber, Layer, Option, Schedule, Schema, Scope, Semaphore, Stream } from "effect"
import type { HttpServerRequest } from "effect/http"
import { HttpApiSchema } from "effect/http-api"
import { ServerAuth } from "../auth"
import { ContentHeaders } from "../content-headers"
import {
  authorizedRequest,
  isPrincipalRevoked,
  resolveFileTicket,
  resolvePrincipal,
} from "../middleware/authorization"
import { ServerPairing } from "../pairing"
import { RemoteAccess } from "../remote-access"
import { DeviceStreamTracker } from "../stream-tracker"
import { serveFile } from "./fs"

const RESUME = Schedule.max([Schedule.spaced("500 millis"), Schedule.during("15 seconds")])

function toDeviceStatus(status: Machine.Status): Device.Status {
  if (status.type !== "online") return status
  return {
    type: "online",
    ...(status.version !== undefined ? { version: status.version } : {}),
    ...(status.connection !== undefined ? { connection: status.connection } : {}),
  }
}
const READ_IN_FLIGHT = globalThis.navigator?.userAgent === "Cloudflare-Workers" ? 4 * 1024 * 1024 : undefined

function extractDeviceRelays(entries: ReadonlyArray<Entry>): ReadonlyArray<string> | undefined {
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
    const ref = Location.Ref.make({ directory: AbsolutePath.make(global.config) })
    const inline = readInlineConfigEntries(inlineContent)
    // `configEntries` evaluates the real `Config` service (global files, OPENCODE_CONFIG, OPENCODE_CONFIG_CONTENT,
    // and managed config) without booting a cold Location's plugins or ModelsDev; fall back to `locations.get`
    // (matching `RemoteAccess.make`) on hand-built maps.
    const read = locations.configEntries
      ? locations.configEntries(ref)
      : Config.Service.use((config) => config.entries()).pipe(Effect.provide(locations.get(ref)))
    return read.pipe(Effect.orElseSucceed(() => inline))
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
    readonly relays?: Effect.Effect<ReadonlyArray<string> | undefined>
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
      deps: [App.node, Global.node, LocationServiceMap.node],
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

const PAIR_PUBLISH_TIMEOUT_MS = 2_500
const PAIR_BIND_WAIT_MS = 2_500
const PAIR_SETTLED_TTL_SECS = 30
const BIND_RETRY_INITIAL_MS = 2_000
const BIND_RETRY_MAX_MS = 60_000
const FATAL_SIGNAL_ERRORS = new Set(["duplicate_login", "auth_failed"])

function relaysEqual(a: ReadonlyArray<string>, b: ReadonlyArray<string>): boolean {
  return a.length === b.length && a.every((url, index) => url === b[index])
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
    readonly isBound: () => boolean
    readonly relays: () => ReadonlyArray<string>
    readonly activeConnections: (deviceId: string) => number
    readonly ensureBound: () => Effect.Effect<void>
    readonly revokeDevice: (deviceId: string) => Effect.Effect<void>
    readonly registerPairing: (input: {
      readonly id: string
      readonly code: string
      readonly workerOnly?: boolean
    }) => Effect.Effect<boolean>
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
        let configuredRelays: ReadonlyArray<string> | undefined
        let canBind = false
        let signalFatal = false
        let ensureBound: Effect.Effect<void> | undefined
        let attachScope: Scope.Scope | undefined
        let onConfigEnabled: (() => Effect.Effect<void>) | undefined
        let retryFiber: Fiber.Fiber<void, never> | undefined
        let retryAttempt = 0
        let boundAt = 0
        const bindLock = Semaphore.makeUnsafe(1)

        const stopRetryFiber = Effect.suspend(() => {
          const fiber = retryFiber
          retryFiber = undefined
          return fiber ? Fiber.interrupt(fiber) : Effect.void
        })
        const cancelRetry = Effect.suspend(() => {
          retryAttempt = 0
          return stopRetryFiber
        })
        const clearPairingEntries = () => {
          for (const entry of pairing.clearP2p()) {
            try {
              entry.lookupKey.wipe()
            } catch {
              // Ignore wipe failures during cleanup.
            }
          }
        }

        const finishPairing = (active: ServerPairing.P2pPairing, status: "used" | "closed") =>
          Effect.sync(() => {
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
              handle.pairPublish(seedCopy, active.seq, status, PAIR_SETTLED_TTL_SECS).pipe(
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
            if (browserTunnel) {
              if (event.id !== ServerAuth.PASSWORD_PRINCIPAL_ID) yield* browserTunnel.revokePrincipal(event.id)
              if (event.tokenHash) yield* browserTunnel.revokePrincipal(event.tokenHash)
            }
            if (pushList) {
              if (event.id !== ServerAuth.PASSWORD_PRINCIPAL_ID) yield* pushList.removeByPrincipal(event.id)
              if (event.tokenHash) yield* pushList.removeByPrincipal(event.tokenHash)
            }
            if (handle) {
              yield* handle.revokeDevice(event.id)
            }
          }),
        )

        const unbindEndpoint = (mode: "policy" | "shutdown", expected?: P2p.EndpointHandle) =>
          bindLock.withPermits(1)(
            Effect.gen(function* () {
              if (expected !== undefined && handle !== expected) return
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
          signalFatal = false
          ensureBound = undefined
          attachScope = undefined
          onConfigEnabled = undefined
          yield* cancelRetry
          yield* unbindEndpoint("shutdown")
        })

        yield* Effect.addFinalizer(() =>
          Effect.sync(unsubRevoke).pipe(Effect.andThen(shutdown())),
        )

        const effectiveRelays = (): ReadonlyArray<string> => {
          if (configuredRelays !== undefined) return configuredRelays
          if (handle) {
            const liveUrls = handle.endpoint.signal.urls
            return liveUrls.length > 0 ? liveUrls : [DEFAULT_RELAY_URL]
          }
          return [DEFAULT_RELAY_URL]
        }

        const currentRelays = (): ReadonlyArray<string> => {
          if (!canBind && !handle) return []
          return effectiveRelays()
        }

        // Watch live config changes in the layer (not only inside `attach`) so `p2p: false` and embedded
        // routes still cancel pending pairing codes and close live streams on `devices: false` or `pair: deny`.
        let wasEnabled = yield* enabled
        yield* bus.subscribe(ConfigEvent.Updated).pipe(
          Stream.runForEach(() =>
            Effect.gen(function* () {
              const denied = yield* policyDenied
              if (denied !== undefined) {
                canBind = false
                signalFatal = false
                yield* cancelRetry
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
                signalFatal = false
                yield* cancelRetry
                // Only tear down and cancel pending pairing codes on a true -> false transition so unrelated
                // config edits never wipe HTTP pairing codes for servers where `devices` was already off.
                if (wasEnabled) {
                  wasEnabled = false
                  yield* pairing.cancelAll("cancelled")
                  streamTracker.revokeMatching(DeviceStreamTracker.isDevicePrincipal)
                  if (browserTunnel) {
                    yield* browserTunnel.revokeMatching(
                      (id) => id !== undefined && DeviceStreamTracker.isDevicePrincipal(id),
                    )
                  }
                  yield* unbindEndpoint("shutdown")
                }
                return
              }
              wasEnabled = true
              if (onConfigEnabled) yield* onConfigEnabled()
            }).pipe(Effect.ignore),
          ),
          Effect.forkScoped,
        )

        const attach = Effect.fn("DeviceP2p.attach")(function* (options: AttachOptions) {
          const testing = yield* P2p.Testing
          const scope = yield* Scope.Scope
          attachScope = scope
          const attachContext = yield* Effect.context<never>()
          const runPromise = Effect.runPromiseWith(attachContext)
          const runFork = Effect.runForkWith(attachContext)

          const hasPairedP2pDevices = Effect.gen(function* () {
            const pairedMachines = yield* machines.list().pipe(Effect.orElseSucceed(() => []))
            if (pairedMachines.length > 0) return true
            const pairedDevices = yield* devices.list().pipe(Effect.orElseSucceed(() => []))
            return pairedDevices.some(
              (device) => device.hasClientKey === true || device.capability === "worker",
            )
          })

          let bindSerialized: Effect.Effect<void> = Effect.void

          const scheduleRetry = (recoverFatal = false) =>
            Effect.gen(function* () {
              if (!canBind || handle || (!recoverFatal && signalFatal) || retryFiber !== undefined) return
              if (currentRelays().length === 0) return
              if (!(yield* enabled)) return
              if ((yield* policyDenied) !== undefined) return
              if (!(yield* hasPairedP2pDevices)) return
              const delayMs = Math.min(BIND_RETRY_INITIAL_MS * 2 ** retryAttempt, BIND_RETRY_MAX_MS)
              retryAttempt += 1
              retryFiber = yield* Effect.sleep(`${delayMs} millis`).pipe(
                Effect.andThen(
                  Effect.sync(() => {
                    retryFiber = undefined
                    if (recoverFatal) signalFatal = false
                  }),
                ),
                Effect.andThen(Effect.suspend(() => bindSerialized)),
                Effect.forkIn(scope),
              )
            })

          const bindIfAllowed = Effect.gen(function* () {
            if (handle) return
            if (!(yield* enabled)) return
            if ((yield* policyDenied) !== undefined) return

            configuredRelays = yield* relaysConfig
            if (configuredRelays !== undefined && configuredRelays.length === 0) return

            const binding = yield* Effect.promise(() => testing.load())
            if (!binding) {
              canBind = false
              return
            }

            const table = new binding.pair.TokenPairTable(ServerPairing.MAX_ACTIVE_CODES)
            pairTable = table
            let attemptHandle: P2p.EndpointHandle | undefined
            let attemptFatal = false
            let attemptRetryable = false

            const p2pServices = Context.empty().pipe(
              Context.add(Identity.Service, identity),
              Context.add(Machines.Service, machines),
              Context.add(P2p.Testing, testing),
            )

            const bound = yield* P2p.listen({
              relays: configuredRelays,
              isEnabled: () => runPromise(enabled),
              isPolicyAllowed: () => runPromise(policyDenied.pipe(Effect.map((m) => m === undefined))),
              isServerReady: options.isServerReady,
              pairTable: table,
              emitConnection: options.emitConnection,
              onSignalError: (err) => {
                if (!FATAL_SIGNAL_ERRORS.has(err.code)) {
                  runFork(Effect.logWarning("blood-p2p relay signaling error", { code: err.code, message: err.message }))
                  return
                }
                attemptFatal = true
                const retryable = err.code === "duplicate_login"
                attemptRetryable = retryable
                if (attemptHandle !== undefined && handle !== attemptHandle) return
                signalFatal = true
                if (retryable && boundAt > 0 && Date.now() - boundAt >= BIND_RETRY_MAX_MS) {
                  retryAttempt = 0
                }
                const message = retryable
                  ? "blood-p2p relay evicted this server (duplicate_login): another process connected with the same home identity; backing off before reconnecting"
                  : "blood-p2p relay disconnected fatally; P2P is disconnected"
                runFork(
                  Effect.logError(message, { code: err.code, detail: err.message }).pipe(
                    Effect.andThen(retryable ? stopRetryFiber : cancelRetry),
                    Effect.andThen(attemptHandle ? unbindEndpoint("shutdown", attemptHandle) : Effect.void),
                    Effect.andThen(retryable && attemptHandle ? scheduleRetry(true) : Effect.void),
                    Effect.ignore,
                  ),
                )
              },
              lookupDevice: (peerId) => Effect.runPromise(devices.lookupByPeerId(peerId)),
              onEnroll: async ({ pairId, req }) => {
                const entry = await runPromise(pairing.findByPairId(pairId))
                if (!entry) return { ok: false, reason: CloseReason.Aborted }

                const closeInvitation = async (reason: ServerPairing.CloseReason) => {
                  await runPromise(pairing.cancel(entry.id, reason))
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

                const claimId = await runPromise(pairing.reserveP2p(entry.id))
                if (!claimId) {
                  return { ok: false, reason: CloseReason.Aborted }
                }

                const preDenied = await checkAllowed()
                if (preDenied !== undefined) {
                  await closeInvitation(preDenied === CloseReason.PolicyDenied ? "policy" : "cancelled")
                  return { ok: false, reason: preDenied }
                }

                const enrolled = await runPromise(
                  devices
                    .enrollP2pDevice({
                      key: req.devicePub,
                      role: req.role,
                      name: req.name,
                      platform: req.platform,
                      ...(entry.workerName !== undefined ? { fixedWorkerName: entry.workerName } : {}),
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
                  await runPromise(devices.remove(res.id).pipe(Effect.ignore))
                }

                const postDenied = await checkAllowed()
                const currentHandle = handle
                if (postDenied !== undefined || !currentHandle) {
                  await rollbackEnrollment()
                  await closeInvitation(postDenied === CloseReason.PolicyDenied ? "policy" : "cancelled")
                  return { ok: false, reason: postDenied ?? CloseReason.Aborted }
                }

                if (!(await runPromise(pairing.get(entry.id)))) {
                  await rollbackEnrollment()
                  return { ok: false, reason: CloseReason.Aborted }
                }

                return {
                  ok: true,
                  resp: {
                    serverSigAlg: SigAlg.Ed25519,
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
                        entry.id,
                        {
                          id: res.id,
                          name: res.assignedName,
                          capability: res.role === "worker" ? "worker" : "client",
                        },
                        claimId,
                      ),
                    )
                    if (!consumed) {
                      await rollbackEnrollment()
                      return false
                    }
                    return true
                  },
                  rollback: async () => {
                    await rollbackEnrollment()
                    await runPromise(pairing.rollbackP2p(entry.id, "cancelled"))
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
              if (!attemptFatal || attemptRetryable) yield* scheduleRetry(attemptRetryable)
              return
            }

            // Re-check after async bind so a concurrent disable/deny/eviction cannot leave an orphan endpoint.
            const deniedAfterBind = (yield* policyDenied) !== undefined
            const enabledAfterBind = yield* enabled
            if (attemptFatal || deniedAfterBind || !enabledAfterBind) {
              try {
                table.wipe()
              } catch {
                // Ignore cleanup failure.
              }
              if (pairTable === table) pairTable = undefined
              yield* deniedAfterBind ? bound.onPolicyDeny() : bound.shutdown()
              if (attemptRetryable && !deniedAfterBind && enabledAfterBind) yield* scheduleRetry(true)
              return
            }

            attemptHandle = bound
            handle = bound
            boundAt = Date.now()
            signalFatal = false
            yield* stopRetryFiber
          })

          bindSerialized = bindLock.withPermits(1)(bindIfAllowed)
          ensureBound = bindSerialized

          // Check the `devices` flag before calling `testing.load()` so compiled builds do not extract
          // the native blood-p2p shared library when `devices` is disabled.
          canBind = false
          signalFatal = false
          const isOn = yield* enabled
          wasEnabled = isOn
          if (isOn) {
            const initialBinding = yield* Effect.promise(() => testing.load())
            canBind = initialBinding !== undefined
            if (canBind) {
              configuredRelays = yield* relaysConfig
              // Bind eagerly (in the background so an offline relay never stalls startup) only when this server
              // already has paired P2P workers/clients; otherwise bind lazily on the first pairing code.
              if (currentRelays().length > 0 && (yield* hasPairedP2pDevices)) {
                yield* Effect.forkIn(bindSerialized, scope)
              }
            }
          }

          const handleConfigEnabled = () =>
            Effect.gen(function* () {
              const prevEffectiveRelays = effectiveRelays()
              const nextRelays = yield* relaysConfig
              const nextEffectiveRelays = nextRelays ?? [DEFAULT_RELAY_URL]
              const relaysChanged = !relaysEqual(prevEffectiveRelays, nextEffectiveRelays)
              configuredRelays = nextRelays
              if (nextEffectiveRelays.length === 0) {
                yield* cancelRetry
              }
              const available = handle !== undefined || (yield* Effect.promise(() => testing.load())) !== undefined
              canBind = available
              if (relaysChanged) {
                signalFatal = false
              }
              if (handle && relaysChanged) {
                yield* handle.updateRelays(nextEffectiveRelays)
              }
              if (!handle && canBind && !signalFatal && nextEffectiveRelays.length > 0 && (yield* hasPairedP2pDevices)) {
                yield* bindSerialized
              }
            })
          onConfigEnabled = handleConfigEnabled
          yield* Scope.addFinalizer(
            scope,
            Effect.sync(() => {
              if (onConfigEnabled === handleConfigEnabled) onConfigEnabled = undefined
            }),
          )
        })

        const recoverAndBind = Effect.suspend(() => {
          if ((!handle || signalFatal) && ensureBound && currentRelays().length > 0) {
            return Effect.gen(function* () {
              if (signalFatal && handle) {
                yield* unbindEndpoint("shutdown", handle)
              }
              signalFatal = false
              if (ensureBound) yield* ensureBound
            })
          }
          return Effect.void
        })

        const registerPairing = Effect.fn("DeviceP2p.registerPairing")(function* (input: {
          readonly id: string
          readonly code: string
          readonly workerOnly?: boolean
        }) {
          if (currentRelays().length === 0) return false
          if ((!handle || signalFatal) && ensureBound) {
            if (input.workerOnly || !attachScope) {
              yield* recoverAndBind
            } else {
              // Keep HTTP pairing snappy when the relay is unreachable without interrupting the background bind.
              const fiber = yield* Effect.forkIn(recoverAndBind, attachScope)
              yield* Fiber.await(fiber).pipe(Effect.timeoutOption(`${PAIR_BIND_WAIT_MS} millis`))
            }
          }
          const current = handle
          const table = pairTable
          if (!current || !table) return false

          const lookupKey = yield* Effect.tryPromise(() => current.binding.pair.deriveTokenLookupKey(input.code)).pipe(
            Effect.catch((cause) =>
              Effect.logWarning("failed to derive P2P pairing lookup key", { cause }).pipe(Effect.as(undefined)),
            ),
          )
          if (!lookupKey) return false
          const inserted = yield* Effect.tryPromise(() => table.insert(lookupKey)).pipe(
            Effect.catch((cause) =>
              Effect.logWarning("failed to insert P2P pairing token", { cause }).pipe(Effect.as(undefined)),
            ),
          )
          if (!inserted) {
            try {
              lookupKey.wipe()
            } catch {
              // Ignore wipe errors.
            }
            return false
          }
          const pairId = inserted.id

          const attached =
            handle === current &&
            pairTable === table &&
            (yield* pairing.attachP2p(input.id, {
              pairId,
              lookupKey,
              seq: 1,
              onSettle: (status, p2p) => finishPairing(p2p, status),
            }))
          if (!attached) {
            try {
              table.cancel(pairId)
            } catch {
              // Ignore already-claimed/cancelled slots.
            }
            try {
              lookupKey.wipe()
            } catch {
              // Ignore wipe errors.
            }
            return false
          }

          const openSeed = new Uint8Array(lookupKey.lookupSeed)
          const published = yield* current
            .pairPublish(openSeed, 1, "open", 300, { timeoutMs: PAIR_PUBLISH_TIMEOUT_MS })
            .pipe(
              Effect.timeoutOption(`${PAIR_PUBLISH_TIMEOUT_MS} millis`),
              Effect.map(Option.getOrUndefined),
              Effect.ensuring(Effect.sync(() => openSeed.fill(0))),
              Effect.orElseSucceed(() => undefined),
            )
          return published !== undefined
        })

        return Service.of({
          isAvailable: () => !signalFatal && (handle !== undefined || canBind),
          isBound: () => !signalFatal && handle !== undefined,
          relays: currentRelays,
          activeConnections: (deviceId) => handle?.activeConnections(deviceId) ?? 0,
          ensureBound: () => recoverAndBind,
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

/** Issues a pairing invitation and, when P2P relays are configured, registers it in `TokenPairTable` and waits (bounded) for relay publish. */
export const issuePairing = Effect.fn("DeviceHandler.issuePairing")(function* (
  pairing: ServerPairing.Interface,
  p2p: DeviceP2p.Interface,
  options?: { readonly workerOnly?: boolean; readonly workerName?: string },
) {
  const issued = yield* pairing.issueToken(options)
  // Check `relays()` rather than `isAvailable()` so `device_relays: []` / `!canBind` never bind, while a
  // previously evicted (`duplicate_login`) endpoint can still recover inside `registerPairing`.
  const p2pPublished =
    p2p.relays().length > 0
      ? yield* p2p.registerPairing({ id: issued.id, code: issued.code, workerOnly: options?.workerOnly })
      : false
  return { ...issued, p2pPublished }
})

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
      const unified = yield* devices.list({ currentDeviceId })

      const data: Device.Info[] = unified.map((item) => {
        const pairedAt = item.pairedAt > 0 ? item.pairedAt : null
        const lastSeen = item.lastSeen > 0 ? item.lastSeen : null
        const current = item.current === true

        if (item.capability === "worker") {
          const worker = item.workerName !== undefined ? workerById.get(item.workerName) : undefined
          const status: Device.Status = worker ? toDeviceStatus(worker.status) : { type: "offline" }
          const platform =
            item.platform ?? (worker?.status.type === "online" ? `${worker.status.os}/${worker.status.arch}` : null)
          const runningProcesses =
            item.workerName !== undefined ? machines.runningProcesses(Environment.ID.make(item.workerName)) : undefined
          return {
            id: item.id,
            name: item.name,
            ...(item.workerName !== undefined ? { workerName: item.workerName } : {}),
            capability: "worker",
            platform,
            pairedAt,
            lastSeen,
            current,
            ...(runningProcesses !== undefined && runningProcesses > 0 ? { runningProcesses } : {}),
            status,
          }
        }

        const status: Device.Status = item.legacy
          ? streamTracker.activeCount(item.id) > 0 ||
            (item.tokenHash !== undefined && streamTracker.activeCount(item.tokenHash) > 0) ||
            current
            ? { type: "online", connection: { type: "http" } }
            : { type: "offline" }
          : p2p.activeConnections(item.id) > 0
            ? { type: "online", connection: { type: "p2p" } }
            : streamTracker.activeCount(item.id) > 0 ||
                (item.tokenHash !== undefined && streamTracker.activeCount(item.tokenHash) > 0) ||
                current
              ? { type: "online", connection: { type: "http" } }
              : { type: "offline" }

        return {
          id: item.id,
          name: item.name,
          capability: "client",
          ...(item.legacy ? { legacy: true } : {}),
          platform: item.platform,
          pairedAt,
          lastSeen,
          current,
          status,
        }
      })

      return { data }
    }),

    remove: Effect.fn("DeviceHandler.remove")(function* (id: string) {
      yield* requireEnabled
      const removed = yield* devices.remove(id)
      if (!removed) {
        return yield* new DeviceNotFoundError({ device: id, message: `No device with id ${JSON.stringify(id)}.` })
      }
      return HttpApiSchema.NoContent.make()
    }),

    pairCreate: Effect.fn("DeviceHandler.pairCreate")(function* (payload: Device.PairPayload) {
      yield* requireEnabled
      yield* requireAllowed
      if (payload.name !== undefined) {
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
        if (yield* pairing.hasActiveWorkerName(payload.name)) {
          return yield* new ConflictError({
            message: `Device ${JSON.stringify(payload.name)} already has a pending pairing invitation.`,
            resource: payload.name,
          })
        }
      }

      const serverPub = yield* identity.publicKey().pipe(
        Effect.map((bytes) => Buffer.from(bytes).toString("hex")),
        Effect.orElseSucceed(() => undefined),
      )
      const workerOnly = payload.workerOnly ?? payload.name !== undefined
      // Keep the invitation even when relay publish fails so direct `opencode-link join --server <url> <code>`
      // still works during a relay outage; callers inspect `p2pPublished` instead of getting a 503.
      const issued = yield* issuePairing(pairing, p2p, {
        ...(payload.name !== undefined ? { workerName: payload.name } : {}),
        workerOnly,
      })
      return {
        data: {
          id: issued.id,
          code: issued.code,
          expires: issued.expires,
          ...(serverPub !== undefined ? { serverPub } : {}),
          p2pPublished: issued.p2pPublished,
        },
      }
    }),

    registerSelfKey: Effect.fn("DeviceHandler.registerSelfKey")(function* (
      payload: Device.RegisterSelfKeyPayload,
      request: HttpServerRequest.HttpServerRequest,
    ) {
      if (!(yield* enabled)) {
        return yield* new DeviceNotFoundError({
          device: "self",
          message: "Devices are disabled; enable experimental.devices",
        })
      }
      yield* requireAllowed

      const principal = yield* resolvePrincipal(request, auth, devices)
      if (principal === undefined && ServerAuth.required(auth)) {
        return yield* new ForbiddenError({
          message: "Client key registration requires an authenticated client or server credential.",
        })
      }

      if (p2p.relays().length === 0) {
        return yield* new ServiceUnavailableError({
          message: "P2P is unavailable on this server.",
          service: "p2p",
        })
      }
      yield* p2p.ensureBound()
      if (!p2p.isBound()) {
        return yield* new ServiceUnavailableError({
          message: "P2P listener could not be started on this server.",
          service: "p2p",
        })
      }

      const keyBytes = new Uint8Array(Buffer.from(payload.key, "hex"))

      let id: string
      if (
        principal?.kind === "client_token" ||
        principal?.kind === "p2p_client" ||
        principal?.kind === "legacy_session"
      ) {
        const deviceId =
          principal.kind === "legacy_session"
            ? (yield* devices.recordLegacyToken(principal.tokenHash, request.headers["user-agent"])).id
            : principal.deviceId
        const bound = yield* devices
          .bindClientKey({
            deviceId,
            key: keyBytes,
            name: payload.name,
            platform: payload.platform,
            allowRotate: principal.kind !== "p2p_client",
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
        if (bound.replacedKey !== null) {
          yield* p2p.revokeDevice(bound.id)
        }
        id = bound.id
      } else {
        const enrolled = yield* devices
          .enrollP2pDevice({
            key: keyBytes,
            role: "client",
            name: payload.name,
            platform: payload.platform,
          })
          .pipe(
            Effect.catchTags({
              "Devices.InvalidKey": (err) =>
                Effect.fail(new InvalidRequestError({ message: err.message, kind: "invalid_key", field: "key" })),
              "Devices.InvalidRole": (err) => Effect.die(err),
              "Devices.KeyAlreadyPaired": (err) =>
                Effect.fail(new ConflictError({ message: err.message, resource: err.existingId })),
            }),
          )
        if (enrolled.alreadyEnrolled && enrolled.device?.tokenHash !== null) {
          return yield* new ConflictError({
            message: `Key is already paired as client ${JSON.stringify(enrolled.id)}.`,
            resource: enrolled.id,
          })
        }
        id = enrolled.id
      }

      const serverPubBytes = yield* identity.publicKey().pipe(
        Effect.mapError(
          (err) =>
            new ServiceUnavailableError({
              message: err.message,
              service: "identity",
            }),
        ),
      )
      const serverPub = Buffer.from(serverPubBytes).toString("hex")
      const serverPeerId = Buffer.from(Identity.peerId(serverPubBytes)).toString("hex")

      return {
        data: {
          id,
          serverPub,
          serverPeerId,
          relays: [...p2p.relays()],
        },
      }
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
      let deviceSummary: Device.Summary | undefined
      if (st.state === "paired" && st.device) {
        const paired = st.device
        const client = yield* devices.getClient(paired.id)
        const listed =
          client === undefined
            ? (yield* devices.list()).find((item) => item.id === paired.id || item.workerName === paired.id)
            : undefined
        deviceSummary = {
          id: client?.id ?? listed?.id ?? paired.id,
          name: paired.name ?? null,
          capability: paired.capability,
          platform: client?.platform ?? listed?.platform ?? null,
        }
      }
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
      if (!principal) return yield* new UnauthorizedError({ message: "Authentication required" })
      const issued = ServerAuth.issuePrincipalFileTicket(auth, text, ServerAuth.principalId(principal))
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
          const decoded = resolveFileTicket(request, ticket, text, auth)
          if (!decoded || (yield* isPrincipalRevoked(decoded.principalId, devices))) {
            return yield* new UnauthorizedError({ message: "File ticket is invalid, expired or for another path" })
          }
          if (decoded.principalId !== ServerAuth.PASSWORD_PRINCIPAL_ID) {
            yield* requireAllowed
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