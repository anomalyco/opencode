export * as SkillMining from "./mining.js"

import path from "path"
import { Option, Schema } from "effect"
import type { SessionMessage } from "@opencode/schema/session-message"

/**
 * Finds workflows that recur across sessions and that no skill describes yet.
 *
 * Sessions are reduced to action tokens (`$ npm run build`, `edit`, `$ xcodebuild test`). Recurring sequences of
 * actions are mined across sessions and grouped by the set of concrete actions they perform, so the variants of one
 * workflow count together. Everything here is synchronous and pure; the plugin owns reading sessions and storing
 * results.
 */

export type Step = {
  /** Abstract action, e.g. `$ npm run build` or `edit`. Patterns are mined over these. */
  readonly token: string
  /** The concrete command with paths, numbers and quoted text abstracted, kept as evidence. */
  readonly example: string
  /** The call ran and failed. */
  readonly error: boolean
  /** The call never ran: a permission rule or the user refused it. */
  readonly denied: boolean
  /** For a skill load, the skill's name. */
  readonly skill?: string
  /** For a shell action, the whole command line it came from, unabstracted, for checking it against permissions. */
  readonly command?: string
}

export type Trace = {
  readonly session: string
  readonly steps: readonly Step[]
  /** When the session started, epoch milliseconds. Needed only to tell runs from before a skill existed. */
  readonly start?: number
}

export type Pattern = {
  /** The concrete actions that define this workflow, in the order of its most common variant. */
  readonly actions: readonly string[]
  readonly sessions: number
  /** Share of occurrences where some step failed or was refused. */
  readonly troubleRate: number
  /** The most common exact step orders, generic steps included. */
  readonly variants: readonly { readonly steps: readonly string[]; readonly sessions: number }[]
  /** The most common concrete command lines for each action, as evidence for a drafted skill. */
  readonly examples: Readonly<Record<string, readonly string[]>>
  /** The most common whole command lines each shell action ran in, unabstracted. */
  readonly samples: Readonly<Record<string, readonly string[]>>
  readonly sessionIDs: readonly string[]
}

/** Marks a prompt the user typed, so a trace knows where each request began. */
export const PROMPT = "<prompt>"

const MIN_LENGTH = 3
const MAX_LENGTH = 6

export function fromMessages(messages: readonly SessionMessage.Info[]): Step[] {
  return messages.flatMap((message): Step[] => {
    if (message.type === "user") return [{ token: PROMPT, example: "", error: false, denied: false }]
    if (message.type === "skill") return [skillStep(message.name)]
    if (message.type === "shell") {
      const failed = message.status !== "exited" || (message.exit ?? 0) !== 0
      return shellSteps(message.command, { error: failed, denied: false })
    }
    if (message.type !== "assistant") return []
    return message.content.flatMap((part) => (part.type === "tool" ? toolSteps(part) : []))
  })
}

export function mine(traces: readonly Trace[], options: { readonly minSessions: number }): Pattern[] {
  const grams = countGrams(traces)
  // Exact orders split one workflow into many variants (`add → diff → commit`, `status → add → commit`). Group them
  // by the set of concrete actions they perform and count the sessions of the whole group.
  const clusters = Map.groupBy(
    [...grams].filter(([, gram]) => gram.sessions.size >= 2),
    ([key]) => specificActions(key.split(SEPARATOR)).toSorted().join("|"),
  )
  const patterns = [...clusters.values()].flatMap((members) => {
    const sessions = new Set(members.flatMap(([, gram]) => [...gram.sessions]))
    if (sessions.size < options.minSessions) return []
    const variants = members
      .toSorted((a, b) => b[1].sessions.size - a[1].sessions.size)
      .map(([key, gram]) => ({ steps: key.split(SEPARATOR), sessions: gram.sessions.size }))
    const occurrences = members.reduce((sum, [, gram]) => sum + gram.occurrences, 0)
    const troubled = members.reduce((sum, [, gram]) => sum + gram.troubled, 0)
    const actions = specificActions(variants[0].steps)
    return [
      {
        actions,
        sessions: sessions.size,
        troubleRate: troubled / occurrences,
        variants: variants.slice(0, 3),
        examples: mostCommon(traces, actions, (step) => (!step.error && !step.denied ? step.example : undefined)),
        samples: mostCommon(traces, actions, (step) => step.command),
        sessionIDs: [...sessions],
      },
    ]
  })
  // A workflow whose actions are a subset of a larger one seen in as many sessions adds nothing.
  return patterns
    .filter(
      (pattern) =>
        !patterns.some(
          (other) =>
            other.actions.length > pattern.actions.length &&
            pattern.actions.every((action) => other.actions.includes(action)) &&
            other.sessions >= pattern.sessions,
        ),
    )
    .toSorted((a, b) => score(b) - score(a))
}

/** Drops patterns an existing skill already describes: every action of the pattern appears among its commands. */
export function uncovered(patterns: readonly Pattern[], skills: readonly { readonly content: string }[]) {
  const described = skills.map((skill) => new Set(skillCommands(skill.content)))
  return patterns.filter((pattern) => !described.some((set) => pattern.actions.every((action) => set.has(action))))
}

/** Shell actions a skill's text tells the agent to run, from its code blocks and inline code. */
export function skillCommands(body: string) {
  const blocks = [...body.matchAll(/```[^\n]*\n([\s\S]*?)```/g)].map((match) => match[1].replace(/\\\n/g, " "))
  // Lines like "Forbidden: `git reset`" or "never `xcodebuild` directly" name commands the skill rules out.
  const inline = body
    .replace(/```[\s\S]*?```/g, "")
    .split("\n")
    .filter((line) => !PROHIBITION.test(line))
    .flatMap((line) => [...line.matchAll(/`([^`]+)`/g)].map((match) => match[1]))
  return [
    ...new Set(
      [...blocks, ...inline].flatMap((snippet) =>
        shellSteps(snippet, { error: false, denied: false }).flatMap((step) => (isShell(step.token) ? [step.token] : [])),
      ),
    ),
  ]
}

export function shellSteps(command: string, outcome: { readonly error: boolean; readonly denied: boolean }): Step[] {
  const steps = stripHeredocs(command)
    .replace(/'[^']*'|"(?:[^"\\]|\\.)*"/g, "Q")
    .replace(/\$\([^)]*\)|`[^`]*`/g, "S")
    .split(/&&|\|\||;|\||\n/)
    .map((segment) => segment.trim().replace(/^[({]+|[)}]+$/g, "").trim())
    .filter(Boolean)
    .flatMap((segment): Step[] => {
      const words = unwrap(segment.split(/\s+/))
      if (words.length === 0) return []
      const program = programName(words[0])
      if (NOISE.has(program) || /^\d*[<>]/.test(words[0])) return []
      return [
        {
          token: `$ ${commandToken(program, words.slice(1))}`,
          example: abstract(segment),
          error: false,
          denied: outcome.denied,
          command,
        },
      ]
    })
  // A failing shell call reports one status; blame its last real command, which is what usually failed.
  if (!outcome.error || steps.length === 0) return steps
  return [...steps.slice(0, -1), { ...steps[steps.length - 1], error: true }]
}

/** One run of a workflow in a session, measured in steps. */
export type Run = {
  readonly session: string
  /** Steps from the first action of the workflow until all of its actions have run. */
  readonly span: number
  /** Steps between the user's prompt and the first action: looking around before acting. */
  readonly discovery: number
  readonly failures: number
  readonly denials: number
}

export type Summary = {
  readonly runs: number
  /** Median span. */
  readonly span: number
  /** Median discovery. */
  readonly discovery: number
  /** Failed or refused steps per run, on average. */
  readonly trouble: number
}

/**
 * - `helps`: runs with the skill loaded are clearly shorter or clearly less troubled than runs without it
 * - `worse`: they are clearly longer or more troubled, so the skill may be outdated
 * - `unused`: the skill exists, but the agent runs the workflow without loading it
 * - `no-effect`: neither
 * - `insufficient`: too few runs on one side to tell
 */
export type Verdict = "helps" | "worse" | "unused" | "no-effect" | "insufficient"

export type Verification = {
  readonly skill: string
  readonly workflow: readonly string[]
  readonly verdict: Verdict
  /**
   * Runs with the skill loaded, and the runs they are compared with: those from before the skill existed when there
   * are enough, since runs where the agent chose not to load it lean towards the easy cases; otherwise all runs
   * without it.
   */
  readonly loaded: Summary
  readonly without: Summary
  /** Runs since the skill existed in which the agent did not load it. */
  readonly notLoaded: number
  readonly groups: { readonly before: readonly Run[]; readonly loaded: readonly Run[]; readonly notLoaded: readonly Run[] }
}

export type VerifiedSkill = {
  readonly name: string
  readonly id?: string
  readonly content: string
  /** When the skill was first seen, epoch milliseconds. Without it, its first load in the traces stands in. */
  readonly since?: number
}

/** A side needs this many runs before it counts. */
const MIN_RUNS = 3
/** Longest span a single run may take; anything longer is unrelated actions that happen to cover the set. */
const MAX_SPAN = 80

/** Measures, for each skill that describes a recurring workflow, how runs of that workflow go with and without it. */
export function verify(
  traces: readonly Trace[],
  patterns: readonly Pattern[],
  skills: readonly VerifiedSkill[],
): Verification[] {
  return skills.flatMap((skill) => {
    const described = new Set(skillCommands(skill.content))
    // The longest recurring workflow the skill fully describes is the one it is for.
    const workflow = patterns
      .filter((pattern) => pattern.actions.every((action) => described.has(action)))
      .toSorted((a, b) => b.actions.length - a.actions.length || b.sessions - a.sessions)[0]
    if (!workflow) return []
    const names = new Set([skill.name, skill.id].filter((name) => name !== undefined))
    const isLoad = (step: Step) => step.skill !== undefined && names.has(step.skill)
    const since =
      skill.since ??
      Math.min(...traces.filter((trace) => trace.steps.some(isLoad)).map((trace) => trace.start ?? Infinity))
    const runs = traces.flatMap((trace) => {
      // In a session that loaded the skill, measure the first run after the load; earlier runs went without it.
      const load = trace.steps.findIndex(isLoad)
      const found = findRun(trace.steps, workflow.actions, Math.max(load, 0))
      if (!found) return []
      const group = load !== -1 ? "loaded" : (trace.start ?? Infinity) < since ? "before" : "notLoaded"
      return [{ group, run: measure(trace.session, trace.steps, found.start, found.end) }] as const
    })
    const groups = {
      before: runs.flatMap((entry) => (entry.group === "before" ? [entry.run] : [])),
      loaded: runs.flatMap((entry) => (entry.group === "loaded" ? [entry.run] : [])),
      notLoaded: runs.flatMap((entry) => (entry.group === "notLoaded" ? [entry.run] : [])),
    }
    const loaded = summarize(groups.loaded)
    const without = summarize(
      groups.before.length >= MIN_RUNS ? groups.before : [...groups.before, ...groups.notLoaded],
    )
    return [
      {
        skill: skill.name,
        workflow: workflow.actions,
        verdict: judge(loaded, without, groups.notLoaded.length),
        loaded,
        without,
        notLoaded: groups.notLoaded.length,
        groups,
      },
    ]
  })
}

function judge(loaded: Summary, without: Summary, notLoaded: number): Verdict {
  // Mostly skipped since it existed: whatever it does, the agent does not reach for it.
  if (notLoaded >= MIN_RUNS && loaded.runs * 2 < notLoaded) return "unused"
  if (loaded.runs < MIN_RUNS || without.runs < MIN_RUNS) return "insufficient"
  // A fifth shorter, or a quarter fewer troubled steps per run, without losing on the other measure.
  const shorter = loaded.span <= without.span * 0.8 && loaded.trouble <= without.trouble + 0.1
  const calmer = loaded.trouble <= without.trouble - 0.25 && loaded.span <= without.span * 1.1
  if (shorter || calmer) return "helps"
  if (loaded.span >= without.span * 1.25 || loaded.trouble >= without.trouble + 0.25) return "worse"
  return "no-effect"
}

function summarize(runs: readonly Run[]): Summary {
  return {
    runs: runs.length,
    span: median(runs.map((run) => run.span)),
    discovery: median(runs.map((run) => run.discovery)),
    trouble: runs.length === 0 ? 0 : runs.reduce((sum, run) => sum + run.failures + run.denials, 0) / runs.length,
  }
}

function median(values: readonly number[]) {
  if (values.length === 0) return 0
  const sorted = values.toSorted((a, b) => a - b)
  const middle = Math.floor(sorted.length / 2)
  return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2
}

/** The earliest window from `from` that starts on one of the workflow's actions and runs all of them. */
function findRun(steps: readonly Step[], actions: readonly string[], from: number) {
  const wanted = new Set(actions)
  for (let start = from; start < steps.length; start++) {
    if (!wanted.has(steps[start].token)) continue
    const seen = new Set<string>()
    for (let end = start; end < steps.length && end - start < MAX_SPAN; end++) {
      if (wanted.has(steps[end].token)) seen.add(steps[end].token)
      if (seen.size === wanted.size) return { start, end }
    }
  }
  return undefined
}

function measure(session: string, steps: readonly Step[], start: number, end: number): Run {
  const window = steps.slice(start, end + 1).filter((step) => step.token !== PROMPT)
  const prompt = steps.slice(0, start).findLastIndex((step) => step.token === PROMPT)
  const before = steps.slice(prompt + 1, start).filter((step) => step.token !== PROMPT && step.skill === undefined)
  return {
    session,
    span: window.length,
    discovery: before.length,
    failures: window.filter((step) => step.error).length,
    denials: window.filter((step) => step.denied).length,
  }
}

// ---------------------------------------------------------------------------------------------------------------

const SEPARATOR = " → "

const SHELL_TOOLS = new Set(["shell", "bash"])
/** Code Mode's single tool, whose result metadata lists the tool calls its program made. */
const CODE_MODE_TOOL = "execute"
const decodeCodeModeCalls = Schema.decodeUnknownOption(
  Schema.Array(
    Schema.Struct({
      tool: Schema.String,
      status: Schema.String,
      input: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
    }),
  ),
)
const TOOL_ALIASES: Record<string, string> = {
  multiedit: "edit",
  apply_patch: "edit",
  patch: "edit",
  glob: "search",
  grep: "search",
  list: "search",
}

/**
 * Actions that make up most sessions but never characterize a workflow on their own: file tools, skill loads, and
 * read-only inspection commands every agent already knows.
 */
const GENERIC = new Set([
  "skill",
  "read",
  "edit",
  "write",
  "search",
  "todowrite",
  "question",
  "$ git status",
  "$ git log",
  "$ git diff",
  "$ git show",
  "$ git branch",
  "$ git fetch",
  "$ python -c",
  "$ node -c",
  "$ ps",
  "$ pgrep",
  "$ bash",
  "$ sh",
  "$ zsh",
])

/** Shell programs that explore or plumb rather than act. They are dropped from sequences. */
const NOISE = new Set(
  (
    "cd export set unset echo printf true false sleep source . pwd ls cat head tail less grep egrep rg sed awk wc " +
    "sort uniq cut tr xargs find tee mkdir rm cp mv touch which type command date clear test [ [[ env basename " +
    "dirname realpath readlink stat file du df jq yq diff open chmod ln tree read wait exit return then fi do done " +
    "else if for while case esac local declare break continue kill pkill lsof"
  ).split(" "),
)

/** Programs whose first positional argument is a subcommand worth keeping (`git commit`, `cargo test`). */
const SUBCOMMAND = new Set(
  (
    "git npm pnpm yarn bun deno cargo go podman kubectl helm swift pod brew pip pip3 uv poetry prisma firebase " +
    "terraform make dotnet flutter dart fastlane supabase vercel az rails mix composer gradle gradlew mvn opencode " +
    "claude codex turbo nx expo eas wrangler alembic django-admin"
  ).split(" "),
)
/** Programs where two positional levels name the action (`xcrun simctl boot`, `gcloud run deploy`). */
const TWO_LEVEL = new Set(["xcrun", "docker", "gcloud", "aws", "gh"])
/** Package managers whose `run <script>` / `<script>` names the real action. */
const SCRIPT_RUNNERS = new Set(["npm", "pnpm", "yarn", "bun"])
const INTERPRETERS = new Set(["python", "node", "ruby", "php"])
const XCODE_ACTIONS = new Set(["build", "test", "clean", "archive", "analyze", "build-for-testing", "test-without-building"])
/** Wrappers that run another program. */
const WRAPPERS = new Set(["sudo", "time", "nohup", "exec", "npx", "bunx", "pnpx", "uvx", "caffeinate", "command"])

const PROHIBITION = /\b(never|forbidden|don't|do not|avoid|instead of)\b/i
/** How a refused permission reads in a tool error. */
const DENIED = /permission|denied|rejected/i

function toolSteps(part: SessionMessage.AssistantTool): Step[] {
  const input = part.state.status === "streaming" ? {} : part.state.input
  const denied = part.state.status === "error" && DENIED.test(`${part.state.error.type} ${part.state.error.message}`)
  const outcome = { error: part.state.status === "error" && !denied, denied }
  if (part.name !== CODE_MODE_TOOL) return callSteps(part.name, input, outcome)
  // Code Mode runs a program that calls the real tools; it records each call it made, in order.
  const metadata = part.state.status === "completed" || part.state.status === "error" ? part.state.metadata : undefined
  const calls = decodeCodeModeCalls(metadata?.toolCalls).pipe(Option.getOrElse(() => []))
  return calls.flatMap((call) =>
    callSteps(call.tool, call.input ?? {}, { error: call.status === "error", denied: false }),
  )
}

function callSteps(tool: string, input: Readonly<Record<string, unknown>>, outcome: Pick<Step, "error" | "denied">) {
  const name = tool.toLowerCase()
  if (SHELL_TOOLS.has(name)) return shellSteps(typeof input.command === "string" ? input.command : "", outcome)
  if (name === "skill") return [{ ...skillStep(String(input.id ?? input.name ?? "unknown")), ...outcome }]
  const alias = TOOL_ALIASES[name] ?? name
  return [{ token: alias, example: alias, ...outcome }]
}

function skillStep(name: string): Step {
  return { token: "skill", example: `skill ${name}`, error: false, denied: false, skill: name }
}

function countGrams(traces: readonly Trace[]) {
  const grams = new Map<string, { sessions: Set<string>; occurrences: number; troubled: number }>()
  for (const trace of traces) {
    // Collapse runs (read, read, read -> read) so patterns describe actions, not how many files were opened.
    const actions = trace.steps.filter((step) => step.token !== PROMPT)
    const collapsed = actions.filter((step, index) => index === 0 || step.token !== actions[index - 1].token)
    for (let n = MIN_LENGTH; n <= MAX_LENGTH; n++) {
      for (let start = 0; start + n <= collapsed.length; start++) {
        const window = collapsed.slice(start, start + n)
        const tokens = window.map((step) => step.token)
        if (specificActions(tokens).length < 2) continue
        const key = tokens.join(SEPARATOR)
        const gram = grams.get(key) ?? { sessions: new Set(), occurrences: 0, troubled: 0 }
        grams.set(key, gram)
        gram.sessions.add(trace.session)
        gram.occurrences++
        if (window.some((step) => step.error || step.denied)) gram.troubled++
      }
    }
  }
  return grams
}

/** The three most frequent values `pick` gives for each action's steps. */
function mostCommon(traces: readonly Trace[], actions: readonly string[], pick: (step: Step) => string | undefined) {
  const byAction = Map.groupBy(
    traces.flatMap((trace) =>
      trace.steps.flatMap((step) => {
        const value = actions.includes(step.token) ? pick(step) : undefined
        return value === undefined ? [] : [{ token: step.token, value }]
      }),
    ),
    (entry) => entry.token,
  )
  return Object.fromEntries(
    [...byAction].map(([token, entries]) => {
      const frequency = Map.groupBy(entries, (entry) => entry.value)
      return [token, [...frequency].toSorted((a, b) => b[1].length - a[1].length).slice(0, 3).map(([value]) => value)]
    }),
  )
}

/** Distinct concrete actions in order of first appearance. */
function specificActions(tokens: readonly string[]) {
  return [...new Set(tokens.filter((token) => !GENERIC.has(token)))]
}

function score(pattern: Pattern) {
  // Sessions say how often it recurs, length how much it saves, trouble how badly the agent needs the help.
  return pattern.sessions * pattern.actions.length * (1 + pattern.troubleRate)
}

function isShell(token: string) {
  return token.startsWith("$ ")
}

function stripHeredocs(command: string) {
  return command
    .split("\n")
    .reduce<{ kept: string[]; terminator?: string }>(
      (state, line) => {
        if (state.terminator) return line.trim() === state.terminator ? { kept: state.kept } : state
        return { kept: [...state.kept, line], terminator: line.match(/<<-?\s*['"]?(\w+)['"]?/)?.[1] }
      },
      { kept: [] },
    )
    .kept.join("\n")
}

function unwrap(words: readonly string[]): string[] {
  // Leading `VAR=value` assignments and wrappers like `sudo` or `npx` don't change the action.
  const start = words.findIndex((word) => word && !/^[A-Za-z_][A-Za-z0-9_]*=/.test(word) && !WRAPPERS.has(word))
  if (start === -1) return []
  const rest = words.slice(start).filter(Boolean)
  return rest[0] === "timeout" ? unwrap(rest.slice(2)) : rest
}

function programName(word: string) {
  return path
    .basename(word)
    .replace(/^python3?(\.\d+)?$/, "python")
    .replace(/^node\d*$/, "node")
}

function commandToken(program: string, words: readonly string[]) {
  // `git -C <dir> commit` and `make -C <dir> build` take a directory before the subcommand.
  const rest = words.filter((word, index) => word !== "-C" && words[index - 1] !== "-C")
  // Flags, quoted text, substitutions and redirections such as `2>&1` never name the action.
  const positional = rest.filter((word) => !word.startsWith("-") && word !== "Q" && word !== "S" && !/[<>&]/.test(word))
  if (SCRIPT_RUNNERS.has(program)) {
    if (positional[0] === "run" && positional[1]) return `${program} run ${positional[1]}`
    return positional[0] ? `${program} ${positional[0]}` : program
  }
  if (program === "xcodebuild") {
    const action = positional.find((word) => XCODE_ACTIONS.has(word))
    return action ? `xcodebuild ${action}` : "xcodebuild"
  }
  if (TWO_LEVEL.has(program)) return [program, ...positional.slice(0, 2)].join(" ")
  if (INTERPRETERS.has(program)) return interpreterToken(program, rest, positional)
  if (SUBCOMMAND.has(program) && positional[0] && /^[a-z][\w:-]*$/.test(positional[0])) {
    return `${program} ${positional[0]}`
  }
  return program
}

function interpreterToken(program: string, rest: readonly string[], positional: readonly string[]) {
  if (rest[0] === "-c" || rest[0] === "-e" || rest[0] === "-") return `${program} -c`
  if (rest[0] === "-m" && rest[1]) return `${program} -m ${rest[1]}`
  if (!positional[0]) return program
  const script = path.basename(positional[0])
  const sub = positional[1]
  return sub && /^[a-z][\w:-]*$/.test(sub) ? `${program} ${script} ${sub}` : `${program} ${script}`
}

function abstract(segment: string) {
  return segment
    .replace(/(?:~|\.{1,2})?\/[\w.@+-]+(?:\/[\w.@+-]*)*/g, "<path>")
    .replace(/\b[0-9a-f]{7,40}\b/g, "<hash>")
    .replace(/\b\d+(\.\d+)*\b/g, "<n>")
    .replace(/\s+/g, " ")
    .slice(0, 160)
}
