import { NodeServices } from "@effect/platform-node"
import { expect } from "bun:test"
import { Effect, FileSystem, Logger } from "effect"
import { copyFileSync, linkSync, realpathSync, renameSync, rmSync, statSync } from "node:fs"
import path from "node:path"
import { RetainedImage } from "../src/services/retained-image"
import { testEffect } from "../../core/test/lib/effect"

const it = testEffect(NodeServices.layer)
// Hard links to a running image are a Windows concern, and /tmp is often another filesystem elsewhere.
const windows = process.platform === "win32" ? it.live : it.live.skip

windows("retain hard-links the running image for the scope and sweeps only links of exited processes", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const directory = yield* fs.makeTempDirectoryScoped({ prefix: "opencode-retained-" })
    // pid 999999999 does not exist; pid 4 is System, alive but not openable (EPERM).
    const kept = [
      "opencode-service-4-aa.exe",
      `opencode-service-${process.pid}-bb.exe`,
      `opencode-client-${process.pid}-dd.exe`,
      "unrelated.exe",
    ]
    yield* Effect.forEach([...kept, "opencode-upgrade-999999999-cc.exe", "opencode-client-999999999-ee.exe"], (name) =>
      fs.writeFileString(path.join(directory, name), name),
    )
    const image = statSync(realpathSync(process.execPath))
    yield* Effect.scoped(
      Effect.gen(function* () {
        const link = yield* RetainedImage.retain(directory, "upgrade")
        if (!link) return yield* Effect.die("Expected a link")
        expect(path.basename(link)).toMatch(new RegExp(`^opencode-upgrade-${process.pid}-[0-9a-f]{8}\\.exe$`))
        expect(statSync(link).ino).toBe(image.ino)
        expect(statSync(link).nlink).toBe(image.nlink + 1)
        expect((yield* fs.readDirectory(directory)).sort()).toEqual([...kept, path.basename(link)].sort())
      }),
    )
    // The running test process does not lock the image's other links, so the release removes it.
    expect((yield* fs.readDirectory(directory)).sort()).toEqual(kept.sort())
  }),
)

windows("retain accepts client role and releases its link on scope close", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const directory = yield* fs.makeTempDirectoryScoped({ prefix: "opencode-retained-client-" })
    const image = statSync(realpathSync(process.execPath))
    yield* Effect.scoped(
      Effect.gen(function* () {
        const link = yield* RetainedImage.retain(directory, "client")
        if (!link) return yield* Effect.die("Expected a link")
        expect(path.basename(link)).toMatch(new RegExp(`^opencode-client-${process.pid}-[0-9a-f]{8}\\.exe$`))
        expect(statSync(link).ino).toBe(image.ino)
        expect(statSync(link).nlink).toBe(image.nlink + 1)
      }),
    )
    expect(yield* fs.readDirectory(directory)).toEqual([])
  }),
)

windows("a running installed binary's package directory can be renamed and deleted while retained", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const root = yield* fs.makeTempDirectoryScoped({ prefix: "opencode-retained-unlink-" })
    const scopeDir = path.join(root, "node_modules", "@opencode")
    const pkg = path.join(scopeDir, "cli")
    const bin = path.join(pkg, "bin")
    const cache = path.join(root, "cache")
    yield* fs.makeDirectory(bin, { recursive: true })
    yield* fs.makeDirectory(cache, { recursive: true })
    const exe = path.join(bin, "opencode.exe")
    copyFileSync(realpathSync(process.execPath), exe)
    const child = Bun.spawn([exe, "-e", "console.log('READY'); setInterval(() => {}, 1000)"], {
      stdout: "pipe",
      stderr: "ignore",
    })
    try {
      const reader = child.stdout.getReader()
      const ready = yield* Effect.promise(() => reader.read())
      reader.releaseLock()
      expect(new TextDecoder().decode(ready.value).trim()).toBe("READY")
      const link = path.join(cache, `opencode-client-${child.pid}-deadbeef.exe`)
      linkSync(exe, link)
      const deleted = path.join(scopeDir, ".cli.DELETE")
      renameSync(pkg, deleted)
      rmSync(deleted, { recursive: true, force: true })
      expect(yield* fs.exists(deleted)).toBe(false)
    } finally {
      child.kill("SIGKILL")
      yield* Effect.promise(() => child.exited)
    }
  }),
)

windows("retain tolerates a directory it cannot link into", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const root = yield* fs.makeTempDirectoryScoped({ prefix: "opencode-retained-" })
    const file = path.join(root, "not-a-directory")
    yield* fs.writeFileString(file, "")
    expect(yield* Effect.scoped(RetainedImage.retain(file, "service"))).toBeUndefined()
  }),
)

it.live("retain sweeps exited client links and keeps live ones", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const directory = yield* fs.makeTempDirectoryScoped({ prefix: "opencode-retained-" })
    const kept = [`opencode-client-${process.pid}-aa.exe`, "unrelated.exe"]
    yield* Effect.forEach([...kept, "opencode-client-999999999-bb.exe"], (name) =>
      fs.writeFileString(path.join(directory, name), name),
    )
    yield* Effect.scoped(RetainedImage.retain(directory, "upgrade")).pipe(Effect.provide(Logger.layer([])))
    expect((yield* fs.readDirectory(directory)).sort()).toEqual(kept.sort())
  }),
)

it.live("relocate moves only retained links out of a directory", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const root = yield* fs.makeTempDirectoryScoped({ prefix: "opencode-retained-" })
    const cache = path.join(root, "cache")
    const tmp = path.join(root, "tmp")
    yield* fs.makeDirectory(cache)
    yield* fs.writeFileString(path.join(cache, "opencode-upgrade-1-ab.exe"), "link")
    yield* fs.writeFileString(path.join(cache, "opencode-client-2-cd.exe"), "link")
    yield* fs.writeFileString(path.join(cache, "models.json"), "{}")
    yield* RetainedImage.relocate(cache, tmp)
    expect(yield* fs.readDirectory(cache)).toEqual(["models.json"])
    expect((yield* fs.readDirectory(tmp)).sort()).toEqual(["opencode-client-2-cd.exe", "opencode-upgrade-1-ab.exe"])
  }),
)

it.live("installed accepts package-manager and curl binaries only", () =>
  Effect.gen(function* () {
    const home =
      process.platform === "win32" ? path.join("C:", "Users", "someone") : path.join(path.sep, "Users", "someone")
    const cases = [
      [path.join(home, ".bun", "install", "global", "node_modules", "@opencode", "cli", "bin", "opencode.exe"), true],
      [path.join(home, ".opencode", "bin", "opencode.exe"), true],
      [path.join(home, ".opencode", "bin", "opencode-server.exe"), true],
      [path.join(home, ".opencode", "bin", "opencode-other.exe"), false],
      [
        path.join(
          home,
          "AppData",
          "Local",
          "Microsoft",
          "WinGet",
          "Packages",
          "Anomaly.OpenCode_Microsoft.Winget.Source_8wekyb3d8bbwe",
          "opencode.exe",
        ),
        true,
      ],
      [path.join(home, "AppData", "Local", "Programs", "OpenCode", "resources", "opencode-cli.exe"), false],
      [path.join(home, "node_modules", "bun", "bin", "bun.exe"), false],
    ] as const
    const original = process.execPath
    const results = (() => {
      try {
        return cases.map(([executable]) => {
          process.execPath = executable
          return RetainedImage.installed(home)
        })
      } finally {
        process.execPath = original
      }
    })()
    expect(results).toEqual(cases.map(([, expected]) => expected))
  }),
)
