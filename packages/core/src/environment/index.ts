export * as Environment from "./index.js"

import type { Workspace } from "@opencode/schema/workspace"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Schema } from "effect"
import { ChildProcessSpawner } from "effect/process"
import path from "node:path"
import { Location } from "../location.js"
import { AbsolutePath } from "../schema.js"
import { type Driver, EnvironmentDriver, type SpawnedFileExit } from "./driver.js"
import { execDefaults, execSpawnToFile, makeFiles } from "./exec-defaults.js"
import {
  type DirEntry,
  exists,
  Failed,
  type FileInfo,
  type Files,
  type FilesImpl,
  type FileType,
  NotFound,
  readAhead,
  stream,
  typeFollowing,
  WrongKind,
} from "./files.js"
import { EnvironmentHost } from "./host.js"
import { localFiles, makeLocalDriver } from "./local.js"
import { makeMemoryDriver, type MemoryDriver } from "./memory.js"
import { WorkspaceConnector } from "./workspace-connector.js"

export {
  type DirEntry,
  type Driver,
  EnvironmentDriver,
  execDefaults,
  execSpawnToFile,
  exists,
  Failed,
  type FileInfo,
  type Files,
  type FilesImpl,
  type FileType,
  localFiles,
  makeFiles,
  makeLocalDriver,
  makeMemoryDriver,
  type MemoryDriver,
  NotFound,
  type SpawnedFileExit,
  readAhead,
  stream,
  typeFollowing,
  WrongKind,
}

// An environment's name: what a path will later use to say where it lives.
export const ID = Schema.String.pipe(Schema.brand("Environment.ID"))
export type ID = typeof ID.Type

/**
 * The server's own Location/environment name. Unlike `environment.local`, this still matches on runtimes without a
 * local host OS (such as workerd) so bare server Locations remain distinct from sandboxed workspace Locations.
 */
export const localID = ID.make("local")

/** Where a file or a directory is: an absolute path in an environment. */
export const Place = Schema.Struct({
  absolute: AbsolutePath,
  environment: Schema.Struct({ id: ID }),
})
export type Place = typeof Place.Type

/** Target properties supplied by whoever constructs an Environment. */
export interface Options {
  /**
   * True only when commands and files live on the server's own OS process (false on workerd and all remotes):
   * commands start from the server's variables, cwds resolve here, the process daemon can hold them, and host
   * formatters and worktree strategies reach its files.
   */
  readonly local?: boolean
  /** False when this environment has no execution plane (such as a bare workerd Location or a removed machine). */
  readonly available?: boolean
  /** The path rules of its files, when they are not the server's. */
  readonly path?: path.PlatformPath
  /** Whether file paths in this environment ignore case by default (macOS and Windows). */
  readonly caseInsensitive?: boolean
  /** The shell every command there runs under, when it is not the configured one. */
  readonly shell?: string
  /** Resolves `~` in this environment when available (host homedir locally, `hello.home` on paired machines). */
  readonly home?: Effect.Effect<string | undefined, unknown>
  /**
   * Ripgrep command to spawn in this environment (`undefined` means search is unavailable).
   * Local environments (`local: true`) use the bundled `RipgrepBinary` when `rg` is set.
   */
  readonly rg?: Effect.Effect<string, unknown>
}

export interface Interface extends Options {
  readonly id: ID
  /** True only when commands and files live on the server's own OS process (false on workerd and all remotes). */
  readonly local: boolean
  /** False when this environment has no execution plane (such as a bare workerd Location or a removed machine). */
  readonly available: boolean
  /** The path rules of its files (host `node:path` locally, POSIX on remotes and workspaces). */
  readonly path: path.PlatformPath
  readonly files: Files
  readonly spawner: ChildProcessSpawner.ChildProcessSpawner["Service"]
  readonly spawnToFile: NonNullable<Driver["spawnToFile"]>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Environment") {}

export const make = (id: ID, driver: Driver, options?: Options): Interface => {
  const paths = options?.path ?? driver.options?.path ?? path
  return {
    ...driver.options,
    ...options,
    id,
    // `local` and `available` are owned exclusively by the explicit `options` argument so a remote driver can never claim host privileges.
    local: options?.local === true,
    available: options?.available !== false,
    path: paths,
    files: makeFiles(driver),
    spawner: driver.spawner,
    spawnToFile: driver.spawnToFile ?? execSpawnToFile(driver.spawner, paths),
  }
}

/** Bare server Location handle for hosts without a local execution plane (such as workerd). */
export const bare = (
  spawner: ChildProcessSpawner.ChildProcessSpawner["Service"] = EnvironmentHost.unavailableSpawner,
) => make(localID, { spawner }, { path: path.posix, available: false })

/** The computer the server runs on. Runtimes without local execution (such as workerd) construct a bare handle via `bare(...)` instead. */
export const local = (spawner: ChildProcessSpawner.ChildProcessSpawner["Service"]) =>
  make(localID, makeLocalDriver(spawner), {
    local: true,
    caseInsensitive: process.platform === "darwin" || process.platform === "win32",
    home: Effect.sync(() => Global.Path.home),
    rg: Effect.succeed("rg"),
  })

/** A workspace sandbox environment; runs ripgrep through its own spawner and uses POSIX path rules and `sh`. */
export const workspace = (id: Workspace.ID, driver: Driver) =>
  make(ID.make(id), driver, {
    shell: "sh",
    rg: Effect.succeed("rg"),
    ...driver.options,
    path: driver.options?.path ?? path.posix,
    local: false,
  })

/**
 * A total environment handle that fails every file and command operation loudly with `cause` instead of
 * silently falling back to the server host.
 */
export const unavailable = (id: ID, cause: Error): Interface =>
  make(
    id,
    EnvironmentDriver.lazy(Effect.fail(cause), {
      module: "Environment",
      spawnDescription: cause.message,
    }),
    { path: path.posix, shell: "sh", available: false },
  )

/**
 * A session's own working directory, bound to its environment, provided by the runner around a step.
 * Absent unless the session sets one, so bare paths and commands stay on the Location's directory.
 */
export const CurrentWorkingDirectory = Context.Reference<
  { readonly absolute: AbsolutePath; readonly environment: Interface } | undefined
>("@opencode/Environment/CurrentWorkingDirectory", { defaultValue: () => undefined })

/** Build once inside a Location layer; resolves CurrentWorkingDirectory per call, falling back to the Location's default. */
export const workingDirectoryResolver = Effect.gen(function* () {
  const location = yield* Location.Service
  const environment = yield* Service
  const fallback = { absolute: location.directory, environment }
  return Effect.map(CurrentWorkingDirectory, (cwd) => cwd ?? fallback)
})

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const host = yield* EnvironmentHost.Service
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
    const location = yield* Location.Service
    const connector = yield* WorkspaceConnector.Service
    if (!location.workspaceID) return Service.of(host.available ? local(spawner) : bare(spawner))
    // An unknown or destroyed placement surfaces on each operation, not here.
    return Service.of(workspace(location.workspaceID, yield* connector.connect(location.workspaceID)))
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [EnvironmentHost.node, CrossSpawnSpawner.node, Location.node, WorkspaceConnector.node],
})
