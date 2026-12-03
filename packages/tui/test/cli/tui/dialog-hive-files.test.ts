import { expect, test } from "bun:test"
import os from "node:os"
import path from "node:path"
import { hivePathFromInput } from "../../../src/component/dialog-hive-files"

test("a typed path is trimmed and unquoted", () => {
  expect(hivePathFromInput("  /tmp/crew.json  ")).toBe("/tmp/crew.json")
  expect(hivePathFromInput("'/tmp/crew.json'")).toBe("/tmp/crew.json")
  expect(hivePathFromInput('"C:\\Users\\me\\crew.json"')).toBe("C:\\Users\\me\\crew.json")
  // Unbalanced quotes are part of the path, not a wrapper.
  expect(hivePathFromInput('"/tmp/crew.json')).toBe('"/tmp/crew.json')
})

test("a leading ~ expands to the home directory with either separator", () => {
  expect(hivePathFromInput("~")).toBe(os.homedir())
  expect(hivePathFromInput("~/crew.json")).toBe(path.join(os.homedir(), "crew.json"))
  expect(hivePathFromInput("~\\docs\\crew.json")).toBe(path.join(os.homedir(), "docs/crew.json"))
  expect(hivePathFromInput('"~/my crew.json"')).toBe(path.join(os.homedir(), "my crew.json"))
  // Only a leading ~ followed by a separator or the end is the home directory.
  expect(hivePathFromInput("~other/crew.json")).toBe("~other/crew.json")
})
