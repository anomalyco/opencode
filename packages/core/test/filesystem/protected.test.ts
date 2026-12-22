import os from "os"
import path from "path"
import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { Protected } from "@opencode/core/filesystem/protected"
import { testEffect } from "../lib/effect"

const it = testEffect(Layer.empty)

const home = path.resolve(os.homedir())

describe("Protected", () => {
  for (const input of [
    { name: "home itself", directory: home, holds: true },
    { name: "an ancestor of home", directory: path.dirname(home), holds: true },
    { name: "the filesystem root", directory: path.parse(home).root, holds: true },
    { name: "a repository nested below home", directory: path.join(home, "work", "repo"), holds: false },
    { name: "a directory beside home", directory: path.join(path.dirname(home), "someone-else"), holds: false },
  ]) {
    it.effect(`holds home: ${input.name}`, () =>
      Effect.sync(() => expect(Protected.containsHome(input.directory)).toBe(input.holds)),
    )
  }

  it.effect("keeps the exact-home check narrower than containment", () =>
    Effect.sync(() => {
      expect(Protected.isHome(home)).toBe(true)
      expect(Protected.isHome(path.dirname(home))).toBe(false)
    }),
  )
})
