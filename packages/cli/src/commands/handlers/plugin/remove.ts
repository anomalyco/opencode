import { EOL } from "node:os"
import { readFile, rename, writeFile } from "node:fs/promises"
import { Effect } from "effect"
import { applyEdits, createScanner, findNodeAtLocation, modify, parse, parseTree, type ParseError } from "jsonc-parser"
import { Global } from "@opencode/util/global"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { Config } from "../../../config"
import { resolveConfigPath } from "../mcp/add"

export default Runtime.handler(
  Commands.commands.plugin.commands.remove,
  Effect.fn("cli.plugin.remove")(function* (input) {
    const global = yield* Global.Service
    const configPath = yield* Effect.promise(() => resolveConfigPath(global.config))
    const server = yield* Effect.promise(() => removePluginConfig(configPath, input.package))
    const config = yield* Config.Service
    const info = yield* config.get()
    const tui = configured(info.plugins, input.package)
    if (tui)
      yield* config.update((draft) => {
        draft.plugins = draft.plugins?.filter((entry) => !matches(entry, input.package))
      })

    const removed = [server ? configPath : undefined, tui ? config.path : undefined].filter(
      (file) => file !== undefined,
    )
    process.stdout.write(
      removed.length
        ? `Plugin "${input.package}" removed from ${removed.join(", ")}${EOL}`
        : `Plugin "${input.package}" is not configured${EOL}`,
    )
  }),
)

export async function removePluginConfig(configPath: string, spec: string) {
  const text = await readFile(configPath, "utf8").catch((error) => {
    if (typeof error === "object" && error !== null && "code" in error && error.code === "ENOENT") return undefined
    throw error
  })
  if (text === undefined) return false
  const errors: ParseError[] = []
  const config: unknown = parse(text, errors, { allowTrailingComma: true })
  if (errors.length || typeof config !== "object" || config === null || Array.isArray(config))
    throw new Error(`Invalid global configuration: ${configPath}`)
  const plugins = "plugins" in config ? config.plugins : undefined
  if (plugins !== undefined && !Array.isArray(plugins)) throw new Error(`Invalid plugins configuration: ${configPath}`)
  const legacy = "plugin" in config ? config.plugin : undefined
  if (legacy !== undefined && !Array.isArray(legacy)) throw new Error(`Invalid plugin configuration: ${configPath}`)
  const edits = [
    ...(Array.isArray(legacy) ? removeEntries(text, "plugin", legacy, spec) : []),
    ...(Array.isArray(plugins) ? removeEntries(text, "plugins", plugins, spec) : []),
  ]
  if (!edits.length) return false

  const updated = applyEdits(text, edits)
  const temporary = configPath + ".tmp"
  await writeFile(temporary, updated.endsWith("\n") ? updated : updated + "\n", { mode: 0o600 })
  await rename(temporary, configPath)
  return true
}

function configured(plugins: readonly unknown[] | undefined, spec: string) {
  return plugins?.some((entry) => matches(entry, spec)) ?? false
}

function matches(entry: unknown, spec: string) {
  if (entry === spec) return true
  if (Array.isArray(entry)) return entry[0] === spec
  return typeof entry === "object" && entry !== null && "package" in entry && entry.package === spec
}

const formatting = { formattingOptions: { tabSize: 2, insertSpaces: true } }

function removeEntries(text: string, key: string, entries: readonly unknown[], spec: string) {
  const matched = entries.flatMap((entry, index) => (matches(entry, spec) ? [index] : []))
  if (!matched.length) return []
  const filtered = entries.filter((entry) => !matches(entry, spec))
  if (matched.length === entries.length) return modify(text, [key], [], formatting)
  const fallback = () => modify(text, [key], filtered, formatting)
  const tree = parseTree(text)
  if (!tree) return fallback()
  const array = findNodeAtLocation(tree, [key])
  const children = array?.children
  if (array?.type !== "array" || !children || children.length !== entries.length) return fallback()

  const runs = matched.reduce<Array<{ start: number; end: number }>>((runs, index) => {
    const last = runs.at(-1)
    if (last && last.end === index - 1) last.end = index
    else runs.push({ start: index, end: index })
    return runs
  }, [])
  const edits: { offset: number; length: number; content: string }[] = []
  for (const run of runs) {
    const first = children[run.start]!
    const last = children[run.end]!
    if (run.end < children.length - 1) {
      const comma = findComma(text, last.offset + last.length, children[run.end + 1]!.offset)
      if (comma === undefined) return fallback()
      let end = comma + 1
      while (end < text.length && /\s/.test(text[end]!)) end++
      edits.push({ offset: first.offset, length: end - first.offset, content: "" })
      continue
    }
    const previous = children[run.start - 1]!
    const comma = findComma(text, previous.offset + previous.length, first.offset)
    if (comma === undefined) return fallback()
    if (text.slice(comma + 1, first.offset).trim()) {
      edits.push({ offset: comma, length: 1, content: "" })
      edits.push({ offset: first.offset, length: last.offset + last.length - first.offset, content: "" })
    } else {
      edits.push({ offset: comma, length: last.offset + last.length - comma, content: "" })
    }
  }
  return edits
}

function findComma(text: string, start: number, end: number) {
  const scanner = createScanner(text, false)
  scanner.setPosition(start)
  while (true) {
    scanner.scan()
    const offset = scanner.getTokenOffset()
    if (scanner.getTokenLength() === 0 || offset >= end) return
    if (text[offset] === ",") return offset
  }
}
