import { describe, expect, test } from "bun:test"
import os from "os"
import path from "path"
import { Protected } from "@opencode/core/filesystem/protected"

const home = os.homedir()

describe("Protected", () => {
  test("isHome matches only the home folder itself", () => {
    expect(Protected.isHome(home)).toBe(true)
    expect(Protected.isHome(path.join(home, "work"))).toBe(false)
    expect(Protected.isHome(path.dirname(home))).toBe(false)
  })

  test("containsHome covers home, its ancestors, and the filesystem root", () => {
    expect(Protected.containsHome(home)).toBe(true)
    expect(Protected.containsHome(path.dirname(home))).toBe(true)
    expect(Protected.containsHome(path.parse(home).root)).toBe(true)
  })

  test("containsHome rejects folders beside and below home", () => {
    expect(Protected.containsHome(path.join(home, "work"))).toBe(false)
    expect(Protected.containsHome(`${home}-sibling`)).toBe(false)
  })

  test("containsHome is not confused by path prefixes", () => {
    const nested = path.join(home, "work")
    expect(Protected.containsHome(nested)).toBe(false)
    expect(Protected.containsHome(`${nested}-other`)).toBe(false)
  })

  test("isHome stays narrower than containsHome", () => {
    expect(Protected.isHome(path.dirname(home))).toBe(false)
    expect(Protected.containsHome(path.dirname(home))).toBe(true)
  })

  test("names skips heavy home folders", () => {
    const names = Protected.names()
    expect(names.has("Downloads")).toBe(true)
    if (process.platform === "darwin") {
      expect(names.has("Library")).toBe(true)
      return
    }
    if (process.platform === "win32") {
      expect(names.has("AppData")).toBe(true)
      return
    }
    expect(names.has("node_modules")).toBe(true)
  })
})
