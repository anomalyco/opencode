import { Machine } from "@opencode/schema/machine"
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import {
  ConflictError,
  FileNotFoundError,
  ForbiddenError,
  InvalidRequestError,
  MachineNotFoundError,
  ServiceUnavailableError,
} from "../errors.js"

export const MACHINE_LINK_PATH = "/api/experimental/machine/link"

const EXPERIMENTAL = "Behind the machines flag. Experimental: may change without compatibility guarantees."

const annotations = (identifier: string, summary: string, description: string) =>
  OpenApi.annotations({
    identifier: `experimental.machine.${identifier}`,
    summary,
    description: `${description} ${EXPERIMENTAL}`,
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  })

/**
 * Whether a request asks to become a WebSocket, the one request the machine link serves and the one the server lets in
 * without its password: a GET with `Upgrade: websocket` and `upgrade` among its `Connection` tokens.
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
export function isMachineLinkUpgrade(request: {
  readonly method: string
  readonly url: string
  readonly headers: Readonly<Record<string, string | undefined>>
}) {
  return request.url.split("?", 1)[0] === MACHINE_LINK_PATH && isWebSocketUpgrade(request)
}

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const MachineLinkEndpoint = HttpApiEndpoint.get("machine.link", MACHINE_LINK_PATH, {
  success: Schema.Boolean,
}).annotateMerge(
  OpenApi.annotations({
    identifier: "experimental.machine.link",
    summary: "Connect a machine",
    description:
      "Upgrade to a WebSocket that carries a machine's link to this server: binary messages only, each at most 65,535 bytes. It takes no server password. The link's own handshake, which starts with the machine's first message, is the only way in: it admits a key this server has paired or a valid join string, and closes the socket on anything else without saying why. Behind the machines flag; without it the route does not exist. Experimental: may change without compatibility guarantees.",
    transform: (operation) => ({ ...operation, "x-websocket": true, tags: ["experimental"] }),
  }),
)

// A query parameter rather than a path segment: URL parsers turn a Windows path's `\` into `/`.
const FileQuery = Schema.Struct({
  path: Schema.String.annotate({
    description: "A machine path, absolute or from its home: `gpu:/work/a.png`, `gpu:~/a.png`, `win:C:/Users/a.png`.",
  }),
})

const FileEntry = Schema.Struct({
  path: Schema.String.annotate({ description: "The entry's machine path; Windows drive paths use forward slashes." }),
  type: Schema.Literals(["file", "directory"]),
}).annotate({ identifier: "Machine.FileEntry" })

const FILE_ERRORS = [
  InvalidRequestError,
  ForbiddenError,
  MachineNotFoundError,
  FileNotFoundError,
  ConflictError,
  ServiceUnavailableError,
] as const

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const MachineEndpoints = [
  MachineLinkEndpoint,
  HttpApiEndpoint.get("machine.list", "/api/experimental/machine", {
    success: Schema.Struct({ data: Schema.Array(Machine.Info) }),
    error: [ForbiddenError],
  }).annotateMerge(annotations("list", "List machines", "List known machines and the status of each.")),
  HttpApiEndpoint.post("machine.add", "/api/experimental/machine", {
    payload: Machine.AddPayload,
    success: Schema.Struct({ data: Machine.Invite }),
    error: [InvalidRequestError, ForbiddenError, MachineNotFoundError, ConflictError],
  }).annotateMerge(
    annotations(
      "add",
      "Add or invite a machine",
      "Add a machine by name if it does not exist, then create a single-use join string carrying the given reach addresses.",
    ),
  ),
  HttpApiEndpoint.delete("machine.remove", "/api/experimental/machine/:name", {
    params: { name: Schema.String },
    success: HttpApiSchema.NoContent,
    error: [ForbiddenError, MachineNotFoundError],
  }).annotateMerge(
    annotations("remove", "Remove a machine", "Forget a machine by name, closing any live link and revoking its key."),
  ),
  HttpApiEndpoint.post("machine.update", "/api/experimental/machine/:name/update", {
    params: { name: Schema.String },
    payload: Machine.UpdatePayload,
    success: Schema.Struct({ data: Machine.UpdateResult }),
    error: [InvalidRequestError, ForbiddenError, MachineNotFoundError, ConflictError, ServiceUnavailableError],
  }).annotateMerge(
    annotations(
      "update",
      "Update a machine's worker",
      "Ask an online machine's worker to update itself to a version, fetched and verified from its own update source, and return its first answer. `drain` (the default) waits for running commands and port forwards to finish; `force` stops them. The machine lists the new version once it reconnects. An invalid version is a 400 InvalidRequestError, a worker that refuses is a 409 ConflictError, and an offline machine or one that does not answer is a 503 ServiceUnavailableError.",
    ),
  ),
  HttpApiEndpoint.get("machine.file.read", "/api/experimental/machine/file/read", {
    query: FileQuery,
    success: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
    error: FILE_ERRORS,
  }).annotateMerge(
    annotations(
      "file.read",
      "Read a machine file",
      "Stream one file on a paired machine with the same ETag, Last-Modified and single-range support as fs.read. A relative path is a 400 InvalidRequestError, a file the machine may not open a 403 ForbiddenError, an unknown machine or a missing file a 404, any other refusal by the machine a 409 ConflictError with its reason, and an offline machine a 503 ServiceUnavailableError.",
    ),
  ),
  HttpApiEndpoint.get("machine.file.list", "/api/experimental/machine/file/list", {
    query: FileQuery,
    success: Schema.Struct({ data: Schema.Array(FileEntry) }),
    error: FILE_ERRORS,
  }).annotateMerge(
    annotations(
      "file.list",
      "List a machine directory",
      "List the files and directories directly in a directory on a paired machine, directories first. A symlink is listed as what it points to, and a dangling one is left out. Errors as in file.read.",
    ),
  ),
] as const
