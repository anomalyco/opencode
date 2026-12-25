import { readdir, readFile } from "node:fs/promises"
import path from "node:path"
import { isMissingPath } from "../util/config-directories"

export type DiscoverThemesOptions = {
  previous?: Record<string, unknown>
  onError?: (name: string, error: unknown) => void
}

export async function discoverThemes(directories: string[], options?: DiscoverThemesOptions) {
  const result: Record<string, unknown> = {}
  for (const directory of directories) {
    const themeDirectory = path.join(directory, "themes")
    const entries = await readdir(themeDirectory, { withFileTypes: true }).catch((error: unknown) => {
      if (isMissingPath(error)) return []
      return Promise.reject(error)
    })
    const files = entries
      .filter((entry) => (entry.isFile() || entry.isSymbolicLink()) && path.extname(entry.name) === ".json")
      .map((entry) => path.join(themeDirectory, entry.name))
      .sort()
    for (const file of files) {
      const name = path.basename(file, ".json")
      try {
        result[name] = JSON.parse(await readFile(file, "utf8")) as unknown
      } catch (error) {
        if (isMissingPath(error)) continue
        options?.onError?.(name, error)
        if (options?.previous && Object.hasOwn(options.previous, name)) {
          result[name] = options.previous[name]
        }
      }
    }
  }
  return result
}
