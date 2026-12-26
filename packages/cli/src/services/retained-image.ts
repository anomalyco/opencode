export * as RetainedImage from "./retained-image"

import { Effect, FileSystem, type PlatformError } from "effect"
import { randomBytes } from "node:crypto"
import path from "node:path"

// Windows refuses to delete the last hard link of a running executable, and bun 1.4 spins
// forever when its package replacement meets one. Any other link to the image can be removed,
// so a process that must survive an installer keeps a second link to its own image while it
// runs. Windows reuses process IDs quickly, so names carry a random suffix and only links of
// processes that no longer exist are swept.
const pattern = /^opencode-(?:service|upgrade|client)-(\d+)-[0-9a-f]+\.exe$/

/** Hold a second link to the running image in `directory` (or a same-volume fallback) for the lifetime of the scope. */
export const retain = Effect.fnUntraced(function* (
  directory: string,
  role: "service" | "upgrade",
  fallbacks: ReadonlyArray<string> = [],
) {
  const fs = yield* FileSystem.FileSystem
  return yield* Effect.acquireRelease(
    Effect.gen(function* () {
      const executable = yield* fs.realPath(process.execPath).pipe(Effect.orElseSucceed(() => process.execPath))
      const filename = `opencode-${role}-${process.pid}-${randomBytes(4).toString("hex")}.exe`
      return yield* linkInto(executable, directory, filename).pipe(
        Effect.catchIf(isCrossDevice, (error) =>
          Effect.gen(function* () {
            const seen = new Set(yield* pathKeys(directory))
            const raw = [...fallbacks, sameVolumeDirectory(executable)].filter(
              (value): value is string => value !== undefined && value.length > 0,
            )
            const candidates = yield* Effect.filter(raw, (candidate) =>
              Effect.gen(function* () {
                const keys = yield* pathKeys(candidate)
                if (keys.some((key) => seen.has(key))) return false
                keys.forEach((key) => seen.add(key))
                return true
              }),
            )
            if (candidates.length === 0) return yield* Effect.fail(error)
            return yield* Effect.firstSuccessOf(
              candidates.map((candidate) => linkInto(executable, candidate, filename)),
            )
          }),
        ),
        Effect.tapError((cause) => Effect.logWarning("could not link the running binary", { cause })),
        Effect.orElseSucceed(() => undefined),
      )
    }),
    // The last link of a still-running image refuses deletion; a later sweep removes it.
    (target) => (target === undefined ? Effect.void : fs.remove(target).pipe(Effect.ignore)),
  )
})

/** Move retained links out of `directory` so it can be removed; renaming a running image is allowed. */
export const relocate = Effect.fnUntraced(function* (directory: string, destination: string) {
  const fs = yield* FileSystem.FileSystem
  const names = yield* fs.readDirectory(directory).pipe(Effect.orElseSucceed((): string[] => []))
  const links = names.filter((name) => pattern.test(name))
  if (links.length === 0) return undefined
  yield* fs.makeDirectory(destination, { recursive: true }).pipe(Effect.ignore)
  const moved = yield* Effect.forEach(links, (name) =>
    fs.rename(path.join(directory, name), path.join(destination, name)).pipe(
      Effect.as(undefined),
      Effect.catchIf(isCrossDevice, () =>
        Effect.gen(function* () {
          const realDirectory = yield* fs.realPath(directory).pipe(Effect.orElseSucceed(() => path.resolve(directory)))
          const parent = path.dirname(realDirectory)
          if (parent === realDirectory) return undefined
          const fallback = path.join(parent, ".opencode-retained")
          yield* fs.makeDirectory(fallback, { recursive: true }).pipe(Effect.ignore)
          return yield* fs.rename(path.join(realDirectory, name), path.join(fallback, name)).pipe(Effect.as(fallback))
        }),
      ),
      Effect.orElseSucceed(() => undefined),
    ),
  )
  return moved.find((value) => value !== undefined)
})

/** Derive a same-volume fallback directory beside a known installation layout when cache/tmp live on another volume. */
export function sameVolumeDirectory(executable: string, platform: path.PlatformPath = path): string | undefined {
  const runtime = platform.basename(executable, platform.extname(executable)).toLowerCase()
  if (runtime === "bun" || runtime === "node" || runtime === "nodejs") return undefined
  const bin = platform.dirname(executable)
  const ancestors: string[] = []
  let current = bin
  while (platform.dirname(current) !== current) {
    ancestors.push(current)
    current = platform.dirname(current)
  }
  const modules = ancestors.findLast((directory) => platform.basename(directory).toLowerCase() === "node_modules")
  if (modules) return platform.join(platform.dirname(modules), ".opencode", "retained-images")
  if (
    platform.basename(bin).toLowerCase() === "bin" &&
    platform.basename(platform.dirname(bin)).toLowerCase() === ".opencode"
  )
    return platform.join(platform.dirname(bin), "retained-images")
  const winget = ancestors.find(
    (directory) =>
      platform.basename(directory).toLowerCase() === "packages" &&
      platform.basename(platform.dirname(directory)).toLowerCase() === "winget",
  )
  if (!winget) return undefined
  const outer = platform.dirname(platform.dirname(winget))
  const base =
    platform.basename(outer).toLowerCase() === "microsoft" && platform.dirname(outer) !== outer
      ? platform.dirname(outer)
      : outer
  return platform.join(base, "opencode", "retained-images")
}

/**
 * Whether the running binary was installed by a package manager or the curl installer, the installs
 * whose upgrades replace it in place. The updater decides the same question from the install location.
 */
export function installed(home: string) {
  const runtime = path.basename(process.execPath, path.extname(process.execPath)).toLowerCase()
  if (runtime === "bun" || runtime === "node" || runtime === "nodejs") return false
  const executable = path.resolve(process.execPath)
  return (
    executable.split(path.sep).includes("node_modules") ||
    /[\\/]winget[\\/]packages[\\/]/i.test(executable) ||
    executable === path.resolve(home, ".opencode", "bin", "opencode.exe") ||
    executable === path.resolve(home, ".opencode", "bin", "opencode-server.exe")
  )
}

// Only ESRCH means the process is gone; EPERM is a live process this user cannot open.
const alive = (pid: number) =>
  Effect.try({ try: () => process.kill(pid, 0), catch: (cause) => cause }).pipe(
    Effect.as(true),
    Effect.catch((cause) => Effect.succeed(!(cause instanceof Error && "code" in cause && cause.code === "ESRCH"))),
  )

const isCrossDevice = (error: PlatformError.PlatformError) => {
  const cause = error.reason.cause
  return cause instanceof Error && "code" in cause && cause.code === "EXDEV"
}

const sweep = Effect.fnUntraced(function* (directory: string) {
  const fs = yield* FileSystem.FileSystem
  const names = yield* fs.readDirectory(directory).pipe(Effect.orElseSucceed((): string[] => []))
  yield* Effect.forEach(names, (name) =>
    Effect.gen(function* () {
      const pid = Number(pattern.exec(name)?.[1])
      if (!pid || (yield* alive(pid))) return
      yield* fs.remove(path.join(directory, name)).pipe(Effect.ignore)
    }),
  )
})

const linkInto = Effect.fnUntraced(function* (executable: string, directory: string, filename: string) {
  const fs = yield* FileSystem.FileSystem
  yield* fs.makeDirectory(directory, { recursive: true }).pipe(Effect.ignore)
  yield* sweep(directory)
  const target = path.join(directory, filename)
  return yield* fs.link(executable, target).pipe(Effect.as(target))
})

const pathKey = (value: string) => {
  const resolved = path.resolve(value)
  return process.platform === "win32" ? resolved.toLowerCase() : resolved
}

const pathKeys = Effect.fnUntraced(function* (value: string) {
  const fs = yield* FileSystem.FileSystem
  const resolved = pathKey(value)
  const real = yield* fs.realPath(value).pipe(
    Effect.map(pathKey),
    Effect.orElseSucceed(() => resolved),
  )
  return real === resolved ? [resolved] : [resolved, real]
})
