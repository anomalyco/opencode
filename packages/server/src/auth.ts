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

export const SESSION_TTL_SECONDS = 30 * 24 * 60 * 60
export const FILE_TICKET_TTL_SECONDS = 60 * 60

export class Config extends Context.Service<Config, Info>()("@opencode/ServerAuthConfig") {
  static configLayer(input: Pick<Info, "password">) {
    return Layer.succeed(this, this.of({ ...input, username: "opencode" }))
  }

  static get layer() {
    return this.configLayer({ password: Option.none() })
  }
}

type Derived = {
  readonly username: string
  readonly password: string
  readonly fingerprint: string
  readonly digest: Buffer
  readonly basicDigest: Buffer
  readonly sessionKey: Buffer
  readonly fileTicketKey: Buffer
}

const derivedCache = new WeakMap<Info, Derived>()

function passwordOf(config: Info) {
  if (Option.isNone(config.password) || config.password.value === "") return undefined
  return config.password.value
}

function derivedOf(config: Info) {
  const password = passwordOf(config)
  if (password === undefined) return undefined
  const cached = derivedCache.get(config)
  if (cached !== undefined && cached.password === password && cached.username === config.username) return cached
  const basic = `Basic ${Buffer.from(`${config.username}:${password}`).toString("base64")}`
  const next: Derived = {
    username: config.username,
    password,
    fingerprint: createHash("sha256").update(`${config.username.length}:${config.username}:${password}`).digest("hex"),
    digest: createHash("sha256").update(password).digest(),
    basicDigest: createHash("sha256").update(basic).digest(),
    sessionKey: createHmac("sha256", password).update(SESSION_KEY).digest(),
    fileTicketKey: createHmac("sha256", password).update(FILE_TICKET_KEY).digest(),
  }
  derivedCache.set(config, next)
  return next
}

export function required(config: Info) {
  return passwordOf(config) !== undefined
}

export function fingerprint(config: Info) {
  return derivedOf(config)?.fingerprint
}

// Fast constant-time check for standard `Basic <base64(user:pass)>` headers without regex or base64 decoding.
export function authorizedBasicHeader(header: string, config: Info) {
  const derived = derivedOf(config)
  if (derived === undefined) return false
  return timingSafeEqual(createHash("sha256").update(header).digest(), derived.basicDigest)
}

// Session tokens issued by pairing links are accepted anywhere the password is.
export function authorized(credentials: DecodedCredentials, config: Info) {
  const derived = derivedOf(config)
  if (derived === undefined || credentials.username !== config.username) return false
  const password = Redacted.value(credentials.password)
  return (
    timingSafeEqual(createHash("sha256").update(password).digest(), derived.digest) ||
    verify(password, Date.now(), (expires) => sign(derived.sessionKey, expires))
  )
}

// Sessions are signed with a key derived from the server password, so rotating the password revokes every session.
export function issueSession(config: Info, now = Date.now()) {
  const derived = derivedOf(config)
  if (derived === undefined) return
  const expires = String(Math.floor(now / 1000) + SESSION_TTL_SECONDS)
  return `${expires}.${sign(derived.sessionKey, expires)}`
}

export function verifySession(token: string, config: Info, now = Date.now()) {
  const derived = derivedOf(config)
  if (derived === undefined) return false
  return verify(token, now, (expires) => sign(derived.sessionKey, expires))
}

// File tickets stand in for credentials on media URLs, which cannot carry a header. Each is signed with its own key
// over its expiry and the exact machine path, so it reads that one file, can't pass as a session or the reverse, and
// is revoked with the password like a session. `expires` is in milliseconds, as the API reports times.
export function issueFileTicket(config: Info, path: string, now = Date.now()) {
  const derived = derivedOf(config)
  if (derived === undefined) return
  const expires = String(Math.floor(now / 1000) + FILE_TICKET_TTL_SECONDS)
  return {
    ticket: `${expires}.${sign(derived.fileTicketKey, `${expires}\n${path}`)}`,
    expires: Number(expires) * 1000,
  }
}

export function verifyFileTicket(ticket: string, path: string, config: Info, now = Date.now()) {
  const derived = derivedOf(config)
  if (derived === undefined) return false
  return verify(ticket, now, (expires) => sign(derived.fileTicketKey, `${expires}\n${path}`))
}

function verify(token: string, now: number, mac: (expires: string) => string) {
  const parts = token.split(".")
  if (parts.length !== 2 || !/^\d+$/.test(parts[0])) return false
  const expires = Number(parts[0])
  if (!Number.isSafeInteger(expires) || expires * 1000 <= now) return false
  const expected = Buffer.from(mac(parts[0]))
  const actual = Buffer.from(parts[1])
  return actual.length === expected.length && timingSafeEqual(actual, expected)
}

// Browsers share cookies across ports on the same host, so the name carries the port to keep local servers apart.
export function sessionCookieName(host: string | undefined) {
  const port = URL.parse(`http://${host ?? ""}`)?.port
  return port ? `opencode_session_${port}` : "opencode_session"
}

const SESSION_KEY = "opencode-session-v1"
const FILE_TICKET_KEY = "opencode-machine-file-v1"

function sign(key: Buffer, payload: string) {
  return createHmac("sha256", key).update(payload).digest("base64url")
}
