import { expect, test } from "bun:test"
import { isSessionRunning } from "./move-session"

const session = (time: { created: number; updated: number; busy?: number; idle?: number }) => ({ time })

test("a session is running between its last busy and idle marks", () => {
  expect(isSessionRunning(session({ created: 1, updated: 2, busy: 3 }))).toBe(true)
  expect(isSessionRunning(session({ created: 1, updated: 2, busy: 3, idle: 3 }))).toBe(false)
  expect(isSessionRunning(session({ created: 1, updated: 2, busy: 3, idle: 4 }))).toBe(false)
  expect(isSessionRunning(session({ created: 1, updated: 2 }))).toBe(false)
})
