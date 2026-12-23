import { expect, test } from "bun:test"
import { older } from "../src/services/service-version"

test.each([
  ["2.2.7", "2.5.1", true],
  ["2.5.1", "2.2.7", false],
  ["2.5.1", "2.5.1", false],
  ["2.4.9", "2.4.10", true],
  ["2.9.0", "2.10.0", true],
  ["2.10.0", "2.9.0", false],
  ["2.5.1", "3.0.0", true],
  ["2.5.1-next.1", "2.5.1", false],
  ["2.5.1", "2.5.1-next.1", false],
  ["2.5.0", "2.5.1-next.1", true],
  ["2.5.1+build.1", "2.5.1+build.2", false],
])("only replaces an older release: %s -> %s", (running, current, expected) => {
  expect(older(running, current)).toBe(expected)
})

test.each(["local", "", "2.4", "invalid", "0.0.0", "0.0.0-dev-1413", "0.0.0-beta-19507"])(
  "does not order unknown or development versions: %s",
  (version) => {
    expect(older(version, "2.5.1")).toBe(false)
    expect(older("2.5.1", version)).toBe(false)
  },
)
