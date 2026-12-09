import { suggestFollowupsParams } from '@codebuff/common/tools/params/tool/suggest-followups'
import { isFreebuffLimitedOfferModelId } from '@codebuff/common/constants/freebuff-models'
import {
  FREEBUFF_CLI_BASE3_AGENT_ID_BY_MODEL,
  hasFreebuffRootSystemPromptOpening,
} from '@codebuff/common/constants/free-agents'
import {
  compactionPolicyForModel,
  LEAN_COMPACTION_POLICY,
} from '@codebuff/common/constants/compaction-policy'
import { TURN_ENDING_RULE } from '@codebuff/common/constants/turn-ending-rule'
import { BASE3_WRITING_TURN_PROMPT } from '@codebuff/common/constants/base3-step-prompt'
import {
  TURN_ENDING_NOTE_WITH_WRITING_REMINDER,
  withSystemReminderTags,
} from '@codebuff/common/util/system-reminder'
import {
  FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID,
  FREEBUFF_SOLAR_MINI_4_MODEL_ID,
  FREEBUFF_SOLAR_PRO_4_MODEL_ID,
  SUPPORTED_FREEBUFF_MODELS,
} from '@codebuff/common/constants/freebuff-models'
import {
  agentChecksGuidance,
  WORKSPACE_QUESTION_GUIDANCE,
} from '@codebuff/common/constants/agent-work-style'
import { describe, test, expect } from 'bun:test'

import {
  createBase3,
  createBase3CliRoot,
} from '../base3'
import base3Evals from '../base3-evals'
import { OPUS_MODEL } from '../constants'
import { PLACEHOLDER } from '../types/secret-agent-definition'
import base3FastFreeDeepseekFlash from '../base3-fast-free-deepseek-flash'
import base3FreeDeepseek from '../base3-free-deepseek'
import base3FreeDeepseekFlash from '../base3-free-deepseek-flash'
import base3FreeDeepseekFlashEvals from '../base3-free-deepseek-flash-evals'
import base3FreeGlm from '../base3-free-glm'
import base3FreeGlmV53Flash from '../base3-free-glm-5-3-flash'
import base3FreeLuna from '../base3-free-luna'
import base3FreeLuna6 from '../base3-free-luna-6'
import base3FreeGpt61Sol from '../base3-free-gpt-6-1-sol'
import base3FreeGpt61Terra from '../base3-free-gpt-6-1-terra'
import base3FreeMimo from '../base3-free-mimo'
import base3FreeMimo26Pro from '../base3-free-mimo-2-6-pro'
import base3FreeMinimaxM3 from '../base3-free-minimax-m3'
import base3FreeMuseSpark from '../base3-free-muse-spark'
import base3FreeMuseSpark13 from '../base3-free-muse-spark-1-3'
import base3FreeOxAlpha from '../base3-free-ox-alpha'
import base3FreeGemini38Flash from '../base3-free-gemini-3-8-flash'
import base3FreeGemini4Argon from '../base3-free-gemini-4-argon'
import base3FreeSolarPro4 from '../base3-free-solar-pro4'
import base3FreeSolarMini4 from '../base3-free-solar-mini4'
import base3FreeSpaceBunnyAlpha from '../base3-free-space-bunny-alpha'

/**
 * The CLI's base3 roots.
 *
 * `CLI_HARNESS` routes Freebuff turns here. These definitions
 * ship compiled into the CLI binary, so a regression requires a new release to
 * repair rather than a server-side kill switch (see
 * docs/freebuff-base3-harness.md).
 *
 * What makes base3 cheaper rides on the DEFINITION, not the call site — the
 * runtime reads `windowedFileReads` and `compactContext` straight off the agent
 * template. A root that loses one keeps working and quietly costs base2 money
 * again. The Web bundle has the same assertions for its own roots
 * (freebuff_bundled_agents.test.ts); these are the CLI's, which ship compiled
 * into the binary instead.
 */
const CLI_ROOTS = [
  base3Evals,
  // The benchmark's own arm. If it lost a lever, the next run would compare
  // base3-minus-that-lever against base2 and report it as base3's score.
  base3FreeDeepseekFlashEvals,
  base3FreeDeepseek,
  base3FreeDeepseekFlash,
  // Fast mode: the plain loop since 2026-10-30, no longer base3-fast's fan-out.
  base3FastFreeDeepseekFlash,
  base3FreeMinimaxM3,
  base3FreeMimo,
  base3FreeMimo26Pro,
  base3FreeGlm,
  base3FreeGlmV53Flash,
  base3FreeLuna,
  base3FreeLuna6,
  base3FreeGpt61Sol,
  base3FreeGpt61Terra,
  base3FreeOxAlpha,
  base3FreeSolarPro4,
  base3FreeSolarMini4,
  base3FreeSpaceBunnyAlpha,
  base3FreeGemini38Flash,
  base3FreeGemini4Argon,
  base3FreeMuseSpark,
  base3FreeMuseSpark13,
]

describe('base3 CLI roots', () => {
  test('keeps the efficiency flags the runtime reads', () => {
    // Fable 5.1 deliberately runs base2 for the trace campaign. The
    // count is asserted so a root added without the flags below cannot slip in
    // unnoticed.
    expect(CLI_ROOTS.length).toBe(22)
    for (const agent of CLI_ROOTS) {
      // Windowed reads + the 100-entry glob cap + search-first tool wording.
      expect(agent.windowedFileReads).toBe(true)
      // Mechanical compaction in-process, instead of spawning context-pruner —
      // with the idle trigger sized per model: an hour for most, so a coffee
      // break never rewrites the history, and 15 minutes for DeepSeek Flash,
      // whose Luminal lane forgets the prefix by then anyway (see base3.ts).
      expect(agent.compactContext).toEqual(
        compactionPolicyForModel(agent.model),
      )
      // Single loop: no subagents at all, which is what the harness IS.
      expect(agent.spawnableAgents ?? []).toEqual([])
      expect(agent.toolNames ?? []).not.toContain('spawn_agents')
      // Per turn: the writing reminder, after the turn-ending note on the
      // models that end turns on a status line. Written as a literal set, so a
      // refactor of base3's own list cannot move both sides at once.
      expect(agent.instructionsPrompt).toBe(
        [
          FREEBUFF_MUSE_SPARK_13_CONTRIBUTOR_MODEL_ID,
          FREEBUFF_SOLAR_PRO_4_MODEL_ID,
          FREEBUFF_SOLAR_MINI_4_MODEL_ID,
        ].includes(agent.model as string)
          ? TURN_ENDING_NOTE_WITH_WRITING_REMINDER
          : withSystemReminderTags(BASE3_WRITING_TURN_PROMPT),
      )
    }
  })

  // Solar Pro 4 and Solar Mini 4 ended 24.0% and 18.8% of their completed
  // Desktop turns in prose with no tool call over the 24h to 2026-10-14,
  // against DeepSeek V4 Flash's 1.7% — and 41.7% vs 17.1% zero-tool among the
  // 402 users who used both. Named here as well as in the loop above: a root
  // that disappears from CLI_ROOTS must fail, not pass silently.
  test('the Solar roots and Muse Spark 1.3 carry the turn-ending note', () => {
    for (const agent of [
      base3FreeSolarPro4,
      base3FreeSolarMini4,
      base3FreeMuseSpark13,
    ]) {
      expect(agent.instructionsPrompt).toBe(TURN_ENDING_NOTE_WITH_WRITING_REMINDER)
    }
    // And the comparison that made it measurable stays off it.
    expect(base3FreeDeepseekFlash.instructionsPrompt).toBe(withSystemReminderTags(BASE3_WRITING_TURN_PROMPT))
  })

  test('DeepSeek Flash roots get 15 minutes / 40k, the rest the hour / 140k', () => {
    // Literal values, so a refactor of the policy table cannot move both
    // sides of the loop above at once (common/src/constants/compaction-policy.ts).
    expect(base3FreeDeepseekFlash.compactContext).toEqual({
      cacheExpiryMs: 15 * 60 * 1000,
      cacheExpiryMinTokens: 40_000,
    })
    expect(base3FreeDeepseek.compactContext).toEqual({
      cacheExpiryMs: 60 * 60 * 1000,
      cacheExpiryMinTokens: 140_000,
    })
  })

  test('declares no reasoning, leaving the catalog the single authority', () => {
    // An agent-declared reasoning reaches the wire as `body.reasoning`, which
    // makes the agent the authority on effort and leaves
    // applyFreebuffReasoningDefaults unable to tell a model default apart from
    // a user's pick — so the effort control silently does nothing on exactly
    // the models people most want to tune. The Web roots make this structural
    // by having no such parameter; the CLI roots spread object literals, so
    // this test is what stops the next one reintroducing it.
    for (const agent of CLI_ROOTS) {
      expect(agent.reasoningOptions).toBeUndefined()
    }
  })

  test('opens with a prompt the free-mode gate accepts', () => {
    // The appendix is appended, never prepended: the canonical opening must
    // stay first.
    for (const agent of CLI_ROOTS) {
      expect(hasFreebuffRootSystemPromptOpening(agent.systemPrompt!)).toBe(true)
      // No git block: it differed per chat and broke the shared prompt cache.
      expect(agent.systemPrompt!).not.toContain('{CODEBUFF_GIT_CHANGES_PROMPT}')
    }
  })

  test('every Freebuff root is pinned to the model its id is registered under', () => {
    const byId = new Map(CLI_ROOTS.map((a) => [a.id, a]))
    for (const [model, agentId] of Object.entries(
      FREEBUFF_CLI_BASE3_AGENT_ID_BY_MODEL,
    )) {
      // A root whose model disagrees with the allowlist cannot run.
      expect(byId.get(agentId)?.model).toBe(model)
    }
  })

  test('ships a root for every model the picker offers', () => {
    for (const model of SUPPORTED_FREEBUFF_MODELS) {
      if (isFreebuffLimitedOfferModelId(model.id)) continue
      const agentId = FREEBUFF_CLI_BASE3_AGENT_ID_BY_MODEL[model.id]
      expect(agentId).toBeDefined()
      expect(CLI_ROOTS.some((a) => a.id === agentId)).toBe(true)
    }
  })

  test('leaves the bare harness alone, so Desktop does not inherit CLI tools', () => {
    // freebuff-desktop builds THREAD_AGENT_TOOLS by unioning
    // createBase3().toolNames with its own extras, so anything added to the
    // base factory lands on every Desktop thread silently.
    expect(createBase3().toolNames).toEqual([
      'read_files',
      'str_replace',
      'write_file',
      'run_terminal_command',
      'code_search',
      'glob',
      'list_directory',
      'read_tool_output',
      'write_todos',
    ])
  })

  test('workspace roots omit todos and scope confirmation without changing CLI roots', () => {
    const workspace = createBase3(undefined, { workspace: true })
    const cli = createBase3CliRoot({ model: OPUS_MODEL })

    expect(workspace.toolNames).toEqual(
      createBase3().toolNames!.filter((name) => name !== 'write_todos'),
    )
    expect(workspace.systemPrompt).not.toContain('write_todos')
    expect(workspace.systemPrompt).toContain(WORKSPACE_QUESTION_GUIDANCE)
    expect(workspace.systemPrompt).toContain(TURN_ENDING_RULE)
    expect(hasFreebuffRootSystemPromptOpening(workspace.systemPrompt!)).toBe(true)

    expect(cli.toolNames).toContain('write_todos')
    // When to use it is in the tool's own description.
    expect(cli.systemPrompt).toContain('(and the last to-do)')
    expect(cli.systemPrompt).not.toContain(WORKSPACE_QUESTION_GUIDANCE)
  })

  test('noWeb drops web_search and read_url and nothing else', () => {
    // The eval harness withholds the web from BOTH arms: the evaluated
    // repositories are public, and a search result quoting their current
    // code is the answer key (2026-10-04: 36% of base3's search results in
    // the bench cited the repository under evaluation).
    const withWeb = createBase3CliRoot({ model: OPUS_MODEL, noAskUser: true })
    const withoutWeb = createBase3CliRoot({ model: OPUS_MODEL, noAskUser: true, noWeb: true })
    expect(withWeb.toolNames).toContain('web_search')
    expect(withWeb.toolNames).toContain('read_url')
    expect(withoutWeb.toolNames).toEqual(
      withWeb.toolNames!.filter(
        (name) => name !== 'web_search' && name !== 'read_url',
      ),
    )
    expect(withoutWeb.systemPrompt).toBe(withWeb.systemPrompt)
  })

  test('noAskUser drops the human tools from the prompt as well as the toolset', () => {
    // The two have to move together. A prompt telling the model to call
    // ask_user when the tool is absent is a wasted step every eval run.
    const withUser = createBase3CliRoot({ model: OPUS_MODEL })
    const withoutUser = createBase3CliRoot({ model: OPUS_MODEL, noAskUser: true })

    expect(withUser.toolNames).toContain('ask_user')
    expect(withUser.toolNames).toContain('suggest_followups')
    // The prompt says nothing about either: each tool's own description
    // says when to use it.

    expect(withoutUser.toolNames).not.toContain('ask_user')
    expect(withoutUser.toolNames).not.toContain('suggest_followups')
    expect(withoutUser.systemPrompt).not.toContain('ask_user')
    expect(withoutUser.systemPrompt).not.toContain('suggest_followups')

    // Otherwise identical: the eval variant must stay a like-for-like
    // comparison, not a differently-equipped agent.
    expect(withoutUser.toolNames).toEqual(
      withUser.toolNames!.filter(
        (name) => name !== 'ask_user' && name !== 'suggest_followups',
      ),
    )
  })

  test('suggest_followups itself says to write the answer first', () => {
    // 2026-11-07: 40% of CLI sessions hit the cards-before-the-answer nudge
    // against 6% on Desktop, whose prompt carries this order rule. The CLI's
    // copy moved from its system prompt into the tool's own description.
    expect(suggestFollowupsParams.description).toContain(
      'First finish all tool work and write your full answer as text, then call this last. Never put the answer in this tool.',
    )
  })

  // Freebuff users reported models refusing work because they were "running
  // out of time" after deadline wording reached every root's system prompt.
  // Only a host that supplies `deadlineAt` may talk about time.
  test('never tells the model it is short on time', () => {
    const prompts = [
      ...CLI_ROOTS.map((root) => root.systemPrompt!),
      createBase3().systemPrompt!,
      createBase3(undefined, { supportsBackgroundCommands: false })
        .systemPrompt!,
    ]
    for (const prompt of prompts) {
      expect(prompt).not.toMatch(
        /deadline|time runs low|reserve time|minimal working result|remaining budget/i,
      )
    }
  })

  // docs/freebuff-muse-spark.md: Muse Spark ended turns on "let me check…".
  test('states that a message without a tool call ends the turn', () => {
    for (const prompt of [
      createBase3().systemPrompt!,
      ...CLI_ROOTS.map((root) => root.systemPrompt!),
    ]) {
      expect(prompt).toContain(TURN_ENDING_RULE)
    }
  })

  // Flash on this prompt read every verification and planning rule as a
  // standing order and built far past small asks, and built a large version of
  // open-ended asks instead of settling scope (docs/freebuff-base3-harness.md,
  // "Scope discipline"). The completeness half stays: base3 once lost to base2
  // on Flash for leaving requested work undone.
  test('every root carries the progress and verification sections', () => {
    for (const prompt of [
      createBase3().systemPrompt!,
      ...CLI_ROOTS.map((root) => root.systemPrompt!),
    ]) {
      expect(prompt).toContain('# Messages')
      expect(prompt).toContain(agentChecksGuidance({ website: false }))
    }
  })

  test('brands Freebuff roots as Freebuff, and Codebuff roots as Codebuff', () => {
    expect(base3FreeDeepseek.systemPrompt).toContain('Freebuff')
    expect(base3FreeDeepseek.systemPrompt).not.toContain('/usage')
    // The Codebuff-branded eval root still explains credits; Freebuff has none.
    expect(base3Evals.systemPrompt).toContain('/usage')
  })
})

describe('a lean compaction policy', () => {
  const { lean: _, ...runtimePolicy } = LEAN_COMPACTION_POLICY
  const lean = createBase3('anthropic/claude-haiku-5.5', {
    compaction: LEAN_COMPACTION_POLICY,
  })
  const plain = createBase3('anthropic/claude-haiku-5.5', {
    compaction: runtimePolicy,
  })

  test('adds the context-budget section, naming where compaction fires', () => {
    expect(lean.systemPrompt).toContain('# Context budget')
    expect(lean.systemPrompt).toContain('past ~88k tokens')
    expect(plain.systemPrompt).not.toContain('# Context budget')
  })

  test('keeps `lean` out of compactContext, whose schema is strict', () => {
    expect(lean.compactContext).toEqual(runtimePolicy)
  })
})

describe('working in batches', () => {
  const FLASH = 'deepseek/deepseek-v4-flash'
  const SECTION = '# Work in batches'

  test('a root gets the section and its reminder only when it asks', () => {
    expect(createBase3(FLASH).systemPrompt).not.toContain(SECTION)
    expect(createBase3(FLASH).stepPrompt).toBeUndefined()
    const batched = createBase3(FLASH, { batching: true })
    expect(batched.systemPrompt).toContain(SECTION)
    expect(batched.stepPrompt).toStartWith('Work in batches:')
    const cli = createBase3CliRoot({ model: FLASH })
    expect(cli.systemPrompt).toContain(SECTION)
    expect(cli.stepPrompt).toBe(batched.stepPrompt)
    const off = createBase3CliRoot({ model: FLASH, batching: false })
    expect(off.systemPrompt).not.toContain(SECTION)
    expect(off.stepPrompt).toBeUndefined()
  })

  test('only on the models it is measured to help', () => {
    // their caches need each request to extend the last: a step prompt,
    // deleted each step, would miss most of every request
    for (const model of ['mimo/mimo-v2.5', 'openai/gpt-6-luna']) {
      const def = createBase3(model, { batching: true })
      expect(def.systemPrompt).not.toContain(SECTION)
      expect(def.stepPrompt).toBeUndefined()
    }
    // a catalog handle is matched by the model it stands for
    const handle = createBase3('fbm1.handle', {
      batching: true,
      compiledModelId: FLASH,
    })
    expect(handle.systemPrompt).toContain(SECTION)
    expect(handle.stepPrompt).toStartWith('Work in batches:')
    // fast mode is the same model on another lane
    const fast = createBase3('deepseek/deepseek-v4-flash-fast', {
      batching: true,
    })
    expect(fast.systemPrompt).toContain(SECTION)
    expect(fast.stepPrompt).toStartWith('Work in batches:')
  })

  test('a lean row never gets it: its context budget says to read narrowly', () => {
    const lean = createBase3(FLASH, {
      compaction: LEAN_COMPACTION_POLICY,
      batching: true,
    })
    expect(lean.systemPrompt).not.toContain(SECTION)
    expect(lean.stepPrompt).toBeUndefined()
  })

  test('batching never reads as economising', () => {
    // "costs less" led Flash to think "my budget is limited" and stop short
    const batched = createBase3(FLASH, { batching: true })
    const section = batched.systemPrompt!.slice(
      batched.systemPrompt!.indexOf(SECTION),
    )
    for (const text of [section, batched.stepPrompt!]) {
      expect(text).not.toMatch(/\bcosts?\b|\bcheap|\bbudget|\bsav(e|ing)\b/i)
    }
    expect(section).toContain(
      'Batching is about fewer round trips, never about doing less: do every part of the request and verify it.',
    )
    expect(batched.stepPrompt).toContain('every part of the request')
  })

  test('it comes after the dynamic context, outside the core the server compares', () => {
    const prompt = createBase3(FLASH, { batching: true }).systemPrompt!
    expect(prompt.indexOf(SECTION)).toBeGreaterThan(
      prompt.indexOf(PLACEHOLDER.KNOWLEDGE_FILES_CONTENTS),
    )
  })
})
