export * as ConfigDiscovery from "./discovery.js"

import path from "path"
import { Effect } from "effect"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { comparablePathKey, containsDirectory } from "@opencode/util/path"
import { Location } from "../location.js"
import { Project } from "../project.js"
import { AbsolutePath } from "../schema.js"
import type { Options } from "../config.js"
import { ConfigHost } from "#config-host"

export const names = ["opencode.json", "opencode.jsonc"]

/** Eligible sources in priority order, including paths that may appear later. */
export interface Sources {
  readonly system?: { readonly path: AbsolutePath; readonly present: boolean }
  /** macOS MDM managed preferences plist (`ai.opencode.managed`), when one is deployed. */
  readonly preferences?: AbsolutePath
  /** Read the Windows Group Policy registry key (`HKLM\SOFTWARE\Policies\opencode`). */
  readonly registry?: boolean
  readonly global?: AbsolutePath
  readonly globalDirs?: readonly { readonly path: AbsolutePath; readonly present: boolean }[]
  readonly explicit?: AbsolutePath
  readonly direct: readonly AbsolutePath[]
  readonly project: readonly { readonly path: AbsolutePath; readonly present: boolean }[]
  readonly claude: readonly AbsolutePath[]
  readonly agents: readonly AbsolutePath[]
}

/** Platform system configuration directory (`/Library/Application Support/opencode`, `/etc/opencode`, `C:\ProgramData\opencode`). */
export function systemDirectory(
  platform: NodeJS.Platform = process.platform,
  windowsDirectory = ConfigHost.windowsDirectory,
) {
  if (platform === "darwin") return AbsolutePath.make("/Library/Application Support/opencode")
  // ProgramData on the drive Windows runs from, never `%ProgramData%`: whoever launches OpenCode sets its environment,
  // and managed policy must not follow it.
  if (platform === "win32")
    return AbsolutePath.make(path.win32.join(path.win32.parse(windowsDirectory()).root, "ProgramData", "opencode"))
  return AbsolutePath.make("/etc/opencode")
}

/** macOS MDM managed preferences plists, most specific first; the first one present wins. */
export function preferencePaths(user: string) {
  const machine = AbsolutePath.make("/Library/Managed Preferences/ai.opencode.managed.plist")
  // Anything but one path segment could point the per-user plist outside Managed Preferences.
  if (!user || user === "." || user === ".." || /[/\0]/.test(user)) return [machine]
  return [AbsolutePath.make(path.posix.join("/Library/Managed Preferences", user, "ai.opencode.managed.plist")), machine]
}

// Keys macOS and MDM profiles inject into managed preferences that are not OpenCode config.
const preferenceMetadata = new Set([
  "PayloadDisplayName",
  "PayloadIdentifier",
  "PayloadType",
  "PayloadUUID",
  "PayloadVersion",
  "_manualProfile",
])

/** Removes MDM payload metadata from `plutil -convert json` output. */
export function stripPreferenceMetadata(json: string) {
  const parsed: unknown = JSON.parse(json)
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return json
  return JSON.stringify(Object.fromEntries(Object.entries(parsed).filter(([key]) => !preferenceMetadata.has(key))))
}

/** Windows Group Policy key whose `Config` string value holds managed config; only administrators can write HKLM. */
export const registryKey = "HKLM\\SOFTWARE\\Policies\\opencode"

/** The project's personal config dir under the global config dir, layered above the repo's own `.opencode` dirs. */
export const overlay = Effect.fn("ConfigDiscovery.overlay")(function* (options?: Options) {
  const fs = yield* FSUtil.Service
  const global = yield* Global.Service
  const location = yield* Location.Service
  if (options?.global === false || options?.project === false || location.project.id === Project.ID.global) return
  const directory = AbsolutePath.make(path.join(global.config, "project", location.project.id))
  return { path: directory, present: yield* fs.isDir(directory) }
})

export const discover = Effect.fn("ConfigDiscovery.discover")(function* (options?: Options) {
  const fs = yield* FSUtil.Service
  const global = yield* Global.Service
  const location = yield* Location.Service
  const system = (() => {
    if (options?.system === false) return
    if (typeof options?.system === "string") return AbsolutePath.make(path.resolve(options.system))
    return systemDirectory()
  })()
  const globalDirectory = AbsolutePath.make(global.config)
  const globalEntries = yield* Effect.forEach(
    global.configDirs.map((directory) => AbsolutePath.make(directory)),
    (directory) =>
      fs
        .resolve(directory)
        .pipe(Effect.map((resolved) => ({ directory, resolved, key: comparablePathKey(resolved) }))),
    { concurrency: "unbounded" },
  )
  // Keep the highest-priority spelling when symlinked global directories resolve to the same path.
  const dedupedGlobalEntries = globalEntries.filter(
    (entry, index) => !globalEntries.slice(index + 1).some((later) => later.key === entry.key),
  )
  const dedupedGlobal = dedupedGlobalEntries.map((entry) => entry.directory)
  const globalAgentsDirectory = AbsolutePath.make(path.join(global.home, ".agents"))
  const globalClaudeDirectory = AbsolutePath.make(path.join(global.home, ".claude"))
  const configDirectories = [...(system ? [system] : []), ...dedupedGlobal]
  const resolvedSystem = system ? [yield* fs.resolve(system)] : []
  const globalRoots = [
    ...resolvedSystem,
    ...dedupedGlobalEntries.map((entry) => entry.resolved),
    yield* fs.resolve(globalClaudeDirectory),
    yield* fs.resolve(globalAgentsDirectory),
  ]
  const globalRootKeys = globalRoots.map(comparablePathKey)
  const current = yield* fs.resolve(location.directory)
  const currentKey = comparablePathKey(current)
  // The global config dir is also the server's base configuration location, so it reads its own nested
  // project entries but never its ancestors'.
  const directories =
    options?.project === false
      ? []
      : globalRootKeys.slice(0, configDirectories.length).includes(currentKey)
        ? [location.directory]
        : yield* fs.up({ targets: ["."], start: location.directory }).pipe(Effect.orDie)
  const candidates = [".claude", ".agents", ".opencode", ...names.toReversed()]
  const discovered = yield* Effect.forEach(
    directories,
    (directory) =>
      Effect.gen(function* () {
        // Resolve the parent too: missing children must honor symlinked global roots.
        const parent = directory === location.directory ? current : yield* fs.resolve(directory)
        // One directory listing skips realpath and stat on absent candidates; sandboxes that deny
        // listing an ancestor fall back to probing each candidate directly.
        const entries = yield* fs.readDirectory(parent).pipe(
          Effect.map((list) => new Set(list.map((entry) => entry.toLowerCase()))),
          Effect.orElseSucceed(() => undefined),
        )
        return yield* Effect.forEach(
          candidates,
          (name) => {
            const item = AbsolutePath.make(path.join(directory, name))
            if (entries && !entries.has(name.toLowerCase())) {
              return Effect.succeed({ item, resolved: path.resolve(parent, name), missing: true })
            }
            return fs
              .resolve(path.join(parent, name))
              .pipe(Effect.map((resolved) => ({ item, resolved, missing: false })))
          },
          { concurrency: "unbounded" },
        )
      }),
    { concurrency: "unbounded" },
  ).pipe(
    Effect.map((items) => items.flat()),
    Effect.orDie,
  )

  const globalEnabled = options?.global !== false
  const globalFiles = yield* Effect.forEach(
    configDirectories.flatMap((directory) => names.map((name) => path.join(directory, name))),
    (file) => fs.resolve(file),
    { concurrency: "unbounded" },
  )
  const globalFileKeys = globalFiles.map(comparablePathKey)
  // Global sources must not re-enter through the project walk.
  const visibleEntries = discovered.filter((entry) => {
    const key = comparablePathKey(entry.resolved)
    return globalEnabled
      ? !globalRootKeys.includes(key) && !globalFileKeys.includes(key)
      : !globalRoots.some((root) => containsDirectory(root, entry.resolved))
  })
  const visible = visibleEntries.map((entry) => entry.item)

  // A custom system directory replaces platform discovery, so it also skips host MDM preferences and Group Policy.
  const platformManaged = globalEnabled && (options?.system ?? true) === true
  const preferences =
    platformManaged && process.platform === "darwin"
      ? (yield* Effect.filter(preferencePaths(ConfigHost.userName()), fs.isFile)).at(0)
      : undefined

  const globalDirs = globalEnabled
    ? yield* Effect.forEach(
        dedupedGlobal,
        (directory) => fs.isDir(directory).pipe(Effect.map((present) => ({ path: directory, present }))),
        { concurrency: "unbounded" },
      )
    : []

  return {
    system: globalEnabled && system ? { path: system, present: yield* fs.isDir(system) } : undefined,
    preferences,
    registry: platformManaged && process.platform === "win32",
    global: globalEnabled ? globalDirectory : undefined,
    globalDirs,
    explicit: options?.file ? AbsolutePath.make(path.resolve(options.file)) : undefined,
    direct: visible.filter((item) => ![".agents", ".claude", ".opencode"].includes(path.basename(item))).toReversed(),
    project: yield* Effect.forEach(
      visibleEntries.filter((entry) => path.basename(entry.item) === ".opencode").toReversed(),
      (entry) =>
        entry.missing
          ? Effect.succeed({ path: entry.item, present: false })
          : fs.isDir(entry.item).pipe(Effect.map((present) => ({ path: entry.item, present }))),
      { concurrency: "unbounded" },
    ),
    claude:
      options?.claude === false
        ? []
        : [
            ...new Set([
              ...(globalEnabled ? [globalClaudeDirectory] : []),
              ...visible.filter((item) => path.basename(item) === ".claude").toReversed(),
            ]),
          ],
    agents: [
      ...new Set([
        ...(globalEnabled ? [globalAgentsDirectory] : []),
        ...visible.filter((item) => path.basename(item) === ".agents").toReversed(),
      ]),
    ],
  } satisfies Sources
})
