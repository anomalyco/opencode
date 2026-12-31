export * as ServerAuth from "./auth"

import { Context, Layer, Option, Redacted } from "effect"
import { createHash, createHmac, timingSafeEqual } from "node:crypto"

export type DecodedCredentials = {
  readonly username: string
  readonly password: Redacted.Redacted
}

export type Info = {
  readonly password: Option.Option<string>
  readonly username: string
}

export type Principal =
  | { readonly kind: "password" }
  | { readonly kind: "client_token"; readonly deviceId: string; readonly tokenHash: string }
  | { readonly kind: "legacy_session"; readonly tokenHash: string }
  | { readonly kind: "p2p_client"; readonly deviceId: string; readonly key: string }
  | { readonly kind: "worker"; readonly machineId: string; readonly key: string }

export const PASSWORD_PRINCIPAL_ID = "password"

export function principalId(principal: Principal): string {
  switch (principal.kind) {
    case "password":
      return PASSWORD_PRINCIPAL_ID
    case "client_token":
    case "p2p_client":
      return principal.deviceId
    case "legacy_session":
      return principal.tokenHash
    case "worker":
      return principal.machineId
  }
}

export function isPairedPrincipal(principal: Principal): boolean {
  return principal.kind !== "password"
}

export function hashToken(token: string): string {
  return createHash("sha256").update(token).digest("hex")
}

// RFC 6265bis caps browser cookie Max-Age at 400 days.
export const SESSION_COOKIE_SECONDS = 400 * 24 * 60 * 60
export const FILE_TICKET_TTL_SECONDS = 60 * 60

export class Config extends Context.Service<Config, Info>()("@opencode/ServerAuthConfig") {
  static configLayer(input: Pick<Info, "password">) {
    return Layer.succeed(this, this.of({ ...input, username: "opencode" }))
  }

  static get layer() {
    return this.configLayer({ password: Option.none() })
  }
}

function passwordOf(config: Info) {
  if (Option.isNone(config.password) || config.password.value === "") return undefined
  return config.password.value
}

function equalSecret(actual: string, expected: string) {
  return timingSafeEqual(createHash("sha256").update(actual).digest(), createHash("sha256").update(expected).digest())
}

export function required(config: Info) {
  return passwordOf(config) !== undefined
}

export function verifyPassword(secret: string, config: Info) {
  const expected = passwordOf(config)
  return expected !== undefined && equalSecret(secret, expected)
}

// Session tokens issued by pairing links are accepted anywhere the password is.
export function authorized(credentials: DecodedCredentials, config: Info) {
  const expected = passwordOf(config)
  if (expected === undefined || credentials.username !== config.username) return false
  const password = Redacted.value(credentials.password)
  return equalSecret(password, expected) || verifySession(password, config)
}

// Sessions are signed with a key derived from the server password, so rotating the password revokes every session.
// Keep the `<seconds>.<mac>` format with a future timestamp so already-paired tokens remain valid and newly minted
// tokens stay accepted if the server rolls back to an older version that still checks expiry.
export function issueSession(config: Info, now = Date.now()) {
  const password = passwordOf(config)
  if (password === undefined) return
  const stamp = String(Math.floor(now / 1000) + SESSION_COOKIE_SECONDS)
  return `${stamp}.${sign(password, stamp)}`
}

export function verifySession(token: string, config: Info) {
  const password = passwordOf(config)
  if (password === undefined) return false
  return verifySignature(token, (timestamp) => sign(password, timestamp)) !== undefined
}

// File tickets stand in for credentials on media URLs, which cannot carry a header. Each is signed with its own key
// over its expiry and the exact machine path, so it reads that one file, can't pass as a session or the reverse, and
// is revoked with the password like a session. `expires` is in milliseconds, as the API reports times.
export function issueFileTicket(config: Info, path: string, now = Date.now()) {
  const password = passwordOf(config)
  if (password === undefined) return
  const expires = String(Math.floor(now / 1000) + FILE_TICKET_TTL_SECONDS)
  return {
    ticket: `${expires}.${sign(password, `${expires}\n${path}`, FILE_TICKET_KEY)}`,
    expires: Number(expires) * 1000,
  }
}

export function verifyFileTicket(ticket: string, path: string, config: Info, now = Date.now()) {
  const password = passwordOf(config)
  if (password === undefined) return false
  const expires = verifySignature(ticket, (timestamp) => sign(password, `${timestamp}\n${path}`, FILE_TICKET_KEY))
  return expires !== undefined && expires * 1000 > now
}

// Principal-bound file tickets extend file tickets with the issuing principal ID (`<expires>.<b64url(principalId)>.<mac>`),
// signed under a distinct domain key so removing a device or flipping policy invalidates its media URLs immediately.
export function issuePrincipalFileTicket(config: Info, path: string, id: string, now = Date.now()) {
  const password = passwordOf(config)
  if (password === undefined || id === "") return
  const expires = String(Math.floor(now / 1000) + FILE_TICKET_TTL_SECONDS)
  const encodedPrincipal = Buffer.from(id, "utf8").toString("base64url")
  const mac = sign(password, `${expires}\n${encodedPrincipal}\n${path}`, PRINCIPAL_FILE_TICKET_KEY)
  return {
    ticket: `${expires}.${encodedPrincipal}.${mac}`,
    expires: Number(expires) * 1000,
  }
}

export function decodePrincipalFileTicket(
  ticket: string,
  path: string,
  config: Info,
  now = Date.now(),
): { readonly principalId: string; readonly expires: number } | undefined {
  const password = passwordOf(config)
  if (password === undefined) return undefined
  const parts = ticket.split(".")
  if (parts.length !== 3 || !/^\d+$/.test(parts[0]) || !/^[A-Za-z0-9_-]+$/.test(parts[1])) return undefined
  const timestamp = Number(parts[0])
  if (!Number.isSafeInteger(timestamp)) return undefined
  const expected = Buffer.from(sign(password, `${parts[0]}\n${parts[1]}\n${path}`, PRINCIPAL_FILE_TICKET_KEY))
  const actual = Buffer.from(parts[2])
  if (actual.length !== expected.length || !timingSafeEqual(actual, expected)) return undefined
  const expires = timestamp * 1000
  if (expires <= now) return undefined
  const decoded = Buffer.from(parts[1], "base64url").toString("utf8")
  if (decoded === "" || Buffer.from(decoded, "utf8").toString("base64url") !== parts[1]) return undefined
  return { principalId: decoded, expires }
}

export function verifyPrincipalFileTicket(
  ticket: string,
  path: string,
  config: Info,
  isRevoked: (principalId: string) => boolean,
  now = Date.now(),
): boolean {
  const decoded = decodePrincipalFileTicket(ticket, path, config, now)
  return decoded !== undefined && !isRevoked(decoded.principalId)
}

/** Redacts `/auth/connect/<anything>` path segments to `/auth/connect/<redacted>` for request logging and tracing. */
export function redactPairingUrl(url: string): string {
  const queryOrHash = url.search(/[?#]/)
  const pathPart = queryOrHash === -1 ? url : url.slice(0, queryOrHash)
  const suffix = queryOrHash === -1 ? "" : url.slice(queryOrHash)
  return pathPart.replace(/(\/auth\/connect\/).+$/i, "$1<redacted>") + suffix
}

function verifySignature(token: string, mac: (timestamp: string) => string) {
  const parts = token.split(".")
  if (parts.length !== 2 || !/^\d+$/.test(parts[0])) return undefined
  const timestamp = Number(parts[0])
  if (!Number.isSafeInteger(timestamp)) return undefined
  const expected = Buffer.from(mac(parts[0]))
  const actual = Buffer.from(parts[1])
  if (actual.length !== expected.length || !timingSafeEqual(actual, expected)) return undefined
  return timestamp
}

const SESSION_KEY = "opencode-session-v1"
const FILE_TICKET_KEY = "opencode-machine-file-v1"
const PRINCIPAL_FILE_TICKET_KEY = "opencode-machine-file-v2"

function sign(password: string, payload: string, label = SESSION_KEY) {
  const key = createHmac("sha256", password).update(label).digest()
  return createHmac("sha256", key).update(payload).digest("base64url")
}
