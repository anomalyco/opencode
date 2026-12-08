#!/usr/bin/env bun
// Fails when the workspace's runtime import graph gains an import cycle. Only edges that load a module when its
// importer loads count: static imports, re-exports and require() calls. Type-only imports (which the transpiler
// erases) and dynamic import() do not. Cycles that already exist are listed in script/import-cycles.json, so
// they don't fail the check; a cycle that grows, a new one, or a listed one that's gone (remove it from the
// list) does. Usage:
//   bun script/check-cycles.ts            report problems, exit 1 if any
//   bun script/check-cycles.ts --update   rewrite script/import-cycles.json from the current graph
import path from "node:path"

const ROOT = path.resolve(import.meta.dir, "..")
const BASELINE = path.join(ROOT, "script/import-cycles.json")
const WORKSPACES = ["packages/*", "packages/plugins/*", "packages/data/*", "services/*"]
const SOURCE = /\.(ts|tsx|mts|cts|js|jsx|mjs|cjs)$/
const SKIP =
  /(^|\/)(node_modules|dist|build|out|\.turbo|\.output|\.vinxi|test|tests|__tests__|fixtures?)\/|\.(test|spec|d)\.[cm]?[jt]sx?$/
const EXTENSIONS = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]
const ALIASES: Record<string, string[]> = {
  ".js": [".ts", ".tsx"],
  ".jsx": [".tsx"],
  ".mjs": [".mts"],
  ".cjs": [".cts"],
}

type Package = { dir: string; name: string; exports: unknown; paths: [string, string[]][]; baseUrl: string }

const packages = await loadPackages()
const byName = new Map(packages.map((pkg) => [pkg.name, pkg]))
const files = (
  await Promise.all(
    packages.map(async (pkg) =>
      (await Array.fromAsync(new Bun.Glob("**/*").scan({ cwd: pkg.dir, onlyFiles: true })))
        .map((file) => file.replaceAll(path.sep, "/"))
        .filter((file) => SOURCE.test(file) && !SKIP.test(file) && !file.startsWith("script/"))
        .map((file) => ({ pkg, file: path.join(pkg.dir, file) })),
    ),
  )
).flat()
const known = new Set(files.map((entry) => entry.file))

const graph = new Map<string, Set<string>>()
await Promise.all(
  files.map(async ({ pkg, file }) => {
    const deps = new Set<string>()
    for (const specifier of await eagerImports(file)) {
      const target = resolve(pkg, file, specifier)
      if (target && target !== file && known.has(target)) deps.add(target)
    }
    graph.set(file, deps)
  }),
)

const cycles = stronglyConnected(graph)
  .filter((component) => component.length > 1)
  .map((component) => component.map(relative).sort())
  .sort((a, b) => a[0]!.localeCompare(b[0]!))

if (process.argv.includes("--update")) {
  await Bun.write(BASELINE, JSON.stringify(cycles, null, 2) + "\n")
  console.log(`Wrote ${cycles.length} known cycle(s) to ${relative(BASELINE)}`)
  process.exit(0)
}

const baseline: string[][] = (await Bun.file(BASELINE).exists()) ? await Bun.file(BASELINE).json() : []
const problems: string[] = []
const matched = new Set<number>()
for (const cycle of cycles) {
  const index = baseline.findIndex((known) => known.every((file) => cycle.includes(file)))
  if (index === -1) {
    problems.push(`New import cycle (${cycle.length} modules):\n${describe(cycle)}`)
    continue
  }
  matched.add(index)
  const added = cycle.filter((file) => !baseline[index]!.includes(file))
  if (added.length) problems.push(`Known import cycle grew by ${added.join(", ")}:\n${describe(cycle)}`)
}
baseline.forEach((known, index) => {
  if (!matched.has(index))
    problems.push(
      `Known import cycle is gone or smaller; remove or shrink it in ${relative(BASELINE)}:\n  ${known.join("\n  ")}`,
    )
})

console.log(
  `${known.size} modules, ${[...graph.values()].reduce((sum, deps) => sum + deps.size, 0)} eager edges, ${cycles.length} cycle(s), ${baseline.length} known`,
)
if (problems.length) {
  console.error(`\n${problems.join("\n\n")}\n`)
  console.error(
    "Break the cycle: move the shared value into a module both sides import, use `import type` for type-only use, or load one side lazily with `await import()`.\n" +
      `If a cycle is intended, run \`bun script/check-cycles.ts --update\` and commit ${relative(BASELINE)}.`,
  )
  process.exit(1)
}

async function eagerImports(file: string) {
  const loader = file.endsWith("x") ? "tsx" : file.match(/\.[cm]?js$/) ? "js" : "ts"
  const source = await Bun.file(file).text()
  try {
    return new Bun.Transpiler({ loader })
      .scan(source)
      .imports.filter((entry) => entry.kind === "import-statement" || entry.kind === "require-call")
      .map((entry) => entry.path)
  } catch {
    return []
  }
}

function resolve(pkg: Package, from: string, specifier: string): string | undefined {
  if (specifier.startsWith(".") || specifier.startsWith("/")) return file(path.resolve(path.dirname(from), specifier))
  for (const [pattern, targets] of pkg.paths) {
    const star = pattern.indexOf("*")
    const rest =
      star === -1
        ? specifier === pattern
          ? ""
          : undefined
        : specifier.startsWith(pattern.slice(0, star)) && specifier.endsWith(pattern.slice(star + 1))
          ? specifier.slice(star, specifier.length - (pattern.length - star - 1))
          : undefined
    if (rest === undefined) continue
    for (const target of targets) {
      const hit = file(path.resolve(pkg.baseUrl, target.replace("*", rest)))
      if (hit) return hit
    }
  }
  const parts = specifier.split("/")
  const name = specifier.startsWith("@") ? parts.slice(0, 2).join("/") : parts[0]!
  const target = byName.get(name)
  if (!target) return
  const subpath = "." + specifier.slice(name.length)
  const entry = exported(target.exports, subpath)
  if (entry) return file(path.resolve(target.dir, entry))
  if (target.exports === undefined) return file(path.resolve(target.dir, subpath === "." ? "src/index" : subpath))
}

function exported(exports: unknown, subpath: string): string | undefined {
  if (exports === undefined || exports === null) return
  if (typeof exports === "string" || Array.isArray(exports) || !Object.keys(exports).some((key) => key.startsWith(".")))
    return subpath === "." ? condition(exports) : undefined
  const map = exports as Record<string, unknown>
  if (subpath in map) return condition(map[subpath])
  for (const [key, value] of Object.entries(map)) {
    const star = key.indexOf("*")
    if (star === -1) continue
    const prefix = key.slice(0, star)
    const suffix = key.slice(star + 1)
    if (!subpath.startsWith(prefix) || !subpath.endsWith(suffix)) continue
    return condition(value)?.replaceAll("*", subpath.slice(prefix.length, subpath.length - suffix.length))
  }
}

function condition(value: unknown): string | undefined {
  if (typeof value === "string") return value
  if (Array.isArray(value)) return value.map(condition).find(Boolean)
  if (!value || typeof value !== "object") return
  const map = value as Record<string, unknown>
  for (const key of ["bun", "import", "default", "node", "browser", "types"]) {
    const hit = key in map ? condition(map[key]) : undefined
    if (hit) return hit
  }
}

function file(candidate: string): string | undefined {
  if (known.has(candidate)) return candidate
  const ext = path.extname(candidate)
  for (const alias of ALIASES[ext] ?? []) {
    const swapped = candidate.slice(0, -ext.length) + alias
    if (known.has(swapped)) return swapped
  }
  for (const extension of EXTENSIONS) if (known.has(candidate + extension)) return candidate + extension
  for (const extension of EXTENSIONS)
    if (known.has(path.join(candidate, "index" + extension))) return path.join(candidate, "index" + extension)
}

// Tarjan's algorithm, iterative so deep import chains can't overflow the stack.
function stronglyConnected(graph: Map<string, Set<string>>) {
  const index = new Map<string, number>()
  const low = new Map<string, number>()
  const onStack = new Set<string>()
  const stack: string[] = []
  const components: string[][] = []
  let counter = 0
  for (const start of graph.keys()) {
    if (index.has(start)) continue
    const work: [string, Iterator<string>][] = [[start, graph.get(start)!.values()]]
    index.set(start, counter)
    low.set(start, counter++)
    stack.push(start)
    onStack.add(start)
    while (work.length) {
      const [node, edges] = work[work.length - 1]!
      const next = edges.next()
      if (!next.done) {
        const dep = next.value
        if (!index.has(dep)) {
          index.set(dep, counter)
          low.set(dep, counter++)
          stack.push(dep)
          onStack.add(dep)
          work.push([dep, (graph.get(dep) ?? new Set()).values()])
        } else if (onStack.has(dep)) low.set(node, Math.min(low.get(node)!, index.get(dep)!))
        continue
      }
      work.pop()
      if (work.length) {
        const parent = work[work.length - 1]![0]
        low.set(parent, Math.min(low.get(parent)!, low.get(node)!))
      }
      if (low.get(node) !== index.get(node)) continue
      const component: string[] = []
      let member: string
      do {
        member = stack.pop()!
        onStack.delete(member)
        component.push(member)
      } while (member !== node)
      components.push(component)
    }
  }
  return components
}

// Each module in the cycle with the modules of the cycle it imports.
function describe(cycle: string[]) {
  const members = new Set(cycle)
  return cycle
    .map((file) => {
      const deps = [...(graph.get(path.join(ROOT, file)) ?? [])].map(relative).filter((dep) => members.has(dep))
      return `  ${file}\n    → ${deps.join("\n    → ")}`
    })
    .join("\n")
}

function relative(file: string) {
  return path.relative(ROOT, file).replaceAll(path.sep, "/")
}

async function loadPackages(): Promise<Package[]> {
  const dirs = (
    await Promise.all(
      WORKSPACES.map((pattern) => Array.fromAsync(new Bun.Glob(`${pattern}/package.json`).scan({ cwd: ROOT }))),
    )
  ).flat()
  return Promise.all(
    dirs.map(async (manifest) => {
      const dir = path.join(ROOT, path.dirname(manifest))
      const json = await Bun.file(path.join(ROOT, manifest)).json()
      const tsconfig = Bun.file(path.join(dir, "tsconfig.json"))
      const options = (await tsconfig.exists())
        ? (
            Bun.JSONC.parse(await tsconfig.text()) as {
              compilerOptions?: { baseUrl?: string; paths?: Record<string, string[]> }
            }
          ).compilerOptions
        : undefined
      return {
        dir,
        name: json.name,
        exports: json.exports,
        paths: Object.entries(options?.paths ?? {}),
        baseUrl: path.resolve(dir, options?.baseUrl ?? "."),
      }
    }),
  )
}
