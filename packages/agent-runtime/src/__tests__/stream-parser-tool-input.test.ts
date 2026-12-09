/**
 * A tool call's arguments stream to clients while the model writes them
 * (COD-1820). Partial arguments are display only: the call runs once, from the
 * finished tool-call chunk, and every streamed call's preview ends.
 */
import { TEST_AGENT_RUNTIME_IMPL } from '@codebuff/common/testing/impl/agent-runtime'
import { getInitialSessionState } from '@codebuff/common/types/session-state'
import {
  getAxiomOnlyLogEvent,
  TOOL_CALL_WRITE_EVENT,
} from '@codebuff/common/util/axiom-only-log'
import { describe, expect, it } from 'bun:test'

import { mockFileContext } from './test-utils'
import { processStream } from '../tools/stream-parser'

import type { AgentTemplate } from '../templates/types'
import type { StreamChunk } from '@codebuff/common/types/contracts/llm'
import type { PrintModeEvent } from '@codebuff/common/types/print-mode'
import type { PromptResult } from '@codebuff/common/util/error'

const template: AgentTemplate = {
  id: 'test-agent',
  displayName: 'Test Agent',
  spawnerPrompt: 'Test agent',
  model: 'deepseek/deepseek-v4-flash',
  inputSchema: {},
  outputMode: 'structured_output',
  includeMessageHistory: true,
  inheritParentSystemPrompt: false,
  mcpServers: {},
  toolNames: ['code_search'],
  spawnableAgents: [],
  systemPrompt: 'Test system prompt',
  instructionsPrompt: 'Test instructions',
  stepPrompt: '',
}

const input = (id: string, delta: string): StreamChunk => ({
  type: 'tool-input',
  id,
  toolName: 'code_search',
  delta,
})

async function run(chunks: StreamChunk[]) {
  async function* stream(): AsyncGenerator<
    StreamChunk,
    PromptResult<string | null>
  > {
    for (const chunk of chunks) yield chunk
    return { aborted: false, value: 'msg-id' }
  }
  const agentState = getInitialSessionState(mockFileContext).mainAgentState
  agentState.messageHistory = []
  const events: (string | PrintModeEvent)[] = []
  const ran: unknown[] = []
  const logged: Record<string, unknown>[] = []
  const logger = {
    ...TEST_AGENT_RUNTIME_IMPL.logger,
    info: (data: unknown) => {
      if (data && typeof data === 'object')
        logged.push(data as Record<string, unknown>)
    },
  }
  await processStream({
    ...TEST_AGENT_RUNTIME_IMPL,
    logger,
    sendAction: () => {},
    agentContext: {},
    agentState,
    agentStepId: 'test-step-id',
    agentTemplate: template,
    ancestorRunIds: [],
    clientSessionId: 'test-session',
    fileContext: mockFileContext,
    fingerprintId: 'test-fingerprint',
    fullResponse: '',
    localAgentTemplates: { 'test-agent': template },
    messages: agentState.messageHistory,
    prompt: 'test prompt',
    repoId: undefined,
    repoUrl: undefined,
    runId: 'test-run-id',
    signal: new AbortController().signal,
    stream: stream(),
    system: 'test system',
    tools: {},
    userId: 'test-user',
    userInputId: 'test-input-id',
    streamFinishReason: () => 'tool_calls',
    onCostCalculated: async () => {},
    onResponseChunk: (chunk: string | PrintModeEvent) => {
      events.push(chunk)
    },
    requestToolCall: async (request: { input: unknown }) => {
      ran.push(request.input)
      return { output: [{ type: 'json', value: {} }] }
    },
  } as never)
  const toolEvents = events.flatMap((event) =>
    typeof event !== 'string' &&
    (event.type === 'tool_input' || event.type === 'tool_call')
      ? [
          event.type === 'tool_input'
            ? `${event.done ? 'done' : 'input'} ${event.inputId} ${event.delta}`.trim()
            : `call ${event.toolName}`,
        ]
      : [],
  )
  return {
    ran,
    toolEvents,
    // As shipped: only the allowlisted fields survive.
    writes: logged.flatMap((data) => {
      const event = getAxiomOnlyLogEvent(data)
      return event?.event === TOOL_CALL_WRITE_EVENT ? [event.data] : []
    }),
  }
}

describe('processStream — streamed tool arguments', () => {
  it('paints the arguments, ends the preview, then runs the finished call once', async () => {
    const { ran, toolEvents } = await run([
      { type: 'text', text: 'Searching.' },
      input('p1', ''),
      input('p1', '{"pattern":'),
      input('p1', '"foo"}'),
      {
        type: 'tool-call',
        toolCallId: 'p1',
        toolName: 'code_search',
        input: { pattern: 'foo' },
      },
    ])
    expect(toolEvents).toEqual([
      'input p1',
      'input p1 {"pattern":',
      'input p1 "foo"}',
      'done p1',
      'call code_search',
    ])
    expect(ran).toHaveLength(1)
    expect(ran).toMatchObject([{ pattern: 'foo' }])
  })

  it('never runs arguments that did not finish, and still ends their preview', async () => {
    const { ran, toolEvents } = await run([
      input('p1', '{"pattern":"fo'),
    ])
    expect(ran).toEqual([])
    expect(toolEvents).toEqual(['input p1 {"pattern":"fo', 'done p1'])
  })

  it('skips a chunk type it does not know instead of failing the step', async () => {
    const { ran } = await run([
      { type: 'future-chunk' } as unknown as StreamChunk,
      {
        type: 'tool-call',
        toolCallId: 'c1',
        toolName: 'code_search',
        input: { pattern: 'bar' },
      },
    ])
    expect(ran).toHaveLength(1)
    expect(ran).toMatchObject([{ pattern: 'bar' }])
  })

  it('times the first call after text, streamed or whole', async () => {
    const { writes } = await run([
      { type: 'text', text: 'One.' },
      input('p1', '{"pattern":"foo"}'),
      {
        type: 'tool-call',
        toolCallId: 'p1',
        toolName: 'code_search',
        input: { pattern: 'foo' },
      },
      // Follows a call, not text: not counted.
      {
        type: 'tool-call',
        toolCallId: 'c2',
        toolName: 'code_search',
        input: { pattern: 'bar' },
      },
      { type: 'text', text: 'Two.' },
      {
        type: 'tool-call',
        toolCallId: 'c3',
        toolName: 'code_search',
        input: { pattern: 'baz' },
      },
    ])
    expect(writes.map((w) => [w.tool_name, w.streamed, w.arg_chars])).toEqual([
      ['code_search', true, 17],
      ['code_search', false, 17],
    ])
    for (const write of writes) {
      expect(write.gap_ms).toBeGreaterThanOrEqual(0)
      expect(write.arg_tokens).toBe(6)
      expect(write.model).toBe(template.model)
      expect(write.agent_id).toBe(template.id)
    }
    expect(typeof writes[0]!.write_ms).toBe('number')
    expect(writes[1]!.write_ms).toBeUndefined()
  })
})
