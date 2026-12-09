/** A failed or cancelled child must terminate its durable lifecycle once,
 * without being reported as successful or exposing raw provider errors. */
import {
  TEST_AGENT_RUNTIME_IMPL,
  mockFileContext,
} from '@codebuff/common/testing/fixtures/agent-runtime'
import {
  printModeSubagentFinishSchema,
  type PrintModeEvent,
} from '@codebuff/common/types/print-mode'
import { getInitialSessionState } from '@codebuff/common/types/session-state'
import { AbortError } from '@codebuff/common/util/error'
import { assistantMessage } from '@codebuff/common/util/messages'
import { afterEach, describe, expect, it, mock, spyOn } from 'bun:test'

import * as runAgentStep from '../run-agent-step'
import {
  createAgentState,
  executeSubagent,
} from '../tools/handlers/tool/spawn-agent-utils'

import type { AgentTemplate } from '@codebuff/common/types/agent-template'

afterEach(() => mock.restore())

function execution() {
  const parent = getInitialSessionState(mockFileContext).mainAgentState
  const template: AgentTemplate = {
    id: 'worker',
    displayName: 'Worker',
    outputMode: 'last_message',
    inputSchema: {},
    spawnerPrompt: '',
    model: '',
    includeMessageHistory: false,
    inheritParentSystemPrompt: false,
    toolNames: [],
    spawnableAgents: [],
    systemPrompt: '',
    instructionsPrompt: '',
    stepPrompt: '',
    mcpServers: {},
  }
  const events: PrintModeEvent[] = []
  const controller = new AbortController()
  const options: Parameters<typeof executeSubagent>[0] = {
    ...TEST_AGENT_RUNTIME_IMPL,
    agentTemplate: template,
    parentAgentState: parent,
    agentState: createAgentState('worker', template, parent, {}, { toolCallId: 'spawn' }),
    ancestorRunIds: [],
    clientSessionId: 'session',
    fileContext: mockFileContext,
    fingerprintId: 'fingerprint',
    localAgentTemplates: {},
    repoId: undefined,
    repoUrl: undefined,
    signal: controller.signal,
    userId: undefined,
    userInputId: 'input',
    prompt: 'Do the task',
    spawnParams: undefined,
    onResponseChunk: (event) => {
      if (typeof event !== 'string') events.push(event)
    },
  }
  const terminal = () => {
    const starts = events.filter(event => event.type === 'subagent_start')
    const finishes = events.filter(event => event.type === 'subagent_finish')
    expect(starts).toHaveLength(1)
    expect(finishes).toHaveLength(1)
    expect(finishes[0].agentId).toBe(starts[0].agentId)
    return finishes[0]
  }
  return { options, events, controller, terminal }
}

describe('subagent terminal lifecycle', () => {
  it('ends a returned error as failed without forwarding its raw message', async () => {
    const run = execution()
    spyOn(runAgentStep, 'loopAgentSteps').mockResolvedValue({
      agentState: run.options.agentState,
      output: { type: 'error', message: 'private-provider-response' },
    })
    await executeSubagent(run.options)
    expect(run.terminal()).toMatchObject({ status: 'failed' })
    expect(run.terminal().detail).not.toContain('private-provider-response')
  })

  it('ends a thrown error exactly once and preserves the rejection', async () => {
    const run = execution()
    const failure = new Error('private-provider-response')
    spyOn(runAgentStep, 'loopAgentSteps').mockRejectedValue(failure)
    await expect(executeSubagent(run.options)).rejects.toBe(failure)
    expect(run.terminal()).toMatchObject({ status: 'failed' })
    expect(run.terminal().detail).not.toContain('private-provider-response')
  })

  it('never reports success when cancellation arrives before the result', async () => {
    const run = execution()
    spyOn(runAgentStep, 'loopAgentSteps').mockImplementation(async () => {
      run.controller.abort()
      return {
        agentState: run.options.agentState,
        output: { type: 'lastMessage', value: [assistantMessage('Finished')] },
      }
    })
    await executeSubagent(run.options)
    expect(run.terminal()).toMatchObject({ status: 'interrupted' })
  })

  it('preserves an execution error when publishing its terminal event also fails', async () => {
    const run = execution()
    const failure = new AbortError()
    spyOn(runAgentStep, 'loopAgentSteps').mockRejectedValue(failure)
    const record = run.options.onResponseChunk
    run.options.onResponseChunk = (event) => {
      record(event)
      if (typeof event !== 'string' && event.type === 'subagent_finish') {
        throw new Error('The transport also failed')
      }
    }
    await expect(executeSubagent(run.options)).rejects.toBe(failure)
    expect(run.terminal()).toMatchObject({ status: 'interrupted' })
  })

  it.each(['thrown', 'returned'] as const)(
    'ends a %s cancellation as interrupted',
    async (kind) => {
      const run = execution()
      const loop = spyOn(runAgentStep, 'loopAgentSteps')
      if (kind === 'thrown') loop.mockRejectedValue(new AbortError())
      else loop.mockResolvedValue({
        agentState: run.options.agentState,
        output: { type: 'error', message: 'Run cancelled by user' },
      })
      await executeSubagent(run.options).catch((error) => {
        if (kind !== 'thrown' || !(error instanceof AbortError)) throw error
      })
      expect(run.terminal()).toMatchObject({ status: 'interrupted' })
    },
  )

  it('continues accepting terminal events from older senders', () => {
    const oldEvent = {
      type: 'subagent_finish',
      agentId: 'child',
      agentType: 'worker',
      displayName: 'Worker',
      onlyChild: true,
    } as const
    expect(printModeSubagentFinishSchema.parse(oldEvent)).toEqual(oldEvent)
  })
})
