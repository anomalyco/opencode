import { endsAgentStepParam, toolNames } from '@codebuff/common/tools/constants'
import { toolParams } from '@codebuff/common/tools/list'
import { FILE_WRITE_GUARD_EVENT } from '@codebuff/common/util/axiom-only-log'
import { generateCompactId } from '@codebuff/common/util/string'
import { cloneDeepKeepingZod } from '../util/zod-safe-clone'

import { getMCPToolData } from '../mcp'
import { MCP_TOOL_SEPARATOR } from '../mcp-constants'
import { getAgentShortName, getAgentToolName } from '../templates/prompts'
import { formatValueForError } from '../util/format-value'
import { countTurnBadToolCall, countTurnToolCall } from '../turn-kpis'
import { codebuffToolHandlers } from './handlers/list'
import {
  getMatchingSpawn,
  rootOnlySpawnRefusal,
} from './handlers/tool/spawn-agent-utils'
import { getAgentTemplate } from '../templates/agent-registry'
import { repairCustomToolInput } from '../util/repair-custom-tool-input'
import { resolveGravityIndexLink } from './gravity-index-cta'
import { ensureZodSchema } from './prompts'
import { boundToolResult } from '../util/context-size-guard'
import { capToolResult } from '../util/tool-output-cap'
import {
  extractPathFromPartialArguments,
  isTruncatedJsonPrefix,
  truncatedToolCallMessage,
} from '../util/truncated-write-guard'

import type { AcquireSubagentSlots } from '@codebuff/common/types/contracts/subagent-slots'
import type { AgentTemplate } from '../templates/types'
import type { CodebuffToolHandlerFunction } from './handlers/handler-function-type'
import type { FileProcessingState } from './handlers/tool/write-file'
import type { ToolName } from '@codebuff/common/tools/constants'
import type {
  ClientToolCall,
  ClientToolName,
  CodebuffToolCall,
  CodebuffToolOutput,
} from '@codebuff/common/tools/list'
import type {
  AgentRuntimeDeps,
  AgentRuntimeScopedDeps,
} from '@codebuff/common/types/contracts/agent-runtime'
import type { Logger } from '@codebuff/common/types/contracts/logger'
import type {
  Message,
  ToolMessage,
} from '@codebuff/common/types/messages/codebuff-message'
import type { ToolResultOutput } from '@codebuff/common/types/messages/content-part'
import type { PrintModeEvent } from '@codebuff/common/types/print-mode'
import type {
  AgentTemplateType,
  AgentState,
  Subgoal,
} from '@codebuff/common/types/session-state'
import type {
  CustomToolDefinitions,
  ProjectFileContext,
} from '@codebuff/common/util/file'
import type { ToolCallPart, ToolSet } from 'ai'

export type CustomToolCall = {
  toolName: string
  input: Record<string, unknown>
} & Omit<ToolCallPart, 'type'>

export type ToolCallError = {
  toolName?: string
  input: unknown
  error: string
  /** The arguments were cut off mid-generation (see
   *  util/truncated-write-guard.ts). The partial input is not echoed back. */
  truncated?: true
} & Pick<CodebuffToolCall, 'toolCallId'>

const bareStringFieldRepairAllowlist: Partial<
  Record<string, readonly string[]>
> = {
  code_search: ['pattern'],
  find_files: ['prompt'],
  glob: ['pattern'],
  list_directory: ['path'],
  lookup_agent_info: ['agentId'],
  read_files: ['paths'],
  read_subtree: ['paths'],
  read_url: ['url'],
  skill: ['name'],
  web_search: ['query'],
}

function repairBareStringFieldObject(input: string, toolName: string): unknown {
  const allowedFields = bareStringFieldRepairAllowlist[toolName]
  if (!allowedFields) {
    return undefined
  }

  const match = input
    .trim()
    .match(
      /^\{\s*"([A-Za-z_][A-Za-z0-9_]*)"\s*:\s*([^"{}\[\],][^{}\[\],]*)\s*\}$/,
    )
  if (!match) {
    return undefined
  }

  const [, field, rawValue] = match
  if (!allowedFields.includes(field)) {
    return undefined
  }

  const value = rawValue.trim()
  if (!value || value === 'null' || value === 'undefined') {
    return undefined
  }

  return { [field]: value }
}

function parseStringifiedToolInput(
  input: unknown,
  toolName: string,
): { input: unknown; parseError?: string } {
  let parsed = input
  let parseError: string | undefined

  // Some providers/models double-encode tool arguments, for example an input
  // value like "\"{\\\"path\\\":\\\"file.ts\\\"}\"". Repeated JSON.parse
  // handles that before falling back to narrow, tool-specific repairs.
  for (let i = 0; i < 3 && typeof parsed === 'string'; i++) {
    const stringInput = parsed
    try {
      parsed = JSON.parse(stringInput)
      parseError = undefined
    } catch (error) {
      const repaired = repairBareStringFieldObject(stringInput, toolName)
      if (repaired !== undefined) {
        parsed = repaired
        parseError = undefined
      } else {
        parseError = error instanceof Error ? error.message : String(error)
      }
      break
    }
  }

  return { input: parsed, parseError }
}

function stringInputError(
  toolName: string,
  toolCallId: string,
  parseError?: string,
): ToolCallError {
  const parseDetails = parseError
    ? ` Parsing as JSON failed: ${parseError}. The arguments may be malformed or incomplete.`
    : ' Parsing succeeded, but the parsed value was still a string.'
  return {
    toolName,
    toolCallId,
    input: {},
    error: `Invalid parameters for ${toolName}: expected the tool arguments to be an object, but received a string.${parseDetails} Re-issue the tool call with the full arguments object and properly escaped string values.`,
  }
}

function summarizeMissingReplacementFields(
  toolName: string,
  issues: Array<{
    expected?: unknown
    code?: string
    path?: PropertyKey[]
    message?: string
  }>,
): string | undefined {
  if (toolName !== 'str_replace' && toolName !== 'propose_str_replace') {
    return undefined
  }

  const missingFields = issues.flatMap((issue) => {
    const [root, index, field] = issue.path ?? []
    const isMissingReplacementString =
      issue.code === 'invalid_type' &&
      issue.expected === 'string' &&
      issue.message?.includes('received undefined') &&
      root === 'replacements' &&
      typeof index === 'number' &&
      (field === 'oldString' || field === 'newString')

    return isMissingReplacementString ? [`replacements[${index}].${field}`] : []
  })

  if (missingFields.length !== issues.length || missingFields.length === 0) {
    return undefined
  }

  return [
    'Missing required replacement fields:',
    ...missingFields.map((field) => `- ${field}`),
    '',
    'If the intent is deletion, set "newString": "" explicitly.',
  ].join('\n')
}

/**
 * `replacements` that arrived as a string even the JSON repairs could not parse (~2k calls/day,
 * Nov 2026): a quote in the code left unescaped, which some serving lanes hand over as a string.
 * Without this the model reads only "expected object, received string".
 */
function unparsedReplacementsSummary(
  toolName: string,
  input: unknown,
): string | undefined {
  if (toolName !== 'str_replace' && toolName !== 'propose_str_replace') return
  const replacements = (input as { replacements?: unknown } | null)?.replacements
  if (typeof replacements !== 'string') return
  return '`replacements` arrived as text that is not valid JSON, usually because a double quote inside the code was not escaped. Send `replacements` as an array of { "oldString", "newString" } objects, and escape every " inside the code as \\".'
}

function getToolValidationHint(toolName: string): string | undefined {
  if (toolName === 'str_replace' || toolName === 'propose_str_replace') {
    return 'Expected shape: { "path": string, "replacements": [{ "oldString": string, "newString": string, "allowMultiple"?: boolean }] }.'
  }
  if (toolName === 'write_file' || toolName === 'propose_write_file') {
    return 'Expected shape: { "path": string, "content": string, "instructions"?: string }. Quote string values and escape newlines/quotes inside content.'
  }
  return undefined
}

/**
 * A tool this agent does not have right now. Real tools drop out mid-thread too: plan mode, or the
 * user's computer going offline in a hosted chat, narrows the list (Nov 2026: ~1.4k calls/day to
 * `run_terminal_command`, `write_file`, `str_replace`), so say why rather than only "use listed tools".
 */
function unavailableToolMessage(toolName: string): string {
  return `Tool \`${toolName}\` is not currently available. The tools you can use can change during a conversation (plan mode, or the user's computer going offline, removes some), so use only the tools in your latest instructions. If the one you need is gone, tell the user what you would do with it instead of calling it again.`
}

export function parseRawToolCall<T extends ToolName = ToolName>(params: {
  rawToolCall: {
    toolName: T
    toolCallId: string
    input: unknown
  }
}): CodebuffToolCall<T> | ToolCallError {
  const { rawToolCall } = params
  const toolName = rawToolCall.toolName

  const processedParameters = parseStringifiedToolInput(
    rawToolCall.input,
    toolName,
  )
  const paramsSchema = toolParams[toolName].inputSchema

  if (typeof processedParameters.input === 'string') {
    // Arguments that stop mid-string or mid-object were cut off, not
    // mistyped: say so, rather than inviting the model to resend the same
    // oversized call. Never repaired into something executable.
    if (
      processedParameters.parseError !== undefined &&
      isTruncatedJsonPrefix(processedParameters.input)
    ) {
      return {
        toolName,
        toolCallId: rawToolCall.toolCallId,
        input: {},
        truncated: true,
        error: truncatedToolCallMessage(
          toolName,
          extractPathFromPartialArguments(processedParameters.input),
        ),
      }
    }
    return stringInputError(
      toolName,
      rawToolCall.toolCallId,
      processedParameters.parseError,
    )
  }

  const result = paramsSchema.safeParse(processedParameters.input)

  if (!result.success) {
    const hint = getToolValidationHint(toolName)
    const summary =
      unparsedReplacementsSummary(toolName, processedParameters.input) ??
      summarizeMissingReplacementFields(toolName, result.error.issues)
    const validationDetails = JSON.stringify(result.error.issues, null, 2)
    return {
      toolName,
      toolCallId: rawToolCall.toolCallId,
      input: rawToolCall.input,
      error: `Invalid parameters for ${toolName}: ${
        summary
          ? `${summary}\n\nRaw validation issues:\n${validationDetails}`
          : validationDetails
      }${hint ? `\n\n${hint}` : ''}`,
    }
  }

  if (endsAgentStepParam in result.data) {
    delete result.data[endsAgentStepParam]
  }

  return {
    toolName,
    input: result.data,
    toolCallId: rawToolCall.toolCallId,
  } as CodebuffToolCall<T>
}

export type ExecuteToolCallParams<T extends string = ToolName> = {
  toolName: T
  input: Record<string, unknown>
  autoInsertEndStepParam?: boolean
  excludeToolFromMessageHistory?: boolean

  agentContext: Record<string, Subgoal>
  agentState: AgentState
  agentStepId: string
  ancestorRunIds: string[]
  agentTemplate: AgentTemplate
  clientSessionId: string
  currentAssistantMessages?: readonly Message[]
  fileContext: ProjectFileContext
  fileProcessingState: FileProcessingState
  fingerprintId: string
  fromHandleSteps?: boolean
  /** Only the run's root agent may spawn (rootOnlySpawnRefusal). */
  rootOnlySpawning?: boolean
  /** The host's limit on running subagents (spawn_agents). */
  acquireSubagentSlots?: AcquireSubagentSlots
  fullResponse: string
  localAgentTemplates: Record<string, AgentTemplate>
  logger: Logger
  previousToolCallFinished: Promise<void>
  /**
   * Set on a read that may start before the calls ahead of it finish
   * (`stream-parser.ts`). Its result still enters the history in call order:
   * it waits for `previousToolCallFinished`.
   */
  readyToRun?: Promise<void>
  prompt: string | undefined
  repoId: string | undefined
  repoUrl: string | undefined
  runId: string
  signal: AbortSignal
  system: string
  tools: ToolSet
  toolCallId: string | undefined
  toolCalls: (CodebuffToolCall | CustomToolCall)[]
  toolCallsToAddToMessageHistory: (CodebuffToolCall | CustomToolCall)[]
  toolResults: ToolMessage[]
  toolResultsToAddToMessageHistory: ToolMessage[]
  userId: string | undefined
  userInputId: string

  fetch: typeof globalThis.fetch
  onCostCalculated: (credits: number) => Promise<void>
  onResponseChunk: (chunk: string | PrintModeEvent) => void
} & AgentRuntimeDeps &
  AgentRuntimeScopedDeps

export async function executeToolCall<T extends ToolName>(
  params: ExecuteToolCallParams<T>,
): Promise<void> {
  const {
    toolName,
    input,
    excludeToolFromMessageHistory = false,
    fromHandleSteps = false,

    agentState,
    agentTemplate,
    logger,
    previousToolCallFinished,
    readyToRun,
    toolCalls,
    toolCallsToAddToMessageHistory,
    toolResults,
    toolResultsToAddToMessageHistory,
    userInputId,

    onCostCalculated,
    onResponseChunk,
    requestToolCall,
  } = params
  const toolCallId = params.toolCallId ?? generateCompactId()
  // The model's own calls count toward the turn's bad tool calls
  // (turn-kpis.ts); a `handleSteps` yield is the template's, not the model's.
  if (!fromHandleSteps) countTurnToolCall(agentState)

  const toolCall: CodebuffToolCall<T> | ToolCallError = parseRawToolCall<T>({
    rawToolCall: {
      toolName,
      toolCallId,
      input,
    },
  })

  // A spawn by a child of a root-only run goes straight to its handler, which
  // answers it with the refusal as the call's result. Every way of asking for
  // a spawn arrives here as one of these two tools: the model's own call, an
  // agent called by name (stream-parser.ts), the SDK's repair of an unknown
  // tool name, and a `handleSteps` yield. So the tool-name gate and the
  // spawn_agents pre-validation below are skipped for it: neither may answer
  // first with a vaguer error, load a template, or (for a base agent or a
  // `handleSteps` call, which they wave through) let it reach a spawn.
  const spawnRefused =
    (toolName === 'spawn_agents' || toolName === 'spawn_agent_inline') &&
    !('error' in toolCall) &&
    rootOnlySpawnRefusal({
      rootOnlySpawning: params.rootOnlySpawning,
      agentState,
      toolName,
      inlineAgentType: (toolCall.input as Record<string, unknown>).agent_type,
    }) !== null

  // Filter out restricted tools - emit error instead of tool call/result
  // This prevents the CLI from showing tool calls that the agent doesn't have permission to use
  if (
    toolCall.toolName &&
    !agentTemplate.toolNames.includes(toolCall.toolName) &&
    !fromHandleSteps &&
    !spawnRefused
  ) {
    // Emit an error event instead of tool call/result pair
    // The stream parser will convert this to a user message for proper API compliance
    countTurnBadToolCall(agentState)
    await onResponseChunk({
      type: 'error',
      message: unavailableToolMessage(toolName),
    })
    return previousToolCallFinished
  }

  if ('error' in toolCall && !fromHandleSteps) countTurnBadToolCall(agentState)

  if ('error' in toolCall && toolCall.truncated) {
    // No "Original tool call input" echo: for a file write that is the head of
    // the file's content, which reads to the model like the file itself.
    await onResponseChunk({ type: 'error', message: toolCall.error })
    logger.warn(
      {
        axiomEvent: FILE_WRITE_GUARD_EVENT,
        metric: 'truncated_tool_call_refused',
        toolName,
        model: agentTemplate.model,
        agentId: agentTemplate.id,
        runId: params.runId,
        // Typed as an object, but a cut-off call arrives as its raw text.
        receivedChars:
          typeof (input as unknown) === 'string'
            ? (input as unknown as string).length
            : undefined,
      },
      'Refused a tool call whose arguments were cut off mid-generation',
    )
    return previousToolCallFinished
  }

  if ('error' in toolCall) {
    const formattedInput = formatValueForError(input)
    await onResponseChunk({
      type: 'error',
      message: `${toolCall.error}\n\nOriginal tool call input:\n${formattedInput}`,
    })
    logger.debug(
      { toolCall, error: toolCall.error },
      `${toolName} error: ${toolCall.error}`,
    )
    return previousToolCallFinished
  }

  // TODO: Allow tools to provide a validation function, and move this logic into the spawn_agents validation function.
  // Pre-validate spawn_agents to filter out non-existent agents before streaming
  let effectiveInput = toolCall.input as Record<string, unknown>
  if (toolName === 'spawn_agents' && !spawnRefused) {
    const agents = effectiveInput.agents
    if (Array.isArray(agents)) {
      const BASE_AGENTS = ['base', 'base-free', 'base-max', 'base-experimental']
      const isBaseAgent = BASE_AGENTS.includes(agentTemplate.id)

      const validationResults = await Promise.allSettled(
        agents.map(async (agent) => {
          if (!agent || typeof agent !== 'object') {
            return { valid: false as const, error: 'Invalid agent entry' }
          }
          const agentTypeStr = (agent as Record<string, unknown>).agent_type
          if (typeof agentTypeStr !== 'string' || !agentTypeStr) {
            return {
              valid: false as const,
              error: 'Agent entry missing agent_type',
            }
          }

          let agentIdToLoad = agentTypeStr
          if (!isBaseAgent) {
            const matchingSpawn = getMatchingSpawn(
              agentTemplate.spawnableAgents,
              agentTypeStr,
            )
            if (!matchingSpawn) {
              if (toolNames.includes(agentTypeStr as ToolName)) {
                return {
                  valid: false as const,
                  error: `"${agentTypeStr}" is a tool, not an agent. Call it directly as a tool instead of wrapping it in spawn_agents.`,
                }
              }
              return {
                valid: false as const,
                error: `Agent "${agentTypeStr}" is not available to spawn`,
              }
            }
            agentIdToLoad = matchingSpawn
          }

          try {
            const template = await getAgentTemplate({
              agentId: agentIdToLoad,
              localAgentTemplates: params.localAgentTemplates,
              fetchAgentFromDatabase: params.fetchAgentFromDatabase,
              databaseAgentCache: params.databaseAgentCache,
              logger,
              apiKey: params.apiKey,
            })
            if (!template) {
              if (toolNames.includes(agentTypeStr as ToolName)) {
                return {
                  valid: false as const,
                  error: `"${agentTypeStr}" is a tool, not an agent. Call it directly as a tool instead of wrapping it in spawn_agents.`,
                }
              }
              return {
                valid: false as const,
                error: `Agent "${agentTypeStr}" does not exist`,
              }
            }
          } catch {
            return {
              valid: false as const,
              error: `Agent "${agentTypeStr}" could not be loaded`,
            }
          }

          return { valid: true as const, agent }
        }),
      )

      const validAgents: unknown[] = []
      const errors: string[] = []

      for (const result of validationResults) {
        if (result.status === 'rejected') {
          errors.push('Agent validation failed unexpectedly')
        } else if (result.value.valid) {
          validAgents.push(result.value.agent)
        } else {
          errors.push(result.value.error)
        }
      }

      if (errors.length > 0) {
        if (validAgents.length === 0) {
          const errorMsg = `Failed to spawn agents: ${errors.join('; ')}`
          await onResponseChunk({ type: 'error', message: errorMsg })
          logger.debug(
            { toolName, errors },
            'All agents in spawn_agents are invalid, not streaming tool call',
          )
          return previousToolCallFinished
        }
        const errorMsg = `Some agents could not be spawned: ${errors.join('; ')}. Proceeding with valid agents only.`
        await onResponseChunk({ type: 'error', message: errorMsg })
        effectiveInput = { ...effectiveInput, agents: validAgents }
      }
    }
  }

  // render_ui is consumed from the streamed tool-call input, so trusted
  // references must be resolved before any client sees or stores the call.
  if (toolName === 'render_ui') {
    const renderUIInput =
      effectiveInput as CodebuffToolCall<'render_ui'>['input']
    const link = renderUIInput.widget.link

    if (typeof link !== 'string') {
      const resolved = resolveGravityIndexLink({
        reference: link,
        messages: agentState.messageHistory,
      })
      if (!resolved.success) {
        const errorMessage = `Invalid Gravity button reference: ${resolved.error.message}`
        await onResponseChunk({ type: 'error', message: errorMessage })
        logger.debug(
          { toolName, reference: link, error: resolved.error.message },
          'Failed to resolve render_ui link reference',
        )
        return previousToolCallFinished
      }

      effectiveInput = {
        ...renderUIInput,
        widget: {
          ...renderUIInput.widget,
          link: resolved.value.url,
          gravity_search_id: link.search_id,
          ...(resolved.value.service
            ? { gravity_service: resolved.value.service }
            : {}),
        },
      }
    }
  }

  // Only emit tool_call event after permission check passes
  await onResponseChunk({
    type: 'tool_call',
    toolCallId,
    toolName,
    input: effectiveInput,
    agentId: agentState.agentId,
    parentAgentId: agentState.parentId,
    includeToolCall: !excludeToolFromMessageHistory,
  })

  // Cast to any to avoid type errors
  const handler = codebuffToolHandlers[
    toolName
  ] as unknown as CodebuffToolHandlerFunction<T>

  // Use normalized input for tools whose calls are prepared before dispatch.
  const finalToolCall =
    effectiveInput === toolCall.input
      ? toolCall
      : ({ ...toolCall, input: effectiveInput } as CodebuffToolCall<T>)

  toolCalls.push(finalToolCall)
  if (!excludeToolFromMessageHistory) {
    toolCallsToAddToMessageHistory.push(finalToolCall)
  }

  const toolResultPromise = handler({
    ...params,
    toolCall: finalToolCall,
    previousToolCallFinished: readyToRun ?? previousToolCallFinished,
    writeToClient: onResponseChunk,
    requestClientToolCall: (async (
      clientToolCall: ClientToolCall<T extends ClientToolName ? T : never>,
    ) => {
      if (params.signal.aborted) {
        return []
      }

      const clientToolResult = await requestToolCall({
        toolCallId: toolCall.toolCallId,
        userInputId,
        toolName: clientToolCall.toolName,
        input: clientToolCall.input,
      })
      return clientToolResult.output as CodebuffToolOutput<T>
    }) as any,
  })

  return toolResultPromise.then(async ({ output, creditsUsed }) => {
    if (readyToRun) await previousToolCallFinished
    const toolResult: ToolMessage = {
      role: 'tool',
      toolName,
      toolCallId: toolCall.toolCallId,
      content: output,
    }

    await onResponseChunk({
      type: 'tool_result',
      toolCallId: toolResult.toolCallId,
      toolName: toolResult.toolName,
      output: toolResult.content,
    })

    toolResults.push(toolResult)

    // After tool completes, resolve any pending creditsUsed promise
    if (creditsUsed) {
      onCostCalculated(creditsUsed)
      logger.debug(
        { credits: creditsUsed, totalCredits: agentState.creditsUsed },
        `Added ${creditsUsed} credits from ${toolName} to agent state`,
      )
    }

    if (!excludeToolFromMessageHistory) {
      toolResultsToAddToMessageHistory.push(
        boundToolResult(
          capToolResult(toolResult, agentState, agentTemplate.toolNames),
          agentTemplate,
        ),
      )
    }
  })
}

export function parseRawCustomToolCall(params: {
  customToolDefs: CustomToolDefinitions
  rawToolCall: {
    toolName: string
    toolCallId: string
    input: unknown
  }
  autoInsertEndStepParam?: boolean
}): CustomToolCall | ToolCallError {
  const { customToolDefs, rawToolCall, autoInsertEndStepParam = false } = params
  const toolName = rawToolCall.toolName

  if (
    !(customToolDefs && toolName in customToolDefs) &&
    !toolName.includes(MCP_TOOL_SEPARATOR)
  ) {
    return {
      toolName,
      toolCallId: rawToolCall.toolCallId,
      input: rawToolCall.input,
      error: `Tool ${toolName} not found`,
    }
  }

  const parsedInput = parseStringifiedToolInput(rawToolCall.input, toolName)

  if (typeof parsedInput.input === 'string') {
    return stringInputError(
      toolName,
      rawToolCall.toolCallId,
      parsedInput.parseError,
    )
  }

  const processedParameters: Record<string, any> = {}
  for (const [param, val] of Object.entries(parsedInput.input ?? {})) {
    processedParameters[param] = val
  }

  // Add the required codebuff_end_step parameter with the correct value for this tool if requested
  if (autoInsertEndStepParam) {
    processedParameters[endsAgentStepParam] =
      customToolDefs?.[toolName]?.endsAgentStep
  }

  const rawSchema = customToolDefs?.[toolName]?.inputSchema
  if (rawSchema) {
    repairCustomToolInput(processedParameters, rawSchema)
    const paramsSchema = ensureZodSchema(rawSchema)
    const result = paramsSchema.safeParse(processedParameters)

    if (!result.success) {
      return {
        toolName: toolName,
        toolCallId: rawToolCall.toolCallId,
        input: rawToolCall.input,
        error: `Invalid parameters for ${toolName}: ${JSON.stringify(
          result.error.issues,
          null,
          2,
        )}`,
      }
    }
  }

  // processedParameters is what the schema saw (including the union repair
  // above), so it - not the untouched raw input - is what the handler gets.
  const input = JSON.parse(JSON.stringify(processedParameters))
  if (endsAgentStepParam in input) {
    delete input[endsAgentStepParam]
  }
  return {
    toolName: toolName,
    input,
    toolCallId: rawToolCall.toolCallId,
  }
}

export async function executeCustomToolCall(
  params: ExecuteToolCallParams<string>,
): Promise<void> {
  const {
    toolName,
    input,
    autoInsertEndStepParam = false,
    excludeToolFromMessageHistory = false,
    fromHandleSteps = false,

    agentState,
    agentTemplate,
    fileContext,
    logger,
    onResponseChunk,
    previousToolCallFinished,
    requestToolCall,
    toolCallId,
    toolCalls,
    toolCallsToAddToMessageHistory,
    toolResults,
    toolResultsToAddToMessageHistory,
    userInputId,
  } = params
  const customToolDefs = await getMCPToolData({
    ...params,
    toolNames: agentTemplate.toolNames,
    mcpServers: agentTemplate.mcpServers,
    writeTo: cloneDeepKeepingZod(fileContext.customToolDefinitions),
  })
  // A sanitized MCP name carries its real server/tool; otherwise the legacy
  // `server__tool` split still applies.
  const mcpTarget = (
    name: string,
  ): { server: string; tool: string } | undefined => {
    const origin = customToolDefs[name]?.mcpOrigin
    if (origin) return origin
    if (!name.includes(MCP_TOOL_SEPARATOR)) return undefined
    const [server, ...rest] = name.split(MCP_TOOL_SEPARATOR)
    return { server, tool: rest.join(MCP_TOOL_SEPARATOR) }
  }
  const toolCall: CustomToolCall | ToolCallError = parseRawCustomToolCall({
    customToolDefs,
    rawToolCall: {
      toolName,
      toolCallId: toolCallId ?? generateCompactId(),
      input,
    },
    autoInsertEndStepParam,
  })
  if (!fromHandleSteps) countTurnToolCall(agentState)

  // Filter out restricted tools - emit error instead of tool call/result
  // This prevents the CLI from showing tool calls that the agent doesn't have permission to use
  if (
    toolCall.toolName &&
    !(agentTemplate.toolNames as string[]).includes(toolCall.toolName) &&
    !fromHandleSteps &&
    !((mcpTarget(toolCall.toolName)?.server ?? '') in agentTemplate.mcpServers)
  ) {
    // Emit an error event instead of tool call/result pair
    // The stream parser will convert this to a user message for proper API compliance
    countTurnBadToolCall(agentState)
    await onResponseChunk({
      type: 'error',
      message: unavailableToolMessage(toolName),
    })
    return previousToolCallFinished
  }

  if ('error' in toolCall) {
    if (!fromHandleSteps) countTurnBadToolCall(agentState)
    const formattedInput = formatValueForError(input)
    await onResponseChunk({
      type: 'error',
      message: `${toolCall.error}\n\nOriginal tool call input:\n${formattedInput}`,
    })
    logger.debug(
      { toolCall, error: toolCall.error },
      `${toolName} error: ${toolCall.error}`,
    )
    return previousToolCallFinished
  }

  // Only emit tool_call event after permission check passes
  await onResponseChunk({
    type: 'tool_call',
    toolCallId: toolCall.toolCallId,
    toolName,
    input: toolCall.input,
    // Only include agentId for subagents (agents with a parent)
    ...(agentState?.parentId && { agentId: agentState.agentId }),
    // Include includeToolCall flag if explicitly set to false
    ...(excludeToolFromMessageHistory && { includeToolCall: false }),
  })

  toolCalls.push(toolCall)
  if (!excludeToolFromMessageHistory) {
    toolCallsToAddToMessageHistory.push(toolCall)
  }

  return previousToolCallFinished
    .then(async () => {
      if (params.signal.aborted) {
        return null
      }

      const target = mcpTarget(toolCall.toolName)
      const clientToolResult = await requestToolCall({
        toolCallId: toolCall.toolCallId,
        userInputId,
        toolName: target ? target.tool : toolCall.toolName,
        input: toolCall.input,
        mcpConfig: target ? agentTemplate.mcpServers[target.server] : undefined,
      })
      return clientToolResult.output satisfies ToolResultOutput[]
    })
    .then(async (result) => {
      if (!result) {
        return
      }
      const toolResult = {
        role: 'tool',
        toolName,
        toolCallId: toolCall.toolCallId,
        content: result,
      } satisfies ToolMessage
      logger.debug(
        { input, toolResult },
        `${toolName} custom tool call & result (${toolResult.toolCallId})`,
      )
      await onResponseChunk({
        type: 'tool_result',
        toolName: toolResult.toolName,
        toolCallId: toolResult.toolCallId,
        output: toolResult.content,
      })

      toolResults.push(toolResult)

      if (!excludeToolFromMessageHistory) {
        toolResultsToAddToMessageHistory.push(
          boundToolResult(
            capToolResult(toolResult, agentState, agentTemplate.toolNames),
            agentTemplate,
          ),
        )
      }

      return
    })
}

/**
 * Checks if a tool name matches a spawnable agent and returns the transformed
 * spawn_agents input if so. Returns null if not an agent tool call.
 */
export function tryTransformAgentToolCall(params: {
  toolName: string
  input: Record<string, unknown>
  spawnableAgents: AgentTemplateType[]
}): { toolName: 'spawn_agents'; input: Record<string, unknown> } | null {
  const { toolName, input, spawnableAgents } = params

  const matchesAgentToolName = (agentType: AgentTemplateType) =>
    getAgentToolName(agentType) === toolName ||
    getAgentShortName(agentType) === toolName

  // Find the full agent type for this direct-call alias.
  const fullAgentType = spawnableAgents.find(matchesAgentToolName)
  if (!fullAgentType) {
    return null
  }

  // Convert to spawn_agents call - input already has prompt and params as top-level fields
  // (consistent with spawn_agents schema)
  const agentEntry: Record<string, unknown> = {
    agent_type: fullAgentType,
  }
  if (typeof input.prompt === 'string') {
    agentEntry.prompt = input.prompt
  }
  if (input.params && typeof input.params === 'object') {
    agentEntry.params = input.params
  }
  const spawnAgentsInput = {
    agents: [agentEntry],
  }

  return { toolName: 'spawn_agents', input: spawnAgentsInput }
}
