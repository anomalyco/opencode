import z from 'zod/v4'

import { jsonToolResultSchema, repairInput } from '../utils'

import type { $ToolParams } from '../../constants'

/**
 * Ceiling on a model-chosen SYNC command timeout.
 *
 * The value came straight from the model to the client with nothing in between
 * — no clamp anywhere in the runtime — and the only guidance was "Default 30".
 * In practice models picked 3-minute, 10-minute and 50-minute budgets for work
 * that finishes in seconds, and the cost of an over-long value is paid entirely
 * by the user: when the command does hang, they wait the whole budget watching
 * nothing happen.
 *
 * 10 minutes is above any legitimate SYNC command we ship (the longest bundled
 * agent budget is the librarian's 180s `git clone`) while cutting the tail that
 * makes a hang indistinguishable from a freeze. Genuinely open-ended work has
 * two better doors that this does not touch: `-1` for an explicit indefinite
 * wait, and `process_type: BACKGROUND` for long-running processes.
 */
export const MAX_TERMINAL_TIMEOUT_SECONDS = 600
export const MAX_TERMINAL_TIMEOUT_MINUTES = MAX_TERMINAL_TIMEOUT_SECONDS / 60

/** Ends every SYNC timeout message. Without it the model mostly re-ran the command and waited
 *  again (36% of hosted timeouts, Nov 2026); with it, more moved the work to the background. */
export const COMMAND_TIMEOUT_HINT =
  'For long-running work, run it with process_type BACKGROUND, redirecting its output to a log, then read the log.'

/** Clamp a model-supplied timeout, preserving the -1 "no timeout" sentinel and
 *  leaving an absent value to the schema default. */
export function clampTerminalTimeoutSeconds(
  seconds: number | undefined,
): number | undefined {
  if (seconds === undefined) return undefined
  if (seconds === -1) return -1
  if (!Number.isFinite(seconds)) return MAX_TERMINAL_TIMEOUT_SECONDS
  // A zero or negative value other than -1 is nonsense rather than a request
  // for a short wait; fall back to the default instead of failing instantly.
  if (seconds <= 0) return 30
  return Math.min(seconds, MAX_TERMINAL_TIMEOUT_SECONDS)
}

export const terminalCommandOutputSchema = z.union([
  z.object({
    command: z.string(),
    processId: z.number(),
    backgroundProcessStatus: z.enum(['running', 'completed', 'error']),
    stdoutPath: z.string().optional(),
    stderrPath: z.string().optional(),
    message: z.string().optional(),
  }),
  z.object({
    command: z.string(),
    startingCwd: z.string().optional(),
    message: z.string().optional(),
    stderr: z.string().optional(),
    stdout: z.string().optional(),
    exitCode: z.number().optional(),
    /** One line naming the real shell when the output shows a dialect
     * mismatch (`common/src/util/shell-mismatch-hint.ts`). */
    hint: z.string().optional(),
  }),
  z.object({
    command: z.string(),
    startingCwd: z.string().optional(),
    message: z.string().optional(),
    stderr: z.string().optional(),
    stdoutOmittedForLength: z.literal(true),
    exitCode: z.number().optional(),
    hint: z.string().optional(),
  }),

  z.object({
    command: z.string(),
    errorMessage: z.string(),
  }),
])

/**
 * The commit guidance, with or without the agent attribution trailer.
 *
 * `attribution: false` exists for ONE caller shape: a run whose commit lands in
 * somebody else's repository on somebody else's behalf. Today that is a
 * sponsored proposal — an advertiser-authored change, committed on a branch in
 * a user's own checkout, delivered through a pull request whose body already
 * says where it came from. A `Co-Authored-By` line there attributes the change
 * to us in a stranger's history, on a change we did not author, redundantly.
 *
 * Suppressed in the TOOL DESCRIPTION rather than by adding a "do not add a
 * trailer" bullet to the run's prompt, because this description ships a worked
 * `git commit` example containing the trailer, and a prose instruction losing
 * to a concrete example is the ordinary failure here. The variant removes the
 * footer step and the example both.
 *
 * Both variants share the same task-authorization guidance. This option only
 * changes commit attribution.
 *
 * `attribution: true` is still the shipped default, and it is still a footer
 * the agent adds without being asked. What it is NOT is unconditional: a user
 * who asks for no AI attribution, or a repository whose instruction file says
 * so, gets none. That exception is stated inside step 4 and repeated beside
 * the worked example, for the reason above — a user's prose instruction
 * arriving in the run's prompt loses to a concrete example in the tool
 * description, which is how a user came to report (2026-10-14) that there was
 * no way to turn the trailer off. There is no user-facing switch for it yet;
 * `suppressCommitAttribution` is an agent-definition field, not a setting.
 */
export function buildGitCommitGuidePrompt(options: {
  attribution: boolean
}): string {
  return GIT_COMMIT_GUIDE_HEAD.concat(
    options.attribution ? GIT_COMMIT_ATTRIBUTION_STEP : GIT_COMMIT_PLAIN_STEP,
    GIT_COMMIT_GUIDE_TAIL,
  )
}

const GIT_COMMIT_ATTRIBUTION_STEP = `4. End the message with this footer, unless the user or an instruction file says no AI attribution:
   🤖 Generated with Codebuff
   Co-Authored-By: Codebuff <noreply@codebuff.com>`

const GIT_COMMIT_PLAIN_STEP = `4. Add no footer, trailer or co-author line.`

const GIT_COMMIT_GUIDE_HEAD = `
Git commits (only when the user asks):
1. Run git diff and git log, to see the changes and the message style.
2. Stage only the files of this change.
3. Write 1 or 2 sentences that say why.
`

const GIT_COMMIT_GUIDE_TAIL = `
5. Use a HEREDOC for the message. Do not push unless the user asked. Do not make an empty commit. Do not use interactive flags (-i).`

/** The default commit guidance, including attribution. */
export const gitCommitGuidePrompt = buildGitCommitGuidePrompt({
  attribution: true,
})

/** Other words models use for SYNC (Solar, Nov 2026, ~55 calls/day). */
const SYNC_SYNONYMS = new Set(['SYN', 'SYNCHRONOUS', 'BLOCKING'])

/**
 * Repairs slips seen in production: `cmd` (another shell tool's name for
 * `command`), and a `process_type` like "SYNC\n", "background" or "synchronous".
 */
function normalizeCommandInput(input: Record<string, unknown>) {
  if (input.command === undefined && typeof input.cmd === 'string') {
    input.command = input.cmd
  }
  if (typeof input.process_type === 'string') {
    const type = (input.process_type.trim().split(/\s+/)[0] ?? '').toUpperCase()
    input.process_type = SYNC_SYNONYMS.has(type) ? 'SYNC' : type
  }
  return input
}

const toolName = 'run_terminal_command'
const endsAgentStep = true
const commandSchema = z.object({
  // Can be empty to use it for a timeout.
  command: z
    .string()
    .min(1, 'Command cannot be empty')
    .describe(
      'Bash command. Use bash syntax on Windows too (rm, mv, /dev/null). Never use > nul.',
    ),
  process_type: z
    .enum(['SYNC', 'BACKGROUND'])
    .default('SYNC')
    .describe(
      'SYNC waits for the output. BACKGROUND starts the command and returns at once.',
    ),
  cwd: z
    .string()
    .optional()
    .describe('Directory to run in. Default: the project root.'),
  timeout_seconds: z
    .number()
    .default(30)
    .optional()
    .transform(clampTerminalTimeoutSeconds)
    .describe(
      `Seconds to wait. Default 30. Leave it out for most commands. Max ${MAX_TERMINAL_TIMEOUT_SECONDS}. -1 waits with no limit. Not used for BACKGROUND.`,
    ),
})
const inputSchema = repairInput(normalizeCommandInput, commandSchema)
const buildDescription = (options: { attribution: boolean }) =>
  `
Run a bash command.
- The user's request lets you do the normal steps for it: run scripts, install packages, build, test, start servers. Do not ask again for these.
- Ask first before you push, deploy, publish, change production data, delete data you did not make, or change system settings.
- If a tool refuses an action, do not try to go around it.
- Use the file edit tools to change source files.
- Check the exit code and the result before you say that it worked.
${buildGitCommitGuidePrompt(options)}`.trim()

const description = buildDescription({ attribution: true })

/**
 * The `run_terminal_command` description with every agent-attribution trailer
 * removed, for a run that commits into somebody else's repository.
 *
 * Selected per run in `getToolSet`, off the agent definition's
 * `suppressCommitAttribution`. See {@link buildGitCommitGuidePrompt}.
 */
export const runTerminalCommandNoAttributionDescription = buildDescription({
  attribution: false,
})

export const runTerminalCommandParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(terminalCommandOutputSchema),
} satisfies $ToolParams
