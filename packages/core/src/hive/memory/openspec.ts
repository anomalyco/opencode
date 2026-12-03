export * as HiveMemoryOpenSpec from "./openspec.js"

import { createRequire } from "node:module"
import { mkdir, readFile, rm } from "node:fs/promises"
import path from "node:path"
import { Option, Schema } from "effect"
import { HiveMemoryVault } from "./vault.js"

export const Change = Schema.Struct({
  id: Schema.String,
  proposal: Schema.String,
  design: Schema.String,
  tasks: Schema.String,
  specs: Schema.Array(Schema.Struct({ capability: Schema.String, content: Schema.String })),
})
export type Change = typeof Change.Type
const decodeChange = Schema.decodeUnknownOption(Change)

/** Converts SPEC.md into an OpenSpec change. `feedback` carries the validation errors of the previous attempt. */
export interface Generator {
  /** `signal` aborts the generation when the archive is interrupted or times out. */
  readonly generate: (input: { spec: string; feedback?: string }, signal?: AbortSignal) => Promise<Change>
}

export interface Result {
  readonly status: "archived" | "archived-without-specs" | "failed"
  readonly id?: string
  /** Archived change folder relative to the vault, for example `openspec/changes/archive/2026-12-01-add-x`. */
  readonly archived?: string
  readonly message?: string
}

export interface Run {
  readonly code: number
  readonly stdout: string
  readonly stderr: string
}
export type Runner = (args: ReadonlyArray<string>, cwd: string, signal?: AbortSignal) => Promise<Run>

/** One openspec process may run this long before it is killed. */
export const RUN_TIMEOUT_MS = 60_000

export const specFile = (root: string) => path.join(root, ".opencode", "SPEC.md")

export const hash = (content: string) => new Bun.CryptoHasher("sha256").update(content).digest("hex")

/** True when the Verification section has at least one checklist item and none is unticked. */
export function verified(content: string) {
  const lines = content.split(/\r?\n/)
  const start = lines.findIndex((line) => /^#{1,6}\s+.*Verification/i.test(line))
  if (start === -1) return false
  const level = /^#+/.exec(lines[start])![0].length
  const end = lines.findIndex((line, index) => index > start && /^#{1,6}\s/.test(line) && /^#+/.exec(line)![0].length <= level)
  const items = lines
    .slice(start + 1, end === -1 ? undefined : end)
    .flatMap((line) => /^\s*[-*]\s+\[([ xX])\]/.exec(line)?.[1] ?? [])
  return items.length > 0 && items.every((item) => item !== " ")
}

/** `node_modules/@fission-ai/openspec` entry script, resolved from this package's dependencies. */
export function binary() {
  const require = createRequire(import.meta.url)
  const manifest = require.resolve("@fission-ai/openspec/package.json")
  const bin: unknown = require(manifest).bin
  const entry = typeof bin === "string" ? bin : (bin as Record<string, string>).openspec
  return path.join(path.dirname(manifest), entry)
}

/**
 * How to start the CLI. A compiled opencode binary becomes a plain `bun` when `BUN_BE_BUN=1` is set, so it runs the
 * package's JS entry itself and no `node` lookup is needed. Under node or bun, `node` is preferred when it exists.
 * The entry must exist on disk; a path inside the compiled bundle (`/$bunfs`, `B:/~BUN`) cannot be started by another process.
 */
export function command(input: { execPath: string; node: string | null; entry: string }) {
  const name = path.basename(input.execPath).toLowerCase().replace(/\.exe$/, "")
  if (name !== "node" && name !== "bun") return { argv: [input.execPath, input.entry], env: { BUN_BE_BUN: "1" } }
  return { argv: [input.node ?? input.execPath, input.entry], env: {} }
}

/** Runs the `openspec` CLI with telemetry off. */
export const run: Runner = async (args, cwd, signal) => {
  const entry = binary()
  if (/^(?:\/\$bunfs\/|[a-z]:[\\/]~BUN)/i.test(entry))
    throw new Error("The openspec CLI is bundled inside this opencode binary and cannot be started; install it next to opencode")
  const launch = command({ execPath: process.execPath, node: Bun.which("node"), entry })
  const process_ = Bun.spawn([...launch.argv, ...args], {
    cwd,
    env: { ...process.env, ...launch.env, OPENSPEC_TELEMETRY: "0", DO_NOT_TRACK: "1", NO_COLOR: "1" },
    stdout: "pipe",
    stderr: "pipe",
    // Kills the process on timeout and when the caller is interrupted.
    timeout: RUN_TIMEOUT_MS,
    killSignal: "SIGKILL",
    signal,
  })
  const [stdout, stderr, code] = await Promise.all([
    new Response(process_.stdout).text(),
    new Response(process_.stderr).text(),
    process_.exited,
  ])
  return { code, stdout, stderr }
}

const kebab = (value: string, fallback: string) =>
  value
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "") || fallback

/** Writes the generated change under `<vault>/openspec/changes/<id>/`, replacing a previous attempt. */
export async function write(root: string, change: Change) {
  const id = kebab(change.id, "spec-change")
  const directory = path.join(HiveMemoryVault.paths(root).changes, id)
  await rm(directory, { recursive: true, force: true })
  await mkdir(directory, { recursive: true })
  await Bun.write(path.join(directory, "proposal.md"), change.proposal)
  if (change.design.trim()) await Bun.write(path.join(directory, "design.md"), change.design)
  await Bun.write(path.join(directory, "tasks.md"), change.tasks)
  for (const spec of change.specs)
    await Bun.write(path.join(directory, "specs", kebab(spec.capability, "spec"), "spec.md"), spec.content)
  return id
}

/**
 * Generates, validates and archives one OpenSpec change. A failed validation is retried once with its errors as
 * feedback; a second failure archives the change without applying its spec deltas.
 */
export async function archive(input: {
  root: string
  spec: string
  generator: Generator
  runner?: Runner
  signal?: AbortSignal
}): Promise<Result> {
  const runner = input.runner ?? run
  const vault = HiveMemoryVault.paths(input.root).vault
  const attempt = async (feedback?: string) => {
    const id = await write(input.root, await input.generator.generate({ spec: input.spec, feedback }, input.signal))
    const validation = await runner(["validate", id, "--strict", "--json", "--no-interactive"], vault, input.signal)
    return { id, validation, errors: errorsOf(validation) }
  }

  const first = await attempt()
  const second = first.validation.code === 0 ? first : await attempt(first.errors)
  const skip = second.validation.code !== 0
  const archived = await runner(
    ["archive", second.id, "-y", ...(skip ? ["--skip-specs", "--no-validate"] : []), "--json"],
    vault,
    input.signal,
  )
  if (archived.code !== 0)
    return { status: "failed", id: second.id, message: `openspec archive failed: ${trim(archived.stderr || archived.stdout)}` }
  return {
    status: skip ? "archived-without-specs" : "archived",
    id: second.id,
    archived: archivedPath(vault, archived.stdout) ?? `openspec/changes/archive/${second.id}`,
    message: skip ? `Validation failed twice: ${trim(second.errors)}` : undefined,
  }
}

function errorsOf(run: Run) {
  return trim(run.stdout || run.stderr)
}

const trim = (text: string) => (text.length > 4_000 ? text.slice(0, 4_000) + "..." : text)

function archivedPath(vault: string, stdout: string) {
  const parsed = Option.getOrUndefined(decodeJson(stdout))
  const value = (parsed as { archive?: { path?: unknown } } | undefined)?.archive?.path
  return typeof value === "string" ? path.relative(vault, value).split(path.sep).join("/") : undefined
}

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

export const PROMPT = `You convert a project specification into an OpenSpec change. Reply with ONLY one JSON object, no code fence and no commentary, of the shape:
{"id": "<kebab-case change id>", "proposal": "<proposal.md>", "design": "<design.md, may be empty>", "tasks": "<tasks.md>", "specs": [{"capability": "<kebab-case capability>", "content": "<spec.md delta>"}]}

Rules:
- proposal.md has the sections "## Why" and "## What Changes".
- tasks.md is a checklist of numbered "- [x] 1.1 ..." items grouped under "## 1. ..." headings; every item is already done.
- Every spec content is a delta that starts with "## ADDED Requirements". Each requirement is "### Requirement: <name>", its text uses SHALL or MUST, and it has at least one "#### Scenario: <name>" with "- **WHEN** ..." and "- **THEN** ..." bullets.
- Group requirements into capabilities by area. Keep the wording faithful to the specification; do not invent requirements.

The specification:
<spec>
{{SPEC}}
</spec>`

export const prompt = (input: { spec: string; feedback?: string }) =>
  PROMPT.replace("{{SPEC}}", () => input.spec) +
  (input.feedback
    ? `\n\nYour previous answer failed \`openspec validate --strict\` with these errors. Fix them and answer again:\n${input.feedback}`
    : "")

/** Parses the model's reply into a change; tolerates a code fence or text around the JSON object. */
export function parse(text: string): Change {
  const start = text.indexOf("{")
  const end = text.lastIndexOf("}")
  if (start === -1 || end <= start) throw new Error("The generator reply has no JSON object")
  const change = Option.getOrUndefined(decodeChange(JSON.parse(text.slice(start, end + 1))))
  if (!change) throw new Error("The generator reply does not match the change shape")
  return change
}

export const readSpec = (root: string) => readFile(specFile(root), "utf8").catch(() => undefined)
