import { expect, test } from "bun:test"
import { resolve } from "../../src/config"
import { parseReducedMotion, reducedMotion } from "../../src/util/reduced-motion"

const mask = (bytes: string) =>
  `\r\nHKEY_CURRENT_USER\\Control Panel\\Desktop\r\n    UserPreferencesMask    REG_BINARY    ${bytes}\r\n\r\n`

test("reads each system's reduced-motion setting", () => {
  expect(parseReducedMotion("1\n", "darwin")).toBe(true)
  expect(parseReducedMotion("0\n", "darwin")).toBe(false)
  expect(parseReducedMotion("false\n", "linux")).toBe(true)
  expect(parseReducedMotion("true\n", "linux")).toBe(false)
  expect(parseReducedMotion(mask("9012038010000000"), "win32")).toBe(true)
  expect(parseReducedMotion(mask("9E1E078012000000"), "win32")).toBe(false)
})

test("a system that does not answer has no preference", () => {
  for (const platform of ["darwin", "linux", "win32"] as const) expect(parseReducedMotion("", platform)).toBe(false)
})

test("OPENCODE_REDUCE_MOTION overrides the system", async () => {
  expect(await reducedMotion({ OPENCODE_REDUCE_MOTION: "1" })).toBe(true)
  expect(await reducedMotion({ OPENCODE_REDUCE_MOTION: "true" })).toBe(true)
  expect(await reducedMotion({ OPENCODE_REDUCE_MOTION: "0" })).toBe(false)
  expect(await reducedMotion({ OPENCODE_REDUCE_MOTION: "False" })).toBe(false)
})

test("a configured value wins over the preference", () => {
  const motion = (animations: boolean | undefined, reducedMotion?: boolean) =>
    resolve({ animations }, { terminalSuspend: true, environment: {}, reducedMotion }).motion
  expect(motion(undefined)).toBe(true)
  expect(motion(undefined, true)).toBe(false)
  expect(motion(true, true)).toBe(true)
  expect(motion(false, false)).toBe(false)
})
