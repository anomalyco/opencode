/**
 * A run's `rootOnlySpawning` option: only the run's root agent may spawn.
 * Access control for hosted Freebuff chats, where a subagent that could spawn
 * would fan out past what the main agent (and the account's limits) can see.
 *
 * Every case drives the real stream parser, tool executor and spawn handlers
 * (nothing spawn-related is stubbed) and judges by whether the grandchild's
 * `handleSteps` ran. Each refused route is also run without the option, where
 * it must still nest: SDK and CLI callers depend on that.
 */
import * as analytics from '@codebuff/common/analytics'
import { TEST_USER_ID } from '@codebuff/common/old-constants'
import { TEST_AGENT_RUNTIME_IMPL } from '@codebuff/common/testing/impl/agent-runtime'
import {
  createMockDbOperations,
  setupDbSpies,
} from '@codebuff/common/testing/mocks/database'
import { getInitialSessionState } from '@codebuff/common/types/session-state'
import { promptSuccess } from '@codebuff/common/util/error'
import { userMessage } from '@codebuff/common/util/messages'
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

import { createToolCallChunk, mockFileContext } from './test-utils'
import { runAgentStep } from '../run-agent-step'
import { clearAgentGeneratorCache } from '../run-programmatic-step'
import { ROOT_ONLY_SPAWN_REFUSAL } from '../tools/handlers/tool/spawn-agent-utils'

import type { AgentTemplate } from '../templates/types'
import type { DbSpies } from '@codebuff/common/testing/mocks/database'
import type {
  AgentRuntimeDeps,
  AgentRuntimeScopedDeps,
} from '@codebuff/common/types/contracts/agent-runtime'
import type { StreamChunk } from '@codebuff/common/types/contracts/llm'
import type { ParamsExcluding } from '@codebuff/common/types/function-params'

describe('rootOnlySpawning', () => {
  let agentRuntimeImpl: AgentRuntimeDeps & AgentRuntimeScopedDeps
  let baseParams: ParamsExcluding<
    typeof runAgentStep,
    | 'agentType'
    | 'prompt'
    | 'localAgentTemplates'
    | 'agentState'
    | 'agentTemplate'
  >
  let dbSpies: DbSpies
  /** How many times the agent at the bottom of each tree started. */
  let leafRuns: number

  const agent = (
    id: string,
    overrides: Partial<AgentTemplate> = {},
  ): AgentTemplate => ({
    id,
    displayName: id,
    spawnerPrompt: id,
    model: 'claude-3-5-sonnet-20241022',
    inputSchema: {},
    outputMode: 'last_message',
    includeMessageHistory: false,
    inheritParentSystemPrompt: false,
    mcpServers: {},
    toolNames: [],
    spawnableAgents: [],
    systemPrompt: 'Test system prompt',
    instructionsPrompt: '',
    stepPrompt: '',
    ...overrides,
  })

  const leaf = (id = 'leaf') =>
    agent(id, {
      handleSteps: function* () {
        leafRuns++
      },
    })

  beforeEach(() => {
    leafRuns = 0
    agentRuntimeImpl = { ...TEST_AGENT_RUNTIME_IMPL, sendAction: () => {} }
    dbSpies = setupDbSpies(createMockDbOperations())
    spyOn(analytics, 'trackEvent').mockImplementation(() => {})
    clearAgentGeneratorCache(agentRuntimeImpl)
    baseParams = {
      ...agentRuntimeImpl,
      // One id per run: a programmatic agent's generator is kept by run id,
      // and these trees run two of them (the child and its grandchild).
      startAgentRun: async () => crypto.randomUUID(),
      additionalToolDefinitions: () => Promise.resolve({}),
      ancestorRunIds: [],
      clientSessionId: 'test-session',
      fileContext: mockFileContext,
      fingerprintId: 'test-fingerprint',
      onResponseChunk: () => {},
      repoId: undefined,
      repoUrl: undefined,
      runId: 'test-run-id',
      signal: new AbortController().signal,
      spawnParams: undefined,
      system: 'Test system prompt',
      tools: {},
      userId: TEST_USER_ID,
      userInputId: 'test-input',
    }
  })

  afterEach(() => {
    dbSpies.restore()
    mock.restore()
  })

  afterAll(() => {
    clearAgentGeneratorCache(agentRuntimeImpl)
  })

  /** One model step of `template`, whose response is `chunks`. With
   *  `asChild` the agent has a parent, as any spawned agent does. */
  const step = async (options: {
    template: AgentTemplate
    others: AgentTemplate[]
    chunks: StreamChunk[]
    asChild: boolean
    rootOnlySpawning: boolean | undefined
  }) => {
    const { template, others, chunks, asChild, rootOnlySpawning } = options
    const state = getInitialSessionState(mockFileContext).mainAgentState
    state.messageHistory = [userMessage('Go.')]
    if (asChild) state.parentId = 'the-root-agent'
    const result = await runAgentStep({
      ...baseParams,
      promptAiSdkStream: async function* () {
        yield* chunks
        return promptSuccess('mock-message-id')
      },
      rootOnlySpawning,
      agentType: template.id,
      localAgentTemplates: Object.fromEntries(
        [template, ...others].map((t) => [t.id, t]),
      ),
      agentTemplate: template,
      agentState: state,
      prompt: 'Go.',
    })
    return JSON.stringify(result.agentState.messageHistory)
  }

  /** The ways a model's response can ask for a spawn. Each is a child's
   *  template and the tool call it makes; `leaf` is what would start. */
  const modelRoutes: Array<{
    name: string
    template: AgentTemplate
    chunk: StreamChunk
  }> = [
    {
      name: 'spawn_agents',
      template: agent('child', {
        toolNames: ['spawn_agents'],
        spawnableAgents: ['leaf'],
      }),
      chunk: createToolCallChunk('spawn_agents', {
        agents: [{ agent_type: 'leaf', prompt: 'work' }],
      }),
    },
    {
      name: 'spawn_agent_inline',
      template: agent('child', {
        toolNames: ['spawn_agent_inline'],
        spawnableAgents: ['leaf'],
      }),
      chunk: createToolCallChunk('spawn_agent_inline', {
        agent_type: 'leaf',
        prompt: 'work',
      }),
    },
    {
      // stream-parser.ts rewrites a call to a spawnable agent's name.
      name: 'an agent called by name',
      template: agent('child', {
        toolNames: ['spawn_agents'],
        spawnableAgents: ['leaf'],
      }),
      chunk: createToolCallChunk('leaf', { prompt: 'work' }),
    },
    {
      // A base agent may spawn any agent, listed or not. The call is also
      // exactly what the SDK's repair of an unknown tool name emits
      // (sdk/src/impl/llm.ts): a spawn_agents call naming the agent.
      name: 'a base agent spawning an agent it does not list',
      template: agent('base', { toolNames: ['spawn_agents'] }),
      chunk: createToolCallChunk('spawn_agents', {
        agents: [{ agent_type: 'leaf', prompt: 'work' }],
      }),
    },
  ]

  for (const route of modelRoutes) {
    it(`refuses a child: ${route.name}`, async () => {
      const history = await step({
        template: route.template,
        others: [leaf()],
        chunks: [{ type: 'text', text: 'Delegating.' }, route.chunk],
        asChild: true,
        rootOnlySpawning: true,
      })
      expect(leafRuns).toBe(0)
      // The child reads why, as the result of its own call.
      expect(history).toContain(ROOT_ONLY_SPAWN_REFUSAL)
      // A refused inline spawn must not take the response's text with it.
      expect(history).toContain('Delegating.')
    })

    it(`still nests without the option: ${route.name}`, async () => {
      await step({
        template: route.template,
        others: [leaf()],
        chunks: [route.chunk],
        asChild: true,
        rootOnlySpawning: undefined,
      })
      expect(leafRuns).toBe(1)
    })

    it(`leaves the root alone: ${route.name}`, async () => {
      await step({
        template: route.template,
        others: [leaf()],
        chunks: [route.chunk],
        asChild: false,
        rootOnlySpawning: true,
      })
      expect(leafRuns).toBe(1)
    })
  }

  it('answers a child that has no spawn tool with the refusal, not a missing-tool error', async () => {
    // A child that inherits its parent's tools (the Projects subagent) is
    // offered the root's spawn_agents although its own template lacks it.
    const history = await step({
      template: agent('child'),
      others: [leaf()],
      chunks: [
        createToolCallChunk('spawn_agents', {
          agents: [{ agent_type: 'leaf', prompt: 'work' }],
        }),
      ],
      asChild: true,
      rootOnlySpawning: true,
    })
    expect(leafRuns).toBe(0)
    expect(history).toContain(ROOT_ONLY_SPAWN_REFUSAL)
  })

  /** The path a hosted chat's subagent takes: the root's response spawns a
   *  model-driven `mid`, whose own response asks for `leaf`. `mid` gets its
   *  parent and the option from the runtime, not from the test. */
  const viaModelDrivenChild = async (rootOnlySpawning: boolean | undefined) => {
    const mid = agent('mid', {
      toolNames: ['spawn_agents', 'end_turn'],
      spawnableAgents: ['leaf'],
    })
    const root = agent('root', {
      toolNames: ['spawn_agents'],
      spawnableAgents: ['mid'],
    })
    const responses: StreamChunk[][] = [
      [
        createToolCallChunk('spawn_agents', {
          agents: [{ agent_type: 'mid', prompt: 'work' }],
        }),
      ],
      [
        createToolCallChunk('spawn_agents', {
          agents: [{ agent_type: 'leaf', prompt: 'work' }],
        }),
      ],
    ]
    let midSawRefusal = false
    const state = getInitialSessionState(mockFileContext).mainAgentState
    state.messageHistory = [userMessage('Go.')]
    await runAgentStep({
      ...baseParams,
      promptAiSdkStream: async function* ({ messages }) {
        if (JSON.stringify(messages).includes(ROOT_ONLY_SPAWN_REFUSAL)) {
          midSawRefusal = true
        }
        yield* responses.shift() ?? [createToolCallChunk('end_turn', {})]
        return promptSuccess('mock-message-id')
      },
      rootOnlySpawning,
      agentType: root.id,
      localAgentTemplates: { root, mid, leaf: leaf() },
      agentTemplate: root,
      agentState: state,
      prompt: 'Go.',
    })
    return { midSawRefusal }
  }

  it('refuses a model-driven child the root spawned, and shows it why on its next step', async () => {
    const { midSawRefusal } = await viaModelDrivenChild(true)
    expect(leafRuns).toBe(0)
    expect(midSawRefusal).toBe(true)
  })

  it('still nests under a model-driven child without the option', async () => {
    await viaModelDrivenChild(undefined)
    expect(leafRuns).toBe(1)
  })

  /** root (a model step) spawns `mid`, whose `handleSteps` yields `call`.
   *  Nothing here sets a parent or hands the option to `mid`: the runtime
   *  does both, which is the path a real run takes. */
  const viaChildHandleSteps = async (options: {
    call: { toolName: string; input: Record<string, unknown> }
    midSpawnable: string[]
    others: AgentTemplate[]
    rootOnlySpawning: boolean | undefined
  }) => {
    let yielded: unknown
    const mid = agent('mid', {
      // No spawn tool: a handleSteps call never passes the tool-name gate.
      toolNames: [],
      spawnableAgents: options.midSpawnable,
      handleSteps: function* () {
        const { toolResult } = yield options.call as never
        yielded = toolResult
      },
    })
    const root = agent('root', {
      toolNames: ['spawn_agents'],
      spawnableAgents: ['mid'],
    })
    await step({
      template: root,
      others: [mid, ...options.others],
      chunks: [
        createToolCallChunk('spawn_agents', {
          agents: [{ agent_type: 'mid', prompt: 'work' }],
        }),
      ],
      asChild: false,
      rootOnlySpawning: options.rootOnlySpawning,
    })
    return JSON.stringify(yielded ?? null)
  }

  const handleStepsRoutes = [
    {
      name: 'spawn_agents',
      call: {
        toolName: 'spawn_agents',
        input: { agents: [{ agent_type: 'leaf', prompt: 'work' }] },
      },
    },
    {
      name: 'spawn_agent_inline',
      call: {
        toolName: 'spawn_agent_inline',
        input: { agent_type: 'leaf', prompt: 'work' },
      },
    },
  ]

  for (const route of handleStepsRoutes) {
    it(`refuses a spawned child's handleSteps: ${route.name}`, async () => {
      const yielded = await viaChildHandleSteps({
        call: route.call,
        midSpawnable: ['leaf'],
        others: [leaf()],
        rootOnlySpawning: true,
      })
      expect(leafRuns).toBe(0)
      expect(yielded).toContain(ROOT_ONLY_SPAWN_REFUSAL)
    })

    it(`still nests from handleSteps without the option: ${route.name}`, async () => {
      await viaChildHandleSteps({
        call: route.call,
        midSpawnable: ['leaf'],
        others: [leaf()],
        rootOnlySpawning: undefined,
      })
      expect(leafRuns).toBe(1)
    })
  }

  const inlinePruner = (
    agentType: string,
    rootOnlySpawning: boolean | undefined,
  ) =>
    viaChildHandleSteps({
      call: {
        toolName: 'spawn_agent_inline',
        input: { agent_type: agentType, params: {} },
      },
      midSpawnable: [agentType],
      others: [leaf(agentType)],
      rootOnlySpawning,
    })

  // The bare id is what every handleSteps generator yields; the registry
  // resolves it to our publisher's.
  for (const own of ['context-pruner', 'codebuff/context-pruner']) {
    it(`lets a child run the inline context pruner, so it can still compact: ${own}`, async () => {
      const yielded = await inlinePruner(own, true)
      expect(leafRuns).toBe(1)
      expect(yielded).not.toContain(ROOT_ONLY_SPAWN_REFUSAL)
    })
  }

  it("refuses another publisher's agent named context-pruner", async () => {
    const yielded = await inlinePruner('acme/context-pruner', true)
    expect(leafRuns).toBe(0)
    expect(yielded).toContain(ROOT_ONLY_SPAWN_REFUSAL)
  })

  it("still runs another publisher's context-pruner without the option", async () => {
    await inlinePruner('acme/context-pruner', undefined)
    expect(leafRuns).toBe(1)
  })

  it('does not exempt the context pruner spawned as a separate agent', async () => {
    await viaChildHandleSteps({
      call: {
        toolName: 'spawn_agents',
        input: { agents: [{ agent_type: 'context-pruner', prompt: '' }] },
      },
      midSpawnable: ['context-pruner'],
      others: [leaf('context-pruner')],
      rootOnlySpawning: true,
    })
    expect(leafRuns).toBe(0)
  })
})
