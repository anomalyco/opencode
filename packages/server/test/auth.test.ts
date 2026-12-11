import { expect, test } from "bun:test"
import { ServerAuth } from "@opencode/server/auth"
import { Option, Redacted } from "effect"

test("accepts only the fixed opencode username", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make("secret") }, config)).toBe(true)
  expect(ServerAuth.authorized({ username: "custom", password: Redacted.make("secret") }, config)).toBe(false)
})

test("session tokens do not expire, resist tampering, and are revoked by changing the password", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const token = ServerAuth.issueSession(config, now)
  if (!token) throw new Error("Expected a session token")
  expect(ServerAuth.verifySession(token, config)).toBe(true)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(token) }, config)).toBe(true)
  const past = ServerAuth.issueSession(config, now - (ServerAuth.SESSION_COOKIE_SECONDS + 60) * 1000)
  if (!past) throw new Error("Expected a past session token")
  expect(Number(past.split(".")[0]) * 1000).toBeLessThan(now)
  expect(ServerAuth.verifySession(past, config)).toBe(true)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(past) }, config)).toBe(true)
  expect(ServerAuth.verifySession(past, { ...config, password: Option.some("rotated") })).toBe(false)
  expect(ServerAuth.verifySession(`${token}x`, config)).toBe(false)
  const parts = token.split(".")
  expect(Number(parts[0])).toBe(Math.floor(now / 1000) + ServerAuth.SESSION_COOKIE_SECONDS)
  expect(ServerAuth.verifySession(`${Number(parts[0]) + 1}.${parts[1]}`, config)).toBe(false)
  expect(ServerAuth.verifySession(token, { ...config, password: Option.some("rotated") })).toBe(false)
  expect(ServerAuth.issueSession({ ...config, password: Option.none() })).toBeUndefined()
})

test("file tickets are scoped to one path, expire, resist tampering, and never pass as sessions", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const path = "gpu:~/clip.mp4"
  const issued = ServerAuth.issueFileTicket(config, path, now)
  if (!issued) throw new Error("Expected a file ticket")
  const { ticket } = issued
  expect(issued.expires).toBe((Math.floor(now / 1000) + ServerAuth.FILE_TICKET_TTL_SECONDS) * 1000)
  expect(ServerAuth.verifyFileTicket(ticket, path, config, now)).toBe(true)
  expect(ServerAuth.verifyFileTicket(ticket, "gpu:~/other.mp4", config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(ticket, path, config, issued.expires)).toBe(false)
  expect(ServerAuth.verifyFileTicket(`${ticket}x`, path, config, now)).toBe(false)
  const parts = ticket.split(".")
  expect(ServerAuth.verifyFileTicket(`${Number(parts[0]) + 1}.${parts[1]}`, path, config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(ticket, path, { ...config, password: Option.some("rotated") }, now)).toBe(false)
  expect(ServerAuth.verifySession(ticket, config)).toBe(false)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(ticket) }, config)).toBe(false)
  const session = ServerAuth.issueSession(config, now)
  if (!session) throw new Error("Expected a session token")
  expect(ServerAuth.verifyFileTicket(session, path, config, now)).toBe(false)
  expect(ServerAuth.issueFileTicket({ ...config, password: Option.none() }, path)).toBeUndefined()
})

test("session asset tickets are scoped to one session and asset, expire, resist tampering, and never pass as files or sessions", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const scope = { sessionID: "ses_abc", assetID: "ast_123", representationKey: "thumb:512" }
  const issued = ServerAuth.issueSessionAssetTicket(config, scope, now)
  if (!issued) throw new Error("Expected a session asset ticket")
  const { ticket } = issued
  expect(issued.expires).toBe((Math.floor(now / 1000) + ServerAuth.SESSION_ASSET_TICKET_TTL_SECONDS) * 1000)
  const parts = ticket.split(".")
  expect(parts).toHaveLength(3)
  expect(Number(parts[0])).toBe(Math.floor(now / 1000) + ServerAuth.SESSION_ASSET_TICKET_TTL_SECONDS)
  expect(parts[1]).toMatch(/^[0-9a-f]{16}$/)

  // Middleware mode omits representationKey and accepts a ticket for the right session and asset.
  const middlewareScope = { sessionID: scope.sessionID, assetID: scope.assetID }
  expect(ServerAuth.verifySessionAssetTicket(ticket, middlewareScope, config, now)).toBe(true)
  expect(ServerAuth.verifySessionAssetTicket(ticket, scope, config, now)).toBe(true)
  expect(ServerAuth.verifySessionAssetTicket(ticket, { ...scope, sessionID: "ses_other" }, config, now)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(ticket, { ...middlewareScope, sessionID: "ses_other" }, config, now)).toBe(
    false,
  )
  expect(ServerAuth.verifySessionAssetTicket(ticket, { ...scope, assetID: "ast_other" }, config, now)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(ticket, { ...middlewareScope, assetID: "ast_other" }, config, now)).toBe(
    false,
  )
  const otherSession = ServerAuth.issueSessionAssetTicket(config, { ...scope, sessionID: "ses_other" }, now)
  if (!otherSession) throw new Error("Expected a session asset ticket")
  expect(ServerAuth.verifySessionAssetTicket(otherSession.ticket, scope, config, now)).toBe(false)
  const otherAsset = ServerAuth.issueSessionAssetTicket(config, { ...scope, assetID: "ast_other" }, now)
  if (!otherAsset) throw new Error("Expected a session asset ticket")
  expect(ServerAuth.verifySessionAssetTicket(otherAsset.ticket, scope, config, now)).toBe(false)

  // Handler mode rejects a representation mismatch, and a tampered repHash fails even without one.
  expect(ServerAuth.verifySessionAssetTicket(ticket, { ...scope, representationKey: "thumb:256" }, config, now)).toBe(
    false,
  )
  expect(
    ServerAuth.verifySessionAssetTicket(ticket, { ...middlewareScope, representationKey: "thumb:256" }, config, now),
  ).toBe(false)
  const tamperedRep = `${parts[0]}.${parts[1] === "0".repeat(16) ? "1".repeat(16) : "0".repeat(16)}.${parts[2]}`
  expect(ServerAuth.verifySessionAssetTicket(tamperedRep, scope, config, now)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(tamperedRep, middlewareScope, config, now)).toBe(false)

  expect(ServerAuth.verifySessionAssetTicket(ticket, scope, config, issued.expires - 1)).toBe(true)
  expect(ServerAuth.verifySessionAssetTicket(ticket, scope, config, issued.expires)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(`${ticket}x`, scope, config, now)).toBe(false)
  expect(
    ServerAuth.verifySessionAssetTicket(`${Number(parts[0]) + 1}.${parts[1]}.${parts[2]}`, scope, config, now),
  ).toBe(false)
  expect(
    ServerAuth.verifySessionAssetTicket(ticket, scope, { ...config, password: Option.some("rotated") }, now),
  ).toBe(false)
  expect(ServerAuth.verifySession(ticket, config)).toBe(false)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(ticket) }, config)).toBe(false)
  const file = ServerAuth.issueFileTicket(config, "gpu:~/a.png", now)
  if (!file) throw new Error("Expected a file ticket")
  expect(ServerAuth.verifySessionAssetTicket(file.ticket, scope, config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(ticket, scope.sessionID, config, now)).toBe(false)
  const session = ServerAuth.issueSession(config, now)
  if (!session) throw new Error("Expected a session token")
  expect(ServerAuth.verifySessionAssetTicket(session, scope, config, now)).toBe(false)
})

test("session asset tickets need a password and reject non-canonical expiry strings", () => {
  const scope = { sessionID: "ses_abc", assetID: "ast_123", representationKey: "thumb:512" }
  const none = { password: Option.none<string>(), username: "opencode" }
  expect(ServerAuth.issueSessionAssetTicket(none, scope)).toBeUndefined()
  expect(ServerAuth.verifySessionAssetTicket("1.abc", scope, none)).toBe(false)
  const empty = { password: Option.some(""), username: "opencode" }
  expect(ServerAuth.issueSessionAssetTicket(empty, scope)).toBeUndefined()
  expect(ServerAuth.verifySessionAssetTicket("1.abc", scope, empty)).toBe(false)

  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const issued = ServerAuth.issueSessionAssetTicket(config, scope, now)
  if (!issued) throw new Error("Expected a session asset ticket")
  const parts = issued.ticket.split(".")
  const expires = parts[0]!
  const rep = parts[1]!
  const mac = parts[2]!
  expect(ServerAuth.verifySessionAssetTicket(` ${expires}.${rep}.${mac}`, scope, config, now)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(`+${expires}.${rep}.${mac}`, scope, config, now)).toBe(false)
  expect(
    ServerAuth.verifySessionAssetTicket(`0x${Number(expires).toString(16)}.${rep}.${mac}`, scope, config, now),
  ).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(`${expires}.${rep}.${mac}.extra`, scope, config, now)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(`${expires}.abc.${mac}`, scope, config, now)).toBe(false)
})

test("empty passwords disable auth consistently and non-canonical expiry strings are rejected", () => {
  const empty = { password: Option.some(""), username: "opencode" }
  expect(ServerAuth.required(empty)).toBe(false)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make("") }, empty)).toBe(false)
  expect(ServerAuth.issueSession(empty)).toBeUndefined()
  expect(ServerAuth.verifySession("1.abc", empty)).toBe(false)
  expect(ServerAuth.issueFileTicket(empty, "gpu:~/a.png")).toBeUndefined()
  expect(ServerAuth.verifyFileTicket("1.abc", "gpu:~/a.png", empty)).toBe(false)

  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const session = ServerAuth.issueSession(config, now)
  const file = ServerAuth.issueFileTicket(config, "gpu:~/a.png", now)
  if (!session || !file) throw new Error("Expected tokens")
  const [sessionExp, sessionMac] = session.split(".")
  const [fileExp, fileMac] = file.ticket.split(".")
  expect(ServerAuth.verifySession(` ${sessionExp}.${sessionMac}`, config)).toBe(false)
  expect(ServerAuth.verifySession(`+${sessionExp}.${sessionMac}`, config)).toBe(false)
  expect(ServerAuth.verifySession(`0x${Number(sessionExp).toString(16)}.${sessionMac}`, config)).toBe(false)
  expect(ServerAuth.verifyFileTicket(` ${fileExp}.${fileMac}`, "gpu:~/a.png", config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(`+${fileExp}.${fileMac}`, "gpu:~/a.png", config, now)).toBe(false)
})
