import {
  compactionPolicyForModel,
  type RootCompactionPolicy,
} from '@codebuff/common/constants/compaction-policy'
import { BASE3_BATCHING_STEP_PROMPT, BASE3_WRITING_TURN_PROMPT } from '@codebuff/common/constants/base3-step-prompt'
import { TURN_ENDING_NOTE_WITH_WRITING_REMINDER, withSystemReminderTags } from '@codebuff/common/util/system-reminder'
import { BASE3_FREEBUFF_OPENING } from '@codebuff/common/constants/free-agents'
import {
  FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
  FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID,
  FREEBUFF_SOLAR_MINI_4_MODEL_ID,
  FREEBUFF_SOLAR_PRO_4_MODEL_ID,
  freebuffModelIdMatches,
} from '@codebuff/common/constants/freebuff-models'
import {
  TURN_ENDING_NOTE,
  TURN_ENDING_RULE,
} from '@codebuff/common/constants/turn-ending-rule'
import {
  agentChecksGuidance,
  agentMessagesGuidance,
  WORKSPACE_QUESTION_GUIDANCE,
} from '@codebuff/common/constants/agent-work-style'

import { leanContextGuidance } from './lean-context'
import {
  gravityIndexGuidance,
  OPUS_MODEL,
  publisher,
  SKILL_DISCOVERY_GUIDANCE,
} from './constants'
import {
  PLACEHOLDER,
  type SecretAgentDefinition,
} from './types/secret-agent-definition'

/**
 * Working in batches, appended to base3's prompt for the roots that ask for it
 * (`batching`) on the models in BATCHING_MODELS. Every response re-sends the
 * conversation, so the same work in fewer responses is faster and cheaper
 * (docs/benchmarks/base3-batched/README.md).
 * It comes after the dynamic context, outside the core the server compares
 * (web/src/llm-api/root-instruction-contract.ts), so older clients still match.
 * Its one-line reminder is the `stepPrompt` below.
 *
 * No cost or budget wording. Users quoted Flash thinking "my budget is
 * limited" before a cheap partial fix (2026-10-31, 11-02); this section's
 * "costs less" was one of the two places our prompts suggested it (the other
 * was the server's DEEPSEEK_BREVITY_NUDGE). The "never about doing less" line
 * is what fixed the same failure for a lean row (lean-context.ts).
 */
const BATCHING_GUIDANCE = `# Work in batches

Each response is a round trip, so do as much as you can in each one. Batching is about fewer round trips, never about doing less: do every part of the request and verify it.

- Make every tool call that does not need another call's result in the same response.
- Search: send every code_search and glob you can think of together (the names, strings and paths it could be under), not one search per response.
- Read: read every file that looks relevant in one read_files call, often 5 to 15 of them. Read more only when a result points to a specific file.
- Explore with code_search, glob, list_directory and read_files, not ls, cat, grep and find in the terminal: they take many patterns or paths per call, and each lone terminal command is a round trip of its own.
- Edit: make all the edits you already know in one response.
- Check: run the checks in the same response as your last edits, as one command that runs every check the change needs (for example the typecheck and the tests that cover it) and echoes each exit status. Do not pipe it into head or tail.`

/**
 * The models the section and its reminder are measured to help: on DeepSeek
 * V4.1 Flash they finished sooner at the same score. On GPT-6 Luna the section
 * bought no time, and on MiMo v2.5 it cost score, so both keep base3's prompt
 * as it was (docs/benchmarks/base3-batched/README.md). Add a model only with a
 * paired buffbench run on it that also checks its cache hit: the reminder
 * comes with the section.
 */
const BATCHING_MODELS = [
  FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
  // The same model in fast mode, on a lane in front of DeepSeek's own API,
  // which caches partial prefixes as Flash's lanes do.
  FREEBUFF_DEEPSEEK_V4_FLASH_FAST_MODEL_ID,
]

/**
 * The models that end a turn on a status line or a plan instead of calling the
 * tool that does the work, and so get TURN_ENDING_NOTE as `instructionsPrompt`
 * — the rule again, right after every user message. The system prompt's
 * TURN_ENDING_RULE alone does not stop them (docs/freebuff-muse-spark.md).
 * Every copy stays in history, so the cached prefix only grows.
 *
 * Muse Spark 1.3 has been here since 2026-10-11, and the note measurably
 * worked: across the Desktop 0.0.171 -> 0.0.172 boundary its short
 * status-line turns (no tool call, 20-400 characters) fell from 8.5% to 2.9%
 * of turns.
 *
 * Solar Pro 4 and Solar Mini 4 joined on 2026-10-14, after five reports in a
 * week ("solar pro keep not replying me when it finish my task", "do not write
 * code into the project") and this measurement over 24h of completed,
 * user-initiated Desktop turns (`desktop.turn_completed`), prose-only meaning
 * zero tool calls and over 1,000 characters of reply:
 *
 *   upstage/solar-pro4           12,742 turns  24.0% prose-only
 *   upstage/solar-mini4           2,302 turns  18.8%
 *   z-ai/glm-5.3-flash           15,484 turns   6.9%
 *   deepseek/deepseek-v4-flash   33,165 turns   1.7%
 *
 * It is not the user mix: among the 402 users with 3+ turns on both models in
 * that window, Solar Pro 4 ended 41.7% of turns with no tool call against
 * DeepSeek V4 Flash's 17.1%. Truncated tool calls (0.25% of turns) and tool
 * markup written as prose (1.3%, LOWER than DeepSeek's 2.0%) are both far too
 * small to be the cause.
 *
 * The note addresses the status-line half. The long-prose half — a model that
 * has decided the request was a question — is a prompt question the note's
 * last sentence arguably licenses, and wants an eval rather than a patch.
 */
const TURN_ENDING_NOTE_MODELS = [
  FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID,
  FREEBUFF_SOLAR_PRO_4_MODEL_ID,
  FREEBUFF_SOLAR_MINI_4_MODEL_ID,
]

/** The root's routing. A subagent that inherits its prompt sends the same, so it reaches the
 *  endpoint holding the root's prompt cache, under the same data policy. */
export function base3ProviderOptions(
  model: string,
): NonNullable<SecretAgentDefinition['providerOptions']> {
  return model.startsWith('anthropic/')
    ? { only: ['amazon-bedrock'], data_collection: 'deny' }
    : { data_collection: 'deny' }
}

export function createBase3(
  model: SecretAgentDefinition['model'] = OPUS_MODEL,
  options: {
    /** Overrides the per-model policy. A server-catalog row supplies it,
     *  because its `model` is an opaque handle the lookup cannot key on; its
     *  `maxContextLength` replaces the runtime's per-model budget lookup for
     *  the same reason. `lean` (with a `maxContextLength`) adds the
     *  context-budget prompt section. */
    compaction?: RootCompactionPolicy
    /** Web/Cloud owns persistent processes through managed sessions. */
    supportsBackgroundCommands?: boolean
    /** Append the "Work in batches" section, on a model in BATCHING_MODELS.
     *  For the roots that run the user's coding agent in build mode: the CLI
     *  (`createBase3CliRoot`), Desktop and Desktop Cloud. Desktop Cloud passes
     *  it in plan mode too, so its system prompt stays the same across a
     *  Plan/Build switch, and drops the step reminder there. Desktop's plan
     *  mode, sponsored runs and Web/Cloud (whose platform runs the checks)
     *  leave it off, and a lean row never gets it: its context budget says to
     *  read narrowly. */
    batching?: boolean
    /** The compiled model a catalog handle stands for, which decides the
     *  per-model parts below; defaults to `model`. */
    compiledModelId?: string
    /** Desktop and the current Cloud workspace omit todos and ask only when blocked. */
    workspace?: boolean
  } = {},
): Omit<SecretAgentDefinition, 'id'> {
  const turnEndingNote = TURN_ENDING_NOTE_MODELS.some((id) =>
    freebuffModelIdMatches(options.compiledModelId ?? model, id),
  )
  const batchingModel = BATCHING_MODELS.some((id) =>
    freebuffModelIdMatches(options.compiledModelId ?? model, id),
  )
  const { lean, ...compactContext }: RootCompactionPolicy =
    options.compaction ?? compactionPolicyForModel(model)
  const leanGuidance =
    lean && compactContext.maxContextLength
      ? `\n${leanContextGuidance(compactContext.maxContextLength)}\n`
      : ''
  const batching = options.batching === true && batchingModel && !lean
  return {
    publisher,
    model,
    providerOptions: base3ProviderOptions(model),
    displayName: 'Buffy',
    spawnerPrompt:
      'Single-loop coding agent that explores, edits, and verifies directly with its own tools',
    inputSchema: {
      prompt: {
        type: 'string',
        description: 'A coding task to complete',
      },
    },
    outputMode: 'last_message',
    includeMessageHistory: true,
    windowedFileReads: true,
    // A root built on this that can spawn lists those agents once, at the end
    // of its system prompt, not in a message after every user prompt that
    // stays in history.
    spawnableAgentsInSystemPrompt: true,
    // Per-model idle gap and token floor (common/src/constants/
    // compaction-policy.ts). Explicit, not `true`: a bare `true` would take
    // the runtime default instead of the model's.
    compactContext,
    instructionsPrompt: turnEndingNote ? TURN_ENDING_NOTE_WITH_WRITING_REMINDER : withSystemReminderTags(BASE3_WRITING_TURN_PROMPT),
    // The section's reminder at the end of every step. Read once, Flash
    // drifts back to one call per step; repeated, it keeps batching. It stays
    // in history (run-agent-step.ts, 2026-11-11): deleted each step, no
    // request extended the previous one, and Flash's lanes re-read the
    // previous step's tail and output uncached on every step (about a quarter
    // of its cache misses). The server skips it where it reads the user's own
    // words (`isRootStepReminderMessage`).
    ...(batching ? { stepPrompt: BASE3_BATCHING_STEP_PROMPT } : {}),
    toolNames: [
      'read_files',
      'str_replace',
      'write_file',
      'run_terminal_command',
      'code_search',
      'glob',
      'list_directory',
      'read_tool_output',
      ...(options.workspace ? [] : ['write_todos'] as const),
    ],

    // No deadline, time-budget or "minimal result early" wording: no product
    // host gives the model a deadline, and that wording made models invent
    // one and stop short. A host with a real deadline passes `deadlineAt`; the
    // runtime then states it.
    systemPrompt: `${BASE3_FREEBUFF_OPENING}

Current date: ${PLACEHOLDER.CURRENT_DATE}.

# Rules

- Do all of what the user asked and nothing more. A question gets an answer, not a change. A small request gets a direct fix.
- Write briefly and to the point, in ASD-STE100 English.
- ${options.workspace ? WORKSPACE_QUESTION_GUIDANCE : 'If a request is broad ("build me an app"), choose the smallest version that meets the goal, build it, and say what you chose.'}
- Follow the project's conventions. Use a library only if the project already uses it.
- Edit existing files before you create new ones.
- Check the result against the exact requirements in the request (paths, names, formats).
- ${options.supportsBackgroundCommands === false ? 'Terminal commands run only SYNC here. Use the preview controls for servers. Split long jobs into short commands.' : 'Use BACKGROUND for servers and long jobs, and check their logs. You get a message when it ends only if its result says so. If not, wait for it with a SYNC command, or tell the user you will not be told when it ends.'}
- Do not run commands that are hard to undo (git push, reset, deploy) unless the user asks.
- Stay in the project folder. Do not read outside it unless the user gives you the path.

${agentMessagesGuidance(TURN_ENDING_RULE, { todos: !options.workspace })}

${agentChecksGuidance({ website: options.workspace === true })}

${PLACEHOLDER.KNOWLEDGE_FILES_CONTENTS}
${leanGuidance}${batching ? `\n${BATCHING_GUIDANCE}` : ''}`,
  }
}

/**
 * The CLI's own base3 roots: every Freebuff model the picker offers, and the
 * eval roots.
 *
 * Kept separate from `createBase3` rather than folded into it, because Freebuff
 * Desktop derives its toolset from `createBase3().toolNames` and would silently
 * inherit whatever is added here (THREAD_AGENT_TOOLS in
 * freebuff-desktop/.../thread-agent.ts unions that array with its own extras).
 * The bare eight are the harness; what follows is CLI product surface.
 *
 * One thing is load-bearing, for the same reason it is on the Web roots
 * (docs/freebuff-base3-harness.md): the appendix is APPENDED. The root prompt
 * must keep its canonical opening first (`hasFreebuffRootSystemPromptOpening`).
 */
export function createBase3CliRoot(
  options: {
    model: SecretAgentDefinition['model']
    /** Freebuff branding and meta-information instead of Codebuff's. */
    isFreebuff?: boolean
    /** Drop the tools that address a human. For the eval harness, where an
     *  ask_user call would stall the run rather than gather anything. */
    noAskUser?: boolean
    /** Drop web_search and read_url. For the eval harness: the evaluated
     *  repositories are public, and a search result that quotes their
     *  current code is the answer key (36% of base3's search results in the
     *  2026-10-04 runs cited the repository under evaluation). */
    noWeb?: boolean
    /** Harness guidance that belongs BETWEEN base3's prompt and the CLI
     *  appendix (base3-fast's fan-out section). Appended, never prepended,
     *  for the reason the appendix is: the canonical opening stays at byte 0. */
    extraSystemPrompt?: string
    /** The model's human name, for the meta-information line. A server
     *  catalog root's `model` is an opaque handle, which must not be what the
     *  prompt tells the model it is running on. */
    modelLabel?: string
    /** See createBase3. */
    compaction?: RootCompactionPolicy
    /** See createBase3. */
    compiledModelId?: string
    /** See createBase3. On for CLI roots; the sponsored root turns it off. */
    batching?: boolean
  },
): Omit<SecretAgentDefinition, 'id'> {
  const {
    model,
    isFreebuff = false,
    noAskUser = false,
    noWeb = false,
    extraSystemPrompt,
  } = options
  const base3 = createBase3(model, {
    compaction: options.compaction,
    compiledModelId: options.compiledModelId,
    batching: options.batching ?? true,
  })

  const root: Omit<SecretAgentDefinition, 'id'> = {
    ...base3,
    // base3's own eight, then the CLI surface: `web_search`/`read_url`
    // replace the researcher subagents base2 spawned; the next five drive the
    // ask-user panel, the followup cards, service discovery, rendered UI and
    // skills; generate_image makes art for the project. (The shipped-agents
    // CI guard checks this toolset by importing the definitions, so it may be
    // assembled rather than restated.)
    toolNames: [
      ...base3.toolNames!,
      'web_search',
      'read_url',
      'ask_user',
      'suggest_followups',
      'gravity_index',
      'render_ui',
      'skill',
      'generate_image',
    ],
    systemPrompt: `${base3.systemPrompt}
${extraSystemPrompt ? `${extraSystemPrompt}\n` : ''}${buildCliAppendix({
      isFreebuff,
      model: options.modelLabel ?? model,
    })}`,
  }

  const withheld = new Set<string>([
    ...(noAskUser ? HUMAN_TOOL_NAMES : []),
    ...(noWeb ? WEB_TOOL_NAMES : []),
  ])
  if (withheld.size === 0) return root
  return {
    ...root,
    toolNames: root.toolNames?.filter((name) => !withheld.has(name)),
  }
}

/** The web, which the eval harness withholds from both arms (see `noWeb`). */
const WEB_TOOL_NAMES: ReadonlySet<string> = new Set(['web_search', 'read_url'])

/** Offered only when there is a human on the other end. */
const HUMAN_TOOL_NAMES: ReadonlySet<string> = new Set([
  'ask_user',
  'suggest_followups',
])


function buildCliAppendix({
  isFreebuff,
  model,
}: {
  isFreebuff: boolean
  /** The model id, or its human name when the id is an opaque handle. */
  model: string
}): string {
  return `
# Working with the user
${gravityIndexGuidance()}
${SKILL_DISCOVERY_GUIDANCE}

# ${isFreebuff ? 'Freebuff' : 'Codebuff'}

Model: ${model}.${
  isFreebuff
    ? ' Freebuff is a free AI coding tool (freebuff.com).'
    : `\n\n${[
        'Users send prompts to you in one of a few user-selected modes, like DEFAULT, LITE, MAX, or PLAN.',
        "Every prompt sent consumes the user's credits, which is calculated based on the API cost of the models used.",
        'The user can use the "/usage" command to see how many credits they have used and have left, so you can tell them to check their usage this way.',
        'For other questions, you can direct them to codebuff.com, or especially codebuff.com/docs for detailed information about the product.',
      ].join('\n')}`
}

${PLACEHOLDER.SYSTEM_INFO_PROMPT}
`
}
