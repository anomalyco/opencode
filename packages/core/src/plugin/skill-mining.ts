export * as SkillMiningPlugin from "./skill-mining.js"

import { define, type Context } from "@opencode/plugin/effect/plugin"
import { Rpc } from "@opencode/schema/rpc"
import type { Session } from "@opencode/schema/session"
import { optional, type AbsolutePath } from "@opencode/schema/schema"
import { Cause, Clock, DateTime, Effect, Option, Schema } from "effect"
import { Environment } from "../environment/index.js"
import { Flag } from "../flag.js"
import { Permission } from "../permission.js"
import { ShellParse } from "../shell/parse.js"
import { SkillMining } from "../skill/mining.js"
import { HomeMemoryPlugin } from "./home-memory.js"

const DAY = 24 * 60 * 60 * 1000
/** Recent root sessions of the project read on each run. */
const SESSION_LIMIT = 100
/** A workflow must recur in this many sessions before it becomes a candidate. */
const MIN_SESSIONS = 3
const CANDIDATE_LIMIT = 20
/** Candidates handed to the agent by the command; the rest stay available over RPC. */
const COMMAND_LIMIT = 8
/** Skill verdicts worth bringing to the user; `no-effect` and `insufficient` are left out. */
const REPORTED = new Set<Health["verdict"]>(["helps", "worse", "unused"])

export const Candidate = Schema.Struct({
  /** The concrete actions that define the workflow, e.g. `$ npm run typecheck`, `$ vitest`. */
  actions: Schema.Array(Schema.String),
  sessions: Schema.Number,
  /** Share of occurrences where some step failed or was refused. */
  troubleRate: Schema.Number,
  variants: Schema.Array(Schema.Struct({ steps: Schema.Array(Schema.String), sessions: Schema.Number })),
  /** The most common concrete command lines per action, paths and numbers abstracted. */
  examples: Schema.Record(Schema.String, Schema.Array(Schema.String)),
  /** The most common whole command lines per shell action, unabstracted, to check against permissions. */
  samples: Schema.Record(Schema.String, Schema.Array(Schema.String)),
  sessionIDs: Schema.Array(Schema.String),
})
export type Candidate = typeof Candidate.Type

/**
 * What the session's permission rules say about running an action: `allow` runs unattended, `ask` needs the user's
 * approval each time, `deny` never runs.
 */
export type PermissionVerdict = "allow" | "ask" | "deny"
export type CheckedCandidate = Candidate & { readonly permissions: Readonly<Record<string, PermissionVerdict>> }

const Summary = Schema.Struct({
  runs: Schema.Number,
  /** Median steps to run the workflow. */
  span: Schema.Number,
  /** Median steps from the prompt to the workflow's first action. */
  discovery: Schema.Number,
  /** Failed or refused steps per run. */
  trouble: Schema.Number,
})

/** How the workflow a skill describes goes with the skill loaded and without it. See `SkillMining.Verdict`. */
export const Health = Schema.Struct({
  skill: Schema.String,
  workflow: Schema.Array(Schema.String),
  verdict: Schema.Literals(["helps", "worse", "unused", "no-effect", "insufficient"]),
  loaded: Summary,
  without: Summary,
  /** Runs since the skill existed in which the agent did not load it. */
  notLoaded: Schema.Number,
})
export type Health = typeof Health.Type

export const Result = Schema.Struct({
  /** When the sessions were last mined, epoch milliseconds. */
  last: Schema.Finite,
  /** Sessions read in that run. */
  sessions: Schema.Number,
  candidates: Schema.Array(Candidate),
  health: Schema.Array(Health),
})
export type Result = typeof Result.Type
const decodeResult = Schema.decodeUnknownOption(Result)

export const Definition = Rpc.define({
  id: "experimental.skill-mining",
  methods: {
    /**
     * Experimental: may change without compatibility guarantees. Workflows that recur in this project's sessions and
     * that no skill describes, and how the project's skills affect the workflows they describe. Mines now when it
     * never ran here or `refresh` is set.
     */
    candidates: {
      input: Schema.Struct({ refresh: Schema.Boolean.pipe(optional) }),
      output: Result,
    },
  },
  events: {},
})

export const key = (directory: string) => `candidates/${directory}`
/** When each of the project's skills was first seen, so runs from before it existed are told apart. */
export const seenKey = (directory: string) => `skills-seen/${directory}`
const decodeSeen = Schema.decodeUnknownOption(Schema.Record(Schema.String, Schema.Finite))
const PRESENT = -1

export const Plugin = define({
  id: "opencode.skill-mining",
  effect: Effect.fn("SkillMiningPlugin")(function* (ctx) {
    if (!(yield* Flag.enabled("skill_mining"))) return
    const environment = yield* Effect.serviceOption(Environment.Service)
    if (Option.isSome(environment) && !environment.value.local) return

    const permission = yield* Permission.Service
    const deps: MiningDeps = {
      storage: ctx.storage,
      session: ctx.session,
      skill: ctx.skill,
      directory: ctx.location.directory,
    }

    yield* ctx.rpc
      .register(Definition, {
        candidates: (input) => runMining({ ...deps, force: input.refresh ?? false }).pipe(Effect.orDie),
      })
      .pipe(Effect.orDie)

    yield* ctx.command.transform((editor) => {
      editor.add({
        name: "suggest-skills",
        description: "turn workflows you repeat into skills [refresh]",
        execute: (input) =>
          Effect.gen(function* () {
            const result = yield* runMining({ ...deps, force: input.prompt.text.trim() === "refresh" })
            const attention = result.health.filter((health) => REPORTED.has(health.verdict))
            if (result.candidates.length === 0 && attention.length === 0) {
              return yield* Effect.fail(
                new Error(
                  `No workflow recurs in ${MIN_SESSIONS}+ of the last ${result.sessions} sessions without a skill for it yet, and no skill has enough runs to measure.`,
                ),
              )
            }
            const shown = yield* Effect.forEach(result.candidates.slice(0, COMMAND_LIMIT), (candidate) =>
              checkPermissions(permission, candidate, { sessionID: input.sessionID, directory: deps.directory }),
            )
            yield* ctx.session.synthetic({
              sessionID: input.sessionID,
              delivery: input.delivery,
              text: instructions(shown, attention, result.sessions),
              description: [
                `Skill candidates: ${shown.length} recurring workflow${shown.length === 1 ? "" : "s"}`,
                `${attention.length} skill${attention.length === 1 ? "" : "s"} measured`,
                `from ${result.sessions} sessions`,
              ].join(", "),
              metadata: { source: "skill-mining" },
            })
          }),
      })
    })

    // Locations unload when idle, so this runs at most daily while the project's location is active.
    yield* runMining(deps).pipe(
      Effect.catchCauseIf(
        (cause) => !Cause.hasInterrupts(cause),
        (cause) => Effect.logWarning("skill mining failed", { cause }),
      ),
      Effect.andThen(Effect.sleep("1 hour")),
      Effect.forever,
      Effect.forkScoped,
    )
  }),
})

export type MiningDeps = {
  readonly storage: Pick<Context["storage"], "get" | "set">
  readonly session: Pick<Context["session"], "list" | "context">
  readonly skill: Pick<Context["skill"], "list">
  readonly directory: AbsolutePath
  /** Mine even when the last run is less than a day old. */
  readonly force?: boolean
}

/** Returns the stored result while it is less than a day old, otherwise mines the project's sessions again. */
export const runMining = Effect.fnUntraced(function* (deps: MiningDeps) {
  const now = yield* Clock.currentTimeMillis
  const stored = decodeResult(yield* deps.storage.get(key(deps.directory))).pipe(Option.getOrUndefined)
  if (stored && !deps.force && now - stored.last < DAY) return stored

  const page = yield* deps.session.list({
    directory: deps.directory,
    parentID: null,
    order: "desc",
    limit: SESSION_LIMIT,
  })
  const traces = yield* Effect.forEach(
    page.data.filter((session) => !HomeMemoryPlugin.isMaintenanceSession(session.metadata)),
    (session) => {
      const start = DateTime.toEpochMillis(session.time.created)
      return deps.session.context({ sessionID: session.id }).pipe(
        Effect.map((messages) => ({ session: session.id, start, steps: SkillMining.fromMessages(messages) })),
        Effect.orElseSucceed(() => ({ session: session.id, start, steps: [] })),
      )
    },
    { concurrency: 4 },
  )
  const skills = (yield* deps.skill.list({ location: { directory: deps.directory } })).data
  const seen = yield* recordSeen(deps, skills, now)
  const patterns = SkillMining.mine(traces, { minSessions: MIN_SESSIONS })
  const result: Result = {
    last: now,
    sessions: traces.length,
    candidates: SkillMining.uncovered(patterns, skills).slice(0, CANDIDATE_LIMIT),
    health: SkillMining.verify(
      traces,
      patterns,
      skills.map((skill) => ({ name: skill.name, id: skill.id, content: skill.content, since: seen[skill.id] })),
    ).map((verification) => ({
      skill: verification.skill,
      workflow: verification.workflow,
      verdict: verification.verdict,
      loaded: verification.loaded,
      without: verification.without,
      notLoaded: verification.notLoaded,
    })),
  }
  yield* deps.storage.set(key(deps.directory), Schema.encodeSync(Result)(result))
  yield* Effect.logInfo("skill mining finished", {
    directory: deps.directory,
    sessions: result.sessions,
    candidates: result.candidates.length,
  })
  return result
})

/**
 * Records when each skill was first seen. A skill already present on the first run gets no date, so its first load in
 * the sessions stands in for when it appeared.
 */
const recordSeen = Effect.fnUntraced(function* (
  deps: MiningDeps,
  skills: readonly { readonly id: string }[],
  now: number,
) {
  const stored = decodeSeen(yield* deps.storage.get(seenKey(deps.directory))).pipe(Option.getOrUndefined)
  const first = stored === undefined
  const seen: Record<string, number> = { ...stored }
  const added = skills.filter((skill) => !(skill.id in seen))
  if (added.length === 0 && !first) return seen
  // -1 marks "already there when first looked", so it is remembered without inventing a date.
  for (const skill of added) seen[skill.id] = first ? PRESENT : now
  yield* deps.storage.set(seenKey(deps.directory), seen)
  return Object.fromEntries(Object.entries(seen).filter(([, time]) => time !== PRESENT))
})

/**
 * Checks each shell action of a candidate against the session's permission rules, the way the shell tool would before
 * running it, without asking the user. A skill must not tell the agent to run what the rules deny.
 */
export const checkPermissions = Effect.fnUntraced(function* (
  permission: Pick<Permission.Interface, "allows" | "assertNotDenied">,
  candidate: Candidate,
  scope: { readonly sessionID: Session.ID; readonly directory: string },
) {
  const verdicts = yield* Effect.forEach(Object.entries(candidate.samples), ([action, samples]) =>
    Effect.gen(function* () {
      const resources = yield* actionResources(action, samples, scope.directory)
      if (resources.length === 0) return [action, "ask"] as const
      const request = { sessionID: scope.sessionID, action: "shell", resources }
      const denied = yield* permission.assertNotDenied(request).pipe(
        Effect.as(false),
        Effect.catchTag("Permission.BlockedError", () => Effect.succeed(true)),
      )
      if (denied) return [action, "deny"] as const
      return [action, (yield* permission.allows(request)) ? "allow" : "ask"] as const
    }),
  )
  return { ...candidate, permissions: Object.fromEntries(verdicts) } satisfies CheckedCandidate
})

/** The permission resources the shell tool would request for an action, from the command lines it ran in. */
const actionResources = Effect.fnUntraced(function* (action: string, samples: readonly string[], directory: string) {
  const scanned = yield* Effect.forEach(samples, (sample) =>
    ShellParse.scan(sample, "bash", directory).pipe(
      Effect.map((result) => result.commands.map((command) => command.resource)),
      Effect.orElseSucceed(() => []),
    ),
  )
  // A command line holds other commands too (`cd app && make deploy`); keep the ones that are this action.
  return [...new Set(scanned.flat())].filter(
    (resource) => SkillMining.shellSteps(resource, { error: false, denied: false })[0]?.token === action,
  )
})

export function instructions(candidates: readonly CheckedCandidate[], health: readonly Health[], sessions: number) {
  const sections = [
    "The user ran /suggest-skills. Commands are normalized: paths became <path>, numbers <n>, quoted text Q.",
    ...(candidates.length > 0 ? [candidateSection(candidates, sessions)] : []),
    ...(health.length > 0 ? [healthSection(health)] : []),
    `Present this to the user briefly. ${candidates.length > 0 ? "List the new candidates as a numbered list: what each workflow does in plain words and why a skill would help (how often it recurs, whether runs fumble). Skip any that is plainly not worth a skill and say why. " : ""}${health.length > 0 ? "Then report on the existing skills in one line each. " : ""}Ask what to do, then stop and wait; do not write or change any file before the user picks.`,
    WRITING,
  ]
  return sections.join("\n\n")
}

function candidateSection(candidates: readonly CheckedCandidate[], sessions: number) {
  const list = candidates.map((candidate, index) =>
    [
      `${index + 1}. ${candidate.actions.join(" + ")}`,
      `   Seen in ${candidate.sessions} of the last ${sessions} sessions; ${Math.round(candidate.troubleRate * 100)}% of runs had a failed or refused step.`,
      `   Most common order: ${candidate.variants[0]?.steps.join(" → ") ?? candidate.actions.join(" → ")}`,
      ...Object.entries(candidate.examples).map(([action, lines]) => `   ${action}: ${lines.join(" | ")}`),
      ...Object.entries(candidate.permissions).flatMap(([action, verdict]) =>
        verdict === "allow"
          ? []
          : [`   Permission for ${action}: ${verdict === "deny" ? "DENIED by this project's rules" : "needs approval each time"}`],
      ),
      `   Sessions: ${candidate.sessionIDs.slice(0, 5).join(", ")}`,
    ].join("\n"),
  )
  return `New skill candidates: workflows that recur across this project's recent sessions and that no existing skill describes.\n\n${list.join("\n\n")}`
}

function healthSection(health: readonly Health[]) {
  const lines = health.map((entry) => {
    const measured = `with it a run takes ${entry.loaded.span} steps (median, ${entry.loaded.runs} runs) and has ${entry.loaded.trouble.toFixed(1)} failed or refused steps; without it ${entry.without.span} steps and ${entry.without.trouble.toFixed(1)} (${entry.without.runs} runs)`
    const head = `- ${entry.skill} (${entry.workflow.join(" + ")}):`
    if (entry.verdict === "unused")
      return `${head} UNUSED. Since it was added the agent ran this workflow ${entry.notLoaded} times without loading it, and ${entry.loaded.runs} times with it. Its description probably does not match how the user asks for this task: offer to rewrite the description.`
    if (entry.verdict === "worse")
      return `${head} WORSE WITH THE SKILL: ${measured}. More failed or refused steps usually mean a step changed or the skill tells the agent to run something the permission rules block: offer to compare it with how recent sessions actually ran the workflow and update it.`
    return `${head} helps: ${measured}.`
  })
  return `Existing skills, measured on the same sessions (first run per session of the workflow each skill describes):\n${lines.join("\n")}`
}

const WRITING = `To write a skill the user picks, read the listed sessions with the session tools (with full tool calls) and the repository's scripts until you know the real procedure, then write .opencode/skills/<name>/SKILL.md:
- frontmatter: name (short kebab-case) and description (when to use it, in the words the user would use when asking for this task)
- the steps in order with the exact commands, which directory to run them from, and how to tell each one worked
- what to do when a step fails, from how earlier sessions recovered
- a final check that proves the workflow succeeded
Permissions were checked against this session's rules. Never put a DENIED command in a skill: find the allowed way to reach the same result from the sessions or the repository, or tell the user the workflow cannot run unattended here. Mark steps that need approval as such in the skill. Do not include commands that were refused in earlier sessions; use what was eventually allowed. To fix an existing skill, edit its SKILL.md in place. Tell the user the file path when done.`
