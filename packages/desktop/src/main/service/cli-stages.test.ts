import { describe, expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { NodeFileSystem, NodePath } from "@effect/platform-node"
import { Effect, Layer, type FileSystem, type Path } from "effect"

import { cleanStages, installCli } from "./cli-stages"
import { keptStages, stageName } from "./cli-version"

describe("cleanStages", () => {
  test.each([
    { name: "upgrade", staged: ["2.0.18", "2.0.19", "2.0.20"], current: "2.0.20" },
    { name: "downgrade", staged: ["2.0.18", "2.0.19", "2.0.20"], current: "2.0.18" },
    { name: "prerelease", staged: ["2.0.20", "2.1.0-beta.1", "local"], current: "2.1.0-beta.1" },
    { name: "adopted server", staged: ["2.0.18", "2.0.19", "2.0.20"], current: "2.0.20", keep: ["2.0.19"] },
  ])("keeps only the current and adopted staged CLIs after $name", async (input) => {
    const root = mkdtempSync(path.join(tmpdir(), "opencode-cli-stages-"))

    try {
      input.staged.forEach((version) => {
        mkdirSync(path.join(root, version))
        writeFileSync(path.join(root, version, "opencode-cli"), version)
      })
      writeFileSync(path.join(root, "unrelated"), "")

      await Effect.runPromise(
        cleanStages(path.join(root, input.current, "opencode-cli"), { keep: input.keep }).pipe(
          Effect.provide(Layer.mergeAll(NodeFileSystem.layer, NodePath.layer)),
        ),
      )

      expect(readdirSync(root).sort()).toEqual([input.current, ...(input.keep ?? []), "unrelated"].sort())
      expect(readdirSync(path.join(root, input.current))).toEqual(["opencode-cli"])
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  })
})

test("stages same-version Nix builds separately and preserves an adopted build during cleanup", async () => {
  const root = mkdtempSync(path.join(tmpdir(), "opencode-nix-stages-"))
  const layers = Layer.mergeAll(NodeFileSystem.layer, NodePath.layer)
  const run = <A, E>(effect: Effect.Effect<A, E, FileSystem.FileSystem | Path.Path>) =>
    Effect.runPromise(effect.pipe(Effect.provide(layers)))

  try {
    const bundled = path.join(root, "bundled-cli")
    const stages = path.join(root, "stages")
    const name = "opencode-cli"
    const version = "2.4.4"
    writeFileSync(bundled, "build A")
    const first = await run(installCli(bundled, stages, name, version, "a".repeat(64)))
    writeFileSync(bundled, "build B")
    const second = await run(installCli(bundled, stages, name, version, "b".repeat(64)))

    expect(readFileSync(second, "utf8")).toBe("build B")
    const unrelated = path.join(stages, stageName("2.4.3", process.arch, "a".repeat(64)))
    mkdirSync(unrelated)

    await run(cleanStages(second, { keep: keptStages(version, version) }))

    expect(readFileSync(first, "utf8")).toBe("build A")
    expect(readdirSync(stages).sort()).toEqual(
      [path.basename(path.dirname(first)), path.basename(path.dirname(second))].sort(),
    )
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
