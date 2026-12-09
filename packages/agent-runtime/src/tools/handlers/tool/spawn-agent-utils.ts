import { MAX_SUBAGENT_STEPS_DEFAULT } from '@codebuff/common/constants/agents'
import { toolNames } from '@codebuff/common/tools/constants'
import {
  normalizeAgentIdForLookup,
  parseAgentId,
} from '@codebuff/common/util/agent-id-parsing'
import { DEFAULT_ORG_PREFIX } from '@codebuff/common/util/agent-name-normalization'
import { dropUnansweredToolCalls } from '@codebuff/common/util/messages'
import { generateCompactId } from '@codebuff/common/util/string'
import { isAbortError } from '@codebuff/common/util/error'

import {
  UNTRACKED_RUN_ID_PREFIX,
  loopAgentSteps,
} from '../../../run-agent-step'
import { getAgentTemplate } from '../../../templates/agent-registry'
import { formatValueForError } from '../../../util/format-value'

import type { AgentTemplate } from '@codebuff/common/types/agent-template'
import type {
  AgentRuntimeDeps,
  AgentRuntimeScopedDeps,
} from '@codebuff/common/types/contracts/agent-runtime'
import type { AgentUsageData } from '@codebuff/common/types/contracts/llm'
import type { Logger } from '@codebuff/common/types/contracts/logger'
import type {
  ParamsExcluding,
  OptionalFields,
} from '@codebuff/common/types/function-params'
import type { Message } from '@codebuff/common/types/messages/codebuff-message'
import type {
  PrintModeEvent,
  PrintModeSubagentFinish,
} from '@codebuff/common/types/print-mode'
import type {
  AgentState,
  AgentTemplateType,
  Subgoal,
} from '@codebuff/common/types/session-state'
import type { ProjectFileContext } from '@codebuff/common/util/file'
import type { ToolSet } from 'ai'

/**
 * Common context params needed for spawning subagents.
 * These are the params that don't change between different spawn calls
 * and are passed through from the parent agent runtime.
 */
export type SubagentContextParams = AgentRuntimeDeps &
  AgentRuntimeScopedDeps & {
    clientSessionId: string
    costMode?: string
    extraCodebuffMetadata?: Record<string, string>
    fileContext: ProjectFileContext
    localAgentTemplates: Record<string, AgentTemplate>
    repoId: string | undefined
    repoUrl: string | undefined
    signal: AbortSignal
    userId: string | undefined
    /** Per-request usage receipts: a subagent's requests report through the
     *  parent's callback (the eval harness prices runs from them). */
    onAgentUsageReceived?: (usage: AgentUsageData) => void
    onAgentUsageIncomplete?: () => void
    /** Only the run's root agent may spawn (see rootOnlySpawnRefusal). It is
     *  carried to every subagent, which is what makes it hold at any depth. */
    rootOnlySpawning?: boolean
  }

/**
 * Extracts the common context params needed for spawning subagents.
 * This avoids bugs from spreading all params with `...params` which can
 * accidentally pass through params that should be overridden.
 */
export function extractSubagentContextParams(
  params: SubagentContextParams,
): SubagentContextParams {
  return {
    // AgentRuntimeDeps - Environment
    clientEnv: params.clientEnv,
    ciEnv: params.ciEnv,
    // AgentRuntimeDeps - Database
    getUserInfoFromApiKey: params.getUserInfoFromApiKey,
    fetchAgentFromDatabase: params.fetchAgentFromDatabase,
    startAgentRun: params.startAgentRun,
    finishAgentRun: params.finishAgentRun,
    addAgentStep: params.addAgentStep,
    // AgentRuntimeDeps - LLM
    promptAiSdkStream: params.promptAiSdkStream,
    promptAiSdk: params.promptAiSdk,
    promptAiSdkStructured: params.promptAiSdkStructured,
    // AgentRuntimeDeps - Mutable State
    databaseAgentCache: params.databaseAgentCache,
    // AgentRuntimeDeps - Analytics
    trackEvent: params.trackEvent,
    // AgentRuntimeDeps - Other
    logger: params.logger,
    fetch: params.fetch,

    // AgentRuntimeScopedDeps - Client (WebSocket)
    handleStepsLogChunk: params.handleStepsLogChunk,
    requestToolCall: params.requestToolCall,
    requestMcpToolData: params.requestMcpToolData,
    requestFiles: params.requestFiles,
    requestImageFile: params.requestImageFile,
    requestOptionalFile: params.requestOptionalFile,
    sendAction: params.sendAction,
    sendSubagentChunk: params.sendSubagentChunk,
    apiKey: params.apiKey,

    // Core context params
    clientSessionId: params.clientSessionId,
    costMode: params.costMode,
    extraCodebuffMetadata: params.extraCodebuffMetadata,
    fileContext: params.fileContext,
    localAgentTemplates: params.localAgentTemplates,
    repoId: params.repoId,
    repoUrl: params.repoUrl,
    signal: params.signal,
    userId: params.userId,
    onAgentUsageReceived: params.onAgentUsageReceived,
    onAgentUsageIncomplete: params.onAgentUsageIncomplete,
    rootOnlySpawning: params.rootOnlySpawning,
  }
}

export const ROOT_ONLY_SPAWN_REFUSAL =
  'Only the main agent can start subagents. Send what you need to the main agent instead.'

/**
 * The one check behind a run's `rootOnlySpawning` option: an agent that has a
 * parent may not spawn. Returns the refusal to give the agent, or null when
 * the spawn may go ahead. Runs without the option always get null, so nested
 * spawning is unchanged for them.
 *
 * The context pruner run inline is not a subagent in the sense meant here:
 * it is how an agent compacts its own history (a `handleSteps` generator
 * yields `spawn_agent_inline` for `context-pruner` before each step), so a
 * child keeps it. Only the repo's own pruner is exempt: the bare id those
 * generators yield, or the same id under our publisher (what the registry
 * resolves a bare id to), at any version. Another publisher's agent of the
 * same name is an ordinary subagent and is refused.
 */
export function rootOnlySpawnRefusal(params: {
  rootOnlySpawning: boolean | undefined
  agentState: Pick<AgentState, 'parentId'>
  toolName: string
  /** The `agent_type` an inline spawn asks for. */
  inlineAgentType?: unknown
}): string | null {
  const { rootOnlySpawning, agentState, toolName, inlineAgentType } = params
  if (!rootOnlySpawning || !agentState.parentId) return null
  if (
    toolName === 'spawn_agent_inline' &&
    typeof inlineAgentType === 'string' &&
    isOwnContextPruner(inlineAgentType)
  ) {
    return null
  }
  return ROOT_ONLY_SPAWN_REFUSAL
}

function isOwnContextPruner(agentType: string): boolean {
  const { publisherId, agentId } = parseAgentId(
    normalizeAgentIdForLookup(agentType),
  )
  return (
    agentId === 'context-pruner' &&
    (publisherId === undefined || `${publisherId}/` === DEFAULT_ORG_PREFIX)
  )
}

/**
 * Checks if a parent agent is allowed to spawn a child agent
 */
export function getMatchingSpawn(
  spawnableAgents: AgentTemplateType[],
  childFullAgentId: string,
) {
  const {
    publisherId: childPublisherId,
    agentId: childAgentId,
    version: childVersion,
  } = parseAgentId(normalizeAgentIdForLookup(childFullAgentId))

  if (!childAgentId) {
    return null
  }

  for (const spawnableAgent of spawnableAgents) {
    const {
      publisherId: spawnablePublisherId,
      agentId: spawnableAgentId,
      version: spawnableVersion,
    } = parseAgentId(normalizeAgentIdForLookup(spawnableAgent))

    if (!spawnableAgentId) {
      continue
    }

    if (
      spawnableAgentId === childAgentId &&
      spawnablePublisherId === childPublisherId &&
      spawnableVersion === childVersion
    ) {
      return spawnableAgent
    }
    if (!childVersion && childPublisherId) {
      if (
        spawnablePublisherId === childPublisherId &&
        spawnableAgentId === childAgentId
      ) {
        return spawnableAgent
      }
    }
    if (!childPublisherId && childVersion) {
      if (
        spawnableAgentId === childAgentId &&
        spawnableVersion === childVersion
      ) {
        return spawnableAgent
      }
    }

    if (!childVersion && !childPublisherId) {
      if (spawnableAgentId === childAgentId) {
        return spawnableAgent
      }
    }
  }
  return null
}

/**
 * Validates agent template and permissions
 */
export async function validateAndGetAgentTemplate(
  params: {
    agentTypeStr: string
    parentAgentTemplate: AgentTemplate
    localAgentTemplates: Record<string, AgentTemplate>
    logger: Logger
  } & ParamsExcluding<typeof getAgentTemplate, 'agentId'>,
): Promise<{ agentTemplate: AgentTemplate; agentType: string }> {
  const { agentTypeStr, parentAgentTemplate } = params
  const BASE_AGENTS = ['base', 'base-free', 'base-max', 'base-experimental']
  const isBaseAgent = BASE_AGENTS.includes(parentAgentTemplate.id)
  const agentType = isBaseAgent
    ? normalizeAgentIdForLookup(agentTypeStr)
    : getMatchingSpawn(parentAgentTemplate.spawnableAgents, agentTypeStr)

  if (!agentType) {
    if (toolNames.includes(agentTypeStr as any)) {
      throw new Error(
        `"${agentTypeStr}" is a tool, not an agent. Call it directly as a tool instead of wrapping it in spawn_agents.`,
      )
    }
    throw new Error(
      `Agent type ${parentAgentTemplate.id} is not allowed to spawn child agent type ${agentTypeStr}.`,
    )
  }

  const agentTemplate = await getAgentTemplate({
    ...params,
    agentId: agentType,
  })

  if (!agentTemplate) {
    if (toolNames.includes(agentTypeStr as any)) {
      throw new Error(
        `"${agentTypeStr}" is a tool, not an agent. Call it directly as a tool instead of wrapping it in spawn_agents.`,
      )
    }
    throw new Error(`Agent type ${agentTypeStr} not found.`)
  }

  return { agentTemplate, agentType }
}

/**
 * Validates prompt and params against agent schema
 */
export function validateAgentInput(
  agentTemplate: AgentTemplate,
  agentType: string,
  prompt?: string,
  params?: any,
): void {
  const { inputSchema } = agentTemplate

  // Validate prompt requirement
  if (inputSchema.prompt) {
    const result = inputSchema.prompt.safeParse(prompt ?? '')
    if (!result.success) {
      throw new Error(
        `Invalid prompt for agent ${agentType}: ${JSON.stringify(result.error.issues, null, 2)}\n\nOriginal prompt value:\n${formatValueForError(prompt ?? '')}`,
      )
    }
  }

  // Validate params if schema exists
  if (inputSchema.params) {
    const result = inputSchema.params.safeParse(params ?? {})
    if (!result.success) {
      throw new Error(
        `Invalid params for agent ${agentType}: ${JSON.stringify(result.error.issues, null, 2)}\n\nOriginal params value:\n${formatValueForError(params ?? {})}`,
      )
    }
  }
}

/**
 * Creates a new agent state for spawned agents
 */
export function createAgentState(
  agentType: string,
  agentTemplate: AgentTemplate,
  parentAgentState: AgentState,
  agentContext: Record<string, Subgoal>,
  spawnBoundary: {
    toolCallId: string
    currentAssistantMessages?: readonly Message[]
  },
): AgentState {
  const agentId = generateCompactId()

  // Programmatic agents add their tool call to history before executing it,
  // while streamed tool calls are added after execution. Make both paths give
  // the child the same transcript: everything before the call that spawned it.
  // The child's prompt is appended as a normal user message by loopAgentSteps.
  let messageHistory: Message[] = []

  if (agentTemplate.includeMessageHistory) {
    const historyBeforeSpawn: Message[] = []
    const historyAtSpawn = [
      ...parentAgentState.messageHistory,
      ...(spawnBoundary.currentAssistantMessages ?? []),
    ]
    for (const message of historyAtSpawn) {
      if (message.role !== 'assistant' || !Array.isArray(message.content)) {
        historyBeforeSpawn.push(message)
        continue
      }

      const spawnPartIndex = message.content.findIndex(
        (part) =>
          part.type === 'tool-call' &&
          part.toolCallId === spawnBoundary.toolCallId,
      )
      if (spawnPartIndex === -1) {
        historyBeforeSpawn.push(message)
        continue
      }

      const contentBeforeSpawn = message.content.slice(0, spawnPartIndex)
      if (contentBeforeSpawn.length > 0) {
        historyBeforeSpawn.push({ ...message, content: contentBeforeSpawn })
      }
      break
    }

    // Session state comes from clients and can contain older interrupted tool
    // calls and synthetic spawn announcements from earlier releases. Keep
    // filtering both so inherited history is provider-safe and unambiguous.
    messageHistory = dropUnansweredToolCalls(
      historyBeforeSpawn.filter(
        (message) => !message.tags?.includes('SUBAGENT_SPAWN'),
      ),
    )
  }

  return {
    agentId,
    agentType,
    agentContext,
    ancestorRunIds: [
      ...parentAgentState.ancestorRunIds,
      parentAgentState.runId ?? 'NULL',
    ],
    subagents: [],
    childRunIds: [],
    messageHistory,
    stepsRemaining: MAX_SUBAGENT_STEPS_DEFAULT,
    creditsUsed: 0,
    directCreditsUsed: 0,
    output: undefined,
    parentId: parentAgentState.agentId,
    systemPrompt: '',
    toolDefinitions: {},
    contextTokenCount: parentAgentState.contextTokenCount,
  }
}

/**
 * Executes a subagent using loopAgentSteps
 */
export async function executeSubagent(
  options: OptionalFields<
    {
      agentTemplate: AgentTemplate
      parentAgentState: AgentState
      parentTools?: ToolSet
      onResponseChunk: (chunk: string | PrintModeEvent) => void
      isOnlyChild?: boolean
      ancestorRunIds: string[]
      /** The spawner's 1-2 word name for this agent's piece of work, shown in place of its displayName. */
      name?: string
    } & ParamsExcluding<typeof loopAgentSteps, 'agentType' | 'ancestorRunIds'>,
    'isOnlyChild' | 'clearUserPromptMessagesAfterResponse'
  >,
) {
  const withDefaults = {
    isOnlyChild: false,
    clearUserPromptMessagesAfterResponse: true,
    ...options,
  }
  const {
    onResponseChunk,
    agentTemplate,
    parentAgentState,
    isOnlyChild,
    ancestorRunIds,
    prompt,
    spawnParams,
  } = withDefaults
  const name = withDefaults.name?.trim().split(/\s+/).slice(0, 3).join(' ').slice(0, 32) || undefined

  const startEvent = {
    type: 'subagent_start' as const,
    agentId: withDefaults.agentState.agentId,
    agentType: agentTemplate.id,
    displayName: agentTemplate.displayName,
    ...(name ? { name } : {}),
    onlyChild: isOnlyChild,
    parentAgentId: parentAgentState.agentId,
    prompt,
    params: spawnParams,
  }
  await onResponseChunk(startEvent)

  let status: NonNullable<PrintModeSubagentFinish['status']> = 'failed'
  let executionThrew = false
  try {
    const result = await loopAgentSteps({
      ...withDefaults,
      // Don't propagate parent's image content to subagents.
      // If subagents need to see images, they get them through includeMessageHistory,
      // not by creating new image-containing messages for their prompts.
      content: undefined,
      // A subagent's prompt is its parent's request, never the host's resume.
      promptIsContinuation: false,
      ancestorRunIds: [...ancestorRunIds, parentAgentState.runId ?? ''],
      agentType: agentTemplate.id,
    })
    // loopAgentSteps returns an error result for cancellation as well as
    // failures. It can catch an AbortError even before the shared signal fires.
    status =
      withDefaults.signal.aborted ||
      (result.output.type === 'error' &&
        result.output.message === 'Run cancelled by user')
        ? 'interrupted'
        : result.output.type === 'error'
          ? 'failed'
          : 'completed'

    // Untracked runs (context-pruner) have no ledger row, so their ids must not
    // be reported as children on the parent's tracked steps.
    if (
      result.agentState.runId &&
      !result.agentState.runId.startsWith(UNTRACKED_RUN_ID_PREFIX)
    ) {
      parentAgentState.childRunIds.push(result.agentState.runId)
    }

    return result
  } catch (error) {
    executionThrew = true
    status =
      withDefaults.signal.aborted || isAbortError(error)
        ? 'interrupted'
        : 'failed'
    throw error
  } finally {
    // Both spawn paths use this boundary. Every started child gets exactly
    // one terminal event, including a thrown failure, without leaking its
    // exception message or provider response into a status summary.
    try {
      await onResponseChunk({
        type: 'subagent_finish',
        agentId: withDefaults.agentState.agentId,
        agentType: agentTemplate.id,
        displayName: agentTemplate.displayName,
        ...(name ? { name } : {}),
        onlyChild: isOnlyChild,
        parentAgentId: parentAgentState.agentId,
        prompt,
        params: spawnParams,
        status,
        ...(status === 'failed'
          ? { detail: 'The agent could not complete this task.' }
          : status === 'interrupted'
            ? { detail: 'The agent stopped before completing this task.' }
            : {}),
      })
    } catch (error) {
      // A failed transport must not replace the execution error (including
      // AbortError) that the parent needs to handle. A successful execution
      // still propagates its transport failure rather than silently losing it.
      if (!executionThrew) throw error
    }
  }
}
