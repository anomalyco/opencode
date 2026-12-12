import { expect, test } from "bun:test"
import path from "node:path"
import { KNOBS } from "./navigation-playground.lab"
import { TABS_KNOBS } from "./navigation-tabs-playground.lab"

const root = path.join(import.meta.dir, "../..")

const files = new Bun.Glob("**/*.{ts,tsx,css}")

const paths = Array.from(files.scanSync(root))

// A knob's source names files by their base name, then the classes and names that hold its shipped value.
test("every knob in both playgrounds points at code that still holds its shipped value", async () => {
  const missing = await Promise.all(
    [...KNOBS, ...TABS_KNOBS].map(async (knob) => {
      const names = knob.source.match(/[\w-]+\.(?:tsx|css)\b/g) ?? []

      const texts = await Promise.all(
        names
          .flatMap((name) => paths.filter((file) => path.basename(file) === name))
          .map((file) => Bun.file(path.join(root, file)).text()),
      )

      const tokens = [...knob.source.matchAll(/`([^`]+)`/g)].map((match) => match[1])

      return tokens.flatMap((token) => (texts.some((text) => text.includes(token)) ? [] : [`${knob.id}: ${token}`]))
    }),
  )

  expect(missing.flat()).toEqual([])
})
