import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import { rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import * as path from "node:path"
import { exampleFiles, examplesDir, renderReadme, unusedExports } from "../script/examples.js"

// Every file in examples/ runs against its cassette in test/fixtures/recordings/examples. A Promise example exports
// `main(fetch?, connector?)` and builds its client with `AI.make({ fetch })`; an Effect example exports `program`, which
// needs `AI.Service`. examples-runner.ts hands both the same recorded transport, so the two versions of an example share
// one cassette and must send the same requests. Without a cassette and outside CI, the first run records it live with
// the provider's key from the environment.

// Replay needs no keys, so stand-ins fill the ones that are unset or empty (CI sets some to ""); the recorder redacts
// credentials either way. They go to a process of its own, since Effect reads `process.env` once per process.
const KEYS = [
  "OPENAI_API_KEY",
  "ANTHROPIC_API_KEY",
  "GEMINI_API_KEY",
  "XAI_API_KEY",
  "ASSEMBLYAI_API_KEY",
  "DEEPGRAM_API_KEY",
]
const output = path.join(tmpdir(), `opencode-ai-examples-${crypto.randomUUID()}.json`)
let results: Record<string, { error: string | null; value?: unknown }> = {}

// The runner gives each replayed example 10 seconds, so a hang fails that example; recording live takes as long as the
// providers do.
beforeAll(
  async () => {
    const runner = Bun.spawn([process.execPath, path.join(import.meta.dir, "examples-runner.ts"), output], {
      cwd: path.resolve(import.meta.dir, ".."),
      env: {
        ...process.env,
        ...Object.fromEntries(KEYS.filter((key) => !process.env[key]).map((key) => [key, "fixture"])),
      },
      stdout: "ignore",
      stderr: "inherit",
    })
    if ((await runner.exited) !== 0) throw new Error("examples-runner.ts failed")
    results = await Bun.file(output).json()
  },
  process.env.CI ? 3 * 60_000 : 30 * 60_000,
)

afterAll(() => rm(output, { force: true }))

describe("examples", () => {
  for (const file of exampleFiles())
    test(file, () => {
      expect(results[file].error).toBeNull()
    })

  for (const file of ["media/speech.ts", "media/speech.effect.ts"])
    test(`${file} returns a whole file and streamed audio`, () => {
      const value = results[file].value as { mediaType: string; received: number }
      expect(value.mediaType).toBe("audio/mpeg")
      expect(value.received).toBeGreaterThan(0)
    })

  test("tutorial.ts runs its offline example", async () => {
    const tutorial = Bun.spawn([process.execPath, path.join(examplesDir, "tutorial.ts"), "fake"], {
      stdout: "pipe",
      stderr: "pipe",
    })
    expect(await tutorial.exited).toBe(0)
  })

  test("README example blocks match their regions", async () => {
    const readme = await Bun.file(path.resolve(import.meta.dir, "..", "README.md")).text()
    expect(renderReadme(readme)).toBe(readme)
  })

  test("tsconfig.types.json typechecks every example", async () => {
    const config = await Bun.file(path.resolve(import.meta.dir, "..", "tsconfig.types.json")).json()
    expect(config.include).toContain("examples/**/*.ts")
  })

  // Reported, not enforced yet: `bun script/examples.ts unused` prints the list, and `audit` refreshes the table in
  // examples/README.md.
  test("reports the public exports no example uses", () => {
    const unused = unusedExports()
    if (unused.length > 0) console.info(`${unused.length} public exports have no example`)
  })
})
