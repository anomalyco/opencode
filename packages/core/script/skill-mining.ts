#!/usr/bin/env bun
/**
 * Mines local coding-agent history for workflows that repeat across sessions.
 *
 * Reads tool-call traces from opencode's own database, Claude Code transcripts and Codex transcripts, normalizes
 * them into action tokens (`$ git commit`, `edit`, `$ xcodebuild test`) and reports:
 *   - commands the agent runs in many sessions, and how often its first attempt in a session fails
 *   - multi-step sequences that recur across sessions (skill candidates)
 *
 * Nothing leaves the machine. Usage:
 *   bun script/skill-mining.ts [--source opencode,claude,codex] [--min-sessions 3] [--out report.json]
 */
import { Database } from "bun:sqlite"
import { Glob } from "bun"
import os from "os"
import { SkillMining } from "../src/skill/mining.js"
import path from "path"

type Event = {
  readonly tool: string
  readonly input: unknown
  /** The call ran and failed (non-zero exit, tool error). */
  error: boolean
  /** The call never ran: the user, a safety check or a permission classifier refused it. */
  denied: boolean
}

type Trace = {
  readonly source: "opencode" | "claude" | "codex"
  readonly session: string
  readonly project: string
  /** When the session started, epoch milliseconds. */
  readonly start: number
  readonly events: Event[]
  /** Text of every skill loaded in this session, by skill name, as it was injected into the conversation. */
  readonly skills: Record<string, string>
}

const PROMPT = SkillMining.PROMPT
type Step = SkillMining.Step
/** Slash commands that are client controls, not skills. */
const BUILTIN_COMMANDS = new Set(
  "model fast clear compact config help login logout cost status resume init mcp memory review exit add-dir agents bug doctor hooks ide permissions plugin rewind theme usage vim".split(
    " ",
  ),
)

// ---------------------------------------------------------------------------------------------------------------
// Sources

async function readOpencode(file: string): Promise<Trace[]> {
  if (!(await Bun.file(file).exists())) return []
  const db = new Database(file, { readonly: true })
  const rows = db
    .query<{ session_id: string; directory: string; time_created: number; data: string }, []>(
      `select p.session_id, s.directory, s.time_created, p.data
       from session_part p join session_v2 s on s.id = p.session_id
       where p.type = 'tool'
       order by p.session_id, p.time_created, p.ordinal`,
    )
    .all()
  db.close()
  const bySession = Map.groupBy(rows, (row) => row.session_id)
  return [...bySession].map(([session, parts]) => ({
    source: "opencode",
    skills: Object.fromEntries(
      parts.flatMap((part) => {
        const data = JSON.parse(part.data)
        const text = data.name === "skill" ? resultText(data.state?.content) : ""
        const name = text.match(/<skill_content name="([^"]+)"/)?.[1]
        return name ? [[name, text]] : []
      }),
    ),
    session,
    project: parts[0].directory,
    start: parts[0].time_created,
    events: parts.map((part) => {
      const data = JSON.parse(part.data)
      return { tool: data.name, input: data.state?.input, error: data.state?.status === "error", denied: false }
    }),
  }))
}

async function readClaude(root: string): Promise<Trace[]> {
  const files = await Array.fromAsync(new Glob("*/*.jsonl").scan({ cwd: root, absolute: true }))
  return Promise.all(
    files.map(async (file) => {
      const byId = new Map<string, Event>()
      const events: Event[] = []
      const skills: Record<string, string> = {}
      let project = ""
      let start = 0
      for (const line of (await Bun.file(file).text()).split("\n")) {
        const entry = parseLine(line)
        if (!entry || entry.isSidechain) continue
        if (entry.type === "user" && entry.isMeta) {
          const text = resultText(entry.message?.content)
          const directory = text.match(/^Base directory for this skill: (.+)$/m)?.[1]
          if (directory) skills[path.basename(directory.trim())] = text
        }
        if (!project && typeof entry.cwd === "string") project = entry.cwd
        if (!start && typeof entry.timestamp === "string") start = Date.parse(entry.timestamp)
        const content = entry.message?.content
        if (entry.type === "user" && !entry.isMeta) events.push(...claudePrompt(content))
        if (!Array.isArray(content)) continue
        for (const item of content) {
          if (entry.type === "assistant" && item.type === "tool_use") {
            const event = { tool: item.name, input: item.input, error: false, denied: false }
            byId.set(item.id, event)
            events.push(event)
          }
          if (entry.type === "user" && item.type === "tool_result" && item.is_error) {
            const event = byId.get(item.tool_use_id)
            if (!event) continue
            if (DENIED.test(resultText(item.content))) event.denied = true
            if (!event.denied) event.error = true
          }
        }
      }
      return { source: "claude" as const, session: path.basename(file, ".jsonl"), project, start, events, skills }
    }),
  )
}

async function readCodex(root: string): Promise<Trace[]> {
  const files = await Array.fromAsync(new Glob("**/*.jsonl").scan({ cwd: root, absolute: true }))
  return Promise.all(
    files.map(async (file) => {
      const byId = new Map<string, Event>()
      const events: Event[] = []
      let project = ""
      let start = 0
      for (const line of (await Bun.file(file).text()).split("\n")) {
        const entry = parseLine(line)
        const payload = entry?.payload
        if (!payload) continue
        if (entry.type === "session_meta") {
          project = payload.cwd ?? ""
          start = Date.parse(payload.timestamp ?? entry.timestamp)
        }
        if (payload.type === "message" && payload.role === "user") {
          events.push({ tool: PROMPT, input: undefined, error: false, denied: false })
        }
        if (payload.type === "function_call") {
          const input = parseLine(payload.arguments) ?? payload.arguments
          const event = { tool: payload.name, input, error: false, denied: false }
          byId.set(payload.call_id, event)
          events.push(event)
        }
        if (payload.type === "function_call_output") {
          const event = byId.get(payload.call_id)
          const output = typeof payload.output === "string" ? payload.output : JSON.stringify(payload.output)
          const code = output.match(/"exit_code":\s*(\d+)|exited with code (\d+)/)
          if (event && code) event.error = Number(code[1] ?? code[2]) !== 0
        }
      }
      return { source: "codex" as const, session: path.basename(file, ".jsonl"), project, start, events, skills: {} }
    }),
  )
}

/**
 * A typed user message becomes a prompt marker; a typed `/name` slash command that isn't a client control also counts
 * as loading the skill `name`. Tool results and injected caveats arrive as user entries too and are skipped.
 */
function claudePrompt(content: unknown): Event[] {
  const text =
    typeof content === "string"
      ? content
      : Array.isArray(content)
        ? content.map((part) => (part?.type === "text" ? part.text : "")).join("")
        : ""
  if (!text.trim() || text.startsWith("<local-command") || text.startsWith("Caveat:")) return []
  const command = text.match(/<command-name>\/?([^<\s]+)<\/command-name>/)?.[1]
  const prompt = { tool: PROMPT, input: undefined, error: false, denied: false }
  if (!command) return [prompt]
  if (BUILTIN_COMMANDS.has(command)) return []
  return [prompt, { tool: "skill", input: { skill: command }, error: false, denied: false }]
}

/** How Claude Code words a tool call that was refused rather than run. */
const DENIED = /has been denied|was denied by|doesn't want to proceed|user rejected|tool use was rejected/i

function resultText(content: unknown) {
  if (typeof content === "string") return content
  if (!Array.isArray(content)) return ""
  return content.map((part) => (typeof part?.text === "string" ? part.text : "")).join(" ")
}

function parseLine(line: string) {
  if (!line.trim()) return undefined
  try {
    return JSON.parse(line)
  } catch {
    return undefined
  }
}

// ---------------------------------------------------------------------------------------------------------------
// Normalization: other agents' tool names, mapped onto opencode's before SkillMining sees them

const SHELL_TOOLS = new Set(["bash", "shell", "exec_command", "local_shell"])
const TOOL_ALIASES: Record<string, string> = {
  multiedit: "edit",
  apply_patch: "edit",
  str_replace_editor: "edit",
  glob: "search",
  grep: "search",
  list: "search",
  ls: "search",
  notebookedit: "edit",
  askuserquestion: "question",
}
/** Harness controls (plan mode, tool discovery, background tasks) that never act on the project. */
const HARNESS_TOOLS = new Set([
  "toolsearch",
  "exitplanmode",
  "enterplanmode",
  "taskstop",
  "taskoutput",
  "monitor",
  "schedulewakeup",
  "listagents",
  "readnotifications",
])

function toSteps(event: Event): Step[] {
  const tool = event.tool.toLowerCase()
  if (HARNESS_TOOLS.has(tool)) return []
  if (SHELL_TOOLS.has(tool)) return SkillMining.shellSteps(shellCommand(event.input), event)
  if (tool.startsWith("mcp__")) {
    return [{ token: `mcp:${tool.split("__")[1]}`, example: tool, error: event.error, denied: event.denied }]
  }
  if (tool === "skill") {
    const input = (event.input ?? {}) as { skill?: string; id?: string; name?: string }
    const skill = (input.skill ?? input.id ?? input.name ?? "unknown").replace(/^.*:/, "")
    return [{ token: "skill", example: `skill ${skill}`, error: event.error, denied: event.denied, skill }]
  }
  const name = TOOL_ALIASES[tool] ?? tool
  return [{ token: name, example: name, error: event.error, denied: event.denied }]
}

function shellCommand(input: unknown) {
  if (typeof input === "string") return input
  if (!input || typeof input !== "object") return ""
  const value = (input as Record<string, unknown>).command ?? (input as Record<string, unknown>).cmd
  if (Array.isArray(value)) return value.join(" ").replace(/^(ba|z)?sh -l?c /, "")
  return typeof value === "string" ? value : ""
}

// ---------------------------------------------------------------------------------------------------------------
// Mining

type Sequence = { trace: Trace; steps: Step[] }
type Pattern = SkillMining.Pattern

type CommandStat = {
  token: string
  sessions: number
  projects: number
  calls: number
  /** Sessions where the first run of this command in that session failed. */
  firstAttemptFailures: number
  /** Failed runs that came before the first success in the same session: rediscovery cost. */
  retriesBeforeSuccess: number
  /** Calls refused before they ran. */
  denied: number
  examples: string[]
}

function mineCommands(sequences: Sequence[], minSessions: number): CommandStat[] {
  const stats = new Map<
    string,
    {
      sessions: Set<string>
      projects: Set<string>
      calls: number
      first: number
      retries: number
      denied: number
      examples: Map<string, number>
    }
  >()
  for (const { trace, steps } of sequences) {
    const seen = new Map<string, { failed: number; succeeded: boolean }>()
    for (const step of steps) {
      if (!step.token.startsWith("$ ")) continue
      const stat = stats.get(step.token) ?? {
        sessions: new Set(),
        projects: new Set(),
        calls: 0,
        first: 0,
        retries: 0,
        denied: 0,
        examples: new Map(),
      }
      stats.set(step.token, stat)
      stat.sessions.add(trace.session)
      stat.projects.add(trace.project)
      stat.calls++
      stat.examples.set(step.example, (stat.examples.get(step.example) ?? 0) + 1)
      if (step.denied) {
        stat.denied++
        continue
      }
      const local = seen.get(step.token)
      if (!local) {
        if (step.error) stat.first++
        seen.set(step.token, { failed: step.error ? 1 : 0, succeeded: !step.error })
        continue
      }
      if (local.succeeded) continue
      if (step.error) local.failed++
      if (!step.error) {
        local.succeeded = true
        stat.retries += local.failed
      }
    }
  }
  return [...stats]
    .filter(([, stat]) => stat.sessions.size >= minSessions)
    .map(([token, stat]) => ({
      token,
      sessions: stat.sessions.size,
      projects: stat.projects.size,
      calls: stat.calls,
      firstAttemptFailures: stat.first,
      retriesBeforeSuccess: stat.retries,
      denied: stat.denied,
      examples: [...stat.examples].toSorted((a, b) => b[1] - a[1]).slice(0, 3).map(([example]) => example),
    }))
    .toSorted((a, b) => b.sessions - a.sessions || b.calls - a.calls)
}

// ---------------------------------------------------------------------------------------------------------------
// Skill comparison: SkillMining.verify measures each skill against the workflow it describes; this prints the groups.

type Occurrence = SkillMining.Run
type Group = "before" | "loaded" | "notLoaded"
type Comparison = SkillMining.Verification

const MIN_GROUP = 3

function compareSkills(sequences: Sequence[], patterns: Pattern[]): Comparison[] {
  const bodies = Object.assign({}, ...sequences.map(({ trace }) => trace.skills)) as Record<string, string>
  return SkillMining.verify(
    sequences.map(({ trace, steps }) => ({ session: trace.session, start: trace.start, steps })),
    patterns,
    Object.entries(bodies).map(([name, content]) => ({ name, content })),
  ).filter(
    (verification) =>
      verification.groups.loaded.length >= MIN_GROUP &&
      verification.groups.before.length + verification.groups.notLoaded.length >= MIN_GROUP,
  )
}

function median(values: number[]) {
  if (values.length === 0) return NaN
  const sorted = values.toSorted((a, b) => a - b)
  const middle = Math.floor(sorted.length / 2)
  return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2
}

function mean(values: number[]) {
  return values.length === 0 ? NaN : values.reduce((sum, value) => sum + value, 0) / values.length
}

// ---------------------------------------------------------------------------------------------------------------
// Report

function summarize(traces: Trace[], sequences: Sequence[], commands: CommandStat[], patterns: Pattern[]) {
  const events = traces.flatMap((trace) => trace.events).filter((event) => event.tool !== PROMPT)
  const shell = events.filter((event) => SHELL_TOOLS.has(event.tool.toLowerCase())).length
  const recurring = new Set(commands.map((command) => command.token))
  const covered = sequences.filter(({ steps }) => steps.some((step) => recurring.has(step.token))).length
  const patternSessions = new Set(patterns.flatMap((pattern) => pattern.sessionIDs))
  return {
    sources: Object.fromEntries(
      ["opencode", "claude", "codex"].map((source) => [source, traces.filter((trace) => trace.source === source).length]),
    ),
    sessions: traces.length,
    projects: new Set(traces.map((trace) => trace.project)).size,
    toolCalls: events.length,
    shellShare: shell / Math.max(events.length, 1),
    recurringCommands: commands.length,
    sessionsUsingRecurringCommands: covered,
    rediscoveryCalls: commands.reduce((sum, command) => sum + command.retriesBeforeSuccess, 0),
    firstAttemptFailures: commands.reduce((sum, command) => sum + command.firstAttemptFailures, 0),
    failedCalls: events.filter((event) => event.error).length,
    deniedCalls: events.filter((event) => event.denied).length,
    patterns: patterns.length,
    sessionsWithAPattern: patternSessions.size,
  }
}

function printReport(summary: ReturnType<typeof summarize>, commands: CommandStat[], patterns: Pattern[]) {
  const pct = (value: number) => `${(value * 100).toFixed(1)}%`
  console.log("# Skill mining report\n")
  console.log(`Sources:            ${Object.entries(summary.sources).map(([k, v]) => `${k}=${v}`).join(", ")}`)
  console.log(`Sessions:           ${summary.sessions} across ${summary.projects} projects`)
  console.log(`Tool calls:         ${summary.toolCalls} (${pct(summary.shellShare)} shell)`)
  console.log(`Failed calls:       ${summary.failedCalls}, denied before running: ${summary.deniedCalls}`)
  console.log(`Recurring commands: ${commands.length} (used in >= ${args.minSessions} sessions)`)
  console.log(`Sessions touching a recurring command: ${summary.sessionsUsingRecurringCommands}/${summary.sessions}`)
  console.log(`First run of a recurring command failed: ${summary.firstAttemptFailures} times`)
  console.log(`Failed retries before first success (rediscovery cost): ${summary.rediscoveryCalls} calls`)
  console.log(`Recurring workflows: ${patterns.length}, seen in ${summary.sessionsWithAPattern}/${summary.sessions} sessions`)

  console.log(`\n## Top recurring commands\n`)
  console.log("sessions  projects  calls  1st-fail  retries  denied  command")
  for (const command of commands.slice(0, args.top)) {
    console.log(
      `${String(command.sessions).padStart(8)}  ${String(command.projects).padStart(8)}  ${String(command.calls).padStart(5)}  ` +
        `${pct(command.firstAttemptFailures / command.sessions).padStart(8)}  ${String(command.retriesBeforeSuccess).padStart(7)}  ${String(command.denied).padStart(6)}  ${command.token}`,
    )
  }

  console.log(`\n## Top recurring workflows (skill candidates)\n`)
  for (const pattern of patterns.slice(0, args.top)) {
    console.log(`[${pattern.sessions} sessions, ${pct(pattern.troubleRate)} with a failure or refusal]`)
    console.log(`  ${pattern.actions.join(" + ")}`)
    for (const variant of pattern.variants) console.log(`    ${variant.sessions}x  ${variant.steps.join(" → ")}`)
  }
}

function printComparisons(comparisons: Comparison[]) {
  console.log(`\n## Workflows with and without their skill\n`)
  if (comparisons.length === 0) return console.log(`No workflow had a skill loaded before it in >= ${MIN_GROUP} sessions.`)
  console.log("Per session's first occurrence. span = steps to run the workflow, discovery = steps from prompt to first action.\n")
  const labels: Record<Group, string> = { before: "before skill", loaded: "skill loaded", notLoaded: "not loaded" }
  for (const comparison of comparisons) {
    console.log(`${comparison.skill}  ←  ${comparison.workflow.join(" + ")}   verdict: ${comparison.verdict}`)
    console.log("  group           n   span med/mean   discovery med/mean   failures/occ   denials/occ")
    for (const group of ["before", "notLoaded", "loaded"] as const) {
      const occurrences = comparison.groups[group]
      if (occurrences.length === 0) continue
      const stat = (pick: (occurrence: Occurrence) => number) => {
        const values = occurrences.map(pick)
        return `${median(values).toFixed(0).padStart(4)} / ${mean(values).toFixed(1).padStart(5)}`
      }
      console.log(
        `  ${labels[group].padEnd(13)} ${String(occurrences.length).padStart(3)}   ${stat((o) => o.span)}       ${stat((o) => o.discovery)}` +
          `        ${mean(occurrences.map((o) => o.failures)).toFixed(2).padStart(6)}        ${mean(occurrences.map((o) => o.denials)).toFixed(2).padStart(6)}`,
      )
    }
    console.log("")
  }
}

function parseArgs(argv: string[]) {
  const value = (flag: string) => {
    const index = argv.indexOf(flag)
    return index === -1 ? undefined : argv[index + 1]
  }
  const home = os.homedir()
  return {
    sources: (value("--source") ?? "opencode,claude,codex").split(",") as Trace["source"][],
    minSessions: Number(value("--min-sessions") ?? 3),
    top: Number(value("--top") ?? 25),
    out: value("--out"),
    opencode: value("--opencode-db") ?? path.join(home, ".local/share/opencode/opencode.db"),
    claude: value("--claude-dir") ?? path.join(home, ".claude/projects"),
    codex: value("--codex-dir") ?? path.join(home, ".codex/sessions"),
  }
}

const args = parseArgs(process.argv.slice(2))
const traces = (
  await Promise.all(
    args.sources.map((source) => {
      if (source === "opencode") return readOpencode(args.opencode)
      if (source === "claude") return readClaude(args.claude)
      return readCodex(args.codex)
    }),
  )
)
  .flat()
  .filter((trace) => trace.events.length > 0)

const sequences = traces.map((trace) => ({ trace, steps: trace.events.flatMap(toSteps) }))
const commands = mineCommands(sequences, args.minSessions)
const patterns = SkillMining.mine(
  sequences.map(({ trace, steps }) => ({ session: trace.session, steps })),
  { minSessions: args.minSessions },
)
const report = summarize(traces, sequences, commands, patterns)
const comparisons = compareSkills(sequences, patterns)

printReport(report, commands, patterns)
printComparisons(comparisons)
if (args.out) {
  await Bun.write(args.out, JSON.stringify({ summary: report, commands, patterns, comparisons }, null, 2))
  console.log(`\nWrote ${args.out}`)
}
