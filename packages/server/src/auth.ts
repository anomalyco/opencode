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

// RFC 6265bis caps browser cookie Max-Age at 400 days.
export const SESSION_COOKIE_SECONDS = 400 * 24 * 60 * 60
export const FILE_TICKET_TTL_SECONDS = 60 * 60
export const SESSION_ASSET_TICKET_TTL_SECONDS = 60 * 60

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

// Session asset tickets stand in for credentials on session asset content and thumbnail URLs. Each is signed with its
// own key over its expiry, session ID, asset ID and representation, so it reads that one representation and cannot
// pass as a file ticket, a session, or the reverse. `expires` is in milliseconds, as the API reports times.
export interface SessionAssetTicketScope {
  readonly sessionID: string
  readonly assetID: string
  readonly representationKey: string
}

function representationHash(key: string) {
  return createHash("sha256").update(key).digest("hex").slice(0, 16)
}

export function issueSessionAssetTicket(config: Info, scope: SessionAssetTicketScope, now = Date.now()) {
  const password = passwordOf(config)
  if (password === undefined) return
  const expires = String(Math.floor(now / 1000) + SESSION_ASSET_TICKET_TTL_SECONDS)
  const rep = representationHash(scope.representationKey)
  const mac = sign(
    password,
    `${expires}\nsession.asset\n${scope.sessionID}\n${scope.assetID}\n${rep}`,
    SESSION_ASSET_TICKET_KEY,
  )
  return { ticket: `${expires}.${rep}.${mac}`, expires: Number(expires) * 1000 }
}

export function verifySessionAssetTicket(
  ticket: string,
  scope: { readonly sessionID: string; readonly assetID: string; readonly representationKey?: string },
  config: Info,
  now = Date.now(),
) {
  const password = passwordOf(config)
  if (password === undefined) return false
  const parts = ticket.split(".")
  if (parts.length !== 3 || !/^\d+$/.test(parts[0]!) || !/^[0-9a-f]{16}$/.test(parts[1]!)) return false
  const timestamp = Number(parts[0]!)
  if (!Number.isSafeInteger(timestamp) || timestamp * 1000 <= now) return false
  const rep = parts[1]!
  if (scope.representationKey !== undefined) {
    const expectedRep = Buffer.from(representationHash(scope.representationKey))
    const actualRep = Buffer.from(rep)
    if (actualRep.length !== expectedRep.length || !timingSafeEqual(actualRep, expectedRep)) return false
  }
  const expected = Buffer.from(
    sign(password, `${parts[0]!}\nsession.asset\n${scope.sessionID}\n${scope.assetID}\n${rep}`, SESSION_ASSET_TICKET_KEY),
  )
  const actual = Buffer.from(parts[2]!)
  return actual.length === expected.length && timingSafeEqual(actual, expected)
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
const SESSION_ASSET_TICKET_KEY = "opencode-session-asset-v1"

function sign(password: string, payload: string, label = SESSION_KEY) {
  const key = createHmac("sha256", password).update(label).digest()
  return createHmac("sha256", key).update(payload).digest("base64url")
}
