export * as HiveStore from "./store.js"

import { Hive } from "@opencode/schema/hive"
import { Option, Result, Schema } from "effect"
import type { Dirent } from "node:fs"
import { mkdir, readdir, rename, rm } from "node:fs/promises"
import path from "path"
import { HiveCompile } from "./compile.js"
import { HivePaths } from "./paths.js"

/**
 * File IO for Hive. Everything lives under `<global config>/hive/` except the compiled agents
 * (`<global config>/agent/hive/<swarm>/`), which the regular agent loader reads. Plain async functions: the
 * service wraps them, tests call them directly.
 */

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))
const decodeState = Schema.decodeUnknownOption(Hive.State)

export interface SwarmFiles {
  readonly swarms: ReadonlyArray<Hive.Swarm>
  readonly invalid: ReadonlyArray<Hive.InvalidFile>
}

export interface StackFiles {
  readonly stacks: ReadonlyArray<Hive.StackFile>
  readonly invalid: ReadonlyArray<Hive.InvalidFile>
}

/** A missing or unreadable state file is the empty state. */
export async function readState(config: string): Promise<Hive.State> {
  const file = Bun.file(HivePaths.dirs(config).state)
  if (!(await file.exists())) return HivePaths.emptyState
  return decodeJson(await file.text()).pipe(
    Option.flatMap(decodeState),
    Option.getOrElse(() => HivePaths.emptyState),
  )
}

/** Writes `<file>.tmp` then renames it, so a crash never leaves a half-written file behind. */
async function writeAtomic(file: string, content: string) {
  await mkdir(path.dirname(file), { recursive: true })
  const temporary = `${file}.tmp`
  await Bun.write(temporary, content)
  await rename(temporary, file)
}

export async function writeState(config: string, state: Hive.State) {
  await writeAtomic(HivePaths.dirs(config).state, JSON.stringify(state, null, 2) + "\n")
}

/** Every `*.json` file in a directory, sorted; a missing directory is empty. */
async function jsonFiles(directory: string) {
  const entries = await readdir(directory).catch(() => [] as string[])
  return entries.filter((entry) => entry.endsWith(".json")).toSorted()
}

export async function readSwarms(config: string): Promise<SwarmFiles> {
  const directory = HivePaths.dirs(config).swarms
  const results = await Promise.all(
    (await jsonFiles(directory)).map(async (name) => {
      const file = path.join(directory, name)
      return parse(await Bun.file(file).text(), file, HiveCompile.validateSwarm)
    }),
  )
  return {
    swarms: results.filter(Result.isSuccess).map((result) => result.success),
    invalid: results.filter(Result.isFailure).map((result) => result.failure),
  }
}

export async function readStacks(config: string): Promise<StackFiles> {
  const directory = HivePaths.dirs(config).stacks
  const results = await Promise.all(
    (await jsonFiles(directory)).map(async (name) => {
      const file = path.join(directory, name)
      return parse(await Bun.file(file).text(), file, HiveCompile.validateStack)
    }),
  )
  return {
    stacks: results.filter(Result.isSuccess).map((result) => result.success),
    invalid: results.filter(Result.isFailure).map((result) => result.failure),
  }
}

/** Parses JSON text then validates it; both failures are one InvalidFile naming `file`. */
export function parse<A>(
  text: string,
  file: string,
  validate: (input: unknown, path: string) => Result.Result<A, Hive.InvalidFile>,
): Result.Result<A, Hive.InvalidFile> {
  const json = decodeJson(text)
  if (Option.isNone(json)) return Result.fail(new Hive.InvalidFile({ path: file, message: "The file is not valid JSON." }))
  return validate(json.value, file)
}

/** Reads a user-chosen file; undefined when it cannot be read. */
export async function readSource(file: string): Promise<string | undefined> {
  const source = Bun.file(file)
  if (!(await source.exists())) return undefined
  return source.text().catch(() => undefined)
}

export async function exists(file: string) {
  return Bun.file(file).exists()
}

/** Replaces a swarm: its source copy, then its compiled agents (the old directory is removed first). */
export async function writeSwarm(
  config: string,
  swarm: Hive.Swarm,
  source: string,
  compiled: ReadonlyArray<{ path: string; content: string }>,
) {
  const dirs = HivePaths.dirs(config)
  await writeAtomic(path.join(dirs.swarms, `${swarm.name}.json`), source)
  await rm(path.join(dirs.agents, swarm.name), { recursive: true, force: true })
  await Promise.all(compiled.map((file) => Bun.write(path.join(dirs.agents, file.path), file.content)))
}

export async function removeSwarm(config: string, name: string) {
  const dirs = HivePaths.dirs(config)
  await rm(path.join(dirs.swarms, `${name}.json`), { force: true })
  await rm(path.join(dirs.agents, name), { recursive: true, force: true })
}

export async function writeStack(config: string, name: string, source: string) {
  const dirs = HivePaths.dirs(config)
  await writeAtomic(path.join(dirs.stacks, `${name}.json`), source)
}

export async function removeStack(config: string, name: string) {
  await rm(path.join(HivePaths.dirs(config).stacks, `${name}.json`), { force: true })
}

/** Writes the compiled agents of built-in swarms that are missing or differ from what the compiler produces. */
export async function ensureCompiled(config: string, swarms: ReadonlyArray<Hive.Swarm>) {
  const agents = HivePaths.dirs(config).agents
  await Promise.all(
    swarms
      .flatMap((swarm) => HiveCompile.compile(swarm))
      .map(async (file) => {
        const target = Bun.file(path.join(agents, file.path))
        if ((await target.exists()) && (await target.text()) === file.content) return
        await Bun.write(target, file.content)
      }),
  )
}

export interface Directory {
  readonly directory: string
  readonly parent?: string
  readonly entries: ReadonlyArray<{ name: string; path: string; type: "directory" | "file" }>
}

/** Directories and `*.json` files, directories first. A directory that cannot be read lists nothing. */
export async function listDirectory(directory: string): Promise<Directory> {
  const entries = await readdir(directory, { withFileTypes: true }).catch(() => [] as Dirent[])
  const parent = path.dirname(directory)
  return {
    directory,
    ...(parent === directory ? {} : { parent }),
    entries: entries
      .flatMap((entry): Directory["entries"] => {
        if (entry.name.startsWith(".")) return []
        if (entry.isDirectory()) return [{ name: entry.name, path: path.join(directory, entry.name), type: "directory" as const }]
        if (entry.isFile() && entry.name.endsWith(".json"))
          return [{ name: entry.name, path: path.join(directory, entry.name), type: "file" as const }]
        return []
      })
      .toSorted((a, b) => (a.type === b.type ? a.name.localeCompare(b.name) : a.type === "directory" ? -1 : 1)),
  }
}
