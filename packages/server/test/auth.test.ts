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
  const active = () => false
  const issued = ServerAuth.issuePrincipalFileTicket(config, path, ServerAuth.PASSWORD_PRINCIPAL_ID, now)
  if (!issued) throw new Error("Expected a file ticket")
  const { ticket } = issued
  expect(issued.expires).toBe((Math.floor(now / 1000) + ServerAuth.FILE_TICKET_TTL_SECONDS) * 1000)
  expect(ServerAuth.verifyPrincipalFileTicket(ticket, path, config, active, now)).toBe(true)
  expect(ServerAuth.verifyPrincipalFileTicket(ticket, "gpu:~/other.mp4", config, active, now)).toBe(false)
  expect(ServerAuth.verifyPrincipalFileTicket(ticket, path, config, active, issued.expires)).toBe(false)
  expect(ServerAuth.verifyPrincipalFileTicket(`${ticket}x`, path, config, active, now)).toBe(false)
  const parts = ticket.split(".")
  expect(ServerAuth.verifyPrincipalFileTicket(`${Number(parts[0]) + 1}.${parts[1]}.${parts[2]}`, path, config, active, now)).toBe(false)
  expect(ServerAuth.verifyPrincipalFileTicket(ticket, path, { ...config, password: Option.some("rotated") }, active, now)).toBe(false)
  expect(ServerAuth.verifySession(ticket, config)).toBe(false)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make(ticket) }, config)).toBe(false)
  const session = ServerAuth.issueSession(config, now)
  if (!session) throw new Error("Expected a session token")
  expect(ServerAuth.verifyPrincipalFileTicket(session, path, config, active, now)).toBe(false)
  expect(ServerAuth.issuePrincipalFileTicket({ ...config, password: Option.none() }, path, ServerAuth.PASSWORD_PRINCIPAL_ID)).toBeUndefined()
})

test("empty passwords disable auth consistently and non-canonical expiry strings are rejected", () => {
  const empty = { password: Option.some(""), username: "opencode" }
  const active = () => false
  expect(ServerAuth.required(empty)).toBe(false)
  expect(ServerAuth.authorized({ username: "opencode", password: Redacted.make("") }, empty)).toBe(false)
  expect(ServerAuth.issueSession(empty)).toBeUndefined()
  expect(ServerAuth.verifySession("1.abc", empty)).toBe(false)
  expect(ServerAuth.issuePrincipalFileTicket(empty, "gpu:~/a.png", ServerAuth.PASSWORD_PRINCIPAL_ID)).toBeUndefined()
  expect(ServerAuth.verifyPrincipalFileTicket("1.cGFzc3dvcmQ.abc", "gpu:~/a.png", empty, active)).toBe(false)

  const config = { password: Option.some("secret"), username: "opencode" }
  const now = Date.now()
  const session = ServerAuth.issueSession(config, now)
  const file = ServerAuth.issuePrincipalFileTicket(config, "gpu:~/a.png", ServerAuth.PASSWORD_PRINCIPAL_ID, now)
  if (!session || !file) throw new Error("Expected tokens")
  const [sessionExp, sessionMac] = session.split(".")
  const [fileExp, filePrincipal, fileMac] = file.ticket.split(".")
  expect(ServerAuth.verifySession(` ${sessionExp}.${sessionMac}`, config)).toBe(false)
  expect(ServerAuth.verifySession(`+${sessionExp}.${sessionMac}`, config)).toBe(false)
  expect(ServerAuth.verifySession(`0x${Number(sessionExp).toString(16)}.${sessionMac}`, config)).toBe(false)
  expect(ServerAuth.verifyPrincipalFileTicket(` ${fileExp}.${filePrincipal}.${fileMac}`, "gpu:~/a.png", config, active, now)).toBe(false)
  expect(ServerAuth.verifyPrincipalFileTicket(`+${fileExp}.${filePrincipal}.${fileMac}`, "gpu:~/a.png", config, active, now)).toBe(false)
})
