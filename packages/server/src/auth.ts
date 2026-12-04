export * as ServerAuth from "./auth"

import { Context, Layer, Option, Redacted } from "effect"
import { createHmac, timingSafeEqual } from "node:crypto"

export type DecodedCredentials = {
  readonly username: string
  readonly password: Redacted.Redacted
}

export type Info = {
  readonly password: Option.Option<string>
  readonly username: string
}

export const SESSION_TTL_SECONDS = 30 * 24 * 60 * 60

export const MEDIA_TICKET_TTL_SECONDS = 60 * 60

/**
 * What a media ticket authorizes: one route, and exactly the arguments that route reads. Two requests to the same file
 * or blob present the same target, so a media element can reuse one ticket across Range seeks and HEAD probes, while a
 * ticket for one file or directory never authorizes another.
 */
export type MediaTicketTarget =
  | { readonly route: "fs.read"; readonly path: string; readonly directory: string }
  | { readonly route: "blob.content"; readonly id: string }
  | { readonly route: "media.get"; readonly hash: string }

export type MediaTicket = {
  readonly ticket: string
  readonly expiresAt: number
}

export class Config extends Context.Service<Config, Info>()("@opencode/ServerAuthConfig") {
  static configLayer(input: Pick<Info, "password">) {
    return Layer.succeed(this, this.of({ ...input, username: "opencode" }))
  }

  static get layer() {
    return this.configLayer({ password: Option.none() })
  }
}

export function required(config: Info) {
  return Option.isSome(config.password) && config.password.value !== ""
}

// Session tokens issued by pairing links are accepted anywhere the password is.
export function authorized(credentials: DecodedCredentials, config: Info) {
  if (Option.isNone(config.password) || credentials.username !== config.username) return false
  const password = Redacted.value(credentials.password)
  return password === config.password.value || verifySession(password, config)
}

// Sessions are signed with a key derived from the server password, so rotating the password revokes every session.
export function issueSession(config: Info, now = Date.now()) {
  if (Option.isNone(config.password)) return
  const expires = String(Math.floor(now / 1000) + SESSION_TTL_SECONDS)
  return `${expires}.${sign(config.password.value, expires)}`
}

export function verifySession(token: string, config: Info, now = Date.now()) {
  if (Option.isNone(config.password)) return false
  const parts = token.split(".")
  if (parts.length !== 2) return false
  const expires = Number(parts[0])
  if (!Number.isSafeInteger(expires) || expires * 1000 <= now) return false
  const expected = Buffer.from(sign(config.password.value, parts[0]))
  const actual = Buffer.from(parts[1])
  return actual.length === expected.length && timingSafeEqual(actual, expected)
}

export function issueMediaTicket(target: MediaTicketTarget, config: Info, now = Date.now()): MediaTicket | undefined {
  if (Option.isNone(config.password) || config.password.value === "") return
  const expires = Math.floor(now / 1000) + MEDIA_TICKET_TTL_SECONDS
  return {
    ticket: `${expires}.${signMediaTicket(config.password.value, canonicalMediaTicketPayload(expires, target))}`,
    expiresAt: expires * 1000,
  }
}

export function verifyMediaTicket(token: string, target: MediaTicketTarget, config: Info, now = Date.now()) {
  if (Option.isNone(config.password) || config.password.value === "") return false
  const parts = token.split(".")
  if (parts.length !== 2) return false
  const expires = Number(parts[0])
  if (!Number.isSafeInteger(expires) || parts[0] !== String(expires) || expires * 1000 <= now) return false
  const expected = Buffer.from(signMediaTicket(config.password.value, canonicalMediaTicketPayload(expires, target)))
  const actual = Buffer.from(parts[1])
  return actual.length === expected.length && timingSafeEqual(actual, expected)
}

// An explicit ordered tuple, so the signed bytes never depend on object key order or on a JSON serializer's choices.
function canonicalMediaTicketPayload(expires: number, target: MediaTicketTarget) {
  switch (target.route) {
    case "fs.read":
      return JSON.stringify([expires, target.route, target.path, target.directory])
    case "blob.content":
      return JSON.stringify([expires, target.route, target.id])
    case "media.get":
      return JSON.stringify([expires, target.route, target.hash])
  }
}

// A key of its own, so a session token can never verify as a media ticket or the reverse.
function signMediaTicket(password: string, payload: string) {
  const key = createHmac("sha256", password).update("opencode-media-ticket-v1").digest()
  return createHmac("sha256", key).update(payload).digest("base64url")
}

// Browsers share cookies across ports on the same host, so the name carries the port to keep local servers apart.
export function sessionCookieName(host: string | undefined) {
  const port = URL.parse(`http://${host ?? ""}`)?.port
  return port ? `opencode_session_${port}` : "opencode_session"
}

function sign(password: string, payload: string) {
  const key = createHmac("sha256", password).update("opencode-session-v1").digest()
  return createHmac("sha256", key).update(payload).digest("base64url")
}
