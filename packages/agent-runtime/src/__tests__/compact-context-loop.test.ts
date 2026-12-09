/**
 * End-to-end cover for the `compactContext` flag: conversation-summary.test.ts
 * proves the pieces, and this proves the loop makes summaries at the right
 * time and that the history the model sees is the one it should.
 */

import * as analytics from '@codebuff/common/analytics'
import { BYOK_RUN_ID_PREFIX } from '@codebuff/common/constants/byok'
import { TEST_USER_ID } from '@codebuff/common/old-constants'
import { createTestAgentRuntimeParams } from '@codebuff/common/testing/fixtures/agent-runtime'
import { clearMockedModules } from '@codebuff/common/testing/mock-modules'
import {
  createMockDbOperations,
  setupDbSpies,
} from '@codebuff/common/testing/mocks/database'
import { getInitialSessionState } from '@codebuff/common/types/session-state'
import { AbortError, promptSuccess } from '@codebuff/common/util/error'
import { assistantMessage, userMessage } from '@codebuff/common/util/messages'
import {
  afterAll,
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  mock,
  spyOn,
} from 'bun:test'

import { automaticCompactionIsWorthwhile } from '../compaction'
import {
  CONTINUATION_PROMPT_TAG,
  conversationSummaries,
  messageFingerprint,
  resetConversationSummariesForTest,
  summaryBandStart,
} from '../conversation-summary'
import { loopAgentSteps, USER_PROMPT_REFUSED_NOTE } from '../run-agent-step'
import { clearAgentGeneratorCache } from '../run-programmatic-step'
import { countTokensMessages } from '../util/token-counter'
import { createToolCallChunk, mockFileContext } from './test-utils'

import type { AgentTemplate } from '../templates/types'
import type { Message } from '@codebuff/common/types/messages/codebuff-message'
import type {
  AgentState,
  ConversationSummary,
} from '@codebuff/common/types/session-state'
import type { DbSpies } from '@codebuff/common/testing/mocks/database'

const MINUTE = 60 * 1000
const SUMMARY_TEXT = `## Objective\n- MODEL SUMMARY of the work so far ${'detail '.repeat(60)}`

const textOf = (message: Message): string =>
  Array.isArray(message.content)
    ? message.content
        .map((part) => ('text' in part ? part.text : ''))
        .join('\n')
    : String(message.content ?? '')

const joined = (messages: Message[]) => messages.map(textOf).join('\n')

describe('compactContext in loopAgentSteps', () => {
  let dbSpies: DbSpies
  let seenMessages: Message[][]
  let summaryRequests: Message[][]
  let summaryFails: boolean
  /** Thrown by the summary request, as the SDK throws an API refusal. */
  let summaryRefusal: Error | undefined
  /** How long a summary request takes, so a test can catch it in progress. */
  let summaryDelayMs: number
  let order: string[]
  let runtimeImpl: any

  const baseTemplate: AgentTemplate = {
    id: 'test-agent',
    displayName: 'Test Agent',
    spawnerPrompt: 'Testing',
    model: 'claude-3-5-sonnet-20241022',
    inputSchema: {},
    outputMode: 'last_message',
    includeMessageHistory: true,
    inheritParentSystemPrompt: false,
    mcpServers: {},
    toolNames: ['end_turn'],
    spawnableAgents: [],
    systemPrompt: 'Test system prompt',
    instructionsPrompt: '',
    stepPrompt: '',
    handleSteps: undefined,
  } satisfies AgentTemplate as AgentTemplate

  const optedIn = { ...baseTemplate, compactContext: true } as AgentTemplate

  /** An old read whose result is most of the history (~53k tokens). */
  const bulkyRead = (body = 'BULKY FILE BODY '): Message[] => [
    {
      role: 'assistant',
      content: [
        {
          type: 'tool-call',
          toolCallId: 'old-read',
          toolName: 'read_files',
          input: { paths: ['big.ts'] },
        },
      ],
      sentAt: 1_000_000,
    },
    {
      role: 'tool',
      toolName: 'read_files',
      toolCallId: 'old-read',
      content: [
        {
          type: 'json',
          value: [{ path: 'big.ts', content: body.repeat(10_000) }],
        },
      ],
    },
  ]

  /** The last assistant message landed `gapMinutes` before the live prompt. */
  const idleHistory = (gapMinutes: number): Message[] => [
    { ...userMessage('the first request'), sentAt: 1_000_000 },
    ...bulkyRead(),
    {
      ...assistantMessage('DISTINCTIVE PRIOR ANSWER '.repeat(100)),
      sentAt: 1_000_000,
    },
    {
      ...userMessage('the live question'),
      tags: ['USER_PROMPT'],
      sentAt: 1_000_000 + gapMinutes * MINUTE,
    },
  ]

  /** The turn is under way: the agent answered its prompt with a read. */
  const midTurn = (history: Message[]): Message[] => [
    ...history,
    {
      role: 'assistant',
      content: [
        {
          type: 'tool-call',
          toolCallId: 'live-read',
          toolName: 'read_files',
          input: { paths: ['live.ts'] },
        },
      ],
      sentAt: 1_000_000,
    },
    {
      role: 'tool',
      toolName: 'read_files',
      toolCallId: 'live-read',
      content: [{ type: 'json', value: [{ path: 'live.ts', content: 'x' }] }],
    },
  ]

  /** The provider's count for the last response, as the saved state holds it. */
  const measured = (tokens: number) => ({
    contextTokenBaseline: {
      model: baseTemplate.model,
      tokens,
      estimatedTokens: tokens,
      scale: 1,
    },
  })

  /** A summary covering everything before the live question. */
  const readySummary = (history: Message[]): ConversationSummary => ({
    id: 'ready-summary',
    text: SUMMARY_TEXT,
    coveredMessages: history.length - 1,
    anchor: messageFingerprint(history[history.length - 2]),
    contextTokens: 55_000,
    createdAt: 1,
  })

  const runLoop = async (
    template: AgentTemplate,
    messageHistory: Message[],
    options: {
      prompt?: string
      logged?: unknown[]
      runtimeOverrides?: Record<string, unknown>
      state?: Partial<AgentState>
      /** The chunks of one agent step; defaults to "ok" and end_turn. */
      step?: () => unknown[]
      /** Input tokens the provider reports; null reports no usage. A
       *  function reports per agent request (1-based). */
      reportedInput?: number | null | ((call: number) => number | null)
      signal?: AbortSignal
    } = {},
  ) => {
    const {
      agentTemplate: _,
      localAgentTemplates: __,
      ...baseRuntimeParams
    } = createTestAgentRuntimeParams()

    runtimeImpl = { ...baseRuntimeParams, ...options.runtimeOverrides }
    if (options.logged) {
      const logged = options.logged
      runtimeImpl.logger = {
        ...baseRuntimeParams.logger,
        info: (data: unknown) => logged.push(data),
      }
    }
    runtimeImpl.promptAiSdkStream = mock(async function* (params: any) {
      if (params.extraCodebuffMetadata?.compaction_summary === '1') {
        summaryRequests.push(params.messages)
        order.push('summary')
        if (summaryRefusal) throw summaryRefusal
        if (summaryDelayMs)
          await new Promise((resolve) => setTimeout(resolve, summaryDelayMs))
        if (summaryFails) {
          yield { type: 'error' as const, message: 'provider down' }
        } else {
          yield { type: 'text' as const, text: SUMMARY_TEXT }
        }
        return promptSuccess('summary-id')
      }
      seenMessages.push(params.messages)
      order.push('agent')
      // The provider's usage receipt: summary decisions read only this.
      const reported =
        typeof options.reportedInput === 'function'
          ? options.reportedInput(seenMessages.length)
          : options.reportedInput
      const inputTokens = reported ?? countTokensMessages(params.messages)
      if (reported !== null)
        params.onUsageReceived?.({
          inputTokens,
          outputTokens: 10,
          cachedInputTokens: 0,
          totalTokens: inputTokens + 10,
        })
      const chunks = options.step?.() ?? [
        { type: 'text' as const, text: 'ok' },
        createToolCallChunk('end_turn', {}),
      ]
      for (const chunk of chunks) yield chunk as any
      return promptSuccess('mock-message-id')
    })

    const sessionState = getInitialSessionState(mockFileContext)
    return loopAgentSteps({
      ...runtimeImpl,
      agentType: template.id,
      localAgentTemplates: { [template.id]: template },
      repoId: undefined,
      repoUrl: undefined,
      userInputId: 'test-user-input',
      agentState: {
        ...sessionState.mainAgentState,
        agentId: 'test-agent-id',
        messageHistory,
        output: undefined,
        stepsRemaining: 5,
        ...options.state,
      },
      prompt: options.prompt,
      spawnParams: undefined,
      fingerprintId: 'test-fingerprint',
      fileContext: mockFileContext,
      userId: TEST_USER_ID,
      clientSessionId: 'test-session',
      ancestorRunIds: [],
      extraCodebuffMetadata: {
        trace_session_id: 'thread-1',
        ...runtimeImpl.extraCodebuffMetadata,
      },
      onResponseChunk: () => {},
      signal: options.signal ?? new AbortController().signal,
    } as any)
  }

  it('links the applied summary, wait, follow-up and first request', async () => {
    const history = idleHistory(6)
    const logged: any[] = []
    await runLoop(optedIn, history, {
      logged,
      state: { compactionSummary: readySummary(history) },
      reportedInput: 1000,
    })
    const attempt = logged.find(
      (row) => row.axiomEvent === 'context_compaction.attempt',
    )
    expect(attempt).toMatchObject({
      outcome: 'applied',
      summary_id: 'ready-summary',
      compaction_version: 'summary-v1',
      ready_summary: true,
      waited_for_pending: false,
    })
    expect(attempt.duration_ms).toBeGreaterThanOrEqual(0)
    const request =
      runtimeImpl.promptAiSdkStream.mock.calls[0][0].extraCodebuffMetadata
    expect(request).toMatchObject({
      compaction_request_group: 'first_after_compaction',
      compaction_id: attempt.compaction_id,
      compaction_summary_id: 'ready-summary',
      compaction_root_version: 'summary-v1',
      compaction_version: 'summary-v1',
    })
    expect(request.compaction_request_id).toBeTruthy()
    expect(
      logged.find(
        (row) => row.axiomEvent === 'context_compaction.first_output',
      ),
    ).toMatchObject({ idle_return: true, agent_run_id: attempt.agent_run_id })
    expect(
      logged.find((row) => row.axiomEvent === 'context_compaction.followup'),
    ).toMatchObject({ compaction_id: attempt.compaction_id })
  })

  it('labels small runs too, without inheriting a parent request group', async () => {
    await runLoop(baseTemplate, [userMessage('small')], {
      reportedInput: 100,
      state: { parentId: 'parent' },
      runtimeOverrides: {
        extraCodebuffMetadata: {
          compaction_root_version: 'summary-v1',
          compaction_root_run_id: 'root',
          compaction_id: 'parent-swap',
          compaction_summary: '1',
          compaction_request_group: 'first_after_compaction',
        },
      },
    })
    const request =
      runtimeImpl.promptAiSdkStream.mock.calls[0][0].extraCodebuffMetadata
    expect(request).toMatchObject({
      compaction_version: 'not-enabled',
      compaction_root_version: 'summary-v1',
      compaction_root_run_id: 'root',
      compaction_request_group: 'other',
    })
    expect(request.compaction_id).toBeUndefined()
    expect(request.compaction_summary).toBeUndefined()
  })

  /** Lets background summaries settle. */
  const settle = () => new Promise((resolve) => setTimeout(resolve, 10))

  beforeEach(() => {
    seenMessages = []
    summaryRequests = []
    summaryFails = false
    summaryRefusal = undefined
    summaryDelayMs = 0
    order = []
    resetConversationSummariesForTest()
    dbSpies = setupDbSpies(createMockDbOperations())
    spyOn(analytics, 'trackEvent').mockImplementation(() => {})
  })

  afterEach(() => {
    if (runtimeImpl) clearAgentGeneratorCache(runtimeImpl)
    dbSpies.restore()
    mock.restore()
  })

  afterAll(() => {
    clearMockedModules()
  })

  it('leaves the history alone when the agent has not opted in', async () => {
    await runLoop(baseTemplate, idleHistory(120))
    await settle()
    expect(joined(seenMessages[0])).toContain('DISTINCTIVE PRIOR ANSWER')
    expect(summaryRequests).toHaveLength(0)
  })

  describe('making summaries', () => {
    it('summarizes in the background with the same prefix the agent sends', async () => {
      const logged: unknown[] = []
      const history = idleHistory(0)
      const result = await runLoop(optedIn, history, { logged })
      await settle()

      // The agent's own request still carries the full history.
      expect(joined(seenMessages[0])).toContain('DISTINCTIVE PRIOR ANSWER')
      expect(summaryRequests).toHaveLength(1)
      // Checked after the step's response, never before its request.
      expect(order).toEqual(['agent', 'summary'])
      const request = summaryRequests[0]
      // The step's request byte for byte, then its response, then the
      // instruction: the provider reads the request part from its cache.
      expect(request.slice(0, seenMessages[0].length)).toEqual(seenMessages[0])
      expect(joined(request.slice(seenMessages[0].length))).toContain('ok')
      expect(textOf(request.at(-1)!)).toContain(
        'Write a structured summary of this whole conversation.',
      )
      // It finishes after the run returned, so it waits in the store.
      expect(
        conversationSummaries('thread-1:test-agent-id').latest(
          undefined,
          result.agentState.messageHistory,
        )?.text,
      ).toBe(SUMMARY_TEXT.trim())
      expect(logged).toContainEqual(
        expect.objectContaining({
          axiomEvent: 'compaction_summary',
          outcome: 'completed',
          mode: 'background',
        }),
      )
    })

    it('hands the finished summary to the host to save', async () => {
      const saved: unknown[] = []
      const result = await runLoop(optedIn, idleHistory(0), {
        runtimeOverrides: {
          onCompactionSummary: (summary: unknown) => saved.push(summary),
        },
      })
      // The run returned before the summary finished.
      expect(result.agentState.compactionSummary).toBeUndefined()
      await settle()
      expect(saved).toEqual([
        expect.objectContaining({ text: SUMMARY_TEXT.trim() }),
      ])
    })

    it('sizes the context from the provider, never from the text', async () => {
      // The text estimate of this history is over 40k; the provider says 30k.
      await runLoop(optedIn, idleHistory(0), { reportedInput: 30_000 })
      await settle()
      expect(summaryRequests).toHaveLength(0)

      // No usage receipt: no decision.
      await runLoop(optedIn, idleHistory(0), { reportedInput: null })
      await settle()
      expect(summaryRequests).toHaveLength(0)
    })

    it('makes no summary for a small conversation', async () => {
      await runLoop(optedIn, [{ ...userMessage('hi'), tags: ['USER_PROMPT'] }])
      await settle()
      expect(summaryRequests).toHaveLength(0)
    })

    it('makes no new summary until the context grows enough', async () => {
      const history = idleHistory(0)
      await runLoop(optedIn, history, {
        state: { compactionSummary: readySummary(history) },
      })
      await settle()
      expect(summaryRequests).toHaveLength(0)
    })

    it('makes a new summary after the context grows by 30k tokens', async () => {
      const history = idleHistory(0)
      await runLoop(optedIn, history, {
        state: {
          compactionSummary: {
            ...readySummary(history),
            contextTokens: 20_000,
          },
        },
      })
      await settle()
      expect(summaryRequests).toHaveLength(1)
    })

    it('waits for a cold cache to warm before summarizing', async () => {
      // An idle return with no summary: the full history goes once, and the
      // summary is made at the turn's end, when the cache is warm again.
      await runLoop(optedIn, idleHistory(120))
      expect(joined(seenMessages[0])).toContain('DISTINCTIVE PRIOR ANSWER')
      await settle()
      expect(summaryRequests).toHaveLength(1)
      expect(joined(summaryRequests[0])).toContain('ok')
    })
  })

  describe('using summaries', () => {
    it.each(['cancelled', 'failed', 'completed'] as const)(
      'keeps history on a two-second resume after a long %s turn',
      async (outcome) => {
        let now = 1_000_000
        spyOn(Date, 'now').mockImplementation(() => now)
        const history = idleHistory(0)
        const result = await runLoop(optedIn, history, {
          state: { compactionSummary: readySummary(history) },
          reportedInput: 1000,
          step: () => {
            now += 6 * MINUTE
            if (outcome === 'cancelled') throw new AbortError()
            if (outcome === 'failed') throw new Error('stream failed')
            return [
              { type: 'text', text: 'done' },
              createToolCallChunk('end_turn', {}),
            ]
          },
        })
        expect(result.agentState.lastActivityAt).toBe(now)

        // A restart reads JSON, without the runtime's in-memory summary store.
        const restored: AgentState = JSON.parse(
          JSON.stringify(result.agentState),
        )
        resetConversationSummariesForTest()
        now += 2000
        const logged: unknown[] = []
        await runLoop(optedIn, restored.messageHistory, {
          prompt: 'continue',
          state: restored,
          reportedInput: 1000,
          logged,
        })
        expect(joined(seenMessages[1])).toContain('DISTINCTIVE PRIOR ANSWER')
        expect(joined(seenMessages[1])).not.toContain('MODEL SUMMARY')
        expect(logged).toContainEqual(
          expect.objectContaining({
            axiomEvent: 'context_compaction.first_output',
            idle_return: false,
          }),
        )

        // The same saved state must still compact after a genuine idle gap.
        now += 6 * MINUTE
        resetConversationSummariesForTest()
        await runLoop(optedIn, restored.messageHistory, {
          prompt: 'continue later',
          state: restored,
          reportedInput: 1000,
        })
        expect(joined(seenMessages[2])).toContain('MODEL SUMMARY')
      },
    )

    it('keeps sending the full history while the cache is warm', async () => {
      const history = idleHistory(4)
      await runLoop(optedIn, history, {
        state: { compactionSummary: readySummary(history) },
      })
      expect(joined(seenMessages[0])).toContain('DISTINCTIVE PRIOR ANSWER')
      expect(joined(seenMessages[0])).not.toContain('MODEL SUMMARY')
    })

    it('swaps in the summary when the user returns after the cache expired', async () => {
      const logged: unknown[] = []
      const history = idleHistory(6)
      const result = await runLoop(optedIn, history, {
        logged,
        state: { compactionSummary: readySummary(history) },
      })

      expect(summaryRequests).toHaveLength(0)
      const sent = joined(seenMessages[0])
      expect(sent).toContain('<conversation_summary>')
      expect(sent).toContain('MODEL SUMMARY')
      expect(sent).toContain('the live question')
      expect(sent).not.toContain('BULKY FILE BODY')
      expect(sent).not.toContain('DISTINCTIVE PRIOR ANSWER')
      expect(joined(result.agentState.messageHistory)).toContain(
        'MODEL SUMMARY',
      )
      expect(logged).toContainEqual(
        expect.objectContaining({
          axiomEvent: 'context_compaction_completed',
          trigger_reason: 'cache_expiry',
        }),
      )
    })

    it("waits DeepSeek Flash's fifteen minutes before swapping", async () => {
      const flash = {
        ...optedIn,
        model: 'deepseek/deepseek-v4-flash-fast',
      } as AgentTemplate
      const warm = idleHistory(12)
      await runLoop(flash, warm, {
        state: { compactionSummary: readySummary(warm) },
      })
      expect(joined(seenMessages[0])).toContain('DISTINCTIVE PRIOR ANSWER')
      expect(joined(seenMessages[0])).not.toContain('MODEL SUMMARY')

      const cold = idleHistory(16)
      await runLoop(flash, cold, {
        state: { compactionSummary: readySummary(cold) },
      })
      expect(joined(seenMessages[1])).toContain('MODEL SUMMARY')
      expect(joined(seenMessages[1])).not.toContain('DISTINCTIVE PRIOR ANSWER')
    })

    // A Cloud turn drained mid-task, queued through a deploy, then resumed on
    // another runner with the worker's continuation prompt: the saved state
    // ends on the agent's own work, long before the resume.
    describe('a drain-resumed turn', () => {
      const drained = (): Message[] => [
        {
          ...userMessage('build the page'),
          tags: ['USER_PROMPT'],
          sentAt: 1_000_000,
        },
        ...bulkyRead(),
        {
          ...assistantMessage('DISTINCTIVE PRIOR ANSWER '.repeat(100)),
          sentAt: 1_000_000,
        },
      ]
      const covering = (history: Message[]): ConversationSummary => ({
        ...readySummary(history),
        coveredMessages: history.length,
        anchor: messageFingerprint(history[history.length - 1]),
      })
      const RESUME = 'The Cloud runner restarted. Continue from where you stopped.'

      it('was read as a cache-expiry return before the prompt was marked', async () => {
        const logged: unknown[] = []
        const history = drained()
        await runLoop(optedIn, history, {
          prompt: RESUME,
          logged,
          state: { compactionSummary: covering(history) },
        })
        expect(joined(seenMessages[0])).toContain('MODEL SUMMARY')
        expect(logged).toContainEqual(
          expect.objectContaining({ trigger_reason: 'cache_expiry' }),
        )
      })

      it('keeps the full history when the prompt is a continuation', async () => {
        const logged: unknown[] = []
        const history = drained()
        const result = await runLoop(optedIn, history, {
          prompt: RESUME,
          logged,
          runtimeOverrides: { promptIsContinuation: true },
          state: { compactionSummary: covering(history) },
        })
        const sent = joined(seenMessages[0])
        expect(sent).toContain('DISTINCTIVE PRIOR ANSWER')
        expect(sent).toContain(RESUME)
        expect(sent).not.toContain('MODEL SUMMARY')
        expect(logged).not.toContainEqual(
          expect.objectContaining({ axiomEvent: 'context_compaction_completed' }),
        )
        // What the post-deploy query counts resumed turns by.
        expect(logged).toContainEqual(
          expect.objectContaining({
            axiomEvent: 'context_compaction.first_output',
            continuation_prompt: 'true',
            idle_return: false,
          }),
        )
        const resumed = result.agentState.messageHistory.find((m) =>
          m.tags?.includes(CONTINUATION_PROMPT_TAG),
        )
        expect(resumed?.tags).toContain('USER_PROMPT')
      })

      it('still swaps when the user next returns after the cache expired', async () => {
        const history: Message[] = [
          ...drained(),
          {
            ...userMessage(RESUME),
            tags: ['USER_PROMPT', CONTINUATION_PROMPT_TAG],
            sentAt: 1_000_000 + 30 * MINUTE,
          },
          {
            ...assistantMessage('finished the page'),
            sentAt: 1_000_000 + 31 * MINUTE,
          },
          {
            ...userMessage('the live question'),
            tags: ['USER_PROMPT'],
            sentAt: 1_000_000 + 60 * MINUTE,
          },
        ]
        await runLoop(optedIn, history, {
          state: { compactionSummary: readySummary(history) },
        })
        expect(joined(seenMessages[0])).toContain('MODEL SUMMARY')
      })
    })

    it('sends the full history after an idle gap when no summary exists', async () => {
      await runLoop(optedIn, idleHistory(120))
      expect(joined(seenMessages[0])).toContain('DISTINCTIVE PRIOR ANSWER')
    })

    it('swaps once, not on every step of the turn', async () => {
      let call = 0
      const template = {
        ...optedIn,
        toolNames: ['read_files', 'end_turn'],
      } as AgentTemplate
      const history = idleHistory(120)
      await runLoop(template, history, {
        state: { compactionSummary: readySummary(history) },
        step: () => {
          call++
          return [
            { type: 'text' as const, text: `STEP ${call} OUTPUT` },
            call >= 3
              ? createToolCallChunk('end_turn', {})
              : createToolCallChunk('read_files', {
                  paths: [`file${call}.txt`],
                }),
          ]
        },
      })

      expect(seenMessages.length).toBe(3)
      const summaryCounts = seenMessages.map(
        (messages) =>
          messages.filter((m) => textOf(m).includes('<conversation_summary>'))
            .length,
      )
      expect(summaryCounts).toEqual([1, 1, 1])
      const lastStep = joined(seenMessages[2])
      expect(lastStep).toContain('STEP 1 OUTPUT')
      expect(lastStep).toContain('STEP 2 OUTPUT')
      expect(lastStep).toContain('the live question')
    })

    it('drops a summary whose covered messages an edit removed', async () => {
      const history = idleHistory(120)
      const summary = {
        ...readySummary(history),
        anchor: messageFingerprint(
          assistantMessage('a message the edit removed'),
        ),
      }
      const result = await runLoop(optedIn, history, {
        state: { compactionSummary: summary },
      })
      expect(joined(seenMessages[0])).toContain('DISTINCTIVE PRIOR ANSWER')
      expect(result.agentState.compactionSummary?.anchor).not.toBe(
        summary.anchor,
      )
    })

    it('reaches the next turn when it finishes after its run ended', async () => {
      const first = await runLoop(optedIn, idleHistory(0))
      await settle()
      expect(summaryRequests).toHaveLength(1)

      // The host persisted the state before the summary finished.
      const persisted: Message[] = JSON.parse(
        JSON.stringify(first.agentState.messageHistory),
      )
      const lastAssistant = persisted.findLast((m) => m.role === 'assistant')!
      seenMessages = []
      await runLoop(optedIn, [
        ...persisted,
        {
          ...userMessage('a question an hour later'),
          tags: ['USER_PROMPT'],
          sentAt: (lastAssistant.sentAt ?? 0) + 60 * MINUTE,
        },
      ])
      const sent = joined(seenMessages[0])
      expect(sent).toContain('MODEL SUMMARY')
      expect(sent).toContain('a question an hour later')
      expect(sent).not.toContain('BULKY FILE BODY')
    })
  })

  describe('at the context limit', () => {
    const smallBudget = {
      ...baseTemplate,
      compactContext: { maxContextLength: 4096 },
    } as AgentTemplate

    it('makes a summary now mid-turn when none is ready, then swaps it in', async () => {
      const result = await runLoop(smallBudget, midTurn(idleHistory(0)), {
        state: measured(60_000),
      })
      expect(result.output.type).not.toBe('error')
      expect(summaryRequests).toHaveLength(1)
      expect(order[0]).toBe('summary')
      // It summarized the full history...
      expect(JSON.stringify(summaryRequests[0])).toContain('BULKY FILE BODY')
      // ...and the agent's request carries only the summary.
      const sent = joined(seenMessages[0])
      expect(sent).toContain('MODEL SUMMARY')
      expect(sent).not.toContain('BULKY FILE BODY')
    })

    it("keeps the turn's own request after compacting for it", async () => {
      // Without this, the request lived only inside the summary, and an edit
      // of it later could not find it and cleared the whole chat.
      const result = await runLoop(smallBudget, idleHistory(0).slice(0, -1), {
        prompt: 'THE NEW REQUEST',
        state: measured(60_000),
      })
      expect(order[0]).toBe('agent')
      const sent = seenMessages[0]
      expect(textOf(sent[1])).toContain('<conversation_summary>')
      expect(textOf(sent[2])).toBe('THE NEW REQUEST')
      expect(
        result.agentState.messageHistory.filter((m) =>
          m.tags?.includes('USER_PROMPT'),
        ),
      ).toHaveLength(1)
    })

    it('decides on the provider count only, never a text estimate', async () => {
      // ~55k of text and no count for it: no decision until a response.
      await runLoop(smallBudget, idleHistory(0), { reportedInput: null })
      await settle()
      expect(summaryRequests).toHaveLength(0)
      expect(JSON.stringify(seenMessages[0])).toContain('BULKY FILE BODY')
    })

    it('uses a ready summary while a newer one is still in progress', async () => {
      // The newer summary never finishes: waiting for it would hang the run.
      conversationSummaries('thread-1:test-agent-id').start(
        70_000,
        () => new Promise(() => {}),
      )
      const history = idleHistory(0)
      const budget = {
        ...baseTemplate,
        compactContext: { maxContextLength: 60_000 },
      } as AgentTemplate
      await runLoop(budget, history, {
        state: {
          compactionSummary: readySummary(history),
          ...measured(55_000),
        },
      })
      const sent = joined(seenMessages[0])
      expect(sent).toContain('MODEL SUMMARY')
      expect(sent).toContain('the live question')
    })

    it('uses a ready summary without waiting for a new one', async () => {
      const history = idleHistory(0)
      const budget = {
        ...baseTemplate,
        compactContext: { maxContextLength: 60_000 },
      } as AgentTemplate
      await runLoop(budget, history, {
        state: {
          compactionSummary: readySummary(history),
          ...measured(55_000),
        },
      })
      expect(summaryRequests).toHaveLength(0)
      const sent = joined(seenMessages[0])
      expect(sent).toContain('MODEL SUMMARY')
      expect(sent).toContain('the live question')
    })

    describe('when no summary can be made', () => {
      const firstLine = (output: { type: string; message?: string }) =>
        output.message?.split('\n')[0]

      it('points a hosted run at a larger-context model', async () => {
        summaryFails = true
        const logged: any[] = []
        const result = await runLoop(smallBudget, midTurn(idleHistory(0)), {
          logged,
          state: measured(60_000),
        })
        expect(seenMessages).toHaveLength(0)
        const summary = logged.find(
          (row) => row.axiomEvent === 'compaction_summary',
        )
        expect(summary).toMatchObject({ outcome: 'failed' })
        expect(
          logged.find((row) => row.axiomEvent === 'context_compaction.attempt'),
        ).toMatchObject({
          outcome: 'failed',
          summary_id: summary.summary_id,
          generated_foreground: true,
        })
        expect(firstLine(result.output)).toBe(
          "Agent run error: Compaction could not bring this conversation under the model's 4,096-token context budget. History has been preserved. Start a new thread, or switch to a model with a larger context window.",
        )
      })

      it('keeps the context window hint for a BYOK run', async () => {
        summaryFails = true
        const result = await runLoop(smallBudget, midTurn(idleHistory(0)), {
          state: measured(60_000),
          runtimeOverrides: {
            startAgentRun: async () => `${BYOK_RUN_ID_PREFIX}test-run`,
          },
        })
        expect(firstLine(result.output)).toBe(
          "Agent run error: Compaction could not bring this conversation under the model's 4,096-token context budget. History has been preserved. Start a new thread, or give a BYOK connection a larger context window if its model supports one.",
        )
      })
    })

    it('keeps no message the size guard refused', async () => {
      const first = await runLoop(smallBudget, [], {
        prompt: 'REFUSED PROMPT BODY '.repeat(2_000),
      })
      expect(seenMessages).toHaveLength(0)
      expect(first.agentState.messageHistory).toHaveLength(1)
      expect(textOf(first.agentState.messageHistory[0])).toContain(
        USER_PROMPT_REFUSED_NOTE,
      )
    })

    it('gives a refused mid-turn steering message the refusal note', async () => {
      const result = await runLoop(smallBudget, [], {
        prompt: 'hello',
        runtimeOverrides: {
          drainSteeringMessages: async () => [
            'REFUSED STEERING '.repeat(2_000),
          ],
        },
      })
      const history = result.agentState.messageHistory
      expect(textOf(history.at(-1)!)).toContain(USER_PROMPT_REFUSED_NOTE)
      expect(JSON.stringify(history)).not.toContain('REFUSED STEERING')
    })
  })

  // COD-1817: web turns waited p50 109-234 s for a summary before their first
  // token (6 h to 12:21 PT, 2026-11-28). A turn's first request never waits
  // on a summary it has to make.
  describe("before the turn's first response", () => {
    const smallBudget = {
      ...baseTemplate,
      compactContext: { maxContextLength: 4096 },
    } as AgentTemplate
    const attemptOf = (logged: any[]) =>
      logged.find((row) => row.axiomEvent === 'context_compaction.attempt')

    it('answers first, without a summary, when none is ready', async () => {
      const logged: any[] = []
      const budget = {
        ...baseTemplate,
        compactContext: { maxContextLength: 60_000 },
      } as AgentTemplate
      const result = await runLoop(budget, idleHistory(0), {
        logged,
        state: measured(55_000),
      })
      expect(result.output.type).not.toBe('error')
      expect(order[0]).toBe('agent')
      expect(JSON.stringify(seenMessages[0])).toContain('BULKY FILE BODY')
      expect(attemptOf(logged)).toMatchObject({
        trigger_reason: 'context_limit',
        outcome: 'noop',
        generated_foreground: false,
        mechanical: false,
      })
    })

    it('applies a ready summary over the hard budget before shrinking', async () => {
      const logged: any[] = []
      const history = idleHistory(0)
      await runLoop(smallBudget, history, {
        logged,
        state: {
          compactionSummary: readySummary(history),
          ...measured(60_000),
        },
      })
      expect(order[0]).toBe('agent')
      expect(joined(seenMessages[0])).toContain('MODEL SUMMARY')
      expect(attemptOf(logged)).toMatchObject({
        outcome: 'applied',
        summary_id: 'ready-summary',
        mechanical: false,
      })
    })

    it("keeps the turn's own request after a mid-turn summary", async () => {
      // Without this, the request lived only inside the summary, and an edit
      // of it later could not find it and cleared the whole chat.
      summaryDelayMs = 30
      const multiStep = {
        ...optedIn,
        toolNames: ['read_files', 'end_turn'],
      } as AgentTemplate
      let call = 0
      const result = await runLoop(multiStep, idleHistory(0).slice(0, -1), {
        prompt: 'THE NEW REQUEST',
        reportedInput: (n) => [250_000, 330_000, 20_000][n - 1] ?? 20_000,
        state: { stepsRemaining: 10 },
        step: () => {
          call++
          return [
            call >= 3
              ? createToolCallChunk('end_turn', {})
              : createToolCallChunk('read_files', { paths: [`f${call}.ts`] }),
          ]
        },
      })
      expect(order).toEqual(['agent', 'agent', 'summary', 'agent'])
      const sent = seenMessages[2]
      const summaryAt = sent.findIndex((m) =>
        textOf(m).includes('<conversation_summary>'),
      )
      expect(summaryAt).toBeGreaterThanOrEqual(0)
      expect(textOf(sent[summaryAt + 1])).toBe('THE NEW REQUEST')
      expect(
        result.agentState.messageHistory.filter((m) =>
          m.tags?.includes('USER_PROMPT'),
        ),
      ).toHaveLength(1)
    })

    it('shrinks a turn over the hard budget without a model call', async () => {
      const logged: any[] = []
      const result = await runLoop(smallBudget, idleHistory(0), {
        logged,
        state: measured(60_000),
      })
      expect(result.output.type).not.toBe('error')
      expect(order[0]).toBe('agent')
      const sent = JSON.stringify(seenMessages[0])
      expect(sent).toContain('the live question')
      expect(sent).not.toContain('BULKY FILE BODY')
      expect(attemptOf(logged)).toMatchObject({
        outcome: 'applied',
        generated_foreground: false,
        mechanical: true,
      })
      expect(
        logged.filter(
          (row) => row.axiomEvent === 'context_compaction_completed',
        ),
      ).toEqual([
        expect.objectContaining({
          trigger_reason: 'context_limit',
          mid_turn: false,
          mechanical: true,
        }),
      ])
    })

    it('shrinks a new prompt that takes the request over the budget', async () => {
      // The last response was small; what was added since is not.
      const result = await runLoop(smallBudget, idleHistory(0), {
        state: measured(1_000),
      })
      expect(result.output.type).not.toBe('error')
      expect(order[0]).toBe('agent')
      expect(JSON.stringify(seenMessages[0])).not.toContain('BULKY FILE BODY')
    })

    it('ends every turn clearly when the fixed prompt alone is over the budget', async () => {
      const oversized = {
        ...smallBudget,
        systemPrompt: 'Follow the project conventions. '.repeat(1_000),
      } as AgentTemplate
      const overBudget =
        "Agent run error: Compaction could not bring this conversation under the model's 4,096-token context budget."
      const first = await runLoop(oversized, idleHistory(0), {
        state: measured(60_000),
      })
      expect((first.output as { message?: string }).message).toStartWith(
        overBudget,
      )
      const second = await runLoop(oversized, first.agentState.messageHistory, {
        prompt: 'try again',
        state: first.agentState,
      })
      expect((second.output as { message?: string }).message).toStartWith(
        overBudget,
      )
      await settle()
      expect(order).toEqual([])
    })
  })

  // Measured 2026-11-10: 416k mid-turn summaries a day, ~107k applied. A
  // mid-turn summary is made only in the band the limit reads from.
  describe('the near-limit band', () => {
    /** A turn of read_files steps whose last step ends it. */
    const multiStep = {
      ...optedIn,
      toolNames: ['read_files', 'end_turn'],
    } as AgentTemplate
    const stepsOf = (count: number) => {
      let call = 0
      return () => {
        call++
        return [
          { type: 'text' as const, text: `STEP ${call} OUTPUT` },
          call >= count
            ? createToolCallChunk('end_turn', {})
            : createToolCallChunk('read_files', { paths: [`f${call}.ts`] }),
        ]
      }
    }
    const sizes =
      (...tokens: number[]) =>
      (call: number) =>
        tokens[call - 1] ?? tokens.at(-1)!
    const wait = (ms: number) =>
      new Promise((resolve) => setTimeout(resolve, ms))
    // 400k budget: compaction at 320k, the band from 290k.
    const BAND = summaryBandStart(400_000)

    it('starts at one growth step below the compaction threshold', () => {
      expect(BAND).toBe(290_000)
      expect(summaryBandStart(375_000)).toBe(270_000)
    })

    it('makes one summary, at the end, for a turn that stays under the band', async () => {
      const logged: any[] = []
      await runLoop(multiStep, idleHistory(0), {
        logged,
        step: stepsOf(5),
        reportedInput: sizes(35_000, 65_000, 95_000, 125_000, 165_000),
        state: { stepsRemaining: 10 },
      })
      await settle()
      expect(seenMessages).toHaveLength(5)
      expect(summaryRequests).toHaveLength(1)
      expect(order.at(-1)).toBe('summary')
      expect(
        logged.filter((row) => row.axiomEvent === 'compaction_summary'),
      ).toEqual([
        expect.objectContaining({ mid_turn: false, context_token_count: 165_010 }),
      ])
    })

    it('makes one mid-turn summary once the turn crosses into the band', async () => {
      const logged: any[] = []
      await runLoop(multiStep, idleHistory(0), {
        logged,
        step: stepsOf(5),
        reportedInput: sizes(200_000, 260_000, 295_000, 305_000, 315_000),
        state: { stepsRemaining: 10 },
      })
      await settle()
      expect(summaryRequests).toHaveLength(1)
      expect(order).toEqual([
        'agent',
        'agent',
        'agent',
        'summary',
        'agent',
        'agent',
      ])
      expect(
        logged.filter((row) => row.axiomEvent === 'compaction_summary'),
      ).toEqual([
        expect.objectContaining({ mid_turn: true, context_token_count: 295_010 }),
      ])
    })

    it('waits at the limit for the summary in the band over an older ready one', async () => {
      const history = idleHistory(0)
      const fresh: ConversationSummary = {
        ...readySummary(history),
        id: 'band-summary',
        text: `## Objective\n- BAND SUMMARY ${'fresh '.repeat(60)}`,
        contextTokens: 300_000,
        createdAt: Date.now(),
      }
      conversationSummaries('thread-1:test-agent-id').start(
        300_000,
        () => new Promise((resolve) => setTimeout(() => resolve(fresh), 20)),
      )
      const logged: any[] = []
      await runLoop(optedIn, history, {
        logged,
        state: {
          // From an earlier turn's end, below the band.
          compactionSummary: readySummary(history),
          ...measured(330_000),
        },
      })
      const sent = joined(seenMessages[0])
      expect(sent).toContain('BAND SUMMARY')
      expect(sent).not.toContain('MODEL SUMMARY')
      expect(summaryRequests).toHaveLength(0)
      expect(
        logged.find((row) => row.axiomEvent === 'context_compaction.attempt'),
      ).toMatchObject({
        outcome: 'applied',
        trigger_reason: 'context_limit',
        summary_id: 'band-summary',
        ready_summary: true,
        waited_for_pending: true,
        generated_foreground: false,
        summary_context_tokens: 300_000,
      })
    })

    it('summarizes after a step that jumps past the threshold, and the limit waits for it', async () => {
      summaryDelayMs = 30
      const logged: any[] = []
      const result = await runLoop(multiStep, idleHistory(0), {
        logged,
        step: stepsOf(3),
        reportedInput: sizes(250_000, 330_000, 20_000),
        state: { stepsRemaining: 10 },
      })
      await wait(50)
      expect(result.output.type).not.toBe('error')
      expect(summaryRequests).toHaveLength(1)
      expect(order).toEqual(['agent', 'agent', 'summary', 'agent'])
      expect(joined(seenMessages[2])).toContain('MODEL SUMMARY')
      expect(
        logged.find((row) => row.axiomEvent === 'context_compaction.attempt'),
      ).toMatchObject({
        outcome: 'applied',
        trigger_reason: 'context_limit',
        waited_for_pending: true,
        generated_foreground: false,
        summary_context_tokens: 330_010,
      })
    })

    it('reaches the band in a small window', async () => {
      const window = {
        ...multiStep,
        compactContext: { maxContextLength: 40_000 },
      } as AgentTemplate
      const history = idleHistory(0)
      // The band is 26k-32k; a summary there clears real room.
      expect(summaryBandStart(40_000)).toBe(26_000)
      expect(
        automaticCompactionIsWorthwhile({
          messages: history,
          maxContextLength: 40_000,
          thresholdTokens: 32_000,
          fixedTokenCount: 2_000,
        }),
      ).toBe(true)
      const logged: any[] = []
      await runLoop(window, history, {
        logged,
        step: stepsOf(3),
        reportedInput: sizes(20_000, 27_000, 30_000),
        state: { stepsRemaining: 10 },
      })
      await settle()
      expect(summaryRequests).toHaveLength(1)
      expect(
        logged.filter((row) => row.axiomEvent === 'compaction_summary'),
      ).toEqual([
        expect.objectContaining({ mid_turn: true, context_token_count: 27_010 }),
      ])
    })

    it('summarizes a cancelled turn once, and closes the run after it', async () => {
      summaryDelayMs = 20
      const controller = new AbortController()
      const finished: string[] = []
      let call = 0
      const logged: any[] = []
      const result = await runLoop(multiStep, idleHistory(0), {
        logged,
        signal: controller.signal,
        // The stopped step reports no size: the decision uses the last one.
        reportedInput: (n) => (n === 1 ? 150_000 : null),
        runtimeOverrides: {
          finishAgentRun: async (run: { status: string }) => {
            order.push('finish')
            finished.push(run.status)
          },
        },
        step: () => {
          call++
          if (call === 1)
            return [createToolCallChunk('read_files', { paths: ['a.ts'] })]
          controller.abort()
          throw new AbortError()
        },
        state: { stepsRemaining: 10 },
      })
      expect(result.output).toMatchObject({ type: 'error' })
      // The run returned without waiting for the summary.
      expect(finished).toEqual([])
      await wait(50)
      expect(summaryRequests).toHaveLength(1)
      expect(finished).toEqual(['cancelled'])
      expect(order).toEqual(['agent', 'agent', 'summary', 'finish'])
      expect(
        logged.filter((row) => row.axiomEvent === 'compaction_summary'),
      ).toEqual([
        expect.objectContaining({
          outcome: 'completed',
          mid_turn: false,
          context_token_count: 150_010,
        }),
      ])
      // Its history is the one the next request sends, before the note.
      expect(joined(summaryRequests[0])).not.toContain(
        joined(result.agentState.messageHistory.slice(-1)),
      )
    })
  })

  describe('manual /compact', () => {
    it('uses the latest summary', async () => {
      const history = idleHistory(0)
      const result = await runLoop(optedIn, history, {
        prompt: '/compact',
        state: { compactionSummary: readySummary(history) },
      })
      expect(result.output.type).not.toBe('error')
      expect(summaryRequests).toHaveLength(0)
      expect(seenMessages).toHaveLength(0)
      const kept = joined(result.agentState.messageHistory)
      expect(kept).toContain('MODEL SUMMARY')
      expect(kept).toContain('the live question')
      expect(kept).not.toContain('/compact')
    })

    it('reports no size until the provider counts the next request', async () => {
      const history = idleHistory(0)
      const receipts: Array<{ preTokens?: number; postTokens?: number }> = []
      const compacted = await runLoop(optedIn, history, {
        prompt: '/compact',
        state: { compactionSummary: readySummary(history) },
        runtimeOverrides: {
          onCompaction: (receipt: { postTokens?: number }) =>
            receipts.push(receipt),
        },
      })
      expect(receipts).toHaveLength(1)
      expect(receipts[0].postTokens).toBeUndefined()
      expect(compacted.agentState.compactionSummary?.contextTokens).toBe(
        undefined,
      )

      // The next turn, in another run: its first response sets the size.
      const next = await runLoop(
        optedIn,
        [
          ...compacted.agentState.messageHistory,
          { ...userMessage('next question'), tags: ['USER_PROMPT'] },
        ],
        {
          reportedInput: 9_000,
          state: {
            compactionSummary: compacted.agentState.compactionSummary,
            pendingCompactionTelemetry: JSON.parse(
              JSON.stringify(compacted.agentState.pendingCompactionTelemetry),
            ),
          },
        },
      )
      expect(next.agentState.compactionSummary?.contextTokens).toBe(9_010)
      expect(
        runtimeImpl.promptAiSdkStream.mock.calls[0][0].extraCodebuffMetadata,
      ).toMatchObject({
        compaction_request_group: 'first_after_compaction',
        compaction_id: compacted.agentState.pendingCompactionTelemetry!.id,
      })
      expect(next.agentState.pendingCompactionTelemetry).toBeUndefined()
    })

    it('makes a summary now when none exists', async () => {
      const result = await runLoop(optedIn, idleHistory(0), {
        prompt: '/compact',
      })
      expect(summaryRequests).toHaveLength(1)
      expect(seenMessages).toHaveLength(0)
      expect(joined(result.agentState.messageHistory)).toContain(
        'MODEL SUMMARY',
      )
    })

    it('labels the summary it makes as manual, on the receipt and the log', async () => {
      const logged: Array<Record<string, unknown>> = []
      await runLoop(optedIn, idleHistory(0), { prompt: '/compact', logged })
      expect(
        runtimeImpl.promptAiSdkStream.mock.calls[0][0].extraCodebuffMetadata,
      ).toMatchObject({
        compaction_request_group: 'summary',
        compaction_trigger: 'manual',
      })
      expect(
        logged.find((row) => row.axiomEvent === 'compaction_summary'),
      ).toMatchObject({ trigger_reason: 'manual', mode: 'foreground' })
      expect(
        logged.find((row) => row.axiomEvent === 'context_compaction.attempt'),
      ).toMatchObject({ trigger_reason: 'manual', outcome: 'applied' })
    })

    it('leaves a tiny chat alone without a model call', async () => {
      const history: Message[] = [
        { ...userMessage('hi'), sentAt: 1_000_000 },
        { ...assistantMessage('hello'), sentAt: 1_000_000 },
      ]
      const logged: Array<Record<string, unknown>> = []
      const receipts: unknown[] = []
      const result = await runLoop(optedIn, history, {
        prompt: '/compact',
        logged,
        runtimeOverrides: {
          onCompaction: (receipt: unknown) => receipts.push(receipt),
        },
      })
      expect(result.output.type).not.toBe('error')
      expect(runtimeImpl.promptAiSdkStream).not.toHaveBeenCalled()
      expect(receipts).toHaveLength(0)
      expect(joined(result.agentState.messageHistory)).not.toContain(
        'conversation_summary',
      )
      expect(
        logged.find((row) => row.axiomEvent === 'context_compaction.attempt'),
      ).toMatchObject({ trigger_reason: 'manual', outcome: 'noop' })
    })

    it('bills one summary for two presses in a row', async () => {
      const first = await runLoop(optedIn, idleHistory(0), {
        prompt: '/compact',
      })
      expect(summaryRequests).toHaveLength(1)
      const second = await runLoop(optedIn, first.agentState.messageHistory, {
        prompt: '/compact',
        state: { compactionSummary: first.agentState.compactionSummary },
      })
      expect(summaryRequests).toHaveLength(1)
      expect(second.output.type).not.toBe('error')
    })

    describe('when the summary request is refused', () => {
      /** The API's session gate, as the AI SDK throws it. */
      const sessionEnded = () =>
        Object.assign(new Error('Conflict'), {
          statusCode: 409,
          responseBody: JSON.stringify({
            error: 'session_superseded',
            message:
              'Your session ended before this request started. Send your message again to start a new one.',
          }),
        })

      it('ends the run on the refusal, with its status and code', async () => {
        summaryRefusal = sessionEnded()
        const logged: Array<Record<string, unknown>> = []
        const history = idleHistory(0)
        const result = await runLoop(optedIn, history, {
          prompt: '/compact',
          logged,
        })
        expect(result.output).toMatchObject({
          type: 'error',
          statusCode: 409,
          error: 'session_superseded',
          message:
            'Your session ended before this request started. Send your message again to start a new one.',
        })
        expect(seenMessages).toHaveLength(0)
        expect(joined(result.agentState.messageHistory)).not.toContain(
          'MODEL SUMMARY',
        )
        expect(
          logged.find((row) => row.axiomEvent === 'compaction_summary'),
        ).toMatchObject({ trigger_reason: 'manual', outcome: 'failed' })
        expect(
          logged.find((row) => row.axiomEvent === 'context_compaction.attempt'),
        ).toMatchObject({ trigger_reason: 'manual', outcome: 'failed' })
      })

      it('still ends quietly on a summary the model failed to write', async () => {
        summaryFails = true
        const result = await runLoop(optedIn, idleHistory(0), {
          prompt: '/compact',
        })
        expect(result.output.type).not.toBe('error')
        expect(seenMessages).toHaveLength(0)
      })

      it('leaves an automatic summary\'s refusal as it was', async () => {
        summaryRefusal = sessionEnded()
        const result = await runLoop(optedIn, midTurn(idleHistory(0)), {
          state: measured(10_000_000),
        })
        expect(summaryRequests).toHaveLength(1)
        expect(result.output).not.toMatchObject({ statusCode: 409 })
        expect((result.output as { message?: string }).message).toContain(
          'Compaction could not bring this conversation',
        )
      })
    })

    it('still bills an automatic summary for a chat that small', async () => {
      const history: Message[] = [
        { ...userMessage('hi'), sentAt: 1_000_000 },
        { ...assistantMessage('hello'), sentAt: 1_000_000 },
        { ...userMessage('next'), tags: ['USER_PROMPT'], sentAt: 1_000_000 },
      ]
      await runLoop(optedIn, midTurn(history), {
        state: measured(10_000_000),
      })
      expect(summaryRequests).toHaveLength(1)
    })
  })

  // Desktop BYOK, 2026-09-24..27 ("compacts every 3-5 turns"): a 32k-default
  // connection's budget is 25,804 tokens and its threshold 20,643, while the
  // prompt and tool catalog take ~15k.
  describe('a small window under a large fixed prompt', () => {
    const smallWindow = {
      ...baseTemplate,
      systemPrompt: 'Follow the project conventions carefully. '.repeat(1_100),
      compactContext: { maxContextLength: 25_804 },
    } as AgentTemplate
    const withReads = (count: number): Message[] => {
      const history: Message[] = [
        { ...userMessage('review the files'), tags: ['USER_PROMPT'] },
      ]
      for (let i = 0; i < count; i++) {
        history.push(
          {
            role: 'assistant',
            content: [
              {
                type: 'tool-call',
                toolCallId: `read-${i}`,
                toolName: 'read_files',
                input: { paths: [`file${i}.ts`] },
              },
            ],
          },
          {
            role: 'tool',
            toolName: 'read_files',
            toolCallId: `read-${i}`,
            content: [
              {
                type: 'json',
                value: [
                  {
                    path: `file${i}.ts`,
                    content: `READ ${i} BODY `.repeat(400),
                  },
                ],
              },
            ],
          },
        )
      }
      return history
    }

    it('keeps working past the threshold instead of compacting futilely', async () => {
      const result = await runLoop(smallWindow, withReads(4), {
        state: measured(21_000),
      })
      const sent = JSON.stringify(seenMessages[0])
      expect(sent.includes('<conversation_summary>')).toBe(false)
      expect(sent.includes('READ 0 BODY')).toBe(true)
      expect(result.output.type).not.toBe('error')
    })

    it('still compacts at the hard budget', async () => {
      const result = await runLoop(smallWindow, withReads(8), {
        state: measured(30_000),
      })
      const sent = JSON.stringify(seenMessages[0])
      expect(sent.includes('READ 0 BODY')).toBe(false)
      expect(sent.includes('MODEL SUMMARY')).toBe(true)
      expect(result.output.type).not.toBe('error')
    })
  })

  it('survives agent-definition validation, which strips unknown keys', async () => {
    const { validateSingleAgent } =
      await import('@codebuff/common/templates/agent-validation')
    const definition = {
      id: 'validated-agent',
      displayName: 'Validated',
      model: 'anthropic/claude-opus-5',
      inputSchema: {},
      compactContext: { cacheExpiryMs: 10 * MINUTE, cacheExpiryMinTokens: 5 },
    }

    const result = validateSingleAgent({ template: definition })
    expect(result.error).toBeUndefined()
    expect(result.agentTemplate?.compactContext).toEqual({
      cacheExpiryMs: 10 * MINUTE,
      cacheExpiryMinTokens: 5,
    })
    expect(
      validateSingleAgent({
        template: { ...definition, compactContext: true },
      }).agentTemplate?.compactContext,
    ).toBe(true)
    expect(
      validateSingleAgent({
        template: { ...definition, compactContext: { cacheExpiry: 1000 } },
      }).success,
    ).toBe(false)
  })
})
