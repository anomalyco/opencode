import { NodeServices } from "@effect/platform-node"
import { expect } from "bun:test"
import { Effect, FileSystem, Logger, PlatformError } from "effect"
import { realpathSync, statSync } from "node:fs"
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
    expect(yield* RetainedImage.relocate(cache, tmp)).toBeUndefined()
    expect(yield* fs.readDirectory(cache)).toEqual(["models.json"])
    expect((yield* fs.readDirectory(tmp)).sort()).toEqual(["opencode-client-2-cd.exe", "opencode-upgrade-1-ab.exe"])
  }),
)

const exdev = (method: string, target: string) =>
  PlatformError.systemError({
    _tag: "Unknown",
    module: "FileSystem",
    method,
    pathOrDescriptor: target,
    cause: Object.assign(new Error("cross-device link not permitted"), { code: "EXDEV" }),
  })

const denied = (method: string, target: string) =>
  PlatformError.systemError({
    _tag: "PermissionDenied",
    module: "FileSystem",
    method,
    pathOrDescriptor: target,
  })

it.live("sameVolumeDirectory derives a same-volume fallback for known installs", () =>
  Effect.sync(() => {
    const cases: ReadonlyArray<readonly [string, string | undefined]> = [
      ["D:\\npm-global\\node_modules\\@opencode\\cli\\bin\\opencode.exe", "D:\\npm-global\\.opencode\\retained-images"],
      [
        "D:\\pnpm\\global\\5\\node_modules\\.pnpm\\@opencode+cli@2.3.4\\node_modules\\@opencode\\cli\\bin\\opencode.exe",
        "D:\\pnpm\\global\\5\\.opencode\\retained-images",
      ],
      ["D:\\node_modules\\@opencode\\cli\\bin\\opencode.exe", "D:\\.opencode\\retained-images"],
      [
        "\\\\server\\share\\npm\\node_modules\\@opencode\\cli\\bin\\opencode.exe",
        "\\\\server\\share\\npm\\.opencode\\retained-images",
      ],
      ["\\\\?\\D:\\npm\\node_modules\\@opencode\\cli\\bin\\opencode.exe", "\\\\?\\D:\\npm\\.opencode\\retained-images"],
      ["D:\\Users\\me\\.opencode\\bin\\opencode.exe", "D:\\Users\\me\\.opencode\\retained-images"],
      ["D:\\Users\\me\\.opencode\\bin\\opencode-server.exe", "D:\\Users\\me\\.opencode\\retained-images"],
      [
        "D:\\Users\\me\\AppData\\Local\\Microsoft\\WinGet\\Packages\\Anomaly.OpenCode_Microsoft.Winget.Source_8wekyb3d8bbwe\\opencode.exe",
        "D:\\Users\\me\\AppData\\Local\\opencode\\retained-images",
      ],
      [
        "D:\\Tools\\WinGet\\Packages\\Anomaly.OpenCode_Microsoft.Winget.Source_8wekyb3d8bbwe\\opencode.exe",
        "D:\\Tools\\opencode\\retained-images",
      ],
      ["D:\\npm\\node_modules\\bun\\bin\\bun.exe", undefined],
      ["D:\\Users\\me\\.opencode\\bin\\node.exe", undefined],
      ["D:\\Programs\\OpenCode\\resources\\opencode-cli.exe", undefined],
    ]
    expect(cases.map(([executable]) => RetainedImage.sameVolumeDirectory(executable, path.win32))).toEqual(
      cases.map(([, expected]) => expected),
    )
  }),
)

const crossVolumeFixture = Effect.fnUntraced(function* (
  errors: (
    dir: string,
    dirs: { readonly cache: string; readonly tmp: string; readonly fallback: string },
  ) => PlatformError.PlatformError | undefined,
) {
  const fs = yield* FileSystem.FileSystem
  const root = yield* fs.makeTempDirectoryScoped({ prefix: "opencode-retained-" })
  const prefix = path.join(root, "prefix")
  const executable = path.join(prefix, "node_modules", "@opencode", "cli", "bin", "opencode.exe")
  yield* fs.makeDirectory(path.dirname(executable), { recursive: true })
  yield* fs.writeFileString(executable, "binary")
  const dirs = {
    cache: path.join(root, "cache"),
    tmp: path.join(root, "tmp"),
    fallback: path.join(yield* fs.realPath(prefix), ".opencode", "retained-images"),
  }
  const mockFs: FileSystem.FileSystem = {
    ...fs,
    realPath: (input) => (input === process.execPath ? fs.realPath(executable) : fs.realPath(input)),
    link: (from, to) => {
      const failure = errors(path.dirname(to), dirs)
      return failure ? Effect.fail(failure) : fs.link(from, to)
    },
  }
  return { fs, executable, dirs, mockFs }
})

it.live("retain falls back to sameVolumeDirectory on EXDEV, sweeps dead links, and releases on scope exit", () =>
  Effect.gen(function* () {
    const { fs, executable, dirs, mockFs } = yield* crossVolumeFixture((dir, layout) =>
      dir === layout.cache || dir === layout.tmp ? exdev("link", dir) : undefined,
    )
    const kept = [`opencode-service-${process.pid}-aa.exe`, "unrelated.exe"]
    yield* fs.makeDirectory(dirs.fallback, { recursive: true })
    yield* Effect.forEach([...kept, "opencode-upgrade-999999999-bb.exe"], (name) =>
      fs.writeFileString(path.join(dirs.fallback, name), name),
    )
    const image = statSync(executable)
    yield* Effect.scoped(
      Effect.gen(function* () {
        const link = yield* RetainedImage.retain(dirs.cache, "upgrade", [dirs.cache, dirs.tmp, dirs.tmp])
        if (!link) return yield* Effect.die(new Error("Expected a fallback link"))
        expect(path.dirname(link)).toBe(dirs.fallback)
        expect(statSync(link).ino).toBe(image.ino)
        expect((yield* fs.readDirectory(dirs.fallback)).sort()).toEqual([...kept, path.basename(link)].sort())
      }),
    ).pipe(Effect.provideService(FileSystem.FileSystem, mockFs), Effect.provide(Logger.layer([])))
    expect((yield* fs.readDirectory(dirs.fallback)).sort()).toEqual(kept.sort())
  }),
)

it.live("retain honors fallback precedence, tolerates unwritable fallbacks, and does not fall back on non-EXDEV", () =>
  Effect.gen(function* () {
    const run = (
      errors: (
        dir: string,
        dirs: { readonly cache: string; readonly tmp: string; readonly fallback: string },
      ) => PlatformError.PlatformError | undefined,
    ) =>
      Effect.gen(function* () {
        const { fs, dirs, mockFs } = yield* crossVolumeFixture(errors)
        const link = yield* Effect.scoped(RetainedImage.retain(dirs.cache, "upgrade", [dirs.tmp])).pipe(
          Effect.provideService(FileSystem.FileSystem, mockFs),
          Effect.provide(Logger.layer([])),
        )
        return { fs, link, dirs }
      })

    const tmpHit = yield* run((dir, dirs) => (dir === dirs.cache ? exdev("link", dir) : undefined))
    expect(tmpHit.link ? path.dirname(tmpHit.link) : undefined).toBe(tmpHit.dirs.tmp)
    expect(yield* tmpHit.fs.exists(tmpHit.dirs.fallback)).toBe(false)

    const installHit = yield* run((dir, dirs) =>
      dir === dirs.cache ? exdev("link", dir) : dir === dirs.tmp ? denied("link", dir) : undefined,
    )
    expect(installHit.link ? path.dirname(installHit.link) : undefined).toBe(installHit.dirs.fallback)

    const allDenied = yield* run((dir, dirs) => (dir === dirs.cache ? exdev("link", dir) : denied("link", dir)))
    expect(allDenied.link).toBeUndefined()

    const primaryDenied = yield* run((dir, dirs) => (dir === dirs.cache ? denied("link", dir) : undefined))
    expect(primaryDenied.link).toBeUndefined()
    expect(yield* primaryDenied.fs.exists(primaryDenied.dirs.tmp)).toBe(false)
    expect(yield* primaryDenied.fs.exists(primaryDenied.dirs.fallback)).toBe(false)
  }),
)

it.live("relocate falls back to a sibling directory on cross-volume rename", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const root = yield* fs.makeTempDirectoryScoped({ prefix: "opencode-retained-" })
    const cache = path.join(root, "cache")
    const tmp = path.join(root, "tmp")
    yield* fs.makeDirectory(cache)
    yield* fs.writeFileString(path.join(cache, "opencode-upgrade-1-ab.exe"), "link")
    yield* fs.writeFileString(path.join(cache, "opencode-client-2-cd.exe"), "link")
    yield* fs.writeFileString(path.join(cache, "models.json"), "{}")
    const mockFs: FileSystem.FileSystem = {
      ...fs,
      rename: (from, to) => (path.dirname(to) === tmp ? Effect.fail(exdev("rename", to)) : fs.rename(from, to)),
    }
    const fallback = yield* RetainedImage.relocate(cache, tmp).pipe(
      Effect.provideService(FileSystem.FileSystem, mockFs),
    )
    const expected = path.join(yield* fs.realPath(root), ".opencode-retained")
    expect(fallback).toBe(expected)
    expect(yield* fs.readDirectory(cache)).toEqual(["models.json"])
    expect((yield* fs.readDirectory(expected)).sort()).toEqual([
      "opencode-client-2-cd.exe",
      "opencode-upgrade-1-ab.exe",
    ])
    expect(yield* fs.readDirectory(tmp)).toEqual([])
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
