// Type-checks every script plugin in packages/cli-rs with `tsc` (@typescript/native) against `opencode-plugin.d.ts`
// and psychoscript's globals, `psychoscript.d.ts` (written by `opencode-native plugin types`), and checks
// `script/script-expect/*.ts`.
//
// Script plugins are JavaScript: each plugin is checked at its `init.js` (or an `entry` ending in `.js`) with
// `allowJs` and `checkJs`. A directory the loader routes to its Luau carrier is skipped, not refused, and the
// refusal fixtures stay TypeScript on purpose; `erasableSyntaxOnly` is theirs alone.
//
// Usage: bun run script/check-plugin-types.ts
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"

const root = path.resolve(import.meta.dir, "..")
const stub = path.join(root, "crates", "plugin", "src", "script", "opencode-plugin.d.ts")

const compilerOptions = {
  strict: true,
  noEmit: true,
  noLib: true,
  allowJs: true,
  checkJs: true,
  target: "es2023",
  types: [],
  module: "preserve",
  moduleResolution: "bundler",
}

// The refusal fixtures are TypeScript, so they can name the non-erasable syntax a script plugin may not use.
const refusalOptions = { ...compilerOptions, erasableSyntaxOnly: true }

let work: string | undefined
let failed = false
try {
  const tsc = await findTsc()
  const version = tscVersion(tsc)
  work = await mkdtemp(path.join(tmpdir(), "opencode-plugin-types-"))
  const globals = writeGlobals(work)
  const config = path.join(work, "tsconfig.json")

  const plugins = Array.from(new Bun.Glob("**/plugin.toml").scanSync({ cwd: root }))
    .map((file) => file.replaceAll("\\", "/"))
    .filter((file) => !/^(target|node_modules|\.opentui)\//.test(file) && !file.includes("/node_modules/"))
    .map((file) => path.join(root, path.dirname(file)))
    .sort()
  const expected = Array.from(new Bun.Glob("script/script-expect/*.ts").scanSync({ cwd: root }))
    .sort()
    .map((file) => path.join(root, file))

  let checked = 0
  let errors = 0
  for (const dir of plugins) {
    const manifest = await Bun.file(path.join(dir, "plugin.toml")).text()
    if ((await carrierOf(dir, manifest)) !== "script") continue
    checked++
    errors += await check(dir, manifest, tsc, config, globals)
  }

  let unmet = 0
  for (const file of expected) {
    if (!(await refused(file, tsc, config, globals))) unmet++
  }

  console.log(
    `check-plugin-types: ${checked} plugin(s), tsc ${version}, ${errors} error(s); ${expected.length - unmet} of ${expected.length} expected refusal(s)`,
  )
  failed = errors > 0 || unmet > 0
} catch (error) {
  console.error(`check-plugin-types: ${error instanceof Error ? error.message : String(error)}`)
  failed = true
} finally {
  if (work) await rm(work, { recursive: true, force: true })
}
if (failed) process.exit(1)

function writeGlobals(dir: string) {
  const proc = Bun.spawnSync(
    [
      "bun",
      "run",
      "cargo",
      "run",
      "--locked",
      "-q",
      "-p",
      "opencode-cli",
      "--bin",
      "opencode-native",
      "--",
      "plugin",
      "types",
      dir,
    ],
    { cwd: root, stdout: "pipe", stderr: "pipe" },
  )
  if (proc.exitCode !== 0) {
    throw new Error(
      `opencode-native plugin types failed:\n${(proc.stdout.toString() + proc.stderr.toString()).trimEnd()}`,
    )
  }
  return path.join(dir, "psychoscript.d.ts")
}

async function refused(file: string, tsc: string, config: string, globals: string) {
  const wants = Array.from((await Bun.file(file).text()).matchAll(/^\/\/ expect: (.+)$/gm), (match) => match[1])
  if (wants.length === 0) throw new Error(`${path.relative(root, file)} names no "// expect: <text>" line`)
  const result = await runTsc(tsc, config, [globals, stub, file], refusalOptions)
  const missing = wants.filter((want) => !result.output.includes(want))
  if (result.exitCode === 0 || missing.length > 0) {
    console.error(
      `${path.relative(root, file)}: expected error(s) ${missing.map((m) => `"${m}"`).join(", ")}, got:\n${result.output.trimEnd()}`,
    )
    return false
  }
  return true
}

// The loader's `source::carrier`: an explicit entry ending in `.luau` is the Luau carrier; without an entry,
// `init.js` or `init.ts` wins over `init.luau`; anything else is a script plugin.
async function carrierOf(dir: string, manifest: string) {
  const entry = manifestEntry(manifest)
  if (entry !== undefined) return entry.endsWith(".luau") ? "luau" : "script"
  if ((await Bun.file(path.join(dir, "init.ts")).exists()) || (await Bun.file(path.join(dir, "init.js")).exists()))
    return "script"
  if (await Bun.file(path.join(dir, "init.luau")).exists()) return "luau"
  return "script"
}

// The loader's `source::manifest_entry`: the first `entry = "..."` line, as the manifest reads it.
function manifestEntry(text: string): string | undefined {
  for (const line of text.split("\n")) {
    const trimmed = line.trim()
    if (trimmed === "" || trimmed.startsWith("#")) continue
    const at = trimmed.indexOf("=")
    if (at < 0) continue
    if (trimmed.slice(0, at).trim() !== "entry") continue
    const value = trimmed.slice(at + 1).trim()
    return value.length >= 2 && value.startsWith('"') && value.endsWith('"') ? value.slice(1, -1) : undefined
  }
  return undefined
}

// The entry a plugin names, else `init.js`, or the `init.ts` left for the refusal: the loader's defaults, so a
// directory it refuses is refused here with the same message.
async function entryOf(dir: string, manifest: string) {
  const named = manifestEntry(manifest)
  if (named) return named
  if (await Bun.file(path.join(dir, "init.js")).exists()) return "init.js"
  if (await Bun.file(path.join(dir, "init.ts")).exists()) return "init.ts"
  return "init.js"
}

async function check(dir: string, manifest: string, tsc: string, config: string, globals: string) {
  const name = await entryOf(dir, manifest)
  const entry = path.join(dir, name)
  if (!name.endsWith(".js")) {
    const renamed = name.replace(/\.ts$/, ".js")
    console.error(
      `${path.relative(root, dir)}: script plugins are JavaScript: rename ${name} to ${renamed} and remove its types`,
    )
    return 1
  }
  if (!(await Bun.file(entry).exists())) {
    console.error(`${path.relative(root, dir)}: the plugin has no ${name}; script plugins are JavaScript`)
    return 1
  }
  const result = await runTsc(tsc, config, [globals, stub, entry])
  if (result.output.trim()) console.error(result.output.trimEnd())
  const count = result.output.split("\n").filter((line) => /error TS\d+:/.test(line)).length
  return result.exitCode === 0 ? count : Math.max(count, 1)
}

async function runTsc(tsc: string, config: string, files: string[], options = compilerOptions) {
  await Bun.write(config, JSON.stringify({ compilerOptions: options, files }, null, 2))
  const proc = Bun.spawnSync([tsc, "-p", config], { stdout: "pipe", stderr: "pipe" })
  return { exitCode: proc.exitCode, output: proc.stdout.toString() + proc.stderr.toString() }
}

async function findTsc() {
  const suffix = process.platform === "win32" ? ".cmd" : ""
  for (const candidate of [
    path.join(root, "node_modules", ".bin", `tsc${suffix}`),
    path.join(root, "..", "..", "node_modules", ".bin", `tsc${suffix}`),
  ]) {
    if (await Bun.file(candidate).exists()) return candidate
  }
  const onPath = Bun.which("tsc")
  if (onPath) return onPath
  throw new Error("no tsc found in node_modules/.bin or PATH; run bun install")
}

function tscVersion(binary: string) {
  const proc = Bun.spawnSync([binary, "--version"], { stdout: "pipe", stderr: "pipe" })
  return (
    proc.stdout
      .toString()
      .trim()
      .replace(/^Version\s+/, "") || "unknown"
  )
}
