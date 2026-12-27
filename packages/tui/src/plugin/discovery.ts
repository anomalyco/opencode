import { readdir, realpath, stat } from "node:fs/promises"
import path from "node:path"
import { localSource } from "@opencode/plugin/source"
import { comparablePathKey } from "@opencode/util/path"
import { isMissingPath, localProjectDirectory, projectConfigDirectories } from "../util/config-directories"

export { localSource }

async function resolveKey(directory: string) {
  return comparablePathKey(await realpath(directory).catch(() => path.resolve(directory)))
}

export async function localPluginDirectories(cwd: string, configDirectory: string | readonly string[]) {
  const globals = typeof configDirectory === "string" ? [configDirectory] : configDirectory
  const projectDirectory = await localProjectDirectory(cwd)
  const projectConfig = path.join(projectDirectory, ".opencode")
  const all = [...globals, ...projectConfigDirectories(projectDirectory, cwd)]
  const entries = await Promise.all(all.map(async (directory) => ({ directory, key: await resolveKey(directory) })))
  const directories = entries.filter(
    (entry, index) => !entries.slice(index + 1).some((later) => later.key === entry.key),
  )
  const globalKeys = new Set(entries.slice(0, globals.length).map((entry) => entry.key))
  const exists = await Promise.all(
    directories.map(async (entry) => {
      if (globalKeys.has(entry.key) || entry.directory === projectConfig) return true
      return await stat(entry.directory).then(
        (info) => info.isDirectory(),
        (error) => (isMissingPath(error) ? false : Promise.reject(error)),
      )
    }),
  )
  return directories
    .filter((_, index) => exists[index])
    .map((entry) => path.join(entry.directory, "plugins"))
}

export async function discoverPluginTargets(directories: string[]) {
  return (
    await Promise.all(
      directories.map(async (directory) => {
        const entries = await readdir(directory, { withFileTypes: true }).catch((error: unknown) => {
          if (isMissingPath(error)) return []
          return Promise.reject(error)
        })
        return (
          await Promise.all(
            entries
              .filter((entry) => entry.isDirectory() || entry.isSymbolicLink())
              .sort((a, b) => a.name.localeCompare(b.name))
              .map(async (entry): Promise<string | undefined> => {
                const plugin = path.join(directory, entry.name)
                const isDirectory =
                  entry.isDirectory() ||
                  (await stat(plugin).then(
                    (info) => info.isDirectory(),
                    (error) => (isMissingPath(error) ? false : Promise.reject(error)),
                  ))
                if (!isDirectory) return undefined
                return plugin
              }),
          )
        ).filter((entry): entry is string => entry !== undefined)
      }),
    )
  ).flat()
}

export function mergePluginTargets<const Target extends { readonly entry: string | { readonly package: string } }>(
  targets: readonly Target[],
  directory: string,
) {
  return [
    ...targets
      .reduce((result, target) => {
        const value = typeof target.entry === "string" ? target.entry : target.entry.package
        return result.set(localSource(value, directory)?.href ?? value, target)
      }, new Map<string, Target>())
      .values(),
  ]
}
