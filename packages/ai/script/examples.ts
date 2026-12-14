#!/usr/bin/env bun
/**
 * Reads the runnable examples in `examples/` for docs and audits.
 *
 *   bun script/examples.ts snippets          # JSON map of every `// #region <id>` to its code
 *   bun script/examples.ts readme [--check]  # refresh README blocks marked `<!-- example: <topic>/<name>#<id> -->`
 *   bun script/examples.ts audit [--check]   # refresh the export table in examples/README.md
 *   bun script/examples.ts unused            # public exports and `ai` methods no example uses
 *
 * Snippet keys are `<topic>/<file>#<id>`, where `<file>` keeps `.effect` for the Effect version.
 */
import { readFileSync } from "node:fs"
import * as path from "node:path"

export const examplesDir = path.resolve(import.meta.dir, "..", "examples")
const readmePath = path.resolve(import.meta.dir, "..", "README.md")

/** Every runnable example, relative to `examples/`. The tutorial is a CLI with its own entry and runs separately. */
export const exampleFiles = () =>
  Array.from(new Bun.Glob("*/**/*.ts").scanSync(examplesDir))
    .map((file) => file.split(path.sep).join("/"))
    .toSorted()

const source = (file: string) => readFileSync(path.join(examplesDir, file), "utf8")

export interface Snippet {
  readonly file: string
  readonly code: string
}

/**
 * Every region in every example, keyed `<topic>/<file>#<id>`, with its code dedented. Regions that share an id in one
 * file join with a blank line, so a snippet can show the file's imports and the code that uses them.
 */
export const snippets = () =>
  Object.fromEntries(
    exampleFiles().flatMap((file) =>
      Object.entries(Object.groupBy(regions(source(file)), (region) => region.id)).map(
        ([id, parts]) =>
          [
            `${file.replace(/\.ts$/, "")}#${id}`,
            { file: `examples/${file}`, code: (parts ?? []).map((part) => part.code).join("\n\n") },
          ] as const,
      ),
    ),
  ) as Record<string, Snippet>

const regions = (text: string) => {
  const lines = text.split("\n")
  const marker = /^\s*\/\/ #(?:region|endregion)\b/
  return lines.flatMap((line, index) => {
    const id = /^\s*\/\/ #region (\S+)/.exec(line)?.[1]
    if (id === undefined) return []
    const end = lines.findIndex((next, at) => {
      if (at <= index) return false
      const match = /^\s*\/\/ #endregion(?:\s+(\S+))?\s*$/.exec(next)
      return match !== null && (match[1] === undefined || match[1] === id)
    })
    if (end === -1) throw new Error(`Region ${id} has no #endregion`)
    return [{ id, code: dedent(lines.slice(index + 1, end).filter((l) => !marker.test(l))) }]
  })
}

const dedent = (lines: ReadonlyArray<string>) => {
  const indent = Math.min(...lines.filter((line) => line.trim() !== "").map((line) => /^ */.exec(line)![0].length))
  return lines.map((line) => line.slice(indent)).join("\n")
}

/** README with every `<!-- example: key -->` block replaced by its snippet. */
export const renderReadme = (readme: string, map = snippets()) => {
  const markers = readme.match(/^<!-- example: \S+ -->$/gm)?.length ?? 0
  let rendered = 0
  const result = readme.replace(
    /^(<!-- example: (\S+) -->\n\s*)```ts\n[\s\S]*?\n```/gm,
    (_, marker: string, key: string) => {
      const snippet = map[key]
      if (snippet === undefined) throw new Error(`README references missing example region ${key}`)
      rendered++
      return `${marker}\`\`\`ts\n${snippet.code}\n\`\`\``
    },
  )
  if (rendered !== markers) throw new Error("Every <!-- example: ... --> marker must be followed by a ts code block")
  return result
}

const entryPoints = {
  "@opencode/ai": "../src/index.ts",
  "@opencode/ai/effect": "../src/effect.ts",
  "@opencode/ai/testing": "../src/testing.ts",
  "@opencode/ai/apis": "../src/apis.ts",
  "@opencode/ai/experimental": "../src/experimental.ts",
  "@opencode/ai/providers": "../src/providers.ts",
} as const
type Entry = keyof typeof entryPoints

export interface AuditRow {
  /** `ai.image.generate` for a method of `ai`, else the export's name. */
  readonly name: string
  readonly entries: ReadonlyArray<Entry>
  /** Examples that use it, by file under `examples/`. */
  readonly files: ReadonlyArray<string>
}

/**
 * Every runtime export of the public entry points and every method of each `ai`, with the examples that use it. An
 * export counts as used when an example imports it, or reads it off a namespace it imported from the same entry
 * (`TestLLM.text` from `@opencode/ai/testing`); a method when an example that imports from that entry calls
 * `ai.<method>`. Type-only exports have no runtime value to list. `@opencode/ai/internal` and the per-provider paths
 * aren't listed.
 */
export const audit = (): ReadonlyArray<AuditRow> => {
  // Joined across line breaks, so `ai.image\n  .stream(` reads as `ai.image.stream(`.
  const texts = exampleFiles().map((file) => ({ file, text: source(file).replace(/\s*\n\s*\./g, ".") }))
  const importsOf = (text: string, entry: string) =>
    Array.from(text.matchAll(/import\s*(?:type\s*)?\{([^}]*)\}\s*from\s*"([^"]+)"/g))
      .filter((match) => match[2] === entry)
      .flatMap((match) => match[1].split(",").map((part) => part.replace(/^\s*type\s+/, "").trim()))
  const modules = Object.fromEntries(
    Object.entries(entryPoints).map(([entry, file]) => [entry, require(path.resolve(import.meta.dir, file))]),
  ) as Record<Entry, Record<string, unknown>>
  // `TestLLM.text` is `text` itself: the namespace re-exports the module.
  const alias = (entry: Entry, namespace: string, name: string) =>
    (modules[entry][namespace] as Record<string, unknown> | undefined)?.[name] === modules[entry][name]
  const users = (entry: Entry, name: string) =>
    texts
      .filter(({ text }) => {
        const names = importsOf(text, entry)
        if (name.startsWith("ai."))
          return names.some((imported) => imported === "ai" || imported === "AI") && text.includes(`${name}(`)
        return (
          names.includes(name) ||
          names.some((namespace) => alias(entry, namespace, name) && text.includes(`${namespace}.${name}`))
        )
      })
      .map(({ file }) => file)
  const names = (entry: Entry) => [
    ...Object.keys(modules[entry]),
    ...(entry === "@opencode/ai" || entry === "@opencode/ai/effect"
      ? Object.entries(modules[entry].ai as Record<string, unknown>).flatMap(([key, value]) =>
          typeof value === "object" && value !== null
            ? Object.keys(value).map((member) => `ai.${key}.${member}`)
            : [`ai.${key}`],
        )
      : []),
  ]
  const rows = new Map<string, { entries: Array<Entry>; files: Set<string> }>()
  for (const entry of Object.keys(entryPoints) as Array<Entry>)
    for (const name of names(entry)) {
      const row = rows.get(name) ?? { entries: [], files: new Set<string>() }
      row.entries.push(entry)
      users(entry, name).forEach((file) => row.files.add(file))
      rows.set(name, row)
    }
  return Array.from(rows, ([name, row]) => ({ name, entries: row.entries, files: Array.from(row.files).toSorted() }))
}

/** `entry name` for every export or method no example uses. */
export const unusedExports = () =>
  audit()
    .filter((row) => row.files.length === 0)
    .map((row) => `${row.entries.join(", ")} ${row.name}`)

/** The audit as a Markdown table: what each export is, where it comes from and which examples show it on which side. */
export const auditTable = () => {
  const side = (files: ReadonlyArray<string>, effect: boolean) => {
    const shown = files.filter((file) => file.endsWith(".effect.ts") === effect)
    if (shown.length === 0) return "—"
    const links = shown.slice(0, 3).map((file) => `[${file.replace(/(\.effect)?\.ts$/, "")}](${file})`)
    return shown.length > 3 ? `${links.join(", ")} and ${shown.length - 3} more` : links.join(", ")
  }
  const parity = (row: AuditRow) => {
    const promise = row.files.some((file) => !file.endsWith(".effect.ts"))
    const effect = row.files.some((file) => file.endsWith(".effect.ts"))
    if (row.files.length === 0) return "not covered"
    if (promise && effect) return "both"
    return promise ? "Promise only" : "Effect only"
  }
  return [
    "| Export | Entry points | Promise examples | Effect examples | Coverage |",
    "| --- | --- | --- | --- | --- |",
    ...audit().map(
      (row) =>
        `| \`${row.name}\` | ${row.entries.map((entry) => `\`${entry}\``).join(" ")} | ${side(row.files, false)} | ${side(row.files, true)} | ${parity(row)} |`,
    ),
  ].join("\n")
}

const auditPath = path.join(examplesDir, "README.md")

/** examples/README.md with the table between its `<!-- audit -->` markers regenerated. */
export const renderAudit = (readme: string) =>
  readme.replace(
    /(<!-- audit -->\n)[\s\S]*?(<!-- \/audit -->)/,
    (_, start: string, end: string) => `${start}${auditTable()}\n${end}`,
  )

if (import.meta.main) {
  const [command, flag] = process.argv.slice(2)
  const refresh = async (file: string, render: (text: string) => string) => {
    const text = await Bun.file(file).text()
    const rendered = render(text)
    if (flag !== "--check") return Bun.write(file, rendered)
    if (rendered === text) return
    console.error(`${path.relative(process.cwd(), file)} is out of date: run \`bun script/examples.ts ${command}\``)
    process.exit(1)
  }
  if (command === "snippets") console.log(JSON.stringify(snippets(), null, 2))
  else if (command === "unused") console.log(unusedExports().join("\n"))
  else if (command === "readme") await refresh(readmePath, renderReadme)
  else if (command === "audit") await refresh(auditPath, renderAudit)
  else {
    console.error("Usage: bun script/examples.ts snippets | readme [--check] | audit [--check] | unused")
    process.exit(1)
  }
}
