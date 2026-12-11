export * as EnvironmentDriver from "./driver.js"

import { Duration, Effect, PlatformError, Scope } from "effect"
import path from "node:path"
import { type ChildProcess, ChildProcessSpawner } from "effect/process"
import type { Options } from "./index.js"
import { execSpawnToFile, makeFiles } from "./exec-defaults.js"
import { Failed, type Files, type FilesImpl } from "./files.js"

export type DriverOptions = Omit<Options, "local" | "available">

export interface SpawnToFileInput {
  readonly command: string
  readonly args: ReadonlyArray<string>
  readonly cwd: string
  readonly env: Readonly<Record<string, string>>
  readonly outputFile: string
  readonly forceKillAfter?: Duration.Input
}

export interface SpawnedFileExit {
  readonly code: number | null
  readonly signal?: string
  /** Exact bytes written, when the backend reports them; stores otherwise read the size from the file. */
  readonly bytes?: number
  readonly lines?: number
  readonly outputError?: string
}

export interface SpawnedFileProcess {
  readonly pid: number
  readonly exit: Effect.Effect<SpawnedFileExit, PlatformError.PlatformError>
  readonly kill: (options?: ChildProcess.KillOptions) => Effect.Effect<void, PlatformError.PlatformError>
  /** Where the backend keeps the output's end apart from the file once the file stops at its limit. */
  readonly tail?: {
    /** The output's whole length and last bytes, when it outgrew the file, which holds `fileSize` bytes now. */
    readonly read: (fileSize: number) => Effect.Effect<{ readonly size: number; readonly bytes: Buffer } | undefined>
    readonly remove: Effect.Effect<void>
  }
}

/**
 * Execution and file primitives supplied by an environment backend.
 *
 * `spawner` runs processes in the target environment. `spawnToFile` optionally runs a command whose merged output is
 * written directly to `outputFile` in the target environment without streaming output frames over the link; a backend
 * without it falls back to `execSpawnToFile` over its `spawner`. `overrides` lets backends with a native file channel
 * (such as the local host or a connected worker) handle file operations directly instead of shelling out through
 * `spawner`. `options` lets the driver declare target defaults such as `path`, `shell`, `home`, or `rg`.
 */
export interface Driver {
  readonly spawner: ChildProcessSpawner.ChildProcessSpawner["Service"]
  readonly spawnToFile?: (
    input: SpawnToFileInput,
  ) => Effect.Effect<SpawnedFileProcess, PlatformError.PlatformError, Scope.Scope>
  readonly overrides?: Partial<Files>
  readonly options?: DriverOptions
}

export interface LazyOptions {
  readonly module: string
  readonly spawnDescription: string
  readonly options?: DriverOptions
}

/**
 * Builds a `Driver` that acquires a scoped backend on each file or spawn operation and maps acquire failures into
 * `Environment.Failed` (files) or `PlatformError` (spawn). Keeps callers (workspaces, pull-mode workers, unavailable
 * stubs) from repeating the same 8-method file wrapper.
 */
export const lazy = (acquire: Effect.Effect<Driver, unknown, Scope.Scope>, config: LazyOptions): Driver => {
  const acquireForSpawn = acquire.pipe(
    Effect.mapError((cause) =>
      PlatformError.systemError({
        _tag: "Unknown",
        module: config.module,
        method: "spawn",
        description: config.spawnDescription,
        cause,
      }),
    ),
  )
  const spawner = ChildProcessSpawner.make((command) =>
    Effect.flatMap(acquireForSpawn, (driver) => driver.spawner.spawn(command)),
  )
  const spawnToFile: NonNullable<Driver["spawnToFile"]> = (input) =>
    Effect.flatMap(acquireForSpawn, (driver) => {
      const paths = driver.options?.path ?? config.options?.path ?? path.posix
      return (driver.spawnToFile ?? execSpawnToFile(driver.spawner, paths, { files: overrides }))(input)
    })
  const withFiles = <A, E>(path: string, use: (files: Files) => Effect.Effect<A, E>): Effect.Effect<A, E | Failed> =>
    Effect.scoped(
      acquire.pipe(
        Effect.mapError(
          (cause) =>
            new Failed({
              path,
              cause,
              ...(isTransientLinkFailure(cause) ? { transient: true } : {}),
            }),
        ),
        Effect.flatMap((driver) => use(makeFiles(driver))),
      ),
    )
  const overrides: FilesImpl = {
    read: (path, range) => withFiles(path, (files) => files.read(path, range)),
    write: (path, bytes) => withFiles(path, (files) => files.write(path, bytes)),
    stat: (path) => withFiles(path, (files) => files.stat(path)),
    list: (path) => withFiles(path, (files) => files.list(path)),
    remove: (path) => withFiles(path, (files) => files.remove(path)),
    move: (from, to) => withFiles(from, (files) => files.move(from, to)),
    mkdir: (path) => withFiles(path, (files) => files.mkdir(path)),
    append: (path, bytes) => withFiles(path, (files) => files.append(path, bytes)),
  }
  return { spawner, spawnToFile, overrides, options: config.options }
}

/** Whether `cause` represents a transient link drop, including errors wrapped in `Workspace.ProviderError` or `Environment.Failed`. */
export const isTransientLinkFailure = (cause: unknown): boolean => {
  if (cause instanceof Failed) return cause.transient === true
  if (cause === null || typeof cause !== "object" || !("_tag" in cause)) return false
  if (cause._tag === "Link.Closed") return true
  if (cause._tag === "WorkspaceDriver.Error" && "cause" in cause) return isTransientLinkFailure(cause.cause)
  return false
}
