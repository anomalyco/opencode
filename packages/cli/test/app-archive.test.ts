import { describe, expect, test } from "bun:test"
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { brotliDecompressSync } from "node:zlib"
import { buildAppArchive } from "../script/app-assets"
import { AppArchive } from "../src/app-archive"

describe("app archive", () => {
  test("reads back every asset's bytes by key", () => {
    const entries = [
      ["index.html", new TextEncoder().encode("<html></html>")],
      ["_assets/empty.js", new Uint8Array()],
      ["_assets/engine.wasm", Uint8Array.from({ length: 70_000 }, (_, index) => index % 251)],
    ] as const

    const assets = AppArchive.decode(AppArchive.encode(entries))

    expect(Object.keys(assets)).toEqual(entries.map((entry) => entry[0]))
    entries.forEach(([key, body]) => expect(assets[key]).toEqual(body))
  })

  test("reads an archive that starts partway into its buffer", () => {
    const archive = AppArchive.encode([["sw.js", new Uint8Array([1, 2, 3])]])
    const shared = new Uint8Array(archive.length + 7)
    shared.set(archive, 7)

    expect(AppArchive.decode(shared.subarray(7))["sw.js"]).toEqual(new Uint8Array([1, 2, 3]))
  })

  test("reads an empty archive as no assets", () => {
    expect(AppArchive.decode(AppArchive.encode([]))).toEqual({})
  })

  test("buildAppArchive requires Rune Web bundle unless skipBuild is set, and skips .br/.map sidecars", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "opencode-rune-web-"))
    const previous = process.env.OPENCODE_WEB_DIR
    try {
      process.env.OPENCODE_WEB_DIR = path.join(dir, "missing")
      expect(AppArchive.decode(await buildAppArchive("beta", "0.0.0-test", { skipBuild: true }))).toEqual({})
      await expect(buildAppArchive("beta", "0.0.0-test")).rejects.toThrow("Rune Web bundle not found")

      process.env.OPENCODE_WEB_DIR = dir
      await writeFile(path.join(dir, "index.html"), "<html>rune</html>")
      await expect(buildAppArchive("beta", "0.0.0-test")).rejects.toThrow("incomplete")

      await mkdir(path.join(dir, "fonts"), { recursive: true })
      await writeFile(path.join(dir, "boot.js"), "console.log('boot')")
      await writeFile(path.join(dir, "app_bg.wasm"), new Uint8Array([0, 97, 115, 109]))
      await writeFile(path.join(dir, "app_bg.wasm.br"), new Uint8Array([1, 2, 3]))
      await writeFile(path.join(dir, "app.js"), "console.log('rune')")
      await writeFile(path.join(dir, "app.js.map"), "{}")
      await writeFile(path.join(dir, "fonts", "InterVariable.woff2"), new Uint8Array([7, 8, 9]))

      const archive = AppArchive.decode(await buildAppArchive("beta", "0.0.0-test"))
      expect(Object.keys(archive)).toEqual([
        "app.js",
        "app_bg.wasm",
        "boot.js",
        "fonts/InterVariable.woff2",
        "index.html",
      ])
      expect(brotliDecompressSync(archive["index.html"]!).toString()).toBe("<html>rune</html>")
      expect(new Uint8Array(brotliDecompressSync(archive["app_bg.wasm"]!))).toEqual(new Uint8Array([0, 97, 115, 109]))
    } finally {
      if (previous === undefined) delete process.env.OPENCODE_WEB_DIR
      else process.env.OPENCODE_WEB_DIR = previous
      await rm(dir, { recursive: true, force: true })
    }
  })
})
