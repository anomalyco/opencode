export * as Machine from "./machine.js"

/**
 * The machines API: other computers this server works on through their workers. Behind the machines flag.
 * Experimental: may change without compatibility guarantees.
 */

import { Schema } from "effect"

/**
 * A machine's name, as a path will use it: `gpu:/work`. Two characters or more, so a Windows drive such as `C:` is
 * never a machine, and never `local`, which is the server's own machine. At most 63, like a DNS label, so the link's
 * welcome, which carries the name, always fits in one Noise message.
 */
export const Name = Schema.String.check(
  Schema.isPattern(/^[a-z][a-z0-9-]{1,62}$/),
  Schema.makeFilter((name) => name !== "local", { expected: "a name other than local" }),
).annotate({ identifier: "Machine.Name" })
export type Name = typeof Name.Type

/** A worker version: `major.minor.patch` in ASCII digits with no leading zeros, as the worker's `parse_version` reads it. */
export const Version = Schema.String.check(
  Schema.isPattern(/^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/),
).annotate({ identifier: "Machine.Version" })
export type Version = typeof Version.Type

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
  Schema.Struct({
    type: Schema.Literal("p2p"),
    /** The path selected, once it has one. */
    route: Schema.optionalKey(
      Schema.Struct({
        path: Schema.Literals(["direct", "relayed"]),
        rtt: Schema.Number.annotate({ description: "Round-trip time in milliseconds" }),
      }),
    ),
  }),
  Schema.Struct({ type: Schema.Literal("http") }),
]).annotate({ identifier: "Machine.Transport" })
export type Transport = typeof Transport.Type

export const Status = Schema.Union([
  /** Joined, and no worker is connected. */
  Schema.Struct({ type: Schema.Literal("offline") }),
  Schema.Struct({
    type: Schema.Literal("online"),
    os: Schema.String,
    arch: Schema.String,
    /** The worker's version, when it reports one. */
    version: Schema.optionalKey(Schema.String),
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

const RELAY_IPV4 = /^(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?:\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)){3}$/
const RELAY_LABEL = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/
const RELAY_NUMERIC_TLD = /^(?:\d+|0[xX][0-9A-Fa-f]*)$/
const RELAY_PORT = /^\d+$/

const isRelayHost = (host: string) => {
  if (host.length === 0) return false
  if (RELAY_IPV4.test(host)) return true
  const domain = host.endsWith(".") ? host.slice(0, -1) : host
  if (domain.length === 0 || domain.length > 253) return false
  const labels = domain.split(".")
  if (!labels.every((label) => RELAY_LABEL.test(label))) return false
  return !RELAY_NUMERIC_TLD.test(labels[labels.length - 1])
}

const isRelayPort = (port: string) => {
  if (!RELAY_PORT.test(port)) return false
  const parsed = Number(port)
  return parsed >= 1 && parsed <= 65_535
}

const isRelayAuthority = (authority: string) => {
  if (authority.length === 0 || authority.includes("@")) return false
  if (authority.startsWith("[")) {
    const close = authority.indexOf("]")
    if (close < 0) return false
    const tail = authority.slice(close + 1)
    if (tail.length === 0) return true
    if (!tail.startsWith(":")) return false
    return isRelayPort(tail.slice(1))
  }
  const colon = authority.lastIndexOf(":")
  if (colon < 0) return isRelayHost(authority)
  return isRelayHost(authority.slice(0, colon)) && isRelayPort(authority.slice(colon + 1))
}

const isRelayUrl = (value: string) => {
  if (value.length === 0 || value.includes("#") || /[\x00-\x20\x7f\\]/.test(value)) return false
  const lower = value.toLowerCase()
  const prefix = ["wss://", "ws://"].find((p) => lower.startsWith(p))
  if (prefix === undefined) return false
  const rest = value.slice(prefix.length)
  const end = rest.search(/[/?]/)
  const authority = end < 0 ? rest : rest.slice(0, end)
  return isRelayAuthority(authority) && URL.canParse(value)
}

/** A `wss://` or `ws://` URL for a blood-p2p relay server. */
export const RelayUrl = Schema.String.check(
  Schema.makeFilter(isRelayUrl, {
    // Provide portable metadata for httpapi-codegen's `checksPortable`; `isRelayUrl` enforces the full rule set.
    ...Schema.isPattern(/^[wW][sS][sS]?:\/\/[^/?#\\@\x00-\x20\x7f]+(?:[/?][^#\\\x00-\x20\x7f]*)?$/).annotations,
    expected: "a wss:// or ws:// relay URL without a fragment",
  }),
)
export type RelayUrl = typeof RelayUrl.Type