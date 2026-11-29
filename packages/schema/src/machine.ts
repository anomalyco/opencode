export * as Machine from "./machine.js"

/**
 * The machines API: other computers this server works on through their workers. Behind the machines flag.
 * Experimental: may change without compatibility guarantees.
 */

import { Schema } from "effect"

/** Why the server refused a worker that proved its key: it cannot serve the worker's first message. */
export const Refusal = Schema.Union([
  /** The worker speaks a different protocol version than this server. Update whichever is older. */
  Schema.Struct({ type: Schema.Literal("protocol-mismatch"), worker: Schema.Int, server: Schema.Int }),
  /** The worker's first message could not be read. */
  Schema.Struct({ type: Schema.Literal("protocol-error") }),
]).annotate({ identifier: "Machine.Refusal" })
export type Refusal = typeof Refusal.Type

/** How an online machine's worker is connected to this server. */
export const Transport = Schema.Union([
  Schema.Struct({ type: Schema.Literal("websocket") }),
  Schema.Struct({
    type: Schema.Literal("iroh"),
    /** The path Iroh selected, once it has one. */
    route: Schema.optionalKey(
      Schema.Struct({
        path: Schema.Literals(["direct", "relayed"]),
        rtt: Schema.Number.annotate({ description: "Round-trip time in milliseconds" }),
      }),
    ),
  }),
]).annotate({ identifier: "Machine.Transport" })
export type Transport = typeof Transport.Type

export const Status = Schema.Union([
  /** Added, and no worker has joined it yet. */
  Schema.Struct({ type: Schema.Literal("unpaired") }),
  /** Joined, and no worker is connected. */
  Schema.Struct({ type: Schema.Literal("offline") }),
  Schema.Struct({
    type: Schema.Literal("online"),
    os: Schema.String,
    arch: Schema.String,
    connection: Schema.optionalKey(Transport),
  }),
  /** The worker's last connection was refused, and none has been served since. */
  Schema.Struct({ type: Schema.Literal("incompatible"), reason: Refusal }),
]).annotate({ identifier: "Machine.Status" })
export type Status = typeof Status.Type

export const Info = Schema.Struct({
  id: Schema.String,
  status: Status,
}).annotate({ identifier: "Machine.Info" })
export type Info = typeof Info.Type

/** A URL the machine's worker can dial this server at. */
export const Reach = Schema.Struct({
  type: Schema.Literal("url"),
  url: Schema.String,
}).annotate({ identifier: "Machine.Reach" })
export type Reach = typeof Reach.Type

/** A way a join string tells the worker to reach this server. `iroh` dials the join string's `home` key. */
export const InviteReach = Schema.Union([Reach, Schema.Struct({ type: Schema.Literal("iroh") })])
export type InviteReach = typeof InviteReach.Type

export const AddPayload = Schema.Struct({
  name: Schema.String,
  reach: Schema.Array(Reach),
  replace: Schema.optional(Schema.Boolean),
}).annotate({ identifier: "Machine.AddPayload" })
export type AddPayload = typeof AddPayload.Type

export const Invite = Schema.Struct({
  name: Schema.String,
  join: Schema.String,
  expires: Schema.Int,
  reach: Schema.Array(InviteReach),
}).annotate({ identifier: "Machine.Invite" })
export type Invite = typeof Invite.Type
