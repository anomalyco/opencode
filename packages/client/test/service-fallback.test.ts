import { afterEach, expect, test } from "bun:test"
import { homedir } from "node:os"
import { join } from "node:path"
import { fallback, netns } from "../src/service-probe"

const saved = process.env["XDG_STATE_HOME"]

// The registration file is scoped to this process's network namespace where
// one can be determined, so the expected name follows netns() instead of
// always being the unscoped service.json.
const expected = () => {
  const id = netns()
  return id === undefined ? "service.json" : `service-netns-${id}.json`
}

afterEach(() => {
  if (saved === undefined) delete process.env["XDG_STATE_HOME"]
  else process.env["XDG_STATE_HOME"] = saved
})

test("an unset XDG_STATE_HOME resolves under the home state directory", () => {
  delete process.env["XDG_STATE_HOME"]
  expect(fallback()).toBe(join(homedir(), ".local", "state", "opencode", expected()))
})

test("an empty XDG_STATE_HOME resolves like an unset one", () => {
  process.env["XDG_STATE_HOME"] = ""
  expect(fallback()).toBe(join(homedir(), ".local", "state", "opencode", expected()))
})

test("an absolute XDG_STATE_HOME is used as the state directory", () => {
  process.env["XDG_STATE_HOME"] = "/tmp/opencode-state"
  expect(fallback()).toBe(join("/tmp/opencode-state", "opencode", expected()))
})
