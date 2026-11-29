import { describe, expect, test } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { Context, Effect, Exit, Layer, Scope } from "effect"
import { native } from "#native"
import { Environment } from "@opencode/core/environment/index"
import { FileSystemSearch } from "@opencode/core/filesystem/search"
import { Location } from "@opencode/core/location"
import { AbsolutePath, RelativePath } from "@opencode/core/schema"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { location } from "./fixture/location"
import { tmpdir } from "./fixture/tmpdir"
import { VcsPatch } from "@opencode/core/vcs/patch"

describe("Rust native optimization layer", () => {
  test("native shared library loads and reports ABI version 1", () => {
    expect(native.available()).toBe(true)
    expect(native.abiVersion()).toBe(1)
    const mem = native.processMemoryInfo()
    expect(mem.rss_bytes).toBeGreaterThan(0)
  })

  test("compact FileIndex indexes and fuzzy-searches files and directories with tiny Rust arena", async () => {
    await using dir = await tmpdir("oc-native-index-")
    await fs.mkdir(path.join(dir.path, "src/components"), { recursive: true })
    await fs.mkdir(path.join(dir.path, "rust/target/debug"), { recursive: true })
    await fs.writeFile(path.join(dir.path, ".gitignore"), "target/\n")
    await fs.writeFile(path.join(dir.path, "src/index.ts"), "export const x = 1\n")
    await fs.writeFile(path.join(dir.path, "src/components/Button.tsx"), "export function Button() {}\n")
    await fs.writeFile(path.join(dir.path, "rust/target/debug/ignored.rs"), "ignored\n")
    expect(Bun.spawnSync(["git", "init", "-q"], { cwd: dir.path }).exitCode).toBe(0)

    const idx = native.createFileIndex()
    try {
      const count = idx.refresh({ cwd: dir.path, hidden: true, limit: 1000 })
      expect(count).toBeGreaterThanOrEqual(4)
      const stats = idx.stats()
      expect(stats.file_count).toBeGreaterThanOrEqual(2)
      expect(stats.dir_count).toBeGreaterThanOrEqual(2)
      expect(stats.arena_bytes).toBeGreaterThan(0)

      const hits = idx.search("Button", "file", 10)
      expect(hits.map((h) => h.path)).toContain("src/components/Button.tsx")
      expect(hits.every((h) => !h.path.includes("target/"))).toBe(true)

      const dirHits = idx.search("comp", "directory", 10)
      expect(dirHits.map((h) => h.path)).toContain("src/components/")
    } finally {
      idx.destroy()
    }
  })

  test("FileSystemSearch.nativeRustLayer honors .gitignore and cleans up on scope close", async () => {
    await using dir = await tmpdir("oc-native-fssearch-")
    await fs.mkdir(path.join(dir.path, "src"), { recursive: true })
    await fs.mkdir(path.join(dir.path, "ignored_dir"), { recursive: true })
    await fs.writeFile(path.join(dir.path, ".gitignore"), "ignored_dir/\n")
    await fs.writeFile(path.join(dir.path, "src/alpha-beta.ts"), "export const a = 1\n")
    await fs.writeFile(path.join(dir.path, "ignored_dir/secret.ts"), "secret\n")
    expect(Bun.spawnSync(["git", "init", "-q"], { cwd: dir.path }).exitCode).toBe(0)

    const ref = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
    const locationLayer = Layer.succeed(
      Location.Service,
      Location.Service.of(
        location(ref, { vcs: { type: "git", store: AbsolutePath.make(path.join(dir.path, ".git")) } }),
      ),
    )
    const layer = FileSystemSearch.nativeRustLayer.pipe(
      Layer.provide(
        Layer.mergeAll(locationLayer, AppNodeBuilder.build(Environment.node, [Location.node.replace(locationLayer)])),
      ),
    )

    const scope = await Effect.runPromise(Scope.make())
    const ctx = await Effect.runPromise(Layer.buildWithScope(layer, scope))
    const search = Context.get(ctx, FileSystemSearch.Service)
    const found = await Effect.runPromise(search.find({ query: "alpha", type: "file" }))
    expect(found.map((e) => e.path)).toContain(RelativePath.make("src/alpha-beta.ts"))
    expect(found.every((e) => !e.path.startsWith("ignored_dir/"))).toBe(true)
    await Effect.runPromise(Scope.close(scope, Exit.void))
  })

  test("VcsPatch.countPatch matches JS baseline on multi-KB unified diffs", () => {
    const hunk = Array.from({ length: 200 }, (_, i) => `+added line ${i}\n-removed line ${i}\n context ${i}\n`).join("")
    const patch = `--- a/file.ts\n+++ b/file.ts\n@@ -1,200 +1,200 @@\n${hunk}`
    expect(patch.length).toBeGreaterThan(4096)
    expect(VcsPatch.countPatch(patch)).toEqual({ additions: 200, deletions: 200 })
  })
})
