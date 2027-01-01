import { Service, type Endpoint } from "@opencode/client/effect/service"
import { Effect, Option } from "effect"
import { EOL } from "node:os"
import { Server, Standalone } from "../../commands"
import { ServerConnection } from "../../../services/server-connection"
import { ServiceConfig } from "../../../services/service-config"
import { errorMessage } from "../../../util/error"

export type DeviceKind = "worker" | "client" | "legacy"
export type DeviceCapability = "client" | "worker"

export type DeviceConnection =
  | { readonly type: "websocket" }
  | { readonly type: "http" }
  | {
      readonly type: "p2p" | "blood-p2p"
      readonly route?: {
        readonly path: "direct" | "relayed"
        readonly rtt?: number
      }
    }

export type DeviceRefusal =
  | { readonly type: "protocol-mismatch"; readonly worker: number; readonly server: number }
  | { readonly type: "protocol-error" }

export type DeviceStatus =
  | { readonly type: "unpaired" }
  | { readonly type: "offline" }
  | {
      readonly type: "online"
      readonly os?: string
      readonly arch?: string
      readonly version?: string
      readonly connection?: DeviceConnection
    }
  | { readonly type: "incompatible"; readonly reason: DeviceRefusal }

export interface DeviceInfo {
  readonly id: string
  readonly name?: string
  readonly role: string
  readonly kind?: DeviceKind
  readonly capabilities?: ReadonlyArray<DeviceCapability>
  readonly workerId?: string
  readonly legacy?: boolean
  readonly platform?: string
  readonly current?: boolean
  readonly pairedAt?: number
  readonly lastSeenAt?: number
  readonly runningProcesses?: number
  readonly status?: DeviceStatus
}

export interface DeviceAddResult {
  readonly code: string
  readonly id?: string
  readonly name?: string
  readonly expiresIn?: number
}

export interface DeviceUpdateInputPayload {
  readonly name: string
  readonly version?: string
  readonly mode?: "drain" | "force"
}

export interface DeviceUpdateResult {
  readonly device: string
  readonly version: string
  readonly state: "downloading" | "draining" | "restarting" | "up-to-date"
  readonly runningProcesses?: number
  readonly activeForwards?: number
}

export interface DeviceApiError {
  readonly _tag: string
  readonly message: string
  readonly status?: number
  readonly kind?: string
  readonly resource?: string
  readonly device?: string
  readonly machine?: string
  readonly service?: string
}

export interface DeviceClient {
  readonly list: (options?: { readonly signal?: AbortSignal }) => Promise<ReadonlyArray<DeviceInfo>>
  readonly add: (
    input: { readonly name: string },
    options?: { readonly signal?: AbortSignal },
  ) => Promise<DeviceAddResult>
  readonly remove: (input: { readonly id: string }, options?: { readonly signal?: AbortSignal }) => Promise<void>
  readonly update: (
    input: DeviceUpdateInputPayload,
    options?: { readonly signal?: AbortSignal },
  ) => Promise<DeviceUpdateResult>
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

export function createDeviceClient(endpoint: Endpoint, fetcher: typeof fetch = fetch): DeviceClient {
  const request = async (
    method: string,
    pathname: string,
    options?: { readonly body?: unknown; readonly signal?: AbortSignal },
  ): Promise<unknown> => {
    const headers = new Headers(Service.headers(endpoint))
    let body: string | undefined
    if (options?.body !== undefined) {
      headers.set("content-type", "application/json")
      body = JSON.stringify(options.body)
    }
    const response = await fetcher(new URL(pathname, endpoint.url), {
      method,
      headers,
      body,
      signal: options?.signal,
    })
    if (response.status === 204) return undefined
    const text = await response.text()
    const parsed = parseJson(text)
    if (!response.ok) throw decodeApiError(response.status, response.statusText, parsed, text)
    return parsed
  }

  return {
    list: async (options) => decodeDeviceList(await request("GET", "/api/experimental/device", options)),
    add: async (input, options) =>
      decodeDeviceAdd(
        await request("POST", "/api/experimental/device/add", { body: { name: input.name }, ...options }),
      ),
    remove: async (input, options) => {
      await request("DELETE", `/api/experimental/device/${encodeURIComponent(input.id)}`, options)
    },
    update: async (input, options) => {
      const payload = {
        ...(input.version !== undefined ? { version: input.version } : {}),
        ...(input.mode !== undefined ? { mode: input.mode } : {}),
      }
      return decodeDeviceUpdate(
        await request("POST", `/api/experimental/device/${encodeURIComponent(input.name)}/update`, {
          body: payload,
          ...options,
        }),
        input.name,
      )
    },
  }
}

export function deviceRoleLabel(device: Pick<DeviceInfo, "id" | "role" | "kind" | "legacy">) {
  if (
    device.kind === "legacy" ||
    device.legacy === true ||
    device.role === "legacy" ||
    device.role === "older" ||
    device.role === "older client" ||
    device.id.startsWith("old_")
  ) {
    return "older client"
  }
  if (device.kind === "worker" || device.role === "worker") return "worker"
  if (device.kind === "client" || device.role === "client") return "client"
  return device.role || "client"
}

export function isWorkerDevice(
  device: Pick<DeviceInfo, "id" | "role" | "kind" | "legacy" | "capabilities">,
): boolean {
  return device.capabilities?.includes("worker") === true || deviceRoleLabel(device) === "worker"
}

export function deviceDisplayName(device: Pick<DeviceInfo, "id" | "name" | "role" | "kind" | "legacy">) {
  if (device.name !== undefined && device.name.trim().length > 0) return device.name
  if (deviceRoleLabel(device) === "worker") return device.id
  return "Client"
}

export function formatDeviceList(devices: ReadonlyArray<DeviceInfo>, now = Date.now()) {
  if (devices.length === 0) return "No devices paired."
  const rows = devices.map((device) => ({
    id: device.id,
    name: deviceDisplayName(device),
    role: deviceRoleLabel(device),
    status: formatDeviceStatus(device, now),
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

export function formatDeviceStatus(device: DeviceInfo, now = Date.now()) {
  if (device.status) return device.status.type
  if (device.lastSeenAt !== undefined) return `last seen ${formatRelativeTime(device.lastSeenAt, now)}`
  if (device.pairedAt !== undefined) return `paired ${formatRelativeTime(device.pairedAt, now)}`
  return "paired"
}

export function formatDeviceStatusDetails(status: DeviceStatus) {
  if (status.type === "online") {
    const connection = status.connection
    const route =
      connection && connection.type !== "websocket" && connection.type !== "http" ? connection.route : undefined
    const carrier = connection
      ? [
          connection.type,
          route?.path,
          route?.rtt !== undefined ? `${Math.round(route.rtt)}ms` : undefined,
        ]
          .filter((part) => part)
          .join(" ")
      : undefined
    const target = status.os && status.arch ? `${status.os}/${status.arch}` : (status.os ?? status.arch)
    return [target, status.version ? `v${status.version}` : undefined, carrier]
      .filter((part) => part !== undefined)
      .join("  ")
  }
  if (status.type !== "incompatible") return undefined
  const reason = status.reason
  if (reason.type === "protocol-error")
    return "worker sent a first message this server can't read; update opencode-worker on that device"
  const update =
    reason.worker < reason.server ? "update opencode-worker on that device" : "update OpenCode on this server"
  return `worker speaks protocol ${reason.worker}, this server needs ${reason.server}; ${update}`
}

export function formatDeviceDetails(device: DeviceInfo, now = Date.now()) {
  const parts: Array<string> = []
  if (device.status) {
    const statusDetails = formatDeviceStatusDetails(device.status)
    if (statusDetails) parts.push(statusDetails)
    else if (device.platform) parts.push(device.platform)
    if (device.status.type === "offline" && device.lastSeenAt !== undefined) {
      parts.push(`last seen ${formatRelativeTime(device.lastSeenAt, now)}`)
    }
    if (device.status.type === "online" && (device.runningProcesses ?? 0) > 0) {
      parts.push(plural(device.runningProcesses ?? 0, "running process", "running processes"))
    }
  } else if (device.platform) {
    parts.push(device.platform)
  }
  if (device.current) parts.push("(current)")
  return parts.length > 0 ? parts.join("  ") : undefined
}

export function formatDeviceError(error: unknown, id?: string) {
  const api = asDeviceApiError(error)
  if (api) {
    if (api._tag === "ForbiddenError") {
      if (/policy/i.test(api.message)) return api.message
      return "Devices are experimental and disabled on this server. Turn them on with OPENCODE_FLAGS=devices or experimental.devices: true in your config."
    }
    if (api._tag === "InvalidRequestError" && api.kind === "invalid_name") {
      const label = id === undefined ? "That name" : JSON.stringify(id)
      return `${label} is not a valid device name. Use lowercase letters, digits, and hyphens, starting with a letter, 2 to 63 characters, and not "local".`
    }
    if (api._tag === "DeviceNotFoundError") {
      return `No device ${JSON.stringify(id ?? api.device ?? api.machine)}.`
    }
    if (api._tag === "ConflictError") {
      const target = id ?? api.resource
      const label = target === undefined ? "This device" : `Device ${JSON.stringify(target)}`
      const removeCmd = target === undefined ? "opencode device remove <id>" : `opencode device remove ${target}`
      return `${label} is already paired. Run \`${removeCmd}\` first, then add it again.`
    }
    if (api._tag === "ServiceUnavailableError") return api.message
  }
  return errorMessage(error)
}

export function formatDeviceUpdate(result: DeviceUpdateResult) {
  switch (result.state) {
    case "up-to-date":
      return `${result.device} already runs worker ${result.version}.`
    case "downloading":
      return `${result.device} is downloading worker ${result.version}.`
    case "draining":
      return `${result.device} has worker ${result.version} ready and restarts once ${plural(result.runningProcesses ?? 0, "running command")} and ${plural(result.activeForwards ?? 0, "port forward")} finish.`
    case "restarting":
      return `${result.device} is restarting on worker ${result.version}.`
  }
}

/** The server words refusals, offline workers and invalid versions itself; the rest read as any device error. */
export function formatDeviceUpdateError(error: unknown, name?: string) {
  const api = asDeviceApiError(error)
  if (api) {
    if (api._tag === "ConflictError" || api._tag === "ServiceUnavailableError") return api.message
    if (api._tag === "InvalidRequestError" && api.kind === "invalid_version") return api.message
  }
  return formatDeviceError(error, name)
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

// Boundary decoders for HTTP responses

function parseJson(text: string): unknown {
  if (!text) return undefined
  try {
    return JSON.parse(text)
  } catch {
    return undefined
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function stringField(record: Record<string, unknown>, ...keys: ReadonlyArray<string>): string | undefined {
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "string") return value
  }
  return undefined
}

function numberField(record: Record<string, unknown>, ...keys: ReadonlyArray<string>): number | undefined {
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "number" && Number.isFinite(value)) return value
  }
  return undefined
}

function timestampField(record: Record<string, unknown>, ...keys: ReadonlyArray<string>): number | undefined {
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "number" && Number.isFinite(value)) return value
    if (typeof value === "string" && value.length > 0) {
      const parsed = Date.parse(value)
      if (!Number.isNaN(parsed)) return parsed
    }
  }
  return undefined
}

function asDeviceApiError(error: unknown): DeviceApiError | undefined {
  if (!isRecord(error)) return undefined
  if (typeof error._tag !== "string" || typeof error.message !== "string") return undefined
  return {
    _tag: error._tag,
    message: error.message,
    status: numberField(error, "status"),
    kind: stringField(error, "kind"),
    resource: stringField(error, "resource"),
    device: stringField(error, "device"),
    machine: stringField(error, "machine"),
    service: stringField(error, "service"),
  }
}

function decodeApiError(status: number, statusText: string, parsed: unknown, rawText: string): DeviceApiError {
  const defaultTag =
    status === 400
      ? "InvalidRequestError"
      : status === 403
        ? "ForbiddenError"
        : status === 404
          ? "DeviceNotFoundError"
          : status === 409
            ? "ConflictError"
            : status === 503
              ? "ServiceUnavailableError"
              : "HttpError"
  if (isRecord(parsed)) {
    return {
      _tag: stringField(parsed, "_tag") ?? defaultTag,
      message: stringField(parsed, "message") ?? (rawText.trim() || `HTTP ${status} ${statusText}`),
      status,
      kind: stringField(parsed, "kind"),
      resource: stringField(parsed, "resource"),
      device: stringField(parsed, "device"),
      machine: stringField(parsed, "machine"),
      service: stringField(parsed, "service"),
    }
  }
  return {
    _tag: defaultTag,
    message: rawText.trim() || `HTTP ${status} ${statusText}`,
    status,
  }
}

function decodeConnection(raw: unknown): DeviceConnection | undefined {
  if (!isRecord(raw)) return undefined
  const type = stringField(raw, "type")
  if (type === "websocket" || type === "http") return { type }
  if (type === "p2p" || type === "blood-p2p") {
    const rawRoute = raw.route
    if (isRecord(rawRoute)) {
      const path = stringField(rawRoute, "path")
      const rtt = numberField(rawRoute, "rtt")
      if (path === "direct" || path === "relayed") {
        return { type, route: { path, ...(rtt !== undefined ? { rtt } : {}) } }
      }
    }
    return { type }
  }
  return undefined
}

function decodeStatus(raw: unknown): DeviceStatus | undefined {
  if (!isRecord(raw)) return undefined
  const type = stringField(raw, "type")
  if (type === "unpaired" || type === "offline") return { type }
  if (type === "online") {
    const os = stringField(raw, "os")
    const arch = stringField(raw, "arch")
    const version = stringField(raw, "version")
    const connection = decodeConnection(raw.connection)
    return {
      type,
      ...(os !== undefined ? { os } : {}),
      ...(arch !== undefined ? { arch } : {}),
      ...(version !== undefined ? { version } : {}),
      ...(connection !== undefined ? { connection } : {}),
    }
  }
  if (type === "incompatible" && isRecord(raw.reason)) {
    const reasonType = stringField(raw.reason, "type")
    if (reasonType === "protocol-error") return { type, reason: { type: "protocol-error" } }
    if (reasonType === "protocol-mismatch") {
      const worker = numberField(raw.reason, "worker")
      const server = numberField(raw.reason, "server")
      if (worker !== undefined && server !== undefined) {
        return { type, reason: { type: "protocol-mismatch", worker, server } }
      }
    }
  }
  return undefined
}

function decodeCapabilities(raw: unknown): ReadonlyArray<DeviceCapability> | undefined {
  if (!Array.isArray(raw)) return undefined
  return raw.filter((item): item is DeviceCapability => item === "client" || item === "worker")
}

function decodeDeviceInfo(raw: unknown, currentId?: string): DeviceInfo | undefined {
  if (!isRecord(raw)) return undefined
  const id = stringField(raw, "id")
  if (!id) return undefined
  const name = stringField(raw, "name")
  const rawKind = stringField(raw, "kind")
  const kind: DeviceKind | undefined =
    rawKind === "worker" || rawKind === "client" || rawKind === "legacy" ? rawKind : undefined
  const capabilities = decodeCapabilities(raw.capabilities)
  const workerId = stringField(raw, "workerId", "worker_id")
  const legacy = kind === "legacy" || raw.legacy === true || id.startsWith("old_")
  const role = stringField(raw, "role") ?? (legacy ? "older client" : (kind ?? "worker"))
  const platform = stringField(raw, "platform")
  const current = raw.current === true || (currentId !== undefined && currentId === id)
  const pairedAt = timestampField(raw, "pairedAt", "paired_at", "createdAt", "created_at")
  const lastSeenAt = timestampField(raw, "lastSeenAt", "last_seen_at", "lastSeen", "last_seen")
  const runningProcesses = numberField(raw, "runningProcesses", "running_processes")
  const status = decodeStatus(raw.status)
  return {
    id,
    ...(name !== undefined ? { name } : {}),
    role,
    ...(kind !== undefined ? { kind } : {}),
    ...(capabilities !== undefined ? { capabilities } : {}),
    ...(workerId !== undefined ? { workerId } : {}),
    ...(legacy ? { legacy: true } : {}),
    ...(platform !== undefined ? { platform } : {}),
    ...(current ? { current: true } : {}),
    ...(pairedAt !== undefined ? { pairedAt } : {}),
    ...(lastSeenAt !== undefined ? { lastSeenAt } : {}),
    ...(runningProcesses !== undefined ? { runningProcesses } : {}),
    ...(status !== undefined ? { status } : {}),
  }
}

export function decodeDeviceList(payload: unknown): Array<DeviceInfo> {
  if (Array.isArray(payload)) {
    return payload.flatMap((item) => {
      const decoded = decodeDeviceInfo(item)
      return decoded ? [decoded] : []
    })
  }
  if (!isRecord(payload)) return []
  const container = isRecord(payload.data) ? payload.data : payload
  const currentId = stringField(container, "current") ?? stringField(payload, "current")
  const items = Array.isArray(container.data)
    ? container.data
    : Array.isArray(container.devices)
      ? container.devices
      : []
  return items.flatMap((item) => {
    const decoded = decodeDeviceInfo(item, currentId)
    return decoded ? [decoded] : []
  })
}

export function decodeDeviceAdd(payload: unknown): DeviceAddResult {
  const container = isRecord(payload) && isRecord(payload.data) ? payload.data : payload
  if (!isRecord(container)) throw new Error("Unexpected response from server when adding device")
  const code = stringField(container, "code", "words")
  if (!code) throw new Error("Server response did not include a four-word pairing code")
  const id = stringField(container, "id")
  const name = stringField(container, "name")
  const expiresIn = numberField(container, "expires_in", "expiresIn")
  return {
    code,
    ...(id !== undefined ? { id } : {}),
    ...(name !== undefined ? { name } : {}),
    ...(expiresIn !== undefined ? { expiresIn } : {}),
  }
}

export function decodeDeviceUpdate(payload: unknown, fallbackName: string): DeviceUpdateResult {
  const container = isRecord(payload) && isRecord(payload.data) ? payload.data : payload
  if (!isRecord(container)) throw new Error("Unexpected response from server when updating device")
  const device = stringField(container, "device", "machine", "id") ?? fallbackName
  const version = stringField(container, "version")
  const state = stringField(container, "state")
  if (
    !version ||
    (state !== "downloading" && state !== "draining" && state !== "restarting" && state !== "up-to-date")
  ) {
    throw new Error("Unexpected update response from server")
  }
  const runningProcesses = numberField(container, "runningProcesses", "running_processes")
  const activeForwards = numberField(container, "activeForwards", "active_forwards")
  return {
    device,
    version,
    state,
    ...(runningProcesses !== undefined ? { runningProcesses } : {}),
    ...(activeForwards !== undefined ? { activeForwards } : {}),
  }
}
