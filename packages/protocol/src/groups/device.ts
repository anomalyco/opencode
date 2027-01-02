import { Device } from "@opencode/schema/device"
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import {
  ConflictError,
  FileNotFoundError,
  ForbiddenError,
  InvalidRequestError,
  ServiceUnavailableError,
  UnauthorizedError,
} from "../errors.js"

export const DEVICE_LINK_PATH = "/api/experimental/device/link"
export const DEVICE_FILE_READ_PATH = "/api/experimental/device/file/read"
export const DEVICE_FILE_TICKET_QUERY = "ticket"

/** Whether a URL reads a device file with a ticket, which the read handler checks in place of credentials. */
export function hasDeviceFileTicketURL(url: URL) {
  return url.pathname === DEVICE_FILE_READ_PATH && !!url.searchParams.get(DEVICE_FILE_TICKET_QUERY)
}

/**
 * Whether a request asks to become a WebSocket: a GET with `Upgrade: websocket` and `upgrade` among its
 * `Connection` tokens.
 */
export function isWebSocketUpgrade(request: {
  readonly method: string
  readonly headers: Readonly<Record<string, string | undefined>>
}) {
  return (
    request.method === "GET" &&
    request.headers.upgrade?.toLowerCase() === "websocket" &&
    (request.headers.connection ?? "").split(",").some((token) => token.trim().toLowerCase() === "upgrade")
  )
}

/**
 * The same, for code that runs before the router has matched a route: the path is the request's own, up to its query,
 * compared as it was sent. A URL parser would resolve `..` and a leading `//host` to this path, and the router would not.
 */
export function isDeviceLinkUpgrade(request: {
  readonly method: string
  readonly url: string
  readonly headers: Readonly<Record<string, string | undefined>>
}) {
  return request.url.split("?", 1)[0] === DEVICE_LINK_PATH && isWebSocketUpgrade(request)
}

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const DeviceLinkEndpoint = HttpApiEndpoint.get("device.link", DEVICE_LINK_PATH, {
  success: Schema.Boolean,
}).annotateMerge(
  OpenApi.annotations({
    identifier: "experimental.device.link",
    summary: "Connect a worker device over WebSocket",
    description:
      "Upgrade to a WebSocket that carries a worker device's link to this server: binary messages only, each at most 65,535 bytes. It takes no server password. The link's own handshake, which starts with the worker's first message, is the only way in: it admits a key this server has paired, and closes the socket on anything else without saying why. Behind the devices flag; without it the route does not exist. Experimental: may change without compatibility guarantees.",
    transform: (operation) => ({ ...operation, "x-websocket": true, tags: ["experimental"] }),
  }),
)

export class DeviceNotFoundError extends Schema.TaggedError<DeviceNotFoundError>()(
  "DeviceNotFoundError",
  {
    device: Schema.String,
    message: Schema.String,
  },
  { httpApiStatus: 404 },
) {}

export class PairingNotFoundError extends Schema.TaggedError<PairingNotFoundError>()(
  "PairingNotFoundError",
  {
    id: Schema.String,
    message: Schema.String,
  },
  { httpApiStatus: 404 },
) {}

const EXPERIMENTAL = "Behind the devices flag. Experimental: may change without compatibility guarantees."

const deviceAnnotations = (identifier: string, summary: string, description: string) =>
  OpenApi.annotations({
    identifier: `experimental.device.${identifier}`,
    summary,
    description: `${description} ${EXPERIMENTAL}`,
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  })

const pairAnnotations = (identifier: string, summary: string, description: string) =>
  OpenApi.annotations({
    identifier: `experimental.pair.${identifier}`,
    summary,
    description: `${description} ${EXPERIMENTAL}`,
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  })

// A query parameter rather than a path segment: URL parsers turn a Windows path's `\` into `/`.
const FileQuery = Schema.Struct({
  path: Schema.String.annotate({
    description:
      "A device or workspace path, absolute or from its home: `gpu:/work/a.png`, `gpu:~/a.png`, `win:C:/Users/a.png`, `wrk_…:/workspace/a.png`.",
  }),
})

const FileReadQuery = Schema.Struct({
  ...FileQuery.fields,
  [DEVICE_FILE_TICKET_QUERY]: Schema.optional(Schema.String).annotateKey({
    description:
      "A ticket from experimental.device.file.ticket for this exact path, which authorizes the read without the usual credentials.",
  }),
})

const FILE_ERRORS = [
  InvalidRequestError,
  ForbiddenError,
  DeviceNotFoundError,
  FileNotFoundError,
  ConflictError,
  ServiceUnavailableError,
] as const

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const DeviceEndpoints = [
  DeviceLinkEndpoint,
  HttpApiEndpoint.get("device.list", "/api/experimental/device", {
    success: Schema.Struct({ data: Schema.Array(Device.Info) }),
    error: [ForbiddenError],
  }).annotateMerge(
    deviceAnnotations(
      "list",
      "List devices",
      "List all paired devices — workers, clients, and older legacy devices — with status, metadata, and active process counts.",
    ),
  ),
  HttpApiEndpoint.delete("device.remove", "/api/experimental/device/:id", {
    params: { id: Schema.String },
    success: HttpApiSchema.NoContent,
    error: [ForbiddenError, DeviceNotFoundError],
  }).annotateMerge(
    deviceAnnotations(
      "remove",
      "Remove a device",
      "Remove a paired device (worker, client, or older legacy token), immediately closing live connections, deleting push registrations, and invalidating tickets.",
    ),
  ),
  HttpApiEndpoint.post("device.self.worker.register", "/api/experimental/device/self/worker", {
    payload: Device.RegisterSelfWorkerPayload,
    success: Schema.Struct({ data: Device.SelfWorkerResult }),
    error: [InvalidRequestError, ForbiddenError, ConflictError, ServiceUnavailableError],
  }).annotateMerge(
    deviceAnnotations(
      "self.worker.register",
      "Register caller's worker key",
      "Link or rotate a 32-byte Ed25519 worker public key on the calling paired client device so it can also connect as a worker over opencode-link/1.",
    ),
  ),
  HttpApiEndpoint.delete("device.self.worker.remove", "/api/experimental/device/self/worker", {
    success: HttpApiSchema.NoContent,
    error: [ForbiddenError],
  }).annotateMerge(
    deviceAnnotations(
      "self.worker.remove",
      "Unlink caller's worker key",
      "Disable worker capability on the calling paired client device, removing its backing worker entry and closing active opencode-link/1 connections without unpairing the client.",
    ),
  ),
  HttpApiEndpoint.post("device.update", "/api/experimental/device/:id/update", {
    params: { id: Schema.String },
    payload: Device.UpdatePayload,
    success: Schema.Struct({ data: Device.UpdateResult }),
    error: [InvalidRequestError, ForbiddenError, DeviceNotFoundError, ConflictError, ServiceUnavailableError],
  }).annotateMerge(
    deviceAnnotations(
      "update",
      "Update a worker device",
      "Ask an online worker device to update itself to a version, fetched and verified from its own update source, and return its first answer. `drain` (the default) waits for running commands and port forwards to finish; `force` stops them.",
    ),
  ),
  HttpApiEndpoint.post("pair.create", "/api/experimental/pair", {
    payload: Device.PairPayload,
    success: Schema.Struct({ data: Device.PairResult }),
    error: [InvalidRequestError, ForbiddenError, ConflictError, ServiceUnavailableError],
  }).annotateMerge(
    pairAnnotations(
      "create",
      "Create a pairing code",
      "Create a short-lived, single-use 22-character pairing token, optionally restricted to a worker or reserved for a worker with the given name.",
    ),
  ),
  HttpApiEndpoint.delete("pair.cancel", "/api/experimental/pair/:id", {
    params: { id: Schema.String },
    success: HttpApiSchema.NoContent,
    error: [ForbiddenError, PairingNotFoundError],
  }).annotateMerge(
    pairAnnotations(
      "cancel",
      "Cancel a pending pairing code",
      "Cancel an active pairing invitation by its opaque id and mark its rendezvous record closed.",
    ),
  ),
  HttpApiEndpoint.get("pair.status", "/api/experimental/pair/:id", {
    params: { id: Schema.String },
    success: Schema.Struct({ data: Device.PairStatus }),
    error: [ForbiddenError, PairingNotFoundError],
  }).annotateMerge(
    pairAnnotations(
      "status",
      "Get pairing invitation status",
      "Check whether a pairing invitation is still pending or has settled (paired, cancelled, expired, or policy), with the paired device summary when paired.",
    ),
  ),
  HttpApiEndpoint.post("device.file.ticket", "/api/experimental/device/file/ticket", {
    query: FileQuery,
    success: Schema.Struct({ data: Device.FileTicket }),
    error: [InvalidRequestError, ForbiddenError],
  }).annotateMerge(
    deviceAnnotations(
      "file.ticket",
      "Create a device file URL",
      "Create a read URL for one device or workspace path that media elements can load without credentials. With authentication it carries a ticket bound to the calling principal, valid for an hour across range requests, for that exact path only.",
    ),
  ),
  HttpApiEndpoint.get("device.file.read", DEVICE_FILE_READ_PATH, {
    query: FileReadQuery,
    success: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
    error: [...FILE_ERRORS, UnauthorizedError],
  }).annotateMerge(
    deviceAnnotations(
      "file.read",
      "Read a device file",
      "Stream one file on a paired worker device or in a workspace with ETag, Last-Modified, and single-range support. A workspace is woken by the read.",
    ),
  ),
  HttpApiEndpoint.get("device.file.list", "/api/experimental/device/file/list", {
    query: FileQuery,
    success: Schema.Struct({ data: Schema.Array(Device.FileEntry) }),
    error: FILE_ERRORS,
  }).annotateMerge(
    deviceAnnotations(
      "file.list",
      "List a device directory",
      "List the files and directories directly in a directory on a paired worker device or in a workspace, directories first. A symlink is listed as what it points to, and a dangling one is left out.",
    ),
  ),
] as const