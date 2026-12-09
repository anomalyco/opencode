import { afterEach, expect, test } from 'bun:test'

import { useByokSelectionStore } from '../../utils/byok'
import {
  __resetAgentValidationCacheForTests,
  shouldValidateAgentsRemotely,
  validateSelectedAgentDefinitions,
} from '../use-agent-validation'

import type { AgentDefinition } from '@codebuff/sdk'

const originalFetch = globalThis.fetch

type Call = { url: string; body: any }

const recordingFetch = (
  calls: Call[],
  respond: () => Promise<Response> = async () =>
    new Response(JSON.stringify({ validationErrors: [] })),
): typeof fetch =>
  Object.assign(
    async (input: URL | RequestInfo, init?: RequestInit) => {
      calls.push({
        url: String(input),
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      })
      return respond()
    },
    { preconnect: originalFetch.preconnect },
  ) as typeof fetch

const agent = (id: string, extra: Partial<AgentDefinition> = {}) =>
  ({
    id,
    displayName: id,
    model: 'openai/gpt-5',
    toolNames: ['end_turn'],
    ...extra,
  }) as AgentDefinition

const bundled = [agent('base'), agent('file-picker')]
const userAgent = agent('my-agent', {
  toolNames: ['spawn_agents', 'end_turn'],
  spawnableAgents: ['file-picker'],
})

afterEach(() => {
  useByokSelectionStore.getState().setSelected(undefined)
  globalThis.fetch = originalFetch
  __resetAgentValidationCacheForTests()
})

test('validates bundled-only definitions locally, with no request', async () => {
  const calls: Call[] = []
  globalThis.fetch = recordingFetch(calls)

  const result = await validateSelectedAgentDefinitions(bundled, {
    userAgentDefinitions: [],
  })

  expect(result.success).toBe(true)
  expect(calls).toEqual([])
})

test('a transport failure never blocks a bundled-only send', async () => {
  const calls: Call[] = []
  globalThis.fetch = recordingFetch(calls, async () => {
    throw new Error('Connection reset')
  })

  const result = await validateSelectedAgentDefinitions(bundled, {
    userAgentDefinitions: [],
  })

  expect(result.success).toBe(true)
  expect(calls).toEqual([])
})

test('still rejects an invalid bundled-only definition locally', async () => {
  const result = await validateSelectedAgentDefinitions(
    [agent('base', { mcpServers: { bad: { type: 'nope' } as any } })],
    { userAgentDefinitions: [] },
  )

  expect(result.success).toBe(false)
})

test('posts only user agents, with every local id, and caches the verdict', async () => {
  const calls: Call[] = []
  globalThis.fetch = recordingFetch(calls)
  const definitions = [...bundled, userAgent]

  const first = await validateSelectedAgentDefinitions(definitions, {
    userAgentDefinitions: [userAgent],
  })
  const second = await validateSelectedAgentDefinitions(definitions, {
    userAgentDefinitions: [userAgent],
  })

  expect(first.success).toBe(true)
  expect(second.success).toBe(true)
  expect(calls).toHaveLength(1)
  expect(new URL(calls[0].url).pathname).toBe('/api/agents/validate')
  expect(calls[0].body.agentDefinitions.map((d: any) => d.id)).toEqual([
    'my-agent',
  ])
  expect(calls[0].body.allLocalAgentIds).toEqual([
    'base',
    'file-picker',
    'my-agent',
  ])
})

test('a transport failure with user agents blocks and is not cached', async () => {
  const calls: Call[] = []
  globalThis.fetch = recordingFetch(calls, async () => {
    throw new Error('Connection reset')
  })
  const definitions = [...bundled, userAgent]

  const failed = await validateSelectedAgentDefinitions(definitions, {
    userAgentDefinitions: [userAgent],
  })
  expect(failed.success).toBe(false)
  expect(failed.validationErrors[0].id).toBe('network_error')

  globalThis.fetch = recordingFetch(calls)
  const retried = await validateSelectedAgentDefinitions(definitions, {
    userAgentDefinitions: [userAgent],
  })
  expect(retried.success).toBe(true)
})

test('validates user agents locally while BYOK is selected', async () => {
  useByokSelectionStore.getState().setSelected({
    id: 'byok-connection',
    revision: 1,
    provider: 'openai-compatible',
    model: 'gpt-oss:120b',
  })
  const calls: Call[] = []
  globalThis.fetch = recordingFetch(calls)

  const result = await validateSelectedAgentDefinitions(
    [...bundled, userAgent],
    { userAgentDefinitions: [userAgent] },
  )

  expect(shouldValidateAgentsRemotely()).toBe(false)
  expect(result.success).toBe(true)
  expect(calls).toEqual([])
})
