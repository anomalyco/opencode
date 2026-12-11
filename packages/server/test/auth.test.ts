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

test("session asset tickets are scoped to one session, expire, resist tampering, and never pass as files or sessions", () => {
  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const sessionID = "ses_abc"
  const issued = ServerAuth.issueSessionAssetTicket(config, sessionID, now)
  if (!issued) throw new Error("Expected a session asset ticket")
  const { ticket } = issued
  expect(issued.expires).toBe((Math.floor(now / 1000) + ServerAuth.SESSION_ASSET_TICKET_TTL_SECONDS) * 1000)
  expect(ServerAuth.verifySessionAssetTicket(ticket, sessionID, config, now)).toBe(true)
  expect(ServerAuth.verifySessionAssetTicket(ticket, "ses_other", config, now)).toBe(false)
  const other = ServerAuth.issueSessionAssetTicket(config, "ses_other", now)
  if (!other) throw new Error("Expected a session asset ticket")
  expect(ServerAuth.verifySessionAssetTicket(other.ticket, sessionID, config, now)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(ticket, sessionID, config, issued.expires - 1)).toBe(true)
  expect(ServerAuth.verifySessionAssetTicket(ticket, sessionID, config, issued.expires)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(`${ticket}x`, sessionID, config, now)).toBe(false)
  const parts = ticket.split(".")
  expect(ServerAuth.verifySessionAssetTicket(`${Number(parts[0]) + 1}.${parts[1]}`, sessionID, config, now)).toBe(false)
  expect(
    ServerAuth.verifySessionAssetTicket(ticket, sessionID, { ...config, password: Option.some("rotated") }, now),
  ).toBe(false)
  expect(ServerAuth.verifySession(ticket, config)).toBe(false)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(ticket) }, config)).toBe(false)
  const file = ServerAuth.issueFileTicket(config, "gpu:~/a.png", now)
  if (!file) throw new Error("Expected a file ticket")
  expect(ServerAuth.verifySessionAssetTicket(file.ticket, sessionID, config, now)).toBe(false)
  expect(ServerAuth.verifyFileTicket(ticket, sessionID, config, now)).toBe(false)
  const session = ServerAuth.issueSession(config, now)
  if (!session) throw new Error("Expected a session token")
  expect(ServerAuth.verifySessionAssetTicket(session, sessionID, config, now)).toBe(false)
})

test("session asset tickets need a password and reject non-canonical expiry strings", () => {
  const sessionID = "ses_abc"
  const none = { password: Option.none<string>(), username: "opencode" }
  expect(ServerAuth.issueSessionAssetTicket(none, sessionID)).toBeUndefined()
  expect(ServerAuth.verifySessionAssetTicket("1.abc", sessionID, none)).toBe(false)
  const empty = { password: Option.some(""), username: "opencode" }
  expect(ServerAuth.issueSessionAssetTicket(empty, sessionID)).toBeUndefined()
  expect(ServerAuth.verifySessionAssetTicket("1.abc", sessionID, empty)).toBe(false)

  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const issued = ServerAuth.issueSessionAssetTicket(config, sessionID, now)
  if (!issued) throw new Error("Expected a session asset ticket")
  const [expires, mac] = issued.ticket.split(".")
  expect(ServerAuth.verifySessionAssetTicket(` ${expires}.${mac}`, sessionID, config, now)).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(`+${expires}.${mac}`, sessionID, config, now)).toBe(false)
  expect(
    ServerAuth.verifySessionAssetTicket(`0x${Number(expires).toString(16)}.${mac}`, sessionID, config, now),
  ).toBe(false)
  expect(ServerAuth.verifySessionAssetTicket(`${expires}.${mac}.extra`, sessionID, config, now)).toBe(false)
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
