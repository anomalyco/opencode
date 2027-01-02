import {
  isConflictError,
  isDeviceNotFoundError,
  isForbiddenError,
  isInvalidRequestError,
  isServiceUnavailableError,
  OpenCode,
  type DeviceInfo,
  type DevicePairResult,
  type DeviceStatus,
  type ServerInfo,
} from "@opencode/client"
import { Service, type Endpoint } from "@opencode/client/effect/service"
import { Effect, Option } from "effect"
import { EOL } from "node:os"
import { Server, Standalone } from "../../commands"
import { ServerConnection } from "../../../services/server-connection"
import { ServiceConfig } from "../../../services/service-config"
import { errorMessage } from "../../../util/error"

export type { DeviceInfo, DevicePairResult, DeviceStatus }

export interface DeviceClient {
  readonly list: (options?: { readonly signal?: AbortSignal }) => Promise<ReadonlyArray<DeviceInfo>>
  readonly add: (
    input: { readonly name: string },
    options?: { readonly signal?: AbortSignal },
  ) => Promise<DevicePairResult>
  readonly remove: (input: { readonly id: string }, options?: { readonly signal?: AbortSignal }) => Promise<void>
  readonly info: (options?: { readonly signal?: AbortSignal }) => Promise<ServerInfo>
}

export const ensureDeviceClient = Effect.fn("cli.device.client")(function* () {
  const standalone = yield* Effect.serviceOption(Standalone)
  if (Option.getOrElse(standalone, () => false))
    return yield* Effect.fail(
      new Error("--standalone starts a server for this command only; managing devices needs one that keeps running."),
    )
  const serverFlag = yield* Effect.serviceOption(Server).pipe(Effect.map(Option.flatten))
  if (Option.isNone(serverFlag) && (yield* ServiceConfig.read()).disabled === true)
    return yield* Effect.fail(
      new Error("Managing devices requires the background service; run `opencode service unset disabled` first."),
    )
  const server = yield* ServerConnection.resolve()
  return createDeviceClient(server.endpoint)
})

export function createDeviceClient(endpoint: Endpoint, fetcher?: typeof fetch): DeviceClient {
  const client = OpenCode.make({
    baseUrl: endpoint.url,
    headers: Service.headers(endpoint),
    ...(fetcher ? { fetch: fetcher } : {}),
  })
  return {
    list: (options) => client.experimental.device.list(options),
    add: (input, options) => client.experimental.pair.create({ name: input.name, workerOnly: true }, options),
    remove: async (input, options) => {
      await client.experimental.device.remove({ id: input.id }, options)
    },
    info: (options) => client.server.info(options),
  }
}

export function deviceRoleLabel(device: Pick<DeviceInfo, "capability" | "legacy">) {
  if (device.legacy === true) return "older client"
  return device.capability === "worker" ? "worker" : "client"
}

export function isWorkerDevice(device: Pick<DeviceInfo, "capability">): boolean {
  return device.capability === "worker"
}

export function deviceDisplayName(device: Pick<DeviceInfo, "id" | "name" | "workerName" | "capability" | "legacy">) {
  const name = device.name != null && device.name.trim().length > 0 ? device.name : undefined
  if (deviceRoleLabel(device) === "worker") {
    const worker = device.workerName != null && device.workerName.trim().length > 0 ? device.workerName.trim() : undefined
    if (worker && name && name.trim() !== worker) return `${name} (${worker})`
    return worker ?? name ?? device.id
  }
  return name ?? "Client"
}

export function formatDeviceList(devices: ReadonlyArray<DeviceInfo>, now = Date.now()) {
  if (devices.length === 0) return "No devices paired."
  const rows = devices.map((device) => ({
    id: device.id,
    name: deviceDisplayName(device),
    role: deviceRoleLabel(device),
    status: device.status.type,
    details: formatDeviceDetails(device, now),
  }))
  const idWidth = Math.max(...rows.map((row) => row.id.length))
  const nameWidth = Math.max(...rows.map((row) => row.name.length))
  const roleWidth = Math.max(...rows.map((row) => row.role.length))
  const statusWidth = Math.max(...rows.map((row) => row.status.length))
  return rows
    .map((row) => {
      const head = `${row.id.padEnd(idWidth)}  ${row.name.padEnd(nameWidth)}  ${row.role.padEnd(roleWidth)}`
      if (!row.details) return `${head}  ${row.status}`
      return `${head}  ${row.status.padEnd(statusWidth)}  ${row.details}`
    })
    .join(EOL)
}

export function formatDeviceStatusDetails(status: DeviceStatus) {
  if (status.type === "online") {
    const connection = status.connection
    const route = connection && connection.type !== "http" ? connection.route : undefined
    const carrier = connection
      ? [connection.type, route?.path, route?.rtt !== undefined ? `${Math.round(route.rtt)}ms` : undefined]
          .filter((part) => part)
          .join(" ")
      : undefined
    return [status.version ? `v${status.version}` : undefined, carrier].filter((part) => part !== undefined).join("  ")
  }
  if (status.type !== "incompatible") return undefined
  const reason = status.reason
  if (reason.type === "protocol-error")
    return "worker sent a first message this server can't read; update opencode-link on that device"
  const update =
    reason.worker < reason.server ? "update opencode-link on that device" : "update OpenCode on this server"
  return `worker speaks protocol ${reason.worker}, this server needs ${reason.server}; ${update}`
}

export function formatDeviceDetails(device: DeviceInfo, now = Date.now()) {
  const parts: Array<string> = []
  const statusDetails = formatDeviceStatusDetails(device.status)
  if (device.status.type === "online") {
    if (device.platform) parts.push(device.platform)
    if (statusDetails) parts.push(statusDetails)
  } else if (statusDetails) {
    parts.push(statusDetails)
  } else if (device.platform) {
    parts.push(device.platform)
  }
  if (device.status.type === "offline" && device.lastSeen != null) {
    parts.push(`last seen ${formatRelativeTime(device.lastSeen, now)}`)
  }
  if (device.status.type === "online" && (device.runningProcesses ?? 0) > 0) {
    parts.push(plural(device.runningProcesses ?? 0, "running process", "running processes"))
  }
  if (device.current) parts.push("(current)")
  return parts.length > 0 ? parts.join("  ") : undefined
}

export function formatDeviceError(error: unknown, id?: string) {
  if (isForbiddenError(error)) {
    if (/policy/i.test(error.message)) return error.message
    return "Devices are experimental and disabled on this server. Turn them on with OPENCODE_FLAGS=devices or experimental.devices: true in your config."
  }
  if (isInvalidRequestError(error) && error.kind === "invalid_name") {
    const label = id === undefined ? "That name" : JSON.stringify(id)
    return `${label} is not a valid device name. Use lowercase letters, digits, and hyphens, starting with a letter, 2 to 63 characters, and not "local".`
  }
  if (isDeviceNotFoundError(error)) {
    return `No device ${JSON.stringify(id ?? error.device)}.`
  }
  if (isConflictError(error)) {
    if (error.message.trim().length > 0) return error.message
    const target = id ?? error.resource
    const label = target === undefined ? "This device" : `Device ${JSON.stringify(target)}`
    const removeCmd = target === undefined ? "opencode link remove <id>" : `opencode link remove ${target}`
    return `${label} is already paired. Run \`${removeCmd}\` first, then add it again.`
  }
  if (isServiceUnavailableError(error)) return error.message
  return errorMessage(error)
}

export function reportDeviceError(error: unknown, id?: string) {
  return Effect.sync(() => {
    process.stderr.write(formatDeviceError(error, id) + EOL)
    process.exitCode = 1
  })
}

export function plural(count: number, singular: string, pluralForm = `${singular}s`) {
  return `${count} ${count === 1 ? singular : pluralForm}`
}

export function formatRelativeTime(timestampMs: number, now = Date.now()) {
  const diff = Math.max(0, now - timestampMs)
  if (diff < 60_000) return "just now"
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)}m ago`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)}h ago`
  return `${Math.floor(diff / 86_400_000)}d ago`
}
