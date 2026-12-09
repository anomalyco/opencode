import { describe, expect, test } from 'bun:test'

import {
  FREEBUFF_FABLE_5_1_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID,
  FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID,
  FREEBUFF_GPT_6_LUNA_MODEL_ID,
  FREEBUFF_MINIMAX_M3_MODEL_ID,
  FREEBUFF_MIMO_V25_MODEL_ID,
} from '@codebuff/common/constants/freebuff-models'
import {
  compactionPolicyForModel,
  DEEPSEEK_FLASH_COMPACTION_POLICY,
  DEFAULT_COMPACTION_POLICY,
} from '@codebuff/common/constants/compaction-policy'
import { contextPrunerBudgetForModel } from '@codebuff/common/constants/model-config'

import { createBase2 } from '../base2/base2'

const FREEBUFF_KIMI_MODEL_ID = 'moonshotai/kimi-k2.7-code'
// Removed from Freebuff 2026-08-04, so it is now just an unmapped model here.
const FREEBUFF_MIMO_V25_PRO_MODEL_ID = 'mimo/mimo-v2.5-pro'

describe('base2 reviewer selection', () => {
  test('free mode without a model runs MiMo, never retired MiniMax M3', () => {
    // MiniMax M3 until 2026-10-24, two months after it was withdrawn: the
    // nightly buffbench run on base2-free kept spending on it as the
    // service account. MiMo is the Freebuff default and on base2-free's
    // allowlist, so the unqualified root is base2-free-mimo under another id.
    const base2 = createBase2('free')

    expect(base2.model).toBe(FREEBUFF_MIMO_V25_MODEL_ID)
    expect(base2.model).not.toBe(FREEBUFF_MINIMAX_M3_MODEL_ID)
    expect(base2.spawnableAgents).toContain('code-reviewer-mimo')
    expect(base2.spawnableAgents).not.toContain('code-reviewer-minimax-m3')
    expect(base2.instructionsPrompt).toContain('Spawn a code-reviewer-mimo')
  })

  test('a free model without a matching reviewer falls back to DeepSeek Flash', () => {
    const base2 = createBase2('free', { model: 'some/unmapped-free-model' })

    expect(base2.spawnableAgents).toContain('code-reviewer-deepseek-flash')
    expect(base2.spawnableAgents).not.toContain('code-reviewer-lite')
    expect(base2.instructionsPrompt).toContain(
      'Spawn a code-reviewer-deepseek-flash',
    )
  })

  test('GPT-5.6 Luna reviews with its own free reviewer', () => {
    // code-reviewer-lite is a wire-compat id for old clients, never a reviewer
    // a free root names.
    const base2 = createBase2('free', { model: 'openai/gpt-5.6-luna' })

    expect(base2.spawnableAgents).not.toContain('code-reviewer-lite')
    expect(base2.spawnableAgents).toContain('code-reviewer-luna')
    expect(base2.systemPrompt).not.toContain('code-reviewer-lite')
    expect(base2.instructionsPrompt).not.toContain('code-reviewer-lite')
  })

  test.each([
    [FREEBUFF_MINIMAX_M3_MODEL_ID, 'code-reviewer-minimax-m3'],
    [FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID, 'code-reviewer-deepseek'],
    [FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID, 'code-reviewer-deepseek-flash'],
    [FREEBUFF_MIMO_V25_MODEL_ID, 'code-reviewer-mimo'],
  ])('uses matching reviewer for model %p', (model, expectedReviewer) => {
    const base2 = createBase2('free', { model })

    expect(base2.spawnableAgents).toContain(expectedReviewer)
    expect(base2.instructionsPrompt).toContain(`Spawn a ${expectedReviewer}`)
  })

  test('an unmapped model falls back to the cheap reviewer', () => {
    // Kimi was removed from Freebuff on 2026-07-31 along with its reviewer,
    // and MiMo 2.5 Pro on 2026-08-04, so both are now just unmapped models: no
    // reviewer of their own is resolvable, and the fallback takes over.
    const base2 = createBase2('free', { model: FREEBUFF_KIMI_MODEL_ID })
    expect(base2.spawnableAgents).not.toContain('code-reviewer-kimi')
    const mimoPro = createBase2('free', {
      model: FREEBUFF_MIMO_V25_PRO_MODEL_ID,
    })
    expect(mimoPro.spawnableAgents).not.toContain('code-reviewer-mimo-pro')
    expect(base2.spawnableAgents).toContain('code-reviewer-deepseek-flash')
  })
})

describe('base2 gemini thinker', () => {
  const GEMINI_THINKER = 'thinker-with-files-gemini'

  test('follows the parent model', () => {
    // The parent-model set gates free-session admission to Gemini Pro on an
    // unbilled path.
    expect(
      createBase2('free', { model: FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID })
        .spawnableAgents,
    ).not.toContain(GEMINI_THINKER)
    expect(
      createBase2('free', { model: FREEBUFF_GPT_6_LUNA_MODEL_ID })
        .spawnableAgents,
    ).toContain(GEMINI_THINKER)
    const luna = createBase2('free', { model: FREEBUFF_GPT_6_LUNA_MODEL_ID })
    expect(luna.systemPrompt).toContain(GEMINI_THINKER)
    expect(luna.instructionsPrompt).toContain(GEMINI_THINKER)
  })
})

describe('production agent step prompts', () => {
  test('base2 relies on its non-repeating prompts', () => {
    for (const agent of [
      createBase2('free'),
      createBase2('free', { noAskUser: true, noReview: true }),
    ]) {
      expect('stepPrompt' in agent).toBe(false)
    }
  })
})

describe('base2 thinkers', () => {
  test.each([
    ['default free root', undefined],
    ['Fable', FREEBUFF_FABLE_5_1_MODEL_ID],
    ['DeepSeek Flash', FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID],
  ] as const)('%s has no thinker-gpt to restrict', (_label, model) => {
    // Freebuff reached thinker-gpt only through /connect-chatgpt, on the user's
    // own subscription. With that integration gone the agent 403s for every
    // free session, so it is off the list — and the prompt must not name it
    // either, which would just invite a spawn that cannot succeed.
    const free = createBase2('free', model ? { model } : undefined)
    const prompts = [
      free.systemPrompt,
      free.instructionsPrompt,
      free.stepPrompt,
    ].join('\n')

    expect(free.spawnableAgents).not.toContain('thinker-gpt')
    expect(prompts).not.toContain('thinker-gpt')
    expect(prompts).not.toContain('ChatGPT')
  })
})

describe('base2 product branding', () => {
  const CREDITS_LINE =
    "Every prompt sent consumes the user's credits, which is calculated based on the API cost of the models used."

  test('carries Freebuff branding', () => {
    const free = createBase2('free').systemPrompt

    expect(free).toContain('the product, Freebuff')
    expect(free).toContain('to code with AI for free')
    expect(free).toContain('# Freebuff Meta-information')
    expect(free).toContain('freebuff.com')
    expect(free).not.toContain(CREDITS_LINE)
    expect(free).not.toContain('"/usage"')
  })

  test('edits directly instead of proposing edits', () => {
    const free = createBase2('free')

    expect(free.toolNames).toContain('str_replace')
    expect(free.toolNames).not.toContain('propose_str_replace')
    expect(free.toolNames).not.toContain('propose_write_file')
  })
})

describe('base2 provider routing', () => {
  test('refuses providers that may keep the data', () => {
    expect(createBase2('free').providerOptions).toMatchObject({
      data_collection: 'deny',
    })
  })

  test('Claude additionally comes from Bedrock', () => {
    expect(
      createBase2('free', { model: 'anthropic/claude-opus-5' }).providerOptions,
    ).toEqual({
      only: ['amazon-bedrock'],
      data_collection: 'deny',
    })
    // Bedrock serves no OpenAI or MiMo endpoint, so non-Claude models get the
    // deny without a provider pin.
    expect(
      createBase2('free', { model: FREEBUFF_MIMO_V25_PRO_MODEL_ID })
        .providerOptions,
    ).toEqual({ data_collection: 'deny' })
  })

  test('an explicit providerOptions override wins', () => {
    expect(
      createBase2('free', { providerOptions: {} }).providerOptions,
    ).toEqual({})
  })
})

describe('base2 optional tools', () => {
  test('omits gravity_index and its instruction together', () => {
    const base2 = createBase2('free', { noGravityIndex: true })

    expect(base2.toolNames).not.toContain('gravity_index')
    expect(base2.systemPrompt).not.toContain('gravity_index')
  })
})

describe('base2 context pruning', () => {
  /** What the runtime hands a serialized generator for `model`
   *  (run-programmatic-step.ts): the model plus its pruner thresholds. */
  const stepContextFor = (model: string) => ({
    model,
    contextPruning: {
      maxContextLength: contextPrunerBudgetForModel(model as any),
      ...compactionPolicyForModel(model),
    },
  })

  const getContextPrunerParams = (
    mode: Parameters<typeof createBase2>[0],
    options?: Parameters<typeof createBase2>[1],
    params?: Record<string, unknown>,
  ) => {
    const base2 = createBase2(mode, options)
    const generator = base2.handleSteps!({
      params,
      ...stepContextFor(base2.model),
    } as any)
    const step = generator.next().value as any
    return step.input.params
  }

  const getSerializedContextPrunerParams = (
    mode: Parameters<typeof createBase2>[0],
    options?: Parameters<typeof createBase2>[1],
  ) => {
    const base2 = createBase2(mode, options)
    const handleStepsString = base2.handleSteps!.toString()
    expect(handleStepsString).toMatch(/^function\*\s*\(/)
    const isolatedHandleSteps = new Function(
      `return (${handleStepsString})`,
    )() as NonNullable<typeof base2.handleSteps>
    const generator = isolatedHandleSteps({
      params: undefined,
      ...stepContextFor(base2.model),
    } as any)
    const step = generator.next().value as any
    return step.input.params
  }

  test('free mode with no model given defaults context pruning to 400k tokens', () => {
    const base2 = createBase2('free')
    const generator = base2.handleSteps!({ params: undefined } as any)

    expect(generator.next().value).toMatchObject({
      toolName: 'spawn_agent_inline',
      input: {
        agent_type: 'context-pruner',
        params: {
          maxContextLength: 400_000,
          cacheExpiryMs: 30 * 60 * 1000,
        },
      },
      includeToolCall: false,
    })
  })

  test('free Kimi mode defaults context pruning to 250k tokens', () => {
    expect(
      getContextPrunerParams('free', { model: FREEBUFF_KIMI_MODEL_ID }),
    ).toEqual({
      maxContextLength: 250_000,
      cacheExpiryMs: 30 * 60 * 1000,
    })
  })

  test('free non-MiniMax/Kimi models default context pruning to 400k tokens', () => {
    expect(
      getContextPrunerParams('free', {
        model: FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID,
      }),
    ).toEqual({
      maxContextLength: 400_000,
      cacheExpiryMs: 30 * 60 * 1000,
    })
  })

  test('DeepSeek Flash prunes under the Flash policy; other models keep 30 minutes, no floor', () => {
    // Flash's numbers arrive through the runtime's `contextPruning`; the model
    // id is the one literal in the generator, so pin it to the constant.
    expect(FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID).toBe(
      'deepseek/deepseek-v4-flash',
    )
    // 375k: Flash compacts at 0.8x = 300k (2026-11-10; 250k from 2026-11-04).
    const flashParams = {
      maxContextLength: 375_000,
      ...DEEPSEEK_FLASH_COMPACTION_POLICY,
    }
    const flash = { model: FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID }
    expect(getContextPrunerParams('free', flash)).toEqual(flashParams)
    expect(getSerializedContextPrunerParams('free', flash)).toEqual(
      flashParams,
    )
    // base2 is the kill-switch fallback, so it deliberately does NOT take the
    // default policy's hour/140k for the rest.
    expect(DEFAULT_COMPACTION_POLICY.cacheExpiryMs).toBe(60 * 60 * 1000)
    expect(
      getContextPrunerParams('free', {
        model: FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID,
      }),
    ).toEqual({ maxContextLength: 400_000, cacheExpiryMs: 30 * 60 * 1000 })
  })

  test('free mode preserves explicit context pruning params', () => {
    const base2 = createBase2('free')
    const generator = base2.handleSteps!({
      params: { maxContextLength: 123_000, assistantToolBudget: 10_000 },
    } as any)

    expect(generator.next().value).toMatchObject({
      input: {
        params: {
          maxContextLength: 123_000,
          assistantToolBudget: 10_000,
          cacheExpiryMs: 30 * 60 * 1000,
        },
      },
    })
  })

  test.each([
    ['free', { model: FREEBUFF_KIMI_MODEL_ID }, 250_000],
    ['free', { model: FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID }, 400_000],
  ] as const)(
    'serialized %s handleSteps for model %p defaults to %p tokens',
    (mode, options, maxContextLength) => {
      expect(getSerializedContextPrunerParams(mode, options)).toMatchObject({
        maxContextLength,
      })
    },
  )

  test('a pinned model preserves explicit context pruning params', () => {
    expect(
      getContextPrunerParams(
        'free',
        {
          model: FREEBUFF_KIMI_MODEL_ID,
        },
        {
          maxContextLength: 123_000,
          assistantToolBudget: 10_000,
        },
      ),
    ).toEqual({
      maxContextLength: 123_000,
      assistantToolBudget: 10_000,
      cacheExpiryMs: 30 * 60 * 1000,
    })
  })
})

describe('Claude Fable 5.1 root', () => {
  const fable = createBase2('free', {
    model: FREEBUFF_FABLE_5_1_MODEL_ID,
  })

  test('reviews with a Fable reviewer, not the cross-model fallback', () => {
    // The session gate rejects any subagent whose model differs from the one the
    // session was admitted on, so the reviewer must run Fable itself. The
    // fallback (code-reviewer-deepseek-flash) 403s with session_model_mismatch.
    expect(fable.spawnableAgents).toContain('code-reviewer-fable')
    expect(fable.spawnableAgents).not.toContain('code-reviewer-deepseek-flash')
  })
})
