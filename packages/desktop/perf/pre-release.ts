#!/usr/bin/env bun
// One-command, cross-platform (macOS + Windows) pre-release performance regression runner for
// OpenCode (Rune). Coordinates Strobe comparisons locally or across dedicated bare-metal machines
// in parallel (never run Strobe on shared CI runners: only bare-metal devices give consistent
// timing). Never invokes cargo/rustc; it compares two already-built binaries or release tags.
//
// Exit codes:
//   0  SHIP          all executed series passed (better / same / no_worse)
//   1  BLOCK         at least one regression (worse / slower / leak) or execution failure
//   2  INCONCLUSIVE  zero regressions, but at least one series was unclear, underpowered, or refused
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, statfsSync, statSync } from "node:fs"
import { cpus, homedir, release, tmpdir, totalmem } from "node:os"
import path from "node:path"

export const DEFAULT_REPO = "anomalyco/opencode"
export const DEFAULT_FILES_BASE = "https://opencode.ai/files/bin"
export const DEFAULT_REMOTE_SCRIPT = "packages/desktop/perf/pre-release.ts"
export const DEFAULT_SUITE = ["binary-size", "update-restart", "launch", "interactions", "interactions-headless", "streaming"] as const
export const HEADLESS_SUITE = ["binary-size", "update-restart", "interactions-headless"] as const
export const ENVELOPE_BEGIN = "PRE_RELEASE_REPORT_BEGIN"
export const ENVELOPE_END = "PRE_RELEASE_REPORT_END"
export const PR_COMMENT_MARKER = "<!-- opencode-pre-release-perf -->"

const BUSY_COMPILERS = new Set(["cargo", "rustc", "lld-link", "lld", "ld64.lld", "rust-lld"])
const MEMORY_PROBE_TARGETS: ReadonlyArray<{ suite: string; filter?: string }> = [
  { suite: "interactions", filter: "scroll-busy" },
  { suite: "streaming" },
]
const TAG_RE = /^[0-9A-Za-z._-]+$/
const REPO_RE = /^[0-9A-Za-z_.-]+\/[0-9A-Za-z_.-]+$/
const KEY_COUNTERS: ReadonlyArray<{ match: RegExp; label: string }> = [
  { match: /(?:^|[._])full_dll_hashes$/i, label: "update.full_dll_hashes" },
  { match: /(?:^|[._])alloc_per_frame$/i, label: "alloc_per_frame" },
  { match: /(?:^|[._])shaped$/i, label: "shaped" },
  { match: /(?:^|[._])dll_bytes$/i, label: "dll_bytes" },
]

export type Preset = "quick" | "standard" | "thorough"
export type SeriesStatus = "better" | "pass" | "worse" | "inconclusive" | "refused" | "failed" | "skipped"
export type OverallVerdict = "SHIP" | "BLOCK" | "INCONCLUSIVE"

const PRESETS: Record<Preset, { pairs: number; noworse: string; memoryProbe: boolean; whyOnRegress: boolean }> = {
  quick: { pairs: 8, noworse: "5%", memoryProbe: false, whyOnRegress: false },
  standard: { pairs: 12, noworse: "3%", memoryProbe: false, whyOnRegress: true },
  thorough: { pairs: 16, noworse: "2%", memoryProbe: true, whyOnRegress: true },
}

export type Options = {
  help: boolean
  base?: string
  head?: string
  baseTag?: string
  headTag?: string
  repo: string
  filesBase?: string
  cacheDir: string
  machines: string[]
  remoteCmd?: string
  remoteScript: string
  preset: Preset
  pairs: number
  noworse: string
  whyOnRegress: boolean
  memoryProbe: boolean
  aa: boolean
  maxTime?: string
  suite: string[]
  suiteExplicit: boolean
  allowMissing: boolean
  checkOnly: boolean
  headlessOnly: boolean
  outDir: string
  saveHtml: boolean
  postPr?: number
  waitIdle: number
  dryRun: boolean
  worker: boolean
  label?: string
  jsonOut?: string
  strobe?: string
}

export type StrobeMetricResult = {
  metric?: string
  base?: number | null
  head?: number | null
  estimate?: number | null
  lo?: number | null
  hi?: number | null
  relative?: boolean
  better?: string
  verdict?: string
  verdict_kind?: string
  n?: number
  needed_pairs?: number | null
  shift?: { estimate?: number; unit?: string } | null
}

export type StrobeRefusal = {
  validator?: string
  summary?: string
  fix?: string
}

export type StrobeWarning = {
  id?: string
  level?: string
  text?: string
}

export type StrobeSeries = {
  case?: string
  label?: string
  target?: string
  state?: string
  kind?: string
  passed?: boolean
  decided?: boolean
  pairs?: number
  primary?: StrobeMetricResult | null
  secondaries?: StrobeMetricResult[]
  descriptive?: StrobeMetricResult[]
  noworse?: Record<string, StrobeMetricResult | string>
  refused?: Record<string, StrobeRefusal | string> | unknown[] | null
  refusal?: StrobeRefusal | null
  error?: string | null
  attribution?: { base?: string; head?: string } | null
  warnings?: StrobeWarning[]
}

export type StrobeResult = {
  id?: string
  kind?: string
  passed?: boolean
  decided?: boolean
  series?: StrobeSeries[]
  warnings?: StrobeWarning[]
  text?: string
  error?: string
}

export type CounterDelta = {
  key: string
  label: string
  base: number | null
  head: number | null
  verdictKind: string | null
}

export type SeriesRow = {
  suite: string
  caseName: string
  label: string
  kind: "compare" | "check" | "memory" | "aa"
  metric: string
  unit: string
  base: number | null
  head: number | null
  deltaPct: number | null
  verdictKind: string
  status: SeriesStatus
  pairs: number | null
  expId: string | null
  triageExpId: string | null
  counters: CounterDelta[]
  detail: string | null
  hotspots: string[]
  warnings: string[]
}

export type Preflight = {
  platform: string
  arch: string
  osRelease: string
  cpuModel: string
  cpuCount: number
  ramGiB: number
  freeDiskGiB: number | null
  strobeVersion: string | null
  strobeDaemonRunning: boolean | null
  strobeWarnings: string[]
  compilerWaitSecs: number
  compilerStillBusy: string[]
}

export type MachineReport = {
  label: string
  ok: boolean
  error: string | null
  preflight: Preflight | null
  baseLabel: string
  headLabel: string
  rows: SeriesRow[]
  skippedSuites: Array<{ suite: string; reason: string }>
  savedHtmlFiles: string[]
  elapsedMs: number
  finishedAt: string
}

export type Summary = {
  verdict: OverallVerdict
  exitCode: 0 | 1 | 2
  regressions: Array<{ machine: string; row: SeriesRow }>
  failures: Array<{ machine: string; suite: string; detail: string }>
  inconclusive: Array<{ machine: string; row: SeriesRow }>
  refused: Array<{ machine: string; row: SeriesRow }>
  skipped: Array<{ machine: string; suite: string; reason: string }>
  passed: number
  better: number
  totalEvaluated: number
}

export type CombinedReport = {
  version: 1
  generatedAt: string
  preset: Preset
  checkOnly: boolean
  baseLabel: string
  headLabel: string
  repo: string
  pairs: number
  noworse: string
  machines: MachineReport[]
  summary: Summary
}

type ExecOutput = {
  exitCode: number
  stdout: string
  stderr: string
  signal?: string | null
}

type ScrubContext = {
  home: string
  extra: Array<{ from: string; to: string }>
}

const PERF_DIR = import.meta.dir
const DESKTOP_DIR = path.resolve(PERF_DIR, "..")

export function usageText(): string {
  return [
    "pre-release.ts — cross-platform Strobe pre-release regression runner for OpenCode (Rune)",
    "",
    "Run on dedicated local bare-metal macOS and Windows machines only (never on shared CI runners).",
    "Never builds or invokes cargo/rustc; compares two built binaries or release tags.",
    "",
    "Usage:",
    "  bun run packages/desktop/perf/pre-release.ts --base <path> --head <path> [options]",
    "  bun run packages/desktop/perf/pre-release.ts --base-tag <tag> --head-tag <tag> [options]",
    "  bun run packages/desktop/perf/pre-release.ts --base-tag <tag> --head-tag <tag> \\",
    '    --machines <win,mac> --remote-cmd "ssh {host} --" [options]',
    "",
    "Variants (one --base* and one --head* required):",
    "  --base <path>              Local base binary, folder, or macOS .app bundle",
    "  --head <path>              Local head binary, folder, or macOS .app bundle",
    "  --base-tag <tag>           Base release tag (e.g. v2.6.4)",
    "  --head-tag <tag>           Head release tag (e.g. v2.6.5)",
    `  --repo <owner/name>        GitHub repository for tags (default: ${DEFAULT_REPO})`,
    `  --files-base <url>         Release-archive fallback URL (default: ${DEFAULT_FILES_BASE} for ${DEFAULT_REPO})`,
    "  --cache-dir <dir>          Download/extract cache dir (default: <tmpdir>/opencode-pre-release-cache)",
    "",
    "Multi-machine orchestration:",
    "  --machines <h1,h2>         Comma-separated remote hosts to run in parallel (serialized per host)",
    "  --remote-cmd <template>    Remote exec template with {host} and optional {cmd}",
    '                             e.g. "ssh {host} --" or "mesh exec --no-stall {host} -c"',
    `  --remote-script <path>     Path to pre-release.ts on remotes (default: ${DEFAULT_REMOTE_SCRIPT})`,
    "",
    "Rigor presets:",
    "  --quick                    8 pairs, --noworse 5%, skip memory probe & --why (dev releases)",
    "  --standard                 12 pairs, --noworse 3%, --why on regressions (default)",
    "  --thorough                 16 pairs, --noworse 2%, memory probe on scroll-busy + streaming, --why",
    "  --pairs <n>                Override pair count",
    "  --noworse <margin>         Override non-inferiority margin (e.g. 2%)",
    "  --why-on-regress           Capture --why always attribution on worse series",
    "  --no-why-on-regress        Skip --why always attribution on worse series",
    "  --aa                       Also run A/A sanity check on --head",
    "  --max-time <duration>      Pass --max-time to strobe bench (e.g. 30m)",
    "",
    "Selection & execution:",
    `  --suite <list>             Comma-separated benches (default: ${DEFAULT_SUITE.join(",")})`,
    "  --allow-missing            Record missing explicit .bench.ts files as SKIP instead of failing",
    "  --check-only               Run strobe --check only (no timed pairs)",
    `  --headless-only            Run cli() benches only (${HEADLESS_SUITE.join(",")})`,
    "  --wait-idle <secs>         Wait up to N s if cargo/rustc/lld-link is active (default: 300)",
    "  --strobe <path>            Explicit strobe executable path",
    "  --dry-run                  Print resolved plan and commands without executing",
    "",
    "Output:",
    "  --out <dir>                Output dir for report.{md,html,json} (default: <tmpdir>/opencode-pre-release-<ts>)",
    "  --save-html                Also save per-experiment strobe HTML reports into --out",
    "  --post-pr <n>              Post or update unified Markdown comment on PR #<n> via gh",
    "  --json-out <file>          Write JSON report to <file>",
    "  --worker                   Worker mode: run locally and emit bounded JSON envelope on stdout",
    "  --label <name>             Machine label shown in reports (default: <platform>-<arch>)",
    "  -h, --help                 Show this help",
    "",
    "Exit codes: 0 = SHIP, 1 = BLOCK (regression or failure), 2 = INCONCLUSIVE (undecided or refused).",
  ].join("\n")
}

function timestampSlug(): string {
  return new Date().toISOString().replace(/[:.]/g, "-")
}

function parsePositiveInt(flag: string, raw: string, allowZero = false): number {
  if (!/^\d+$/.test(raw)) throw new Error(`${flag} expects an integer, got: ${raw}`)
  const value = Number.parseInt(raw, 10)
  if (allowZero ? value < 0 : value <= 0) throw new Error(`${flag} expects ${allowZero ? ">= 0" : "> 0"}, got: ${raw}`)
  return value
}

function requireValue(argv: string[], index: number, flag: string): string {
  const next = argv[index + 1]
  if (next === undefined || next.startsWith("--")) throw new Error(`missing value for ${flag}`)
  return next
}

export function parseArgs(argv: string[]): Options {
  let help = false
  let base: string | undefined
  let head: string | undefined
  let baseTag: string | undefined
  let headTag: string | undefined
  let repo = DEFAULT_REPO
  let filesBase: string | undefined
  let cacheDir = path.join(tmpdir(), "opencode-pre-release-cache")
  let machines: string[] = []
  let remoteCmd: string | undefined
  let remoteScript = DEFAULT_REMOTE_SCRIPT
  let preset: Preset = "standard"
  let pairsOverride: number | undefined
  let noworseOverride: string | undefined
  let whyOverride: boolean | undefined
  let aa = false
  let maxTime: string | undefined
  let suiteOverride: string[] | undefined
  let allowMissing = false
  let checkOnly = false
  let headlessOnly = false
  let outDir = path.join(tmpdir(), `opencode-pre-release-${timestampSlug()}`)
  let saveHtml = false
  let postPr: number | undefined
  let waitIdle = 300
  let dryRun = false
  let worker = false
  let label: string | undefined
  let jsonOut: string | undefined
  let strobe: string | undefined

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!
    if (arg === "-h" || arg === "--help") {
      help = true
      continue
    }
    if (arg === "--base") { base = requireValue(argv, i++, arg); continue }
    if (arg === "--head") { head = requireValue(argv, i++, arg); continue }
    if (arg === "--base-tag") { baseTag = requireValue(argv, i++, arg); continue }
    if (arg === "--head-tag") { headTag = requireValue(argv, i++, arg); continue }
    if (arg === "--repo") { repo = requireValue(argv, i++, arg); continue }
    if (arg === "--files-base") { filesBase = requireValue(argv, i++, arg).replace(/\/+$/, ""); continue }
    if (arg === "--cache-dir") { cacheDir = requireValue(argv, i++, arg); continue }
    if (arg === "--machines") {
      machines = requireValue(argv, i++, arg).split(",").map((s) => s.trim()).filter(Boolean)
      continue
    }
    if (arg === "--remote-cmd") { remoteCmd = requireValue(argv, i++, arg); continue }
    if (arg === "--remote-script") { remoteScript = requireValue(argv, i++, arg); continue }
    if (arg === "--quick") { preset = "quick"; continue }
    if (arg === "--standard") { preset = "standard"; continue }
    if (arg === "--thorough") { preset = "thorough"; continue }
    if (arg === "--pairs") { pairsOverride = parsePositiveInt(arg, requireValue(argv, i++, arg)); continue }
    if (arg === "--noworse") { noworseOverride = requireValue(argv, i++, arg); continue }
    if (arg === "--why-on-regress") { whyOverride = true; continue }
    if (arg === "--no-why-on-regress") { whyOverride = false; continue }
    if (arg === "--aa") { aa = true; continue }
    if (arg === "--max-time") { maxTime = requireValue(argv, i++, arg); continue }
    if (arg === "--suite") {
      suiteOverride = requireValue(argv, i++, arg)
        .split(",")
        .map((s) => s.trim().replace(/\.bench\.ts$/, ""))
        .filter(Boolean)
      continue
    }
    if (arg === "--allow-missing") { allowMissing = true; continue }
    if (arg === "--check-only") { checkOnly = true; continue }
    if (arg === "--headless-only") { headlessOnly = true; continue }
    if (arg === "--out") { outDir = requireValue(argv, i++, arg); continue }
    if (arg === "--save-html") { saveHtml = true; continue }
    if (arg === "--post-pr") { postPr = parsePositiveInt(arg, requireValue(argv, i++, arg)); continue }
    if (arg === "--wait-idle") { waitIdle = parsePositiveInt(arg, requireValue(argv, i++, arg), true); continue }
    if (arg === "--dry-run") { dryRun = true; continue }
    if (arg === "--worker") { worker = true; continue }
    if (arg === "--label") { label = requireValue(argv, i++, arg); continue }
    if (arg === "--json-out") { jsonOut = requireValue(argv, i++, arg); continue }
    if (arg === "--strobe") { strobe = requireValue(argv, i++, arg); continue }
    throw new Error(`unknown argument: ${arg}`)
  }

  const presetConfig = PRESETS[preset]
  const headlessSet = new Set<string>(HEADLESS_SUITE)
  const baseSuite = suiteOverride ?? (headlessOnly ? [...HEADLESS_SUITE] : [...DEFAULT_SUITE])
  const suite = suiteOverride && headlessOnly ? baseSuite.filter((s) => headlessSet.has(s)) : baseSuite

  const options: Options = {
    help,
    base,
    head,
    baseTag,
    headTag,
    repo,
    filesBase: filesBase ?? (repo === DEFAULT_REPO ? DEFAULT_FILES_BASE : undefined),
    cacheDir,
    machines,
    remoteCmd,
    remoteScript,
    preset,
    pairs: pairsOverride ?? presetConfig.pairs,
    noworse: noworseOverride ?? presetConfig.noworse,
    whyOnRegress: whyOverride ?? presetConfig.whyOnRegress,
    memoryProbe: presetConfig.memoryProbe && !checkOnly,
    aa: aa && !checkOnly,
    maxTime,
    suite,
    suiteExplicit: suiteOverride !== undefined,
    allowMissing,
    checkOnly,
    headlessOnly,
    outDir,
    saveHtml,
    postPr,
    waitIdle,
    dryRun,
    worker,
    label,
    jsonOut,
    strobe,
  }

  if (!help) validateOptions(options)
  return options
}

function validateOptions(options: Options): void {
  if (Boolean(options.base) === Boolean(options.baseTag)) {
    throw new Error("specify exactly one of --base <path> or --base-tag <tag>")
  }
  if (Boolean(options.head) === Boolean(options.headTag)) {
    throw new Error("specify exactly one of --head <path> or --head-tag <tag>")
  }
  if (!REPO_RE.test(options.repo)) throw new Error(`invalid --repo value: ${options.repo}`)
  if (options.baseTag && (!TAG_RE.test(options.baseTag) || options.baseTag.includes(".."))) {
    throw new Error(`invalid --base-tag value: ${options.baseTag}`)
  }
  if (options.headTag && (!TAG_RE.test(options.headTag) || options.headTag.includes(".."))) {
    throw new Error(`invalid --head-tag value: ${options.headTag}`)
  }
  if (options.filesBase && !/^https?:\/\//.test(options.filesBase)) {
    throw new Error(`--files-base must start with http:// or https://: ${options.filesBase}`)
  }
  if (options.suite.length === 0) throw new Error("no benchmark suites selected")
  if (options.worker && options.machines.length > 0) {
    throw new Error("--worker cannot be combined with --machines")
  }
  if (options.machines.length > 0 && !options.remoteCmd) {
    throw new Error("--machines requires --remote-cmd <template with {host}>")
  }
  if (options.remoteCmd && !options.remoteCmd.includes("{host}")) {
    throw new Error("--remote-cmd template must include {host}")
  }
}

export function splitCommandTemplate(template: string): string[] {
  const tokens: string[] = []
  let current = ""
  let quote: '"' | "'" | "" = ""
  let hasToken = false

  for (let i = 0; i < template.length; i++) {
    const ch = template[i]!
    if (quote === '"') {
      if (ch === "\\" && (template[i + 1] === '"' || template[i + 1] === "\\")) {
        current += template[++i]!
        continue
      }
      if (ch === '"') { quote = ""; continue }
      current += ch
      continue
    }
    if (quote === "'") {
      if (ch === "'") { quote = ""; continue }
      current += ch
      continue
    }
    if (ch === '"' || ch === "'") {
      quote = ch
      hasToken = true
      continue
    }
    if (/\s/.test(ch)) {
      if (hasToken) {
        tokens.push(current)
        current = ""
        hasToken = false
      }
      continue
    }
    current += ch
    hasToken = true
  }

  if (quote) throw new Error(`unclosed quote in --remote-cmd: ${template}`)
  if (hasToken) tokens.push(current)
  return tokens
}

export function quoteRemoteArg(arg: string): string {
  if (/^[A-Za-z0-9_./:=+%,@-]+$/.test(arg)) return arg
  return `"${arg.replace(/"/g, '\\"')}"`
}

export function buildWorkerArgs(options: Options, host: string): string[] {
  const args = ["bun", "run", options.remoteScript, "--worker", "--label", host, `--${options.preset}`]
  if (options.base) args.push("--base", options.base)
  if (options.head) args.push("--head", options.head)
  if (options.baseTag) args.push("--base-tag", options.baseTag)
  if (options.headTag) args.push("--head-tag", options.headTag)
  if (options.repo !== DEFAULT_REPO) args.push("--repo", options.repo)
  if (options.filesBase && options.filesBase !== DEFAULT_FILES_BASE) args.push("--files-base", options.filesBase)
  if (options.pairs !== PRESETS[options.preset].pairs) args.push("--pairs", String(options.pairs))
  if (options.noworse !== PRESETS[options.preset].noworse) args.push("--noworse", options.noworse)
  if (options.whyOnRegress !== PRESETS[options.preset].whyOnRegress) {
    args.push(options.whyOnRegress ? "--why-on-regress" : "--no-why-on-regress")
  }
  if (options.aa) args.push("--aa")
  if (options.maxTime) args.push("--max-time", options.maxTime)
  if (options.suiteExplicit) args.push("--suite", options.suite.join(","))
  if (options.allowMissing) args.push("--allow-missing")
  if (options.checkOnly) args.push("--check-only")
  if (options.headlessOnly) args.push("--headless-only")
  if (options.waitIdle !== 300) args.push("--wait-idle", String(options.waitIdle))
  if (options.strobe) args.push("--strobe", options.strobe)
  return args
}

export function buildRemoteInvocation(template: string, host: string, workerArgs: string[]): string[] {
  const tokens = splitCommandTemplate(template).map((token) => token.replaceAll("{host}", host))
  const quoted = workerArgs.map(quoteRemoteArg)
  const commandString = quoted.join(" ")
  if (tokens.some((token) => token.includes("{cmd}"))) {
    return tokens.map((token) => token.replaceAll("{cmd}", commandString))
  }
  const tail = tokens[tokens.length - 1]?.toLowerCase()
  if (tail === "-c" || tail === "/c" || tail === "-command") {
    return [...tokens, commandString]
  }
  return [...tokens, ...quoted]
}

export function formatCommand(argv: string[]): string {
  return argv.map(quoteRemoteArg).join(" ")
}

export function defaultScrubContext(extra: Array<{ from: string; to: string }> = []): ScrubContext {
  return { home: homedir(), extra }
}

export function scrubText(text: string, ctx: ScrubContext = defaultScrubContext()): string {
  let out = text
  for (const item of ctx.extra) {
    if (!item.from) continue
    out = out.replaceAll(item.from, item.to)
    out = out.replaceAll(item.from.replaceAll("\\", "/"), item.to)
  }
  if (ctx.home) {
    out = out.replaceAll(ctx.home, "<home>")
    out = out.replaceAll(ctx.home.replaceAll("\\", "/"), "<home>")
  }
  out = out.replace(/[A-Za-z]:\\+[Uu]sers\\+[^\\\s"'`,;)\]]+/g, "<home>")
  out = out.replace(/[A-Za-z]:\/+[Uu]sers\/+[^/\s"'`,;)\]]+/g, "<home>")
  out = out.replace(/(?<![A-Za-z0-9_.-])\/(?:Users|home)\/[^/\s"'`,;)\]]+/g, "<home>")
  out = out.replace(/\b[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.ts\.net\b/gi, (match) => {
    if (/(?:^|\.)example\.ts\.net$/i.test(match)) return match
    return "<tailnet-host>"
  })
  out = out.replace(
    /(?<![.\d])100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?![.\d]|\/10\b)/g,
    "<tailnet-ip>",
  )
  return out
}

async function execCmd(argv: string[], cwd?: string, env?: Record<string, string | undefined>): Promise<ExecOutput> {
  try {
    const proc = Bun.spawn(argv, {
      cwd,
      env: env ? { ...process.env, ...env } : process.env,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      windowsHide: true,
    })
    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ])
    return { exitCode, stdout, stderr, signal: proc.signalCode }
  } catch (error) {
    return { exitCode: 127, stdout: "", stderr: error instanceof Error ? error.message : String(error) }
  }
}

function resolveStrobeCommand(override?: string): string[] {
  if (override) return [override]
  const binExt = process.platform === "win32" ? ".exe" : ""
  const pinned = path.join(PERF_DIR, "node_modules", ".bin", `strobe${binExt}`)
  if (existsSync(pinned)) return [pinned]
  if (Bun.which("strobe")) return ["strobe"]
  return ["bunx", "--no-install", "strobe"]
}

async function listBusyCompilers(): Promise<string[]> {
  if (process.platform === "win32") {
    const res = await execCmd(["tasklist", "/FO", "CSV", "/NH"])
    if (res.exitCode !== 0) return []
    const found = new Set<string>()
    for (const line of res.stdout.split(/\r?\n/)) {
      const match = /^"([^"]+)"/.exec(line.trim())
      if (!match) continue
      const name = match[1]!.toLowerCase().replace(/\.exe$/, "")
      if (BUSY_COMPILERS.has(name)) found.add(name)
    }
    return [...found].sort()
  }
  const res = await execCmd(["ps", "-eo", "comm="])
  if (res.exitCode !== 0) return []
  const found = new Set<string>()
  for (const line of res.stdout.split(/\r?\n/)) {
    const name = path.basename(line.trim()).toLowerCase()
    if (BUSY_COMPILERS.has(name)) found.add(name)
  }
  return [...found].sort()
}

async function waitForIdleCompilers(maxSecs: number): Promise<{ waitedSecs: number; stillBusy: string[] }> {
  const start = Date.now()
  let busy = await listBusyCompilers()
  if (busy.length === 0 || maxSecs === 0) return { waitedSecs: 0, stillBusy: busy }
  console.error(`[pre-release] waiting up to ${maxSecs}s for active compiler(s): ${busy.join(", ")}`)
  let lastLog = start
  while (busy.length > 0 && Date.now() - start < maxSecs * 1000) {
    await Bun.sleep(5000)
    busy = await listBusyCompilers()
    const now = Date.now()
    if (busy.length > 0 && now - lastLog >= 30_000) {
      const elapsed = Math.round((now - start) / 1000)
      console.error(`[pre-release] still busy after ${elapsed}s: ${busy.join(", ")}`)
      lastLog = now
    }
  }
  return { waitedSecs: Math.round((Date.now() - start) / 1000), stillBusy: busy }
}

function readFreeDiskGiB(targetDir: string): number | null {
  try {
    mkdirSync(targetDir, { recursive: true })
    const info = statfsSync(targetDir)
    return Math.round(((info.bavail * info.bsize) / 1024 ** 3) * 10) / 10
  } catch {
    return null
  }
}

async function collectPreflight(strobeCmd: string[], options: Options, scrub: ScrubContext): Promise<Preflight> {
  const cpuList = cpus()
  const [verRes, statusRes, idle] = await Promise.all([
    execCmd([...strobeCmd, "--version"], DESKTOP_DIR),
    execCmd([...strobeCmd, "status", "--fast", "--json"], DESKTOP_DIR),
    waitForIdleCompilers(options.waitIdle),
  ])
  const strobeVersion = verRes.exitCode === 0 ? scrubText(verRes.stdout.trim().split(/\r?\n/)[0] ?? "", scrub) : null
  let strobeDaemonRunning: boolean | null = null
  const strobeWarnings: string[] = []
  const statusJson = parseJsonObject(statusRes.stdout)
  if (statusJson) {
    const daemon = statusJson.daemon
    if (isRecord(daemon) && typeof daemon.running === "boolean") strobeDaemonRunning = daemon.running
    if (statusJson.background_priority) {
      strobeWarnings.push(`background_priority: ${scrubText(String(statusJson.background_priority), scrub)}`)
    }
    if (isRecord(statusJson.timers) && statusJson.timers.coalesced) {
      strobeWarnings.push("timer coalescing active (macOS remote shell without ProcessType)")
    }
    if (isRecord(statusJson.deep) && isRecord(statusJson.deep.access) && statusJson.deep.access.helper === false) {
      strobeWarnings.push("strobe deep helper not installed (user-space sampler only)")
    }
  }
  if (verRes.exitCode !== 0) {
    strobeWarnings.push(`strobe --version failed (exit ${verRes.exitCode})`)
  }
  return {
    platform: process.platform,
    arch: process.arch,
    osRelease: release(),
    cpuModel: cpuList[0]?.model?.trim() || "unknown",
    cpuCount: cpuList.length,
    ramGiB: Math.round((totalmem() / 1024 ** 3) * 10) / 10,
    freeDiskGiB: readFreeDiskGiB(options.cacheDir),
    strobeVersion,
    strobeDaemonRunning,
    strobeWarnings,
    compilerWaitSecs: idle.waitedSecs,
    compilerStillBusy: idle.stillBusy,
  }
}

export function candidateAssetsForPlatform(platform: string, arch: string): string[] {
  const normalizedArch = arch === "arm64" ? "arm64" : arch === "x64" ? "x64" : arch
  if (platform === "win32") {
    return [`opencode-desktop-win-${normalizedArch}.zip`, `opencode-desktop-win-${normalizedArch}.tar.zst`]
  }
  if (platform === "darwin") {
    return [`opencode-desktop-mac-${normalizedArch}.zip`, `opencode-desktop-mac-${normalizedArch}.dmg`]
  }
  if (platform === "linux") {
    const linuxArch = normalizedArch === "x64" ? "x86_64" : normalizedArch
    return [`opencode-desktop-linux-${linuxArch}.tar.zst`]
  }
  return []
}

function resolveMacAppExecutable(appDir: string): string {
  const plistPath = path.join(appDir, "Contents", "Info.plist")
  if (existsSync(plistPath)) {
    const plist = readFileSync(plistPath, "utf8")
    const match = /<key>CFBundleExecutable<\/key>\s*<string>([^<]+)<\/string>/.exec(plist)
    if (match) {
      const candidate = path.join(appDir, "Contents", "MacOS", match[1]!.trim())
      if (existsSync(candidate)) return candidate
    }
  }
  const preferred = path.join(appDir, "Contents", "MacOS", "opencode-desktop")
  if (existsSync(preferred)) return preferred
  const macosDir = path.join(appDir, "Contents", "MacOS")
  if (existsSync(macosDir)) {
    const first = readdirSync(macosDir).find((entry) => !entry.startsWith("."))
    if (first) return path.join(macosDir, first)
  }
  throw new Error(`could not find executable inside macOS app bundle: ${appDir}`)
}

function findDesktopBinary(rootDir: string, depth = 0): string | null {
  if (depth > 3 || !existsSync(rootDir)) return null
  if (process.platform === "darwin" && rootDir.endsWith(".app")) {
    return resolveMacAppExecutable(rootDir)
  }
  if (process.platform === "win32") {
    const direct = path.join(rootDir, "opencode-desktop.exe")
    if (existsSync(direct)) return direct
  }
  if (process.platform === "linux") {
    const direct = path.join(rootDir, "opencode-desktop")
    if (existsSync(direct)) return direct
  }
  const entries = readdirSync(rootDir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))
  if (process.platform === "darwin") {
    const appEntry = entries.find((e) => e.isDirectory() && /^OpenCode.*\.app$/i.test(e.name))
    if (appEntry) return resolveMacAppExecutable(path.join(rootDir, appEntry.name))
  }
  for (const entry of entries) {
    if (!entry.isDirectory()) continue
    const nested = findDesktopBinary(path.join(rootDir, entry.name), depth + 1)
    if (nested) return nested
  }
  return null
}

function resolveLocalBinary(rawPath: string): string {
  const resolved = path.resolve(rawPath)
  if (!existsSync(resolved)) throw new Error(`binary path not found: ${resolved}`)
  if (!statSync(resolved).isDirectory()) return resolved
  const found = findDesktopBinary(resolved)
  if (!found) throw new Error(`could not locate desktop executable inside directory: ${resolved}`)
  return found
}

async function downloadFile(url: string, destPath: string): Promise<boolean> {
  const response = await fetch(url, { redirect: "follow" })
  if (!response.ok) return false
  const tmpPath = `${destPath}.tmp-${process.pid}`
  try {
    await Bun.write(tmpPath, response)
    renameSync(tmpPath, destPath)
    return true
  } catch (error) {
    rmSync(tmpPath, { force: true })
    throw error
  }
}

async function extractArchive(archivePath: string, extractDir: string): Promise<void> {
  rmSync(extractDir, { recursive: true, force: true })
  mkdirSync(extractDir, { recursive: true })
  const lower = archivePath.toLowerCase()
  if (process.platform === "darwin" && lower.endsWith(".zip")) {
    const ditto = await execCmd(["/usr/bin/ditto", "-x", "-k", "--norsrc", archivePath, extractDir])
    if (ditto.exitCode === 0) return
    const unzip = await execCmd(["unzip", "-q", "-o", archivePath, "-d", extractDir])
    if (unzip.exitCode === 0) return
    throw new Error(`failed to extract ${path.basename(archivePath)}: ${ditto.stderr.trim() || unzip.stderr.trim()}`)
  }
  if (process.platform === "darwin" && lower.endsWith(".dmg")) {
    const mountDir = mkdtempSync(path.join(tmpdir(), "opencode-dmg-"))
    let attached = false
    try {
      const attach = await execCmd(["hdiutil", "attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint", mountDir, archivePath])
      if (attach.exitCode !== 0) throw new Error(`hdiutil attach failed: ${attach.stderr.trim()}`)
      attached = true
      const app = readdirSync(mountDir).find((name) => name.endsWith(".app"))
      if (!app) throw new Error(`no .app bundle found inside ${path.basename(archivePath)}`)
      const copy = await execCmd(["/usr/bin/ditto", path.join(mountDir, app), path.join(extractDir, app)])
      if (copy.exitCode !== 0) throw new Error(`ditto copy from dmg failed: ${copy.stderr.trim()}`)
    } finally {
      if (attached) {
        const detach = await execCmd(["hdiutil", "detach", "-quiet", mountDir])
        if (detach.exitCode !== 0) await execCmd(["hdiutil", "detach", "-force", "-quiet", mountDir])
      }
      rmSync(mountDir, { recursive: true, force: true })
    }
    return
  }
  if (process.platform === "win32" && lower.endsWith(".zip")) {
    const shell = Bun.which("pwsh") ?? "powershell"
    const res = await execCmd(
      [shell, "-NoProfile", "-Command", "Expand-Archive -LiteralPath $env:PR_ZIP -DestinationPath $env:PR_DST -Force"],
      undefined,
      { PR_ZIP: archivePath, PR_DST: extractDir },
    )
    if (res.exitCode !== 0) throw new Error(`Expand-Archive failed: ${res.stderr.trim()}`)
    return
  }
  if (lower.endsWith(".tar.zst")) {
    const tar = process.platform === "win32" ? path.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe") : "tar"
    const res = await execCmd([tar, "-xf", archivePath, "-C", extractDir])
    if (res.exitCode === 0) return
    if (process.platform !== "win32") {
      const pipe = await execCmd(["sh", "-c", 'zstd -dc "$1" | tar -xf - -C "$2"', "--", archivePath, extractDir])
      if (pipe.exitCode === 0) return
      throw new Error(`failed to extract ${path.basename(archivePath)}: ${pipe.stderr.trim()}`)
    }
    throw new Error(`tar -xf failed for ${path.basename(archivePath)}: ${res.stderr.trim()}`)
  }
  throw new Error(`unsupported archive format: ${archivePath}`)
}

async function resolveTagBinary(tag: string, options: Options): Promise<string> {
  const candidates = candidateAssetsForPlatform(process.platform, process.arch)
  if (candidates.length === 0) throw new Error(`unsupported platform/arch for tag download: ${process.platform}/${process.arch}`)
  const safeRepo = options.repo.replace(/[^0-9A-Za-z._-]/g, "_")
  const slotDir = path.join(options.cacheDir, safeRepo, tag, `${process.platform}-${process.arch}`)
  const downloadDir = path.join(slotDir, "dl")
  const extractDir = path.join(slotDir, "app")
  const readyFile = path.join(slotDir, ".ready")

  if (existsSync(readyFile)) {
    const rel = readFileSync(readyFile, "utf8").trim()
    const cached = path.resolve(extractDir, rel)
    if (rel && cached.startsWith(extractDir + path.sep) && existsSync(cached)) return cached
  }

  mkdirSync(downloadDir, { recursive: true })
  const version = tag.replace(/^v/, "")
  const tried: string[] = []
  let archivePath: string | null = null

  for (const asset of candidates) {
    const target = path.join(downloadDir, asset)
    if (existsSync(target) && statSync(target).size > 0) {
      archivePath = target
      break
    }
    tried.push(`gh:${options.repo}@${tag}/${asset}`)
    const gh = await execCmd(["gh", "release", "download", tag, "--repo", options.repo, "--pattern", asset, "--dir", downloadDir, "--clobber"])
    if (gh.exitCode === 0 && existsSync(target) && statSync(target).size > 0) {
      archivePath = target
      break
    }
    if (!options.filesBase) continue
    const url = `${options.filesBase}/${encodeURIComponent(version)}/${asset}`
    tried.push(url)
    const ok = await downloadFile(url, target)
    if (ok && existsSync(target) && statSync(target).size > 0) {
      archivePath = target
      break
    }
  }

  if (!archivePath) {
    const winHint =
      process.platform === "win32"
        ? " (GitHub Releases only ship the Windows setup .exe, which registers shortcuts and closes running copies; this runner requires the portable .zip/.tar.zst from the release files server or --base/--head.)"
        : ""
    throw new Error(`could not download desktop release archive for ${tag}; tried: ${tried.join(", ")}${winHint}`)
  }

  console.error(`[pre-release] extracting ${path.basename(archivePath)} for ${tag}...`)
  await extractArchive(archivePath, extractDir)
  const binary = findDesktopBinary(extractDir)
  if (!binary) throw new Error(`extracted ${path.basename(archivePath)} for ${tag}, but found no desktop executable`)
  await Bun.write(readyFile, path.relative(extractDir, binary))
  return binary
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

export function parseJsonObject(raw: string): Record<string, unknown> | null {
  const trimmed = raw.trim()
  if (!trimmed) return null
  const first = trimmed.indexOf("{")
  const last = trimmed.lastIndexOf("}")
  if (first === -1 || last <= first) return null
  try {
    const parsed: unknown = JSON.parse(trimmed.slice(first, last + 1))
    return isRecord(parsed) ? parsed : null
  } catch {
    return null
  }
}

export function extractEnvelope(stdout: string): MachineReport {
  const lines = stdout.split(/\r?\n/)
  const beginIdx = lines.lastIndexOf(ENVELOPE_BEGIN)
  if (beginIdx === -1) throw new Error(`missing ${ENVELOPE_BEGIN} marker in worker output`)
  const endIdx = lines.indexOf(ENVELOPE_END, beginIdx + 1)
  if (endIdx === -1) throw new Error(`missing ${ENVELOPE_END} marker in worker output`)
  const payload = lines.slice(beginIdx + 1, endIdx).join("\n").trim()
  const parsed: unknown = JSON.parse(payload)
  if (!isRecord(parsed) || typeof parsed.label !== "string" || !Array.isArray(parsed.rows)) {
    throw new Error("worker JSON envelope did not match MachineReport shape")
  }
  return parsed as MachineReport
}

export function classifyVerdictKind(raw: string | undefined | null): SeriesStatus {
  const kind = (raw ?? "").trim().toLowerCase()
  if (kind === "better" || kind === "faster" || kind === "less" || kind === "fewer") return "better"
  if (kind === "same" || kind === "no_worse" || kind === "no worse" || kind === "pass" || kind === "ok") return "pass"
  if (kind === "worse" || kind === "slower" || kind === "more" || kind === "leaks" || kind === "leak") return "worse"
  if (kind === "refused" || kind === "gap" || kind === "parity_gap") return "refused"
  if (kind === "fail" || kind === "failed" || kind === "error") return "failed"
  if (kind === "skipped" || kind === "skip") return "skipped"
  return "inconclusive"
}

function collectCounters(series: StrobeSeries): CounterDelta[] {
  const metrics: StrobeMetricResult[] = []
  if (series.primary) metrics.push(series.primary)
  if (Array.isArray(series.secondaries)) metrics.push(...series.secondaries)
  if (Array.isArray(series.descriptive)) metrics.push(...series.descriptive)
  if (isRecord(series.noworse)) {
    for (const [key, val] of Object.entries(series.noworse)) {
      if (isRecord(val)) metrics.push({ metric: key, ...val })
    }
  }
  const seen = new Set<string>()
  const out: CounterDelta[] = []
  for (const item of metrics) {
    const name = item.metric
    if (!name || seen.has(name)) continue
    const descriptor = KEY_COUNTERS.find((entry) => entry.match.test(name))
    if (!descriptor) continue
    seen.add(name)
    out.push({
      key: name,
      label: descriptor.label,
      base: typeof item.base === "number" ? item.base : null,
      head: typeof item.head === "number" ? item.head : null,
      verdictKind: typeof item.verdict_kind === "string" ? item.verdict_kind : null,
    })
  }
  return out
}

function computeDeltaPct(metric: StrobeMetricResult | null | undefined): number | null {
  if (!metric) return null
  if (metric.relative === true && typeof metric.estimate === "number" && Number.isFinite(metric.estimate)) {
    return metric.estimate * 100
  }
  if (typeof metric.base === "number" && typeof metric.head === "number" && metric.base !== 0) {
    return ((metric.head - metric.base) / metric.base) * 100
  }
  return null
}

function formatRefusal(refusal: StrobeRefusal | null | undefined, scrub: ScrubContext): string | null {
  if (!refusal) return null
  const parts = [refusal.validator, refusal.summary].filter((s): s is string => Boolean(s && s.trim()))
  if (parts.length === 0) return null
  return scrubText(parts.join(": "), scrub)
}

function parseSeriesWarnings(warnings: StrobeWarning[] | undefined, scrub: ScrubContext): string[] {
  if (!Array.isArray(warnings)) return []
  return warnings
    .map((w) => [w.id, w.text].filter(Boolean).join(": "))
    .filter(Boolean)
    .map((s) => scrubText(s, scrub))
}

export function extractSeriesRows(
  suite: string,
  kind: SeriesRow["kind"],
  result: StrobeResult | null,
  exitCode: number,
  fallbackError: string,
  scrub: ScrubContext = defaultScrubContext(),
): SeriesRow[] {
  const expId = typeof result?.id === "string" ? result.id : null
  const list = Array.isArray(result?.series) ? result.series : []
  if (list.length === 0) {
    const status: SeriesStatus =
      exitCode === 4 ? "refused" : exitCode === 124 || exitCode === 130 ? "inconclusive" : "failed"
    const detail = scrubText(
      result?.error ?? (fallbackError.trim() || `strobe exited ${exitCode} with no series output`),
      scrub,
    )
    return [
      {
        suite,
        caseName: suite,
        label: suite,
        kind,
        metric: "—",
        unit: "",
        base: null,
        head: null,
        deltaPct: null,
        verdictKind: exitCode === 124 ? "timeout" : exitCode === 130 ? "stopped" : status,
        status,
        pairs: null,
        expId,
        triageExpId: null,
        counters: [],
        detail,
        hotspots: [],
        warnings: parseSeriesWarnings(result?.warnings, scrub),
      },
    ]
  }

  return list.map((series) => {
    const caseName = series.case ?? series.label ?? suite
    const label = series.label ?? caseName
    const primary = series.primary ?? null
    const counters = collectCounters(series)
    const warnings = parseSeriesWarnings(series.warnings, scrub)
    const details: string[] = []

    const refusalText = formatRefusal(series.refusal, scrub)
    if (refusalText) details.push(refusalText)
    if (series.error) details.push(scrubText(series.error, scrub))

    let verdictKind = primary?.verdict_kind ?? ""
    let status: SeriesStatus

    if (kind === "check") {
      if (series.state === "refused" || (!series.passed && refusalText && !series.error)) {
        verdictKind = verdictKind || "refused"
        status = "refused"
      } else if (series.passed === false || series.state === "fail" || series.error) {
        verdictKind = verdictKind || "failed"
        status = "failed"
      } else {
        verdictKind = verdictKind || "pass"
        status = "pass"
      }
    } else if (series.state === "refused" || (refusalText && !verdictKind)) {
      verdictKind = "refused"
      status = "refused"
    } else if (series.state === "fail" || (series.error && !verdictKind)) {
      verdictKind = "failed"
      status = "failed"
    } else if (!verdictKind) {
      verdictKind = exitCode === 4 ? "refused" : "unclear"
      status = classifyVerdictKind(verdictKind)
    } else {
      status = classifyVerdictKind(verdictKind)
    }

    if (kind === "compare" && exitCode === 5 && status === "pass" && series.decided === false) {
      status = "inconclusive"
      verdictKind = "unclear"
      details.push("marked undecided under --require-verdict")
    }

    if (kind === "compare") {
      const secondaryList = Array.isArray(series.secondaries) ? series.secondaries : []
      for (const sec of secondaryList) {
        if (classifyVerdictKind(sec.verdict_kind) === "worse") {
          status = "worse"
          verdictKind = "worse"
          details.push(`secondary regression: ${sec.metric ?? "metric"} (${sec.verdict_kind})`)
        }
      }
      if (isRecord(series.noworse)) {
        for (const [metricName, entry] of Object.entries(series.noworse)) {
          const vk = typeof entry === "string" ? entry : entry.verdict_kind
          if (classifyVerdictKind(vk) === "worse") {
            status = "worse"
            verdictKind = "worse"
            details.push(`noworse violation: ${metricName} (${vk})`)
          }
        }
      }
      if (suite === "update-restart") {
        for (const counter of counters) {
          if (counter.label === "update.full_dll_hashes" && counter.head !== null && counter.head > (counter.base ?? 0)) {
            status = "worse"
            verdictKind = "worse"
            details.push(`new full-DLL hash (${counter.base ?? 0} -> ${counter.head})`)
          }
        }
      }
    }

    return {
      suite,
      caseName,
      label,
      kind,
      metric: primary?.metric ?? "—",
      unit: primary?.shift?.unit ?? "",
      base: typeof primary?.base === "number" ? primary.base : null,
      head: typeof primary?.head === "number" ? primary.head : null,
      deltaPct: computeDeltaPct(primary),
      verdictKind: verdictKind || status,
      status,
      pairs: typeof series.pairs === "number" ? series.pairs : typeof primary?.n === "number" ? primary.n : null,
      expId,
      triageExpId: null,
      counters,
      detail: details.length > 0 ? details.join("; ") : null,
      hotspots: [],
      warnings,
    }
  })
}

function noworseArgForSuite(suite: string, baseMargin: string): string {
  if (suite === "update-restart") return `${baseMargin},metric.update_full_dll_hashes=0`
  return baseMargin
}

function buildCheckArgs(strobeCmd: string[], suite: string, basePath: string, headPath: string): string[] {
  return [...strobeCmd, "bench", `perf/${suite}.bench.ts`, "--base", `exe:${basePath}`, "--head", `exe:${headPath}`, "--check", "--json", "--progress", "stderr"]
}

function buildCompareArgs(strobeCmd: string[], suite: string, basePath: string, headPath: string, options: Options): string[] {
  const args = [
    ...strobeCmd,
    "bench",
    `perf/${suite}.bench.ts`,
    "--base",
    `exe:${basePath}`,
    "--head",
    `exe:${headPath}`,
    "--pairs",
    String(options.pairs),
    "--noworse",
    noworseArgForSuite(suite, options.noworse),
    "--require-verdict",
    "--unit",
    "ms",
    "--json",
    "--progress",
    "stderr",
  ]
  if (options.maxTime) args.push("--max-time", options.maxTime)
  return args
}

function buildWhyArgs(strobeCmd: string[], suite: string, caseName: string, basePath: string, headPath: string): string[] {
  return [
    ...strobeCmd,
    "bench",
    `perf/${suite}.bench.ts`,
    "--filter",
    caseName,
    "--base",
    `exe:${basePath}`,
    "--head",
    `exe:${headPath}`,
    "--check",
    "--why",
    "always",
    "--json",
    "--progress",
    "stderr",
  ]
}

function buildMemoryProbeArgs(strobeCmd: string[], suite: string, filter: string | undefined, headPath: string): string[] {
  const args = [...strobeCmd, "bench", `perf/${suite}.bench.ts`]
  if (filter) args.push("--filter", filter)
  args.push("--head", `exe:${headPath}`, "--probes", "memory", "--repeat", "10", "--json", "--progress", "stderr")
  return args
}

function buildAaArgs(strobeCmd: string[], suite: string, headPath: string, options: Options): string[] {
  return [
    ...strobeCmd,
    "bench",
    `perf/${suite}.bench.ts`,
    "--aa",
    "--head",
    `exe:${headPath}`,
    "--pairs",
    String(options.pairs),
    "--unit",
    "ms",
    "--json",
    "--progress",
    "stderr",
  ]
}

async function captureHotspots(
  strobeCmd: string[],
  row: SeriesRow,
  basePath: string,
  headPath: string,
  scrub: ScrubContext,
): Promise<{ triageExpId: string | null; lines: string[] }> {
  const why = await execCmd(buildWhyArgs(strobeCmd, row.suite, row.caseName, basePath, headPath), DESKTOP_DIR)
  const parsed = parseJsonObject(why.stdout) as StrobeResult | null
  const triageExpId = typeof parsed?.id === "string" ? parsed.id : null
  const handle = triageExpId ?? row.expId
  if (handle) {
    const query = await execCmd([...strobeCmd, "query", handle, "hotspots", "--top", "10"], DESKTOP_DIR)
    if (query.exitCode === 0 && query.stdout.trim()) {
      const lines = query.stdout
        .split(/\r?\n/)
        .map((line) => scrubText(line.trimEnd(), scrub))
        .filter((line) => line.trim().length > 0)
        .slice(0, 14)
      return { triageExpId, lines }
    }
  }
  const fallback = typeof parsed?.text === "string" ? parsed.text : why.stderr
  const lines = fallback
    .split(/\r?\n/)
    .map((line) => scrubText(line.trimEnd(), scrub))
    .filter((line) => line.trim().length > 0)
    .slice(0, 10)
  return { triageExpId, lines }
}

async function maybeSaveStrobeHtml(
  strobeCmd: string[],
  expId: string | null,
  outDir: string,
  fileName: string,
  saved: string[],
): Promise<void> {
  if (!expId) return
  mkdirSync(outDir, { recursive: true })
  const dest = path.join(outDir, fileName)
  const res = await execCmd([...strobeCmd, "report", expId, "--format", "html", "--out", dest], DESKTOP_DIR)
  if (res.exitCode === 0 && existsSync(dest)) saved.push(fileName)
}

function variantLabel(localPath: string | undefined, tag: string | undefined): string {
  if (tag) return tag
  if (!localPath) return "unknown"
  const normalized = path.basename(localPath.replace(/[\\/]+$/, ""))
  return normalized || "local"
}

async function runWorker(options: Options): Promise<MachineReport> {
  const started = Date.now()
  const label = options.label ?? `${process.platform}-${process.arch}`
  const baseLabel = variantLabel(options.base, options.baseTag)
  const headLabel = variantLabel(options.head, options.headTag)
  const strobeCmd = resolveStrobeCommand(options.strobe)
  let scrub = defaultScrubContext()
  const rows: SeriesRow[] = []
  const skippedSuites: Array<{ suite: string; reason: string }> = []
  const savedHtmlFiles: string[] = []

  const preflight = await collectPreflight(strobeCmd, options, scrub)
  if (preflight.compilerStillBusy.length > 0) {
    rows.push({
      suite: "preflight",
      caseName: "wait-idle",
      label: "preflight · wait-idle",
      kind: "compare",
      metric: "—",
      unit: "",
      base: null,
      head: null,
      deltaPct: null,
      verdictKind: "refused",
      status: "refused",
      pairs: null,
      expId: null,
      triageExpId: null,
      counters: [],
      detail: `compiler(s) still active after ${preflight.compilerWaitSecs}s: ${preflight.compilerStillBusy.join(", ")}`,
      hotspots: [],
      warnings: [],
    })
    return {
      label,
      ok: true,
      error: null,
      preflight,
      baseLabel,
      headLabel,
      rows,
      skippedSuites,
      savedHtmlFiles,
      elapsedMs: Date.now() - started,
      finishedAt: new Date().toISOString(),
    }
  }

  const basePath = options.base ? resolveLocalBinary(options.base) : await resolveTagBinary(options.baseTag!, options)
  const headPath = options.head ? resolveLocalBinary(options.head) : await resolveTagBinary(options.headTag!, options)
  scrub = defaultScrubContext([
    { from: path.dirname(basePath), to: "<base-dir>" },
    { from: path.dirname(headPath), to: "<head-dir>" },
  ])

  const presentSuites: string[] = []
  for (const suite of options.suite) {
    const file = path.join(PERF_DIR, `${suite}.bench.ts`)
    if (existsSync(file)) {
      presentSuites.push(suite)
      continue
    }
    if (!options.suiteExplicit || options.allowMissing) {
      skippedSuites.push({ suite, reason: `perf/${suite}.bench.ts not found` })
      continue
    }
    throw new Error(`requested benchmark file not found: perf/${suite}.bench.ts (pass --allow-missing to skip)`)
  }

  const rawDir = options.worker ? undefined : path.join(options.outDir, "raw")
  if (rawDir) mkdirSync(rawDir, { recursive: true })
  const safeLabel = label.replace(/[^0-9A-Za-z._-]/g, "_")

  for (const suite of presentSuites) {
    console.error(`[pre-release] [${label}] check: ${suite}`)
    const check = await execCmd(buildCheckArgs(strobeCmd, suite, basePath, headPath), DESKTOP_DIR)
    const checkJson = parseJsonObject(check.stdout) as StrobeResult | null
    if (rawDir && check.stdout.trim()) await Bun.write(path.join(rawDir, `${safeLabel}-${suite}-check.json`), check.stdout)
    const checkRows = extractSeriesRows(suite, "check", checkJson, check.exitCode, check.stderr || check.stdout, scrub)

    if (options.checkOnly || check.exitCode === 1 || check.exitCode === 2 || check.exitCode === 3 || check.exitCode === 4 || check.exitCode === 255) {
      rows.push(...checkRows)
      if (!options.checkOnly) console.error(`[pre-release] [${label}] skipping timed run for ${suite} (check exit ${check.exitCode})`)
      continue
    }

    console.error(`[pre-release] [${label}] bench: ${suite} (${options.pairs} pairs, noworse ${noworseArgForSuite(suite, options.noworse)})`)
    const compare = await execCmd(buildCompareArgs(strobeCmd, suite, basePath, headPath, options), DESKTOP_DIR)
    const compareJson = parseJsonObject(compare.stdout) as StrobeResult | null
    if (rawDir && compare.stdout.trim()) await Bun.write(path.join(rawDir, `${safeLabel}-${suite}.json`), compare.stdout)
    const compareRows = extractSeriesRows(suite, "compare", compareJson, compare.exitCode, compare.stderr || compare.stdout, scrub)
    rows.push(...compareRows)

    if (options.saveHtml && !options.worker) {
      const expId = typeof compareJson?.id === "string" ? compareJson.id : null
      await maybeSaveStrobeHtml(strobeCmd, expId, options.outDir, `${safeLabel}-${suite}.html`, savedHtmlFiles)
    }

    if (options.whyOnRegress) {
      for (const row of compareRows) {
        if (row.status !== "worse") continue
        console.error(`[pre-release] [${label}] triage (--why always): ${suite}#${row.caseName}`)
        const triage = await captureHotspots(strobeCmd, row, basePath, headPath, scrub)
        row.triageExpId = triage.triageExpId
        row.hotspots = triage.lines
      }
    }

    if (options.aa) {
      console.error(`[pre-release] [${label}] A/A: ${suite}`)
      const aa = await execCmd(buildAaArgs(strobeCmd, suite, headPath, options), DESKTOP_DIR)
      const aaJson = parseJsonObject(aa.stdout) as StrobeResult | null
      rows.push(...extractSeriesRows(suite, "aa", aaJson, aa.exitCode, aa.stderr || aa.stdout, scrub))
    }
  }

  if (options.memoryProbe) {
    const presentSet = new Set(presentSuites)
    for (const target of MEMORY_PROBE_TARGETS) {
      if (!presentSet.has(target.suite)) continue
      const tag = target.filter ? `${target.suite}#${target.filter}` : target.suite
      console.error(`[pre-release] [${label}] memory probe: ${tag}`)
      const mem = await execCmd(buildMemoryProbeArgs(strobeCmd, target.suite, target.filter, headPath), DESKTOP_DIR)
      const memJson = parseJsonObject(mem.stdout) as StrobeResult | null
      if (rawDir && mem.stdout.trim()) {
        await Bun.write(path.join(rawDir, `${safeLabel}-${target.suite}-memory.json`), mem.stdout)
      }
      rows.push(...extractSeriesRows(target.suite, "memory", memJson, mem.exitCode, mem.stderr || mem.stdout, scrub))
    }
  }

  return {
    label,
    ok: true,
    error: null,
    preflight,
    baseLabel,
    headLabel,
    rows,
    skippedSuites,
    savedHtmlFiles,
    elapsedMs: Date.now() - started,
    finishedAt: new Date().toISOString(),
  }
}

export function summarizeRun(machines: MachineReport[]): Summary {
  const regressions: Summary["regressions"] = []
  const failures: Summary["failures"] = []
  const inconclusive: Summary["inconclusive"] = []
  const refused: Summary["refused"] = []
  const skipped: Summary["skipped"] = []
  let passed = 0
  let better = 0
  let totalEvaluated = 0

  for (const machine of machines) {
    if (!machine.ok) {
      failures.push({ machine: machine.label, suite: "worker", detail: machine.error ?? "worker failed" })
    }
    for (const item of machine.skippedSuites) {
      skipped.push({ machine: machine.label, suite: item.suite, reason: item.reason })
    }
    for (const row of machine.rows) {
      if (row.kind === "aa") continue
      totalEvaluated++
      if (row.status === "worse") regressions.push({ machine: machine.label, row })
      else if (row.status === "failed") failures.push({ machine: machine.label, suite: `${row.suite}#${row.caseName}`, detail: row.detail ?? "failed" })
      else if (row.status === "refused") refused.push({ machine: machine.label, row })
      else if (row.status === "inconclusive") inconclusive.push({ machine: machine.label, row })
      else if (row.status === "better") better++
      else if (row.status === "pass") passed++
    }
  }

  if (regressions.length > 0 || failures.length > 0) {
    return { verdict: "BLOCK", exitCode: 1, regressions, failures, inconclusive, refused, skipped, passed, better, totalEvaluated }
  }
  if (totalEvaluated === 0) {
    failures.push({ machine: "coordinator", suite: "suite", detail: "no benchmark series were executed" })
    return { verdict: "BLOCK", exitCode: 1, regressions, failures, inconclusive, refused, skipped, passed, better, totalEvaluated }
  }
  if (inconclusive.length > 0 || refused.length > 0) {
    return { verdict: "INCONCLUSIVE", exitCode: 2, regressions, failures, inconclusive, refused, skipped, passed, better, totalEvaluated }
  }
  return { verdict: "SHIP", exitCode: 0, regressions, failures, inconclusive, refused, skipped, passed, better, totalEvaluated }
}

function formatNumber(value: number | null, unit: string): string {
  if (value === null || !Number.isFinite(value)) return "—"
  const abs = Math.abs(value)
  const formatted = Number.isInteger(value) ? String(value) : abs >= 100 ? value.toFixed(1) : abs >= 1 ? value.toFixed(2) : value.toFixed(3)
  return unit ? `${formatted} ${unit}` : formatted
}

function formatDelta(deltaPct: number | null): string {
  if (deltaPct === null || !Number.isFinite(deltaPct)) return "—"
  const sign = deltaPct > 0 ? "+" : ""
  return `${sign}${deltaPct.toFixed(2)}%`
}

function formatDuration(ms: number): string {
  const secs = Math.round(ms / 1000)
  if (secs < 60) return `${secs}s`
  const mins = Math.floor(secs / 60)
  const rem = secs % 60
  return `${mins}m ${rem}s`
}

function statusTag(row: SeriesRow): string {
  if (row.status === "worse") return `**${row.verdictKind.toUpperCase()}**`
  if (row.status === "failed") return "**FAIL**"
  if (row.status === "refused") return "REFUSED"
  if (row.status === "inconclusive") return row.verdictKind.toUpperCase()
  return row.verdictKind
}

function bannerText(report: CombinedReport): string {
  const s = report.summary
  if (s.verdict === "SHIP") {
    if (report.checkOnly) return `SHIP (check-only) — ${s.totalEvaluated} passed`
    return `SHIP — ${s.better} better, ${s.passed} pass, 0 regressions`
  }
  if (s.verdict === "BLOCK") {
    const parts: string[] = []
    if (s.regressions.length > 0) parts.push(`${s.regressions.length} REGRESSION${s.regressions.length === 1 ? "" : "S"}`)
    if (s.failures.length > 0) parts.push(`${s.failures.length} FAILURE${s.failures.length === 1 ? "" : "S"}`)
    return `BLOCK — ${parts.join(", ")}`
  }
  return `INCONCLUSIVE — ${s.inconclusive.length} UNDECIDED, ${s.refused.length} REFUSED`
}

function escapeMd(text: string): string {
  return text.replace(/\|/g, "\\|").replace(/\r?\n/g, " ")
}

function buildMatrix(machines: MachineReport[]): Array<{ key: string; workload: string; metric: string; cells: Map<string, SeriesRow> }> {
  const rows = new Map<string, { key: string; workload: string; metric: string; cells: Map<string, SeriesRow> }>()
  for (const machine of machines) {
    for (const row of machine.rows) {
      if (row.kind !== "compare" && row.kind !== "check") continue
      const workload = `${row.suite} / ${row.label}`
      const key = `${row.kind}|${workload}|${row.metric}`
      let entry = rows.get(key)
      if (!entry) {
        entry = { key, workload, metric: row.metric, cells: new Map() }
        rows.set(key, entry)
      }
      entry.cells.set(machine.label, row)
    }
  }
  return [...rows.values()]
}

export function renderMarkdown(report: CombinedReport): string {
  const lines: string[] = [
    PR_COMMENT_MARKER,
    `## ${bannerText(report)}`,
    "",
    `- **Compare:** \`${report.baseLabel}\` -> \`${report.headLabel}\` (${report.repo})`,
    `- **Rigor:** \`${report.preset}\` (${report.pairs} pairs, \`--noworse ${report.noworse}\`${report.checkOnly ? ", check-only" : ""})`,
    `- **Machines:** ${report.machines.map((m) => `\`${m.label}\``).join(", ")} (local bare-metal only; never run on shared CI runners)`,
    `- **Generated:** ${report.generatedAt}`,
    "",
  ]

  const matrix = buildMatrix(report.machines)
  if (matrix.length > 0) {
    lines.push("### Comparison matrix", "")
    const headers = ["Workload", "Metric", ...report.machines.map((m) => m.label)]
    lines.push(`| ${headers.map(escapeMd).join(" | ")} |`)
    lines.push(`| ${headers.map(() => "---").join(" | ")} |`)
    for (const item of matrix) {
      const cells = report.machines.map((m) => {
        const row = item.cells.get(m.label)
        if (!row) return "—"
        const values = `${formatNumber(row.base, row.unit)} -> ${formatNumber(row.head, row.unit)} (${formatDelta(row.deltaPct)})`
        const counterText = row.counters
          .map((c) => `${c.label}: ${formatNumber(c.base, "")}->${formatNumber(c.head, "")}`)
          .join(", ")
        return escapeMd(counterText ? `${values} · ${statusTag(row)} · ${counterText}` : `${values} · ${statusTag(row)}`)
      })
      lines.push(`| ${escapeMd(item.workload)} | \`${escapeMd(item.metric)}\` | ${cells.join(" | ")} |`)
    }
    lines.push("")
  }

  const counterRows: Array<{ machine: string; workload: string; counter: CounterDelta }> = []
  for (const machine of report.machines) {
    for (const row of machine.rows) {
      for (const counter of row.counters) {
        counterRows.push({ machine: machine.label, workload: `${row.suite} / ${row.caseName}`, counter })
      }
    }
  }
  if (counterRows.length > 0) {
    lines.push("### Key exact counters", "")
    lines.push("| Machine | Workload | Counter | Base | Head | Verdict |")
    lines.push("| --- | --- | --- | --- | --- | --- |")
    for (const item of counterRows) {
      lines.push(
        `| ${escapeMd(item.machine)} | ${escapeMd(item.workload)} | \`${escapeMd(item.counter.label)}\` | ${formatNumber(item.counter.base, "")} | ${formatNumber(item.counter.head, "")} | ${escapeMd(item.counter.verdictKind ?? "—")} |`,
      )
    }
    lines.push("")
  }

  if (report.summary.regressions.length > 0) {
    lines.push("### Regressions", "")
    for (const { machine, row } of report.summary.regressions) {
      lines.push(
        `- **${escapeMd(machine)} — ${escapeMd(row.suite)} / ${escapeMd(row.label)}** (\`${escapeMd(row.metric)}\`): ${formatNumber(row.base, row.unit)} -> ${formatNumber(row.head, row.unit)} (${formatDelta(row.deltaPct)}) · \`${row.verdictKind}\``,
      )
      if (row.detail) lines.push(`  - Detail: ${escapeMd(row.detail)}`)
      const drillId = row.triageExpId ?? row.expId
      if (drillId) {
        const cmds = [`strobe query ${drillId} insights`, `strobe query ${drillId} hotspots --top 20`, `strobe open ${drillId}/head`]
        lines.push(`  - Drill down: ${cmds.map((c) => `\`${c}\``).join(" · ")}`)
      }
      if (row.hotspots.length > 0) {
        lines.push("  ```text", ...row.hotspots.map((line) => `  ${line}`), "  ```")
      }
    }
    lines.push("")
  }

  if (report.summary.failures.length > 0) {
    lines.push("### Failures", "")
    for (const fail of report.summary.failures) {
      lines.push(`- **${escapeMd(fail.machine)} — ${escapeMd(fail.suite)}:** ${escapeMd(fail.detail)}`)
    }
    lines.push("")
  }

  const memoryRows = report.machines.flatMap((m) => m.rows.filter((r) => r.kind === "memory").map((row) => ({ machine: m.label, row })))
  if (memoryRows.length > 0) {
    lines.push("### Memory leak checks (`--probes memory`)", "")
    lines.push("| Machine | Workload | Metric | Head | Verdict | Detail |")
    lines.push("| --- | --- | --- | --- | --- | --- |")
    for (const { machine, row } of memoryRows) {
      lines.push(
        `| ${escapeMd(machine)} | ${escapeMd(row.suite)} / ${escapeMd(row.label)} | \`${escapeMd(row.metric)}\` | ${formatNumber(row.head, row.unit)} | ${statusTag(row)} | ${escapeMd(row.detail ?? "—")} |`,
      )
    }
    lines.push("")
  }

  const { refused, inconclusive, skipped } = report.summary
  if (refused.length > 0 || inconclusive.length > 0 || skipped.length > 0) {
    lines.push("### Refused / inconclusive / skipped", "")
    lines.push("| Machine | Workload | State | Reason |")
    lines.push("| --- | --- | --- | --- |")
    for (const { machine, row } of refused) {
      lines.push(`| ${escapeMd(machine)} | ${escapeMd(row.suite)} / ${escapeMd(row.label)} | refused | ${escapeMd(row.detail ?? "refused")} |`)
    }
    for (const { machine, row } of inconclusive) {
      lines.push(`| ${escapeMd(machine)} | ${escapeMd(row.suite)} / ${escapeMd(row.label)} | ${escapeMd(row.verdictKind)} | ${escapeMd(row.detail ?? "undecided — re-run quieter or increase --pairs")} |`)
    }
    for (const item of skipped) {
      lines.push(`| ${escapeMd(item.machine)} | ${escapeMd(item.suite)} | skipped | ${escapeMd(item.reason)} |`)
    }
    lines.push("")
  }

  const aaRows = report.machines.flatMap((m) => m.rows.filter((r) => r.kind === "aa").map((row) => ({ machine: m.label, row })))
  if (aaRows.length > 0) {
    lines.push("### A/A sanity checks", "")
    lines.push("| Machine | Workload | Metric | Delta | Verdict |")
    lines.push("| --- | --- | --- | --- | --- |")
    for (const { machine, row } of aaRows) {
      lines.push(`| ${escapeMd(machine)} | ${escapeMd(row.suite)} / ${escapeMd(row.label)} | \`${escapeMd(row.metric)}\` | ${formatDelta(row.deltaPct)} | ${escapeMd(row.verdictKind)} |`)
    }
    lines.push("")
  }

  lines.push("<details>", "<summary>Machines &amp; preflight</summary>", "")
  lines.push("| Machine | OS / Arch | CPU | RAM | Free disk | Strobe | Elapsed | Notes |")
  lines.push("| --- | --- | --- | --- | --- | --- | --- | --- |")
  for (const m of report.machines) {
    const p = m.preflight
    if (!p) {
      lines.push(`| ${escapeMd(m.label)} | — | — | — | — | — | ${formatDuration(m.elapsedMs)} | ${escapeMd(m.error ?? "no preflight")} |`)
      continue
    }
    const notes: string[] = [...p.strobeWarnings]
    if (p.compilerWaitSecs > 0) notes.push(`waited ${p.compilerWaitSecs}s for compiler`)
    if (p.compilerStillBusy.length > 0) notes.push(`busy: ${p.compilerStillBusy.join(", ")}`)
    lines.push(
      `| ${escapeMd(m.label)} | ${p.platform}/${p.arch} (${escapeMd(p.osRelease)}) | ${escapeMd(p.cpuModel)} (${p.cpuCount}) | ${p.ramGiB} GiB | ${p.freeDiskGiB === null ? "—" : `${p.freeDiskGiB} GiB`} | ${escapeMd(p.strobeVersion ?? "unknown")} | ${formatDuration(m.elapsedMs)} | ${escapeMd(notes.join("; ") || "ok")} |`,
    )
  }
  lines.push("", "</details>", "")
  return lines.join("\n")
}

function escapeHtml(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;")
}

function pillClass(status: SeriesStatus): string {
  if (status === "better") return "pill better"
  if (status === "pass") return "pill pass"
  if (status === "worse" || status === "failed") return "pill worse"
  if (status === "refused" || status === "inconclusive") return "pill warn"
  return "pill skip"
}

export function renderHtml(report: CombinedReport): string {
  const bannerClass = report.summary.verdict === "SHIP" ? "ship" : report.summary.verdict === "BLOCK" ? "block" : "warn"
  const matrix = buildMatrix(report.machines)

  const matrixHtml = matrix
    .map((item) => {
      const cells = report.machines
        .map((m) => {
          const row = item.cells.get(m.label)
          if (!row) return "<td>—</td>"
          const counters = row.counters
            .map((c) => `<div class="sub">${escapeHtml(c.label)}: ${escapeHtml(formatNumber(c.base, ""))} → ${escapeHtml(formatNumber(c.head, ""))}</div>`)
            .join("")
          return `<td><div class="val">${escapeHtml(formatNumber(row.base, row.unit))} → ${escapeHtml(formatNumber(row.head, row.unit))}</div><div class="meta">${escapeHtml(formatDelta(row.deltaPct))} <span class="${pillClass(row.status)}">${escapeHtml(row.verdictKind)}</span></div>${counters}</td>`
        })
        .join("")
      return `<tr><td>${escapeHtml(item.workload)}</td><td><code>${escapeHtml(item.metric)}</code></td>${cells}</tr>`
    })
    .join("")

  const regressionsHtml = report.summary.regressions
    .map(({ machine, row }) => {
      const drillId = row.triageExpId ?? row.expId
      const drill = drillId
        ? `<div class="cmds"><code>strobe query ${escapeHtml(drillId)} insights</code> <code>strobe query ${escapeHtml(drillId)} hotspots --top 20</code> <code>strobe open ${escapeHtml(drillId)}/head</code></div>`
        : ""
      const pre = row.hotspots.length > 0 ? `<pre>${escapeHtml(row.hotspots.join("\n"))}</pre>` : ""
      const detail = row.detail ? `<p class="sub">${escapeHtml(row.detail)}</p>` : ""
      return `<article class="card"><h4>${escapeHtml(machine)} — ${escapeHtml(row.suite)} / ${escapeHtml(row.label)} <code>${escapeHtml(row.metric)}</code></h4><p>${escapeHtml(formatNumber(row.base, row.unit))} → ${escapeHtml(formatNumber(row.head, row.unit))} (<strong>${escapeHtml(formatDelta(row.deltaPct))}</strong>) <span class="${pillClass(row.status)}">${escapeHtml(row.verdictKind)}</span></p>${detail}${drill}${pre}</article>`
    })
    .join("")

  const memoryHtml = report.machines
    .flatMap((m) =>
      m.rows
        .filter((r) => r.kind === "memory")
        .map(
          (row) =>
            `<tr><td>${escapeHtml(m.label)}</td><td>${escapeHtml(row.suite)} / ${escapeHtml(row.label)}</td><td><code>${escapeHtml(row.metric)}</code></td><td>${escapeHtml(formatNumber(row.head, row.unit))}</td><td><span class="${pillClass(row.status)}">${escapeHtml(row.verdictKind)}</span></td><td>${escapeHtml(row.detail ?? "—")}</td></tr>`,
        ),
    )
    .join("")

  const caveats = [
    ...report.summary.failures.map((f) => `<tr><td>${escapeHtml(f.machine)}</td><td>${escapeHtml(f.suite)}</td><td><span class="pill worse">failed</span></td><td>${escapeHtml(f.detail)}</td></tr>`),
    ...report.summary.refused.map(({ machine, row }) => `<tr><td>${escapeHtml(machine)}</td><td>${escapeHtml(row.suite)} / ${escapeHtml(row.label)}</td><td><span class="pill warn">refused</span></td><td>${escapeHtml(row.detail ?? "refused")}</td></tr>`),
    ...report.summary.inconclusive.map(({ machine, row }) => `<tr><td>${escapeHtml(machine)}</td><td>${escapeHtml(row.suite)} / ${escapeHtml(row.label)}</td><td><span class="pill warn">${escapeHtml(row.verdictKind)}</span></td><td>${escapeHtml(row.detail ?? "undecided")}</td></tr>`),
    ...report.summary.skipped.map((s) => `<tr><td>${escapeHtml(s.machine)}</td><td>${escapeHtml(s.suite)}</td><td><span class="pill skip">skipped</span></td><td>${escapeHtml(s.reason)}</td></tr>`),
  ].join("")

  const preflightRows = report.machines
    .map((m) => {
      const p = m.preflight
      if (!p) return `<tr><td>${escapeHtml(m.label)}</td><td colspan="5">${escapeHtml(m.error ?? "no preflight")}</td><td>${escapeHtml(formatDuration(m.elapsedMs))}</td></tr>`
      const notes = [...p.strobeWarnings, ...(p.compilerWaitSecs > 0 ? [`waited ${p.compilerWaitSecs}s`] : [])].join("; ") || "ok"
      return `<tr><td>${escapeHtml(m.label)}</td><td>${escapeHtml(`${p.platform}/${p.arch}`)}</td><td>${escapeHtml(p.cpuModel)} (${p.cpuCount})</td><td>${p.ramGiB} GiB</td><td>${p.freeDiskGiB === null ? "—" : `${p.freeDiskGiB} GiB`}</td><td>${escapeHtml(p.strobeVersion ?? "unknown")}</td><td>${escapeHtml(formatDuration(m.elapsedMs))} · ${escapeHtml(notes)}</td></tr>`
    })
    .join("")

  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>${escapeHtml(bannerText(report))}</title>
<style>
  :root { color-scheme: light dark; --bg: #0f1115; --fg: #e7e9ee; --muted: #9aa3b2; --panel: #171a21; --border: #262b36; --ship: #1f7a4c; --block: #a62639; --warn: #9a6700; --skip: #4b5563; }
  @media (prefers-color-scheme: light) { :root { --bg: #f8f9fb; --fg: #111827; --muted: #4b5563; --panel: #ffffff; --border: #e5e7eb; } }
  body { margin: 0; font: 14px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; background: var(--bg); color: var(--fg); }
  main { max-width: 1200px; margin: 0 auto; padding: 24px; }
  .banner { padding: 18px 22px; border-radius: 10px; color: #fff; margin-bottom: 18px; }
  .banner.ship { background: var(--ship); } .banner.block { background: var(--block); } .banner.warn { background: var(--warn); }
  .banner h1 { margin: 0 0 6px; font-size: 20px; }
  .banner p { margin: 0; opacity: 0.92; font-size: 13px; }
  .chips { display: flex; flex-wrap: wrap; gap: 10px; margin-bottom: 20px; }
  .chip { background: var(--panel); border: 1px solid var(--border); border-radius: 8px; padding: 8px 12px; font-size: 13px; }
  h2 { font-size: 16px; margin: 24px 0 10px; }
  table { width: 100%; border-collapse: collapse; background: var(--panel); border: 1px solid var(--border); border-radius: 8px; overflow: hidden; }
  th, td { padding: 9px 12px; border-bottom: 1px solid var(--border); text-align: left; vertical-align: top; }
  th { font-weight: 600; font-size: 12px; text-transform: uppercase; letter-spacing: 0.03em; color: var(--muted); }
  tr:last-child td { border-bottom: 0; }
  code { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 12px; }
  pre { margin: 8px 0 0; padding: 10px 12px; background: var(--bg); border: 1px solid var(--border); border-radius: 6px; overflow-x: auto; font-size: 12px; }
  .pill { display: inline-block; padding: 1px 7px; border-radius: 999px; font-size: 11px; font-weight: 600; color: #fff; }
  .pill.better, .pill.pass { background: var(--ship); } .pill.worse { background: var(--block); } .pill.warn { background: var(--warn); } .pill.skip { background: var(--skip); }
  .sub, .meta { color: var(--muted); font-size: 12px; margin-top: 2px; }
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 8px; padding: 12px 16px; margin-bottom: 12px; }
  .card h4 { margin: 0 0 6px; }
  .cmds { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 6px; }
  .cmds code { background: var(--bg); padding: 2px 6px; border-radius: 4px; border: 1px solid var(--border); }
</style>
</head>
<body>
<main>
  <section class="banner ${bannerClass}">
    <h1>${escapeHtml(bannerText(report))}</h1>
    <p>${escapeHtml(report.baseLabel)} → ${escapeHtml(report.headLabel)} · ${escapeHtml(report.repo)} · ${escapeHtml(report.preset)} (${report.pairs} pairs, --noworse ${escapeHtml(report.noworse)}) · local bare-metal only · ${escapeHtml(report.generatedAt)}</p>
  </section>
  <section class="chips">
    <div class="chip"><strong>${report.summary.better}</strong> better</div>
    <div class="chip"><strong>${report.summary.passed}</strong> pass</div>
    <div class="chip"><strong>${report.summary.regressions.length}</strong> regressions</div>
    <div class="chip"><strong>${report.summary.failures.length}</strong> failures</div>
    <div class="chip"><strong>${report.summary.inconclusive.length}</strong> undecided</div>
    <div class="chip"><strong>${report.summary.refused.length}</strong> refused</div>
    <div class="chip"><strong>${report.summary.skipped.length}</strong> skipped</div>
  </section>
  ${matrixHtml ? `<h2>Comparison matrix</h2><table><thead><tr><th>Workload</th><th>Metric</th>${report.machines.map((m) => `<th>${escapeHtml(m.label)}</th>`).join("")}</tr></thead><tbody>${matrixHtml}</tbody></table>` : ""}
  ${regressionsHtml ? `<h2>Regressions</h2>${regressionsHtml}` : ""}
  ${memoryHtml ? `<h2>Memory leak checks</h2><table><thead><tr><th>Machine</th><th>Workload</th><th>Metric</th><th>Head</th><th>Verdict</th><th>Detail</th></tr></thead><tbody>${memoryHtml}</tbody></table>` : ""}
  ${caveats ? `<h2>Failures / refused / inconclusive / skipped</h2><table><thead><tr><th>Machine</th><th>Workload</th><th>State</th><th>Detail</th></tr></thead><tbody>${caveats}</tbody></table>` : ""}
  <h2>Machines &amp; preflight</h2>
  <table><thead><tr><th>Machine</th><th>OS / Arch</th><th>CPU</th><th>RAM</th><th>Free disk</th><th>Strobe</th><th>Elapsed &amp; notes</th></tr></thead><tbody>${preflightRows}</tbody></table>
</main>
</body>
</html>
`
}

async function runRemoteMachine(host: string, options: Options): Promise<MachineReport> {
  const started = Date.now()
  const workerArgs = buildWorkerArgs(options, host)
  const invocation = buildRemoteInvocation(options.remoteCmd!, host, workerArgs)
  console.error(`[pre-release] launching ${host}: ${formatCommand(invocation)}`)
  const res = await execCmd(invocation)
  if (res.stderr.trim()) {
    for (const line of res.stderr.split(/\r?\n/)) {
      if (line.trim()) console.error(`[${host}] ${line}`)
    }
  }
  const scrub = defaultScrubContext()
  try {
    return extractEnvelope(res.stdout)
  } catch (error) {
    return {
      label: host,
      ok: false,
      error: scrubText(`remote exit ${res.exitCode}: ${error instanceof Error ? error.message : String(error)}`, scrub),
      preflight: null,
      baseLabel: variantLabel(options.base, options.baseTag),
      headLabel: variantLabel(options.head, options.headTag),
      rows: [],
      skippedSuites: [],
      savedHtmlFiles: [],
      elapsedMs: Date.now() - started,
      finishedAt: new Date().toISOString(),
    }
  }
}

async function postPrComment(repo: string, prNumber: number, markdownPath: string): Promise<void> {
  const list = await execCmd(["gh", "api", `repos/${repo}/issues/${prNumber}/comments`, "--paginate", "--slurp", "--jq", "add"])
  let existingId: number | null = null
  if (list.exitCode === 0) {
    try {
      const parsed: unknown = JSON.parse(list.stdout)
      if (Array.isArray(parsed)) {
        for (const item of parsed) {
          if (isRecord(item) && typeof item.id === "number" && typeof item.body === "string" && item.body.includes(PR_COMMENT_MARKER)) {
            existingId = item.id
          }
        }
      }
    } catch {
      existingId = null
    }
  }
  if (existingId !== null) {
    const update = await execCmd(["gh", "api", "-X", "PATCH", `repos/${repo}/issues/comments/${existingId}`, "-F", `body=@${markdownPath}`])
    if (update.exitCode !== 0) throw new Error(`failed to update PR comment #${existingId}: ${update.stderr.trim()}`)
    console.error(`[pre-release] updated PR #${prNumber} comment ${existingId}`)
    return
  }
  const create = await execCmd(["gh", "pr", "comment", String(prNumber), "--repo", repo, "--body-file", markdownPath])
  if (create.exitCode !== 0) throw new Error(`failed to post PR #${prNumber} comment: ${create.stderr.trim()}`)
  console.error(`[pre-release] posted comment on PR #${prNumber}`)
}

function printDryRun(options: Options): void {
  const baseLabel = variantLabel(options.base, options.baseTag)
  const headLabel = variantLabel(options.head, options.headTag)
  console.log("Pre-release performance regression plan (dry run)")
  console.log(`  compare:  ${baseLabel} -> ${headLabel} (${options.repo})`)
  console.log(`  rigor:    ${options.preset} (pairs=${options.pairs}, noworse=${options.noworse}, why=${options.whyOnRegress}, memoryProbe=${options.memoryProbe}, aa=${options.aa}, checkOnly=${options.checkOnly})`)
  console.log(`  out:      ${options.outDir}`)
  console.log(`  waitIdle: ${options.waitIdle}s`)
  console.log("  note:     dedicated local bare-metal machines only (never run Strobe on shared CI runners)")
  console.log("")

  if (options.machines.length > 0 && !options.worker) {
    console.log(`Machines (${options.machines.length}, parallel coordinator):`)
    for (const host of options.machines) {
      const invocation = buildRemoteInvocation(options.remoteCmd!, host, buildWorkerArgs(options, host))
      console.log(`  [${host}] ${formatCommand(invocation)}`)
    }
    console.log("")
  }

  const strobeCmd = resolveStrobeCommand(options.strobe)
  const basePlaceholder = options.base ?? `<cache>/${options.baseTag}/opencode-desktop`
  const headPlaceholder = options.head ?? `<cache>/${options.headTag}/opencode-desktop`
  const label = options.label ?? `${process.platform}-${process.arch}`
  console.log(`Per-worker commands (example on ${label}, cwd=packages/desktop):`)
  if (options.baseTag || options.headTag) {
    const assets = candidateAssetsForPlatform(process.platform, process.arch)
    console.log(`  [download] assets tried in order: ${assets.join(", ")} (gh release download -> ${options.filesBase ?? "none"})`)
  }
  const present: string[] = []
  for (const suite of options.suite) {
    const exists = existsSync(path.join(PERF_DIR, `${suite}.bench.ts`))
    if (!exists) {
      const note = !options.suiteExplicit || options.allowMissing ? "missing — would skip" : "missing — would fail without --allow-missing"
      console.log(`  [skip]     perf/${suite}.bench.ts (${note})`)
      continue
    }
    present.push(suite)
    console.log(`  [check]    ${formatCommand(buildCheckArgs(strobeCmd, suite, basePlaceholder, headPlaceholder))}`)
    if (!options.checkOnly) {
      console.log(`  [compare]  ${formatCommand(buildCompareArgs(strobeCmd, suite, basePlaceholder, headPlaceholder, options))}`)
      if (options.whyOnRegress) {
        console.log(`  [triage]   ${formatCommand(buildWhyArgs(strobeCmd, suite, "<worse-case>", basePlaceholder, headPlaceholder))}`)
      }
      if (options.aa) {
        console.log(`  [aa]       ${formatCommand(buildAaArgs(strobeCmd, suite, headPlaceholder, options))}`)
      }
    }
  }
  if (options.suite.includes("update-restart") && !options.checkOnly) {
    console.log(`  [note]     update-restart enforces --noworse ${noworseArgForSuite("update-restart", options.noworse)} (0 new full-DLL hashes)`)
  }
  if (options.memoryProbe) {
    for (const target of MEMORY_PROBE_TARGETS) {
      if (!options.suite.includes(target.suite)) continue
      const marker = present.includes(target.suite) ? "" : " (when present)"
      console.log(`  [memory]   ${formatCommand(buildMemoryProbeArgs(strobeCmd, target.suite, target.filter, headPlaceholder))}${marker}`)
    }
  }
  if (options.postPr) {
    console.log(`  [post-pr]  would post/update comment on ${options.repo}#${options.postPr}`)
  }
}

async function main(): Promise<number> {
  const options = parseArgs(process.argv.slice(2))
  if (options.help) {
    console.log(usageText())
    return 0
  }
  if (options.dryRun) {
    printDryRun(options)
    return 0
  }

  if (options.worker) {
    let report: MachineReport
    try {
      report = await runWorker(options)
    } catch (error) {
      report = {
        label: options.label ?? `${process.platform}-${process.arch}`,
        ok: false,
        error: scrubText(error instanceof Error ? error.message : String(error)),
        preflight: null,
        baseLabel: variantLabel(options.base, options.baseTag),
        headLabel: variantLabel(options.head, options.headTag),
        rows: [],
        skippedSuites: [],
        savedHtmlFiles: [],
        elapsedMs: 0,
        finishedAt: new Date().toISOString(),
      }
    }
    const serialized = JSON.stringify(report)
    if (options.jsonOut) {
      mkdirSync(path.dirname(path.resolve(options.jsonOut)), { recursive: true })
      await Bun.write(options.jsonOut, serialized)
    }
    console.log(ENVELOPE_BEGIN)
    console.log(serialized)
    console.log(ENVELOPE_END)
    return summarizeRun([report]).exitCode
  }

  let machines: MachineReport[]
  if (options.machines.length > 0) {
    const settled = await Promise.allSettled(options.machines.map((host) => runRemoteMachine(host, options)))
    machines = settled.map((entry, idx) => {
      if (entry.status === "fulfilled") return entry.value
      return {
        label: options.machines[idx]!,
        ok: false,
        error: scrubText(String(entry.reason)),
        preflight: null,
        baseLabel: variantLabel(options.base, options.baseTag),
        headLabel: variantLabel(options.head, options.headTag),
        rows: [],
        skippedSuites: [],
        savedHtmlFiles: [],
        elapsedMs: 0,
        finishedAt: new Date().toISOString(),
      }
    })
  } else {
    try {
      machines = [await runWorker(options)]
    } catch (error) {
      machines = [
        {
          label: options.label ?? `${process.platform}-${process.arch}`,
          ok: false,
          error: scrubText(error instanceof Error ? error.message : String(error)),
          preflight: null,
          baseLabel: variantLabel(options.base, options.baseTag),
          headLabel: variantLabel(options.head, options.headTag),
          rows: [],
          skippedSuites: [],
          savedHtmlFiles: [],
          elapsedMs: 0,
          finishedAt: new Date().toISOString(),
        },
      ]
    }
  }

  const combined: CombinedReport = {
    version: 1,
    generatedAt: new Date().toISOString(),
    preset: options.preset,
    checkOnly: options.checkOnly,
    baseLabel: variantLabel(options.base, options.baseTag),
    headLabel: variantLabel(options.head, options.headTag),
    repo: options.repo,
    pairs: options.pairs,
    noworse: options.noworse,
    machines,
    summary: summarizeRun(machines),
  }

  mkdirSync(options.outDir, { recursive: true })
  const mdPath = path.join(options.outDir, "report.md")
  const htmlPath = path.join(options.outDir, "report.html")
  const jsonPath = path.join(options.outDir, "report.json")
  const markdown = renderMarkdown(combined)
  await Promise.all([
    Bun.write(mdPath, markdown),
    Bun.write(htmlPath, renderHtml(combined)),
    Bun.write(jsonPath, JSON.stringify(combined, null, 2)),
  ])
  if (options.jsonOut) {
    mkdirSync(path.dirname(path.resolve(options.jsonOut)), { recursive: true })
    await Bun.write(options.jsonOut, JSON.stringify(combined, null, 2))
  }
  if (options.postPr) await postPrComment(options.repo, options.postPr, mdPath)

  console.log(markdown)
  console.error(`[pre-release] reports written to ${options.outDir} (exit ${combined.summary.exitCode}: ${combined.summary.verdict})`)
  return combined.summary.exitCode
}

if (import.meta.main) {
  main()
    .then((code) => process.exit(code))
    .catch((error) => {
      console.error(`pre-release: ${error instanceof Error ? error.message : String(error)}`)
      process.exit(1)
    })
}
