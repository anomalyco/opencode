import { expect, test } from "bun:test"
import { logo } from "../../src/logo"
import { epilogue } from "../../src/util/presentation"

const rows = (text: string | undefined) =>
  Bun.stripANSI(text ?? "")
    .split("\n")
    .filter((line) => line.trim() && !/[▀▄█\u2800-\u28ff]/.test(line))

test("prints nothing without a session or update", () => {
  expect(epilogue({})).toBeUndefined()
})

test("prints the braille wordmark before the summary", () => {
  const text = epilogue({ session: { title: "A session", sessionID: "ses_123" } })!
  const lines = Bun.stripANSI(text).split("\n")

  expect(lines.slice(0, logo.art.length)).toEqual(logo.art.map((line) => `  ${line}`))
  expect(lines[logo.art.length]).toBe("")
  for (const line of logo.art) expect(text).toContain(`  \x1b[90m${line}\x1b[0m`)
})

test("formats session continuation summary", () => {
  expect(rows(epilogue({ session: { title: "A session", sessionID: "ses_123" } }))).toEqual([
    "  Session   A session",
    "  Continue  opencode -s ses_123",
  ])
})

test("tells the user to start OpenCode again after an update", () => {
  expect(rows(epilogue({ updatedVersion: "2.0.0" }))).toEqual(["  Run opencode to use 2.0.0"])
})

test("keeps the session continuation after an update", () => {
  expect(rows(epilogue({ session: { title: "A session", sessionID: "ses_123" }, updatedVersion: "2.0.0" }))).toEqual([
    "  Run opencode to use 2.0.0",
    "  Session   A session",
    "  Continue  opencode -s ses_123",
  ])
})
