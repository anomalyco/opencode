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
export function issueSession(config: Info, now = Date.now()) {
  const password = passwordOf(config)
  if (password === undefined) return
  const expires = String(Math.floor(now / 1000) + SESSION_TTL_SECONDS)
  return `${expires}.${sign(password, expires)}`
}

export function verifySession(token: string, config: Info, now = Date.now()) {
  const password = passwordOf(config)
  if (password === undefined) return false
  return verify(token, now, (expires) => sign(password, expires))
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
  return verify(ticket, now, (expires) => sign(password, `${expires}\n${path}`, FILE_TICKET_KEY))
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

function sign(password: string, payload: string, label = SESSION_KEY) {
  const key = createHmac("sha256", password).update(label).digest()
  return createHmac("sha256", key).update(payload).digest("base64url")
}
