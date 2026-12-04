import { expect, test } from "bun:test"
import { ServerAuth } from "@opencode/server/auth"
import { Option, Redacted } from "effect"

test("accepts only the fixed opencode username", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make("secret") }, config)).toBe(true)
  expect(ServerAuth.authorized({ username: "custom", password: Redacted.make("secret") }, config)).toBe(false)
})

test("session tokens expire, resist tampering, and are revoked by changing the password", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const token = ServerAuth.issueSession(config, now)
  if (!token) throw new Error("Expected a session token")
  expect(ServerAuth.verifySession(token, config, now)).toBe(true)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(token) }, config)).toBe(true)
  expect(ServerAuth.verifySession(token, config, now + ServerAuth.SESSION_TTL_SECONDS * 1000)).toBe(false)
  expect(ServerAuth.verifySession(`${token}x`, config, now)).toBe(false)
  const parts = token.split(".")
  expect(ServerAuth.verifySession(`${Number(parts[0]) + 1}.${parts[1]}`, config, now)).toBe(false)
  expect(ServerAuth.verifySession(token, { ...config, password: Option.some("rotated") }, now)).toBe(false)
  expect(ServerAuth.issueSession({ ...config, password: Option.none() })).toBeUndefined()
})

const config = { password: Option.some("secret"), username: "opencode" }
const now = 1_700_000_000_000

const targets = [
  { route: "fs.read", path: "clip.mp4", directory: "/work" },
  { route: "blob.content", id: "blob_0123456789abABCDEFGHIJKLMN" },
  { route: "media.get", hash: "a".repeat(64) },
] as const

test("media tickets bind one route and its exact arguments, and expire after an hour", () => {
  for (const target of targets) {
    const issued = ServerAuth.issueMediaTicket(target, config, now)
    if (!issued) throw new Error("Expected a media ticket")
    expect(issued.expiresAt).toBe((Math.floor(now / 1000) + ServerAuth.MEDIA_TICKET_TTL_SECONDS) * 1000)
    expect(ServerAuth.verifyMediaTicket(issued.ticket, target, config, now)).toBe(true)
    expect(ServerAuth.verifyMediaTicket(issued.ticket, target, config, now + 60_000)).toBe(true)
    expect(
      ServerAuth.verifyMediaTicket(issued.ticket, target, config, now + ServerAuth.MEDIA_TICKET_TTL_SECONDS * 1000),
    ).toBe(false)
    expect(ServerAuth.verifyMediaTicket(issued.ticket, altered(target), config, now)).toBe(false)
  }
})

test("media tickets resist tampering and are revoked by changing the password", () => {
  const target = targets[0]
  const issued = ServerAuth.issueMediaTicket(target, { ...config, password: Option.some("secret") }, now)
  if (!issued) throw new Error("Expected a media ticket")
  const [expires, signature] = issued.ticket.split(".")

  expect(ServerAuth.verifyMediaTicket(`${expires}.${signature}x`, target, config, now)).toBe(false)
  expect(ServerAuth.verifyMediaTicket(`${expires}.x${signature}`, target, config, now)).toBe(false)
  expect(ServerAuth.verifyMediaTicket(`${Number(expires) + 1}.${signature}`, target, config, now)).toBe(false)
  expect(ServerAuth.verifyMediaTicket(`${expires}`, target, config, now)).toBe(false)
  expect(ServerAuth.verifyMediaTicket(`draft.${signature}`, target, config, now)).toBe(false)
  expect(ServerAuth.verifyMediaTicket(`${expires}.${signature}.extra`, target, config, now)).toBe(false)
  expect(
    ServerAuth.verifyMediaTicket(issued.ticket, target, { ...config, password: Option.some("rotated") }, now),
  ).toBe(false)
  // A session token is signed under another key, so it never verifies as a media ticket.
  expect(ServerAuth.verifyMediaTicket(ServerAuth.issueSession(config, now)!, target, config, now)).toBe(false)
})

test("media tickets are disabled with the password", () => {
  const disabled = { password: Option.none<string>(), username: "opencode" }
  for (const target of targets) {
    expect(ServerAuth.issueMediaTicket(target, disabled, now)).toBeUndefined()
    expect(ServerAuth.verifyMediaTicket("0.signature", target, disabled, now)).toBe(false)
  }
  expect(
    ServerAuth.issueMediaTicket(targets[0], { password: Option.some(""), username: "opencode" }, now),
  ).toBeUndefined()
})

function altered(target: (typeof targets)[number]) {
  switch (target.route) {
    case "fs.read":
      return { ...target, path: "secret.txt" }
    case "blob.content":
      return { ...target, id: "blob_0123456789abABCDEFGHIJKLMO" }
    case "media.get":
      return { ...target, hash: "b".repeat(64) }
  }
}
