export * as Device from "./device.js"

/**
 * Unified devices API: workers, paired clients, older legacy devices, and pairing invitations.
 * Behind the `devices` flag. Experimental: may change without compatibility guarantees.
 */

import { Schema } from "effect"
import { Machine } from "./machine.js"
import { NonNegativeInt, optional } from "./schema.js"

/** Capabilities enabled for a paired device on this server. */
export const Capability = Schema.Literals(["client", "worker"]).annotate({ identifier: "Device.Capability" })
export type Capability = typeof Capability.Type

/**
 * How an online device is connected to this server.
 * `p2p` covers peer-to-peer connections (direct or relayed).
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
  Schema.Struct({ type: Schema.Literal("http") }),
]).annotate({ identifier: "Device.Transport" })
export type Transport = typeof Transport.Type

/** Live connection status for a device. */
export const Status = Schema.Union([
  /** Paired, and not currently connected. */
  Schema.Struct({ type: Schema.Literal("offline") }),
  /** Currently connected. Worker devices report version; clients may omit it. */
  Schema.Struct({
    type: Schema.Literal("online"),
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
  /** Worker machine name used as the `<name>:/path` prefix; set only on worker rows. */
  workerName: Schema.optional(Schema.String),
  /** Capability of this device (`"client"` or `"worker"`). */
  capability: Capability,
  /** True for older legacy password-derived session tokens; omitted otherwise. */
  legacy: Schema.optional(Schema.Boolean),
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
  capability: Capability,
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

const PublicKeyHex = Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/))

/** Response body for `POST /api/experimental/pair`. */
export const PairResult = Schema.Struct({
  id: Schema.String,
  code: Schema.String,
  expires: Schema.Int.annotate({ description: "When the pairing code expires, in milliseconds since the Unix epoch." }),
  /** Server's 32-byte Ed25519 public key encoded as 64-character lowercase hex, when available. */
  serverPub: Schema.optional(PublicKeyHex),
  /** Whether the pairing invitation was published to the P2P relay. */
  p2pPublished: Schema.optional(Schema.Boolean),
}).annotate({ identifier: "Device.PairResult" })
export type PairResult = typeof PairResult.Type
const SignatureHex = Schema.String.check(Schema.isPattern(/^[0-9a-f]{128}$/))

/** Request body for `POST /api/experimental/pair/join`: enroll a worker directly using a pairing code. */
export const PairJoinPayload = Schema.Struct({
  /** Single-use 22-character pairing token. */
  code: Schema.String,
  /** Worker's 32-byte Ed25519 public key encoded as 64-character lowercase hex. */
  key: PublicKeyHex,
  /** Ed25519 signature (128-character lowercase hex) by `key` over `"opencode-link-direct.v1.pair-join\0" || code`. */
  sig: SignatureHex,
  /** Optional proposed worker name (ignored when the pairing invitation has a pre-assigned worker name). */
  name: optional(Schema.String),
  /** Optional platform string (for example `darwin/arm64` or `linux/x64`). */
  platform: optional(Schema.String),
}).annotate({ identifier: "Device.PairJoinPayload" })
export type PairJoinPayload = typeof PairJoinPayload.Type

/** Response body for `POST /api/experimental/pair/join`. */
export const PairJoinResult = Schema.Struct({
  /** Enrolled device ID. */
  id: Schema.String,
  /** Assigned worker machine name. */
  name: Schema.String,
  /** Server's 32-byte Ed25519 public key encoded as 64-character lowercase hex. */
  serverPub: PublicKeyHex,
}).annotate({ identifier: "Device.PairJoinResult" })
export type PairJoinResult = typeof PairJoinResult.Type

/** Request body for `PUT /api/experimental/device/self/key`. */
export const RegisterSelfKeyPayload = Schema.Struct({
  /** 32-byte Ed25519 public key encoded as 64-character lowercase hex. */
  key: PublicKeyHex,
  /** Optional display name for the client device. */
  name: optional(Schema.String),
  /** Optional platform string (for example `ios`, `android`, or `linux/x64`). */
  platform: optional(Schema.String),
}).annotate({ identifier: "Device.RegisterSelfKeyPayload" })
export type RegisterSelfKeyPayload = typeof RegisterSelfKeyPayload.Type

/** Response body for `PUT /api/experimental/device/self/key`. */
export const SelfKeyResult = Schema.Struct({
  /** Unified paired device ID (`dev_*`). */
  id: Schema.String,
  /** Server's 32-byte Ed25519 public key encoded as 64-character lowercase hex. */
  serverPub: PublicKeyHex,
  /** Server's 32-byte hashed blood-p2p v2 peer ID encoded as 64-character lowercase hex. */
  serverPeerId: PublicKeyHex,
  /** Active P2P relay WebSocket URLs this server listens on. */
  relays: Schema.Array(Schema.String),
}).annotate({ identifier: "Device.SelfKeyResult" })
export type SelfKeyResult = typeof SelfKeyResult.Type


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