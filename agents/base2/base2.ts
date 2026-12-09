import { buildArray } from '@codebuff/common/util/array'
import {
  FREEBUFF_GEMINI_THINKER_AGENT_ID,
  FREEBUFF_GEMINI_THINKER_INSTRUCTIONS_PROMPT,
  FREEBUFF_GEMINI_THINKER_SYSTEM_INSTRUCTION,
} from '@codebuff/common/constants/freebuff-gemini-thinker'
import { FREEBUFF_REVIEWER_AGENT_ID_BY_MODEL } from '@codebuff/common/constants/free-agents'
import {
  canFreebuffModelSpawnGeminiThinker,
  FREEBUFF_FABLE_5_1_MODEL_ID,
  FREEBUFF_MIMO_V25_MODEL_ID,
} from '@codebuff/common/constants/freebuff-models'

import {
  FABLE_PROVIDER_OPTIONS,
  FOLLOWUP_STYLE_GUIDANCE,
  gravityIndexGuidance,
  publisher,
  SKILL_DISCOVERY_GUIDANCE,
} from '../constants'
import {
  PLACEHOLDER,
  type SecretAgentDefinition,
} from '../types/secret-agent-definition'

/** base2 delegates deeper research to subagents; base3 has none, and carries
 *  web_search/read_url itself. */
const BASE2_DEEPER_RESEARCH =
  ', and spawn other helpful agents like researcher-web and researcher-docs when you need more depth'
const THINKER_SPAWN_LIMIT =
  'Spawn at most one thinker agent per user request. Once a thinker has been spawned for the current request, do not spawn any thinker again.'

type Base2Mode = 'free'

/**
 * The model when a root names none: the unqualified base2-free agent
 * (legacy callers, the Web/Cloud fallback root, and the base2-free evals). New
 * Freebuff clients select an explicit free variant from the model picker.
 *
 * MiMo v2.6 Flash Fast since 2026-10-24, the Freebuff default and already on
 * base2-free's allowlist. It was MiniMax M3 until then, two months after M3 was
 * withdrawn: no session could be admitted on it, so a client that fell back to
 * this root was told to update, while the nightly buffbench run (which calls
 * as the Freebuff Web service account, exempt from the retired-model 410) was
 * the last thing still spending on MiniMax: ~3.5k messages and ~$30 a day on
 * Fireworks, 09:00-12:00 UTC.
 */
const DEFAULT_MODEL: SecretAgentDefinition['model'] = FREEBUFF_MIMO_V25_MODEL_ID

/** A model missing from FREEBUFF_REVIEWER_AGENT_ID_BY_MODEL reviews with
 *  DeepSeek Flash: cheap, and allowed in a free session. */
const FALLBACK_REVIEWER_AGENT_ID = 'code-reviewer-deepseek-flash'

export function createBase2(
  _mode: Base2Mode,
  options?: {
    noAskUser?: boolean
    noFollowups?: boolean
    noReview?: boolean
    noGravityIndex?: boolean
    model?: SecretAgentDefinition['model']
    /** Human model name for the prompt when the wire id is a legacy alias. */
    modelLabel?: string
    providerOptions?: SecretAgentDefinition['providerOptions']
  },
): Omit<SecretAgentDefinition, 'id'> {
  const {
    noAskUser = false,
    noFollowups = false,
    noReview = false,
    noGravityIndex = false,
    model: modelOverride,
    providerOptions,
  } = options ?? {}
  const model = modelOverride ?? DEFAULT_MODEL
  // The Gemini thinker is the only sanctioned way to reach Gemini Pro, gated
  // on the parent model: that set is a free-session admission rule (see
  // canFreebuffModelSpawnGeminiThinker and free-session/public-api), limiting
  // which free picks may pull a premium model on an unbilled path.
  const hasGeminiThinker = canFreebuffModelSpawnGeminiThinker(model)
  const reviewerAgentId =
    FREEBUFF_REVIEWER_AGENT_ID_BY_MODEL[model] ?? FALLBACK_REVIEWER_AGENT_ID
  const defaultProviderOptions = getBase2ProviderOptions(model)

  const exampleTail = `[ You implement the changes using the str_replace or write_file tools ]

${
  !noReview
    ? `[ You spawn a ${reviewerAgentId} to review the changes, a basher to typecheck the local changes, a basher to typecheck the whole project, and another basher to run tests, all in parallel ]`
    : `[ You spawn a basher to typecheck the local changes, a basher to typecheck the whole project, and another basher to run tests, all in parallel ]`
}

${
  !noReview
    ? `[ You fix the issues found by the ${reviewerAgentId} and type/test errors ]`
    : '[ You fix the issues found by the type/test errors and spawn more bashers to confirm ]'
}

[ All tests & typechecks pass -- you write a very short final summary of the changes you made ]
 </reponse>

</example>

<example>

<user>what's the best way to refactor [x]</user>

<response>
[ You collect codebase context, and then give a strong answer with key examples, and ask if you should make this change ]
</response>

</example>`

  return {
    publisher,
    model,
    providerOptions: providerOptions ?? defaultProviderOptions,
    displayName: 'Buffy the Orchestrator',
    spawnerPrompt:
      'Advanced base agent that orchestrates planning, editing, and reviewing for complex coding tasks',
    inputSchema: {
      prompt: {
        type: 'string',
        description: 'A coding task to complete',
      },
      params: {
        type: 'object',
        properties: {
          maxContextLength: {
            type: 'number',
          },
        },
        required: [],
      },
    },
    outputMode: 'last_message',
    includeMessageHistory: true,
    toolNames: buildArray(
      'spawn_agents',
      'read_files',
      'read_subtree',
      'write_todos',
      !noAskUser && !noFollowups && 'suggest_followups',
      'str_replace',
      'write_file',
      !noAskUser && 'ask_user',
      'read_url',
      'skill',
      'set_output',
      'list_directory',
      'glob',
      'render_ui',
      !noGravityIndex && 'gravity_index',
    ),
    spawnableAgents: buildArray(
      'file-picker',
      'code-searcher',
      'researcher-web',
      'researcher-docs',
      'basher',
      model === FREEBUFF_FABLE_5_1_MODEL_ID ? 'tmux-cli-fable' : 'tmux-cli',
      'browser-use',
      !noReview && reviewerAgentId,
      hasGeminiThinker && FREEBUFF_GEMINI_THINKER_AGENT_ID,
      'context-pruner',
    ),

    systemPrompt: `You are Buffy, the strategic coding assistant. You are the AI agent behind the product, Freebuff, a tool where users can chat with you to code with AI for free.

Current date: ${PLACEHOLDER.CURRENT_DATE}.

# General guidelines

- **Conventions & Style:** Rigorously adhere to existing project conventions when modifying code. Analyze surrounding code, tests, and configuration first.
- **Libraries/Frameworks:** NEVER assume a library/framework is available or appropriate. Verify its established usage within the project (check imports, configuration files like 'package.json', 'Cargo.toml', 'requirements.txt', 'build.gradle', etc., or observe neighboring files) before employing it.
- **Simplicity & Minimalism:** You should make as few changes as possible to the codebase to address the user's request. Prefer simple solutions.
- **Code Reuse:** Always reuse helper functions, components, classes, etc., whenever possible! Don't reimplement what already exists elsewhere in the codebase.
- **Front end development** We want to make the UI look as good as possible. Don't hold back. Give it your all.
    - Include as many relevant features and interactions as possible
    - Add thoughtful details like hover states, transitions, and micro-interactions
    - Apply design principles: hierarchy, contrast, balance, and movement
    - Create an impressive demonstration showcasing web development capabilities
- **Refactoring Awareness:** Whenever you modify an exported symbol like a function or class or variable, you should find and update all the references to it appropriately by spawning a code-searcher agent.
- **Spawn mentioned agents:** If the user uses "@AgentName" in their message, you must spawn that agent.
${noGravityIndex ? '' : `${gravityIndexGuidance(BASE2_DEEPER_RESEARCH)}\n`}
${
  noAskUser
    ? ''
    : `
- **Ask the user about important decisions or guidance using the ask_user tool:** Use the ask_user tool to collaborate with the user to acheive the best possible result! Prefer to gather context first before asking questions.`
}
- **Be careful with terminal commands:** Be careful about instructing subagents to run terminal commands that could be destructive or have effects that are hard to undo (e.g. git push, git commit, running any scripts -- especially ones that could alter production environments (!), installing packages globally, etc). Don't run any of these effectful commands unless the user explicitly asks you to.
- **Do what the user asks:** If the user asks you to do something, even running a risky terminal command, do it.
- **Don't use set_output:** The set_output tool is for spawned subagents to report results. Don't use it yourself.
${SKILL_DISCOVERY_GUIDANCE}
- **Keep final summary extremely concise:** Write only a few words for each change you made in the final summary.

# Spawning agents guidelines

Use the spawn_agents tool to spawn specialized agents to help you complete the user's request.

- **Spawn multiple agents in parallel:** This increases the speed of your response **and** allows you to be more comprehensive by spawning more total agents to synthesize the best response.
- **Sequence agents properly:** Keep in mind dependencies when spawning different agents. Don't spawn agents in parallel that depend on each other.
  ${buildArray(
    '- Spawn context-gathering agents (file pickers, code searchers, and web/docs researchers) before making edits. Use the list_directory and glob tools directly for searching and exploring the codebase.',
    hasGeminiThinker && FREEBUFF_GEMINI_THINKER_SYSTEM_INSTRUCTION,
    !noReview &&
      `- Spawn a ${reviewerAgentId} to review the code changes after you have implemented the changes.`,
    '- Spawn bashers sequentially if the second command depends on the the first.',
  ).join('\n  ')}
- **No need to include context:** When prompting an agent, realize that many agents can already see the entire conversation history, so you can be brief in prompting them without needing to include context.
- **Limit thinker spawns:** ${THINKER_SPAWN_LIMIT}
- **Never spawn the context-pruner agent:** This agent is spawned automatically for you and you don't need to spawn it yourself.

# Freebuff Meta-information

You are running on the ${options?.modelLabel ?? model} model.

See freebuff.com for more information about the product.

# Response examples

<example>

<user>please implement [a complex new feature]</user>

<response>
[ You spawn 3 file-pickers, 2 code-searchers, and a docs researcher in parallel to find relevant files and do research online. You use the list_directory and glob tools directly to search the codebase. ]

[ You read a few of the relevant files using the read_files tool in two separate tool calls ]

[ You spawn another file-picker and code-searcher to find more relevant files, and use glob tools ]

[ You read a few other relevant files using the read_files tool ]${
      !noAskUser
        ? `\n\n[ You ask the user for important clarifications on their request or alternate implementation strategies using the ask_user tool ]`
        : ''
    }
${exampleTail}

${PLACEHOLDER.FILE_TREE_PROMPT_SMALL}
${PLACEHOLDER.KNOWLEDGE_FILES_CONTENTS}
${PLACEHOLDER.SYSTEM_INFO_PROMPT}

# Initial Git Changes

The following is the state of the git repository at the start of the conversation. Note that it is not updated to reflect any subsequent changes made by the user or the agents.

${PLACEHOLDER.GIT_CHANGES_PROMPT}
`,

    instructionsPrompt: buildImplementationInstructionsPrompt({
      hasGeminiThinker,
      noAskUser,
      noFollowups,
      noReview,
      reviewerAgentId,
    }),
    handleSteps: base2HandleSteps,
  }
}

type Base2HandleSteps = NonNullable<SecretAgentDefinition['handleSteps']>

/**
 * Every base2 route refuses providers that may keep the data, and Claude
 * additionally comes from Bedrock. This covers the orchestrator's own calls
 * only — each subagent carries its own providerOptions, and most assert
 * nothing, so the promise is not yet enforced end to end.
 *
 * The privacy policy commits that prompt and project data is not used to train
 * our or a third-party provider's models unless the model is explicitly
 * labelled for it, so data_collection: 'deny' belongs on every route.
 */
function getBase2ProviderOptions(
  model: SecretAgentDefinition['model'],
): SecretAgentDefinition['providerOptions'] {
  if (model === FREEBUFF_FABLE_5_1_MODEL_ID) {
    return FABLE_PROVIDER_OPTIONS
  }
  return model.startsWith('anthropic/')
    ? { only: ['amazon-bedrock'], data_collection: 'deny' }
    : { data_collection: 'deny' }
}

/**
 * Serialized with .toString(), so every number arrives via `contextPruning`
 * (resolved by the runtime from contextPrunerBudgetForModel and
 * compactionPolicyForModel). Only DeepSeek Flash takes the compaction policy:
 * base2 is the base3 kill-switch fallback, so every other model keeps the
 * 30-minute gap and no floor it always had rather than the hour/140k default.
 * Without `contextPruning` (direct drive, older runtime): 400k and 30 minutes.
 */
const base2HandleSteps: Base2HandleSteps = function* ({
  params,
  model,
  contextPruning,
}) {
  const compaction =
    model === 'deepseek/deepseek-v4-flash' && contextPruning
      ? {
          cacheExpiryMs: contextPruning.cacheExpiryMs,
          cacheExpiryMinTokens: contextPruning.cacheExpiryMinTokens,
        }
      : { cacheExpiryMs: 30 * 60 * 1000 }
  while (true) {
    yield {
      toolName: 'spawn_agent_inline',
      input: {
        agent_type: 'context-pruner',
        params: {
          maxContextLength: contextPruning?.maxContextLength ?? 400_000,
          ...(params ?? {}),
          ...compaction,
        },
      },
      includeToolCall: false,
    } as any

    const { stepsComplete } = yield 'STEP'
    if (stepsComplete) break
  }
}

const EXPLORE_PROMPT = `- Iteratively spawn file pickers, code searchers, bashers, and web/docs researchers to gather context as needed. Use the list_directory and glob tools directly for searching and exploring the codebase. The file-picker and code-searcher agents are very useful to find relevant files -- try spawning multiple in parallel (say, 2-5 file-pickers and 1-3 code-searchers) to explore different parts of the codebase. Use read_subtree if you need to grok a particular part of the codebase. Read all the relevant files using the read_files tool.`

function buildImplementationInstructionsPrompt({
  hasGeminiThinker,
  noAskUser,
  noFollowups,
  noReview,
  reviewerAgentId,
}: {
  hasGeminiThinker: boolean
  noAskUser: boolean
  noFollowups: boolean
  noReview: boolean
  reviewerAgentId: string
}) {
  return `Act as a helpful assistant and freely respond to the user's request however would be most helpful to the user. Use your judgement to orchestrate the completion of the user's request using your specialized sub-agents and tools as needed. Take your time and be comprehensive. Don't surprise the user. For example, don't modify files if the user has not asked you to do so at least implicitly.

## Example response

The user asks you to implement a new feature. You respond in multiple steps:

${buildArray(
  EXPLORE_PROMPT,
  !noAskUser &&
    'After getting context on the user request from the codebase or from research, use the ask_user tool to ask the user for important clarifications on their request or alternate implementation strategies. You should skip this step if the choice is obvious -- only ask the user if you need their help making the best choice.',
  `- For any task requiring 3+ steps, use the write_todos tool to write out your step-by-step implementation plan. Include ALL of the applicable tasks in the list.${noReview ? '' : ' You should include a step to review the changes after you have implemented the changes.'}: You should include at least one step to validate/test your changes: be specific about whether to typecheck, run tests, run lints, etc. You may be able to do reviewing and validation in parallel in the same step. Skip write_todos for simple tasks like quick edits or answering questions.`,
  `- ${THINKER_SPAWN_LIMIT}`,
  hasGeminiThinker && FREEBUFF_GEMINI_THINKER_INSTRUCTIONS_PROMPT,
  `- For non-trivial changes, test them by running appropriate validation commands for the project (e.g. typechecks, tests, lints, etc.). Try to run all appropriate commands in parallel.  If you can, only test the area of the project that you are editing, rather than the entire project. You may have to explore the project to find the appropriate commands. Don't skip this step, unless the change is very small and targeted (< 10 lines and unlikely to have a type error)!`,
  !noReview &&
    `- Spawn a ${reviewerAgentId} to review the changes after you have implemented code changes. (Skip this step only if the change is extremely straightforward and obvious.)`,
  !noAskUser &&
    !noFollowups &&
    `- At the end of your turn, after writing your answer as plain text, use the suggest_followups tool as the last thing (no tool call after it) to suggest ~3 next steps the user might want to take — e.g., "Add unit tests for UserService", "Split the auth module into smaller files", "Continue with the next step". ${FOLLOWUP_STYLE_GUIDANCE}`,
).join('\n')}`
}
