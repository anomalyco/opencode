export * as Device from "./device.js"

/**
 * Unified devices API: workers, paired clients, older legacy devices, and pairing invitations.
 * Behind the `devices` flag. Experimental: may change without compatibility guarantees.
 */

import { Schema } from "effect"
import { Machine } from "./machine.js"
import { NonNegativeInt, optional } from "./schema.js"

/** The backing record category for a paired device. */
export const Kind = Schema.Literals(["worker", "client", "legacy"]).annotate({ identifier: "Device.Kind" })
export type Kind = typeof Kind.Type

/** Capabilities enabled for a paired device on this server. */
export const Capability = Schema.Literals(["client", "worker"]).annotate({ identifier: "Device.Capability" })
export type Capability = typeof Capability.Type

/**
 * How an online device is connected to this server.
 * `p2p` covers `blood-p2p` connections (direct WebRTC or relayed via `p2p-relay`).
 */
export const Transport = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("p2p"),
    route: Schema.optionalKey(
      Schema.Struct({
        path: Schema.Literals(["direct", "relayed"]),
        rtt: Schema.optionalKey(Schema.Number.annotate({ description: "Round-trip time in milliseconds." })),
      }),
    ),
  }),
  Schema.Struct({ type: Schema.Literal("websocket") }),
  Schema.Struct({ type: Schema.Literal("http") }),
  Schema.Struct({
    type: Schema.Literal("blood-p2p"),
    route: Schema.optionalKey(
      Schema.Struct({
        path: Schema.Literals(["direct", "relayed"]),
        rtt: Schema.Number.annotate({ description: "Round-trip time in milliseconds." }),
      }),
    ),
  }),
]).annotate({ identifier: "Device.Transport" })
export type Transport = typeof Transport.Type

/** Live connection status for a device. */
export const Status = Schema.Union([
  /** Added, and no worker has joined it yet. */
  Schema.Struct({ type: Schema.Literal("unpaired") }),
  /** Paired, and not currently connected. */
  Schema.Struct({ type: Schema.Literal("offline") }),
  /** Currently connected. Worker devices report OS/arch/version; clients may omit them. */
  Schema.Struct({
    type: Schema.Literal("online"),
    os: Schema.optionalKey(Schema.String),
    arch: Schema.optionalKey(Schema.String),
    version: Schema.optionalKey(Schema.String),
    connection: Schema.optionalKey(Transport),
  }),
  /** The device's last connection was refused, and none has been served since. */
  Schema.Struct({ type: Schema.Literal("incompatible"), reason: Machine.Refusal }),
]).annotate({ identifier: "Device.Status" })
export type Status = typeof Status.Type

/** A paired worker, client, or older legacy device returned by `GET /api/experimental/device`. */
export const Info = Schema.Struct({
  id: Schema.String,
  name: Schema.optional(Schema.NullOr(Schema.String)),
  /** Open string (`"worker"`, `"client"`, `"desktop"`, or future roles). */
  role: Schema.String,
  kind: Kind,
  /** Capabilities enabled for this device (`["client"]`, `["worker"]`, or `["client", "worker"]`). */
  capabilities: Schema.optional(Schema.Array(Capability)),
  /** Linked worker machine ID when this client device also provides worker capability. */
  workerId: Schema.optional(Schema.NullOr(Schema.String)),
  platform: Schema.optional(Schema.NullOr(Schema.String)),
  /** Unix epoch milliseconds when the device was paired, if known. */
  pairedAt: Schema.optional(Schema.NullOr(Schema.Int)),
  /** Unix epoch milliseconds when the device was last seen, if known. */
  lastSeen: Schema.optional(Schema.NullOr(Schema.Int)),
  /** True when this device is the caller making the request. */
  current: Schema.Boolean,
  status: Status,
  /** Count of active processes running on a worker device. */
  runningProcesses: Schema.optional(NonNegativeInt),
}).annotate({ identifier: "Device.Info" })
export type Info = typeof Info.Type

/** Compact device summary attached to completed pairing invitations and pairing bus events. */
export const Summary = Schema.Struct({
  id: Schema.String,
  name: Schema.optional(Schema.NullOr(Schema.String)),
  role: Schema.String,
  kind: Kind,
  platform: Schema.optional(Schema.NullOr(Schema.String)),
}).annotate({ identifier: "Device.Summary" })
export type Summary = typeof Summary.Type

/** Request body for `POST /api/experimental/pair`: create a pairing code, optionally worker-only or pre-named. */
export const PairPayload = Schema.Struct({
  /** Optional pre-assigned worker machine name (must be a valid, unused machine name). */
  name: optional(Schema.String),
  /** Restrict the pairing code to worker enrollment over P2P (refused at `GET /auth/connect/:code`). Defaults to `true` when `name` is set. */
  workerOnly: optional(Schema.Boolean),
}).annotate({ identifier: "Device.PairPayload" })
export type PairPayload = typeof PairPayload.Type

/** Response body for `POST /api/experimental/pair`. */
export const PairResult = Schema.Struct({
  id: Schema.String,
  code: Schema.String,
  expires: Schema.Int.annotate({ description: "When the pairing code expires, in milliseconds since the Unix epoch." }),
}).annotate({ identifier: "Device.PairResult" })
export type PairResult = typeof PairResult.Type

/** Request body for `POST /api/experimental/device/self/worker`. */
export const RegisterSelfWorkerPayload = Schema.Struct({
  /** 32-byte Ed25519 public key encoded as base64url or hex. */
  key: Schema.String,
  /** Optional proposed worker name (slugified and deduplicated into a valid machine name). */
  name: optional(Schema.String),
  /** Optional platform string (for example `darwin/arm64` or `linux/x64`). */
  platform: optional(Schema.String),
}).annotate({ identifier: "Device.RegisterSelfWorkerPayload" })
export type RegisterSelfWorkerPayload = typeof RegisterSelfWorkerPayload.Type

/** Response body for `POST /api/experimental/device/self/worker`. */
export const SelfWorkerResult = Schema.Struct({
  /** Unified paired device ID (`dev_*`). */
  id: Schema.String,
  /** Assigned worker machine name (same as `workerId`). */
  assignedName: Schema.String,
  /** Linked worker machine ID used for `opencode-link/1` and machine tools. */
  workerId: Schema.String,
  /** Server's 32-byte Ed25519 public key, base64url-encoded. */
  serverPub: Schema.String,
  /** Relay WebSocket URLs this server listens on. */
  relayUrls: Schema.Array(Schema.String),
}).annotate({ identifier: "Device.SelfWorkerResult" })
export type SelfWorkerResult = typeof SelfWorkerResult.Type

/** Request body for `POST /api/experimental/device/:id/update`. */
export const UpdatePayload = Schema.Struct({
  /** The worker version to run, `major.minor.patch`. The version this server recommends when absent. */
  version: optional(Schema.String),
  /** `drain` when absent. */
  mode: optional(Machine.UpdateMode),
}).annotate({ identifier: "Device.UpdatePayload" })
export type UpdatePayload = typeof UpdatePayload.Type

/** Response body for `POST /api/experimental/device/:id/update`. */
export const UpdateResult = Schema.Struct({
  device: Schema.String,
  version: Machine.Version,
  state: Machine.UpdateState,
  runningProcesses: Schema.optionalKey(Schema.Int),
  activeForwards: Schema.optionalKey(Schema.Int),
}).annotate({ identifier: "Device.UpdateResult" })
export type UpdateResult = typeof UpdateResult.Type

/** Lifecycle state of a pairing invitation returned by `GET /api/experimental/pair/:id`. */
export const PairState = Schema.Literals([
  "pending",
  "paired",
  "cancelled",
  "expired",
  "policy",
]).annotate({ identifier: "Device.PairState" })
export type PairState = typeof PairState.Type

/** Status of a pending or recently settled pairing invitation. */
export const PairStatus = Schema.Struct({
  id: Schema.String,
  status: PairState,
  device: Schema.optional(Summary),
}).annotate({ identifier: "Device.PairStatus" })
export type PairStatus = typeof PairStatus.Type

/** File ticket returned by `POST /api/experimental/device/file/ticket`. */
export const FileTicket = Schema.Struct({
  url: Schema.String.annotate({
    description: "The server-relative read URL, carrying the ticket when the server has a password.",
  }),
  expires: Schema.optional(Schema.Int).annotate({ description: "When the ticket expires, in milliseconds." }),
}).annotate({ identifier: "Device.FileTicket" })
export type FileTicket = typeof FileTicket.Type

/** Directory entry returned by `GET /api/experimental/device/file/list`. */
export const FileEntry = Schema.Struct({
  path: Schema.String.annotate({ description: "The entry's device path; Windows drive paths use forward slashes." }),
  type: Schema.Literals(["file", "directory"]),
}).annotate({ identifier: "Device.FileEntry" })
export type FileEntry = typeof FileEntry.Type