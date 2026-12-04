import { expect, test } from "bun:test"
import { interpret } from "../src/session-bootstrap"

test("a clean launchctl exit means the login session is alive", () => {
  expect(interpret(null)).toBe(true)
})

test("a non-zero exit status means the Mach bootstrap is dead", () => {
  // This is what `launchctl managername` reports after a logout: launchd is gone.
  expect(interpret({ code: 1 })).toBe(false)
  expect(interpret({ code: 113 })).toBe(false)
})

test("spawn failures and timeouts stay healthy so a probe glitch never restarts a server", () => {
  expect(interpret({ code: "ENOENT" })).toBe(true)
  expect(interpret({ code: "ETIMEDOUT" })).toBe(true)
  expect(interpret({ code: null, signal: "SIGTERM" })).toBe(true)
})
