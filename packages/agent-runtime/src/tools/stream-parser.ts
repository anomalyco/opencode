import { toolNames } from '@codebuff/common/tools/constants'
import { buildArray } from '@codebuff/common/util/array'
import { STREAM_RECOVERY_EVENT } from '@codebuff/common/util/axiom-only-log'
import { AbortError } from '@codebuff/common/util/error'
import {
  assistantMessage,
  userMessage,
} from '@codebuff/common/util/messages'
import { generateCompactId } from '@codebuff/common/util/string'

import { processStreamWithTools } from '../tool-stream-parser'
import { createToolInputStream } from './tool-input-stream'
import { INCLUDE_REASONING_IN_MESSAGE_HISTORY } from '../constants'
import { noteTurnFirstToken } from '../turn-kpis'
import {
  executeCustomToolCall,
  executeToolCall,
  parseRawToolCall,
  tryTransformAgentToolCall,
} from './tool-executor'
import { rootOnlySpawnRefusal } from './handlers/tool/spawn-agent-utils'
import { withSystemTags } from '../util/messages'
import {
  historyLeaksThinkTags,
  stripThinkScaffolding,
  ThinkTagStream,
} from '../util/think-tag-stream'

import type { CustomToolCall, ExecuteToolCallParams } from './tool-executor'
import type { ThinkStreamSegment } from '../util/think-tag-stream'
import type { AgentTemplate } from '../templates/types'
import type { FileProcessingState } from './handlers/tool/write-file'
import type { ToolName } from '@codebuff/common/tools/constants'
import type { CodebuffToolCall } from '@codebuff/common/tools/list'
import type { Logger } from '@codebuff/common/types/contracts/logger'
import type { StreamRecoverySource } from '@codebuff/common/types/contracts/llm'
import type { ParamsExcluding } from '@codebuff/common/types/function-params'
import type {
  Message,
  ToolMessage,
} from '@codebuff/common/types/messages/codebuff-message'
import type { ProviderMetadata } from '@codebuff/common/types/messages/provider-metadata'
import type {
  PrintModeEvent,
  PrintModeText,
} from '@codebuff/common/types/print-mode'
import type { Subgoal } from '@codebuff/common/types/session-state'
import type { ProjectFileContext } from '@codebuff/common/util/file'

/** History tags for the notes appended when a step's stream ends without a
 *  usable response and the loop auto-retries (see
 *  sdk/src/impl/stream-interruption.ts for detection): the connection was cut
 *  mid-response, completion metadata was missing, or the model ended after
 *  reasoning without an answer. */
export const STREAM_INTERRUPTED_TAG = 'STREAM_INTERRUPTED'
export const OUTPUT_LIMIT_TAG = 'OUTPUT_LIMIT'
/** The provider reported a retryable failure (5xx, 429) mid-stream. */
export const PROVIDER_ERROR_TAG = 'PROVIDER_ERROR'

/** How many back-to-back recovery retries (nothing but the model's partial
 *  output between them, every recovery kind combined) run before
 *  the turn fails loudly. One covers the deploy/network blip or one-off
 *  thinking overrun this retry exists for; a run of them means every attempt
 *  is failing the same way. */
export const MAX_CONSECUTIVE_STREAM_RECOVERIES = 3

export const REPEATED_STREAM_INTERRUPTIONS_MESSAGE =
  'Freebuff could not confirm that the provider finished its response after several retries. This can be a connection problem or an incompatible provider response. Check the provider settings or try a different model.'

export const REPEATED_OUTPUT_LIMIT_MESSAGE =
  'The model kept ending after reasoning without producing a response. Try a simpler request or a different model.'

export const REPEATED_PROVIDER_ERRORS_MESSAGE =
  'The model provider kept returning errors mid-response after several retries. Try again in a moment, or switch to a different model.'

/**
 * Follow-up suggestion tools render a clickable card per call and do nothing
 * else, so a model that degenerates into repeating one inside a single
 * response has no natural brake: every call streams, executes and renders
 * before the model ever sees a result. Seen 2026-09-22 on Freebuff Desktop
 * (MiMo v2.5): a single response streamed suggest_prompts calls for 3.5
 * minutes (the turn logged 90 tool calls) until the user pressed Stop. The
 * guidance asks for two to four, one per call, so this cap leaves generous
 * headroom for legitimate use.
 */
export const FOLLOWUP_SUGGESTION_TOOL_NAMES: ReadonlySet<string> = new Set([
  'suggest_prompts',
  'suggest_followups',
])
export const MAX_FOLLOWUP_SUGGESTION_CALLS_PER_RESPONSE = 8
export const FOLLOWUP_SUGGESTION_LIMIT_TAG = 'FOLLOWUP_SUGGESTION_LIMIT'
export const FOLLOWUP_SUGGESTION_LIMIT_MESSAGE = `Your previous response was cut off because it called a follow-up suggestion tool more than ${MAX_FOLLOWUP_SUGGESTION_CALLS_PER_RESPONSE} times. The first ${MAX_FOLLOWUP_SUGGESTION_CALLS_PER_RESPONSE} suggestions were shown to the user. Do not suggest more follow-ups this turn.`

/**
 * Any tool, once a single response has made this many calls. Seen 10-22 on
 * Freebuff Desktop and Cloud (mostly MiMo v2.5): a response streamed one tool
 * call per assistant message, 0-1 ms apart, for 6 to 58 minutes (3,539,
 * 6,723, 7,623 and 12,146 calls, mostly run_terminal_command with a few
 * hundred distinct inputs). Compaction always keeps the newest tool exchange
 * whole, so the chat could never shrink back under the model's window and
 * every later turn failed with the 400k compaction-budget error. A real
 * response fans out to a few dozen calls at most.
 */
export const MAX_TOOL_CALLS_PER_RESPONSE = 100
/** Read-only tools adjacent calls of which run at once; the rest run in order. */
export const CONCURRENT_READ_TOOLS: ReadonlySet<string> = new Set([
  'read_files',
  'code_search',
  'glob',
  'list_directory',
])
export const MAX_CONCURRENT_READS = 8
export const TOOL_CALL_LIMIT_TAG = 'TOOL_CALL_LIMIT'
export const TOOL_CALL_LIMIT_MESSAGE = `Your previous response was cut off because it made more than ${MAX_TOOL_CALLS_PER_RESPONSE} tool calls. The first ${MAX_TOOL_CALLS_PER_RESPONSE} ran and their results are above. Do not repeat a call whose result you already have; if more work is needed, make fewer calls per response.`

const RECOVERY_BY_SOURCE: Record<
  StreamRecoverySource,
  { tag: string; giveUpMessage: string }
> = {
  'stream-interrupted': {
    tag: STREAM_INTERRUPTED_TAG,
    giveUpMessage: REPEATED_STREAM_INTERRUPTIONS_MESSAGE,
  },
  'output-limit': {
    tag: OUTPUT_LIMIT_TAG,
    giveUpMessage: REPEATED_OUTPUT_LIMIT_MESSAGE,
  },
  'provider-error': {
    tag: PROVIDER_ERROR_TAG,
    giveUpMessage: REPEATED_PROVIDER_ERRORS_MESSAGE,
  },
}

// Map (not a plain object) so an arbitrary message tag like 'constructor'
// can't match via the prototype chain.
const SOURCE_BY_RECOVERY_TAG: ReadonlyMap<string, StreamRecoverySource> =
  new Map(
    Object.entries(RECOVERY_BY_SOURCE).map(([source, recovery]) => [
      recovery.tag,
      source as StreamRecoverySource,
    ]),
  )

export interface TrailingStreamRecoveryStreak {
  /** How many recovery notes (either kind) are stacked at the tail. */
  count: number
  /** The kind of the most recent one, or undefined if count is 0. A streak
   *  can mix both kinds; this is the one immediately preceding wherever the
   *  caller is looking from — e.g. the step that's about to give up, or the
   *  step that just succeeded. */
  lastSource: StreamRecoverySource | undefined
}

/**
 * Walk the tail of the conversation and measure the current recovery streak.
 * Assistant/system content between notes is the retries' partial output, and
 * STEP_PROMPT messages are per-step scaffolding (run-agent-step appends one
 * to the history before every step) — neither breaks the streak. A completed
 * tool exchange or any other user message (a real prompt, a tool-error note)
 * means a step fully succeeded or failed differently in between, so the
 * streak resets there.
 */
export function trailingStreamRecoveryStreak(
  messages: Message[],
): TrailingStreamRecoveryStreak {
  let count = 0
  let lastSource: StreamRecoverySource | undefined
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i]!
    if (message.role === 'tool') break
    if (message.role !== 'user') continue
    if (message.tags?.includes('STEP_PROMPT')) continue
    const tag = message.tags?.find((t) => SOURCE_BY_RECOVERY_TAG.has(t))
    if (!tag) break
    if (count === 0) lastSource = SOURCE_BY_RECOVERY_TAG.get(tag)
    count++
  }
  return { count, lastSource }
}

export async function processStream(
  params: {
    agentContext: Record<string, Subgoal>
    agentTemplate: AgentTemplate
    ancestorRunIds: string[]
    fileContext: ProjectFileContext
    fingerprintId: string
    fullResponse: string
    logger: Logger
    messages: Message[]
    repoId: string | undefined
    runId: string
    signal: AbortSignal
    userId: string | undefined

    onCostCalculated: (credits: number) => Promise<void>
    onResponseChunk: (chunk: string | PrintModeEvent) => void
    /** Cancels this step's model request (not the run). Called when the
     *  response is cut short by the follow-up suggestion or tool-call cap. */
    stopStream?: () => void
    /** The finish reason the model's stream reported, once it has ended
     *  (undefined when it never reported one). Tells the think-tag split
     *  whether a still-open `<think>` was cut off or was the answer. */
    streamFinishReason?: () => string | undefined
  } & Omit<
    ExecuteToolCallParams<any>,
    | 'currentAssistantMessages'
    | 'fileProcessingState'
    | 'fromHandleSteps'
    | 'fullResponse'
    | 'input'
    | 'previousToolCallFinished'
    | 'state'
    | 'toolCallId'
    | 'toolCalls'
    | 'toolCallsToAddToMessageHistory'
    | 'toolName'
    | 'toolResults'
    | 'toolResultsToAddToMessageHistory'
  > &
    ParamsExcluding<
      typeof processStreamWithTools,
      | 'processors'
      | 'defaultProcessor'
      | 'executeXmlToolCall'
    >,
) {
  const {
    agentState,
    agentTemplate,
    ancestorRunIds,
    fileContext,
    fullResponse,
    logger,
    onCostCalculated,
    onResponseChunk,
    runId,
    signal,
    stopStream,
    streamFinishReason,
    userId,
  } = params
  const fullResponseChunks: string[] = [fullResponse]

  // === LEAKED-REASONING SPLIT ===
  // Reasoning that a lane failed to put in its native field arrives here as
  // ordinary text, tags and all. Reclassify it before it reaches a surface, so
  // the thinking box is the only place a chain of thought is ever rendered.
  // See util/think-tag-stream.ts for the three shapes and why the implicit-open
  // rule is armed from the history rather than from a model id.
  const thinkTagStream = new ThinkTagStream({
    implicitOpen: historyLeaksThinkTags(agentState.messageHistory),
  })
  // The parser's `text` events, each a copy of text chunks the split may still
  // be holding. Every consumer keeps the event when no chunk came before it, so
  // one sent ahead of its held chunks shows the text twice (2026-12-07: a step
  // with no reasoning on an armed thread held its whole reply until the step's
  // end, after the event). They wait here until the split has let go.
  const pendingTextEvents: PrintModeText[] = []
  const forwardTextEvents = async () => {
    while (pendingTextEvents.length > 0 && !thinkTagStream.holding) {
      await onResponseChunk(pendingTextEvents.shift()!)
    }
  }
  const emitThinkSegments = async (segments: ThinkStreamSegment[]) => {
    for (const segment of segments) {
      if (segment.type === 'text') {
        await onResponseChunk(segment.text)
      } else {
        await onResponseChunk({
          type: 'reasoning_delta',
          text: segment.text,
          ancestorRunIds,
          runId,
          agentId: agentState.agentId,
        })
      }
    }
    await forwardTextEvents()
  }

  // === MUTABLE STATE ===
  const toolResults: ToolMessage[] = []
  const toolResultsToAddToMessageHistory: ToolMessage[] = []
  const toolCalls: (CodebuffToolCall | CustomToolCall)[] = []
  const toolCallsToAddToMessageHistory: (CodebuffToolCall | CustomToolCall)[] = []
  // The provider metadata each native tool call arrived with (e.g. Gemini's
  // thought signature), stored on its history part so the next request can
  // replay it. Kept off the tool call itself, which also reaches clients.
  const toolCallProviderOptions = new Map<string, ProviderMetadata>()
  const assistantMessages: Message[] = []
  // Inline agents replace the parent's history with their result. Track which
  // current-step messages they inherited so finalization does not append them
  // a second time. Object identity is local to this stream and never serialized.
  const claimedByInlineAgent = new Set<Message>()
  let hadToolCallError = false
  let sawStreamRecovery = false
  let sawToolCall = false
  let followupSuggestionCalls = 0
  let followupSuggestionLimitHit = false
  let toolCallsInResponse = 0
  let toolCallLimitHit = false
  // Either cap ends the response: no more calls run, and the loop stops reading.
  const responseCutOff = () => followupSuggestionLimitHit || toolCallLimitHit
  const errorMessages: Message[] = []
  let resolveStreamDonePromise!: () => void
  const streamDonePromise = new Promise<void>((resolve) => {
    resolveStreamDonePromise = resolve
  })
  let previousToolCallFinished = streamDonePromise
  // Tool calls whose arguments are still streaming: painted by clients, never run.
  const toolInputs = createToolInputStream({
    emit: onResponseChunk,
    logger,
    model: agentTemplate.model,
    agentTemplateId: agentTemplate.id,
    agentId: agentState.agentId,
    parentAgentId: agentState.parentId,
  })
  // What the current run of concurrent reads waits for, and how many it holds.
  let readGate: Promise<void> | null = null
  let readsBehindGate = 0

  const fileProcessingState: FileProcessingState = {
    promisesByPath: {},
    allPromises: [],
    fileChangeErrors: [],
    fileChanges: [],
    firstFileProcessed: false,
  }

  // === RESPONSE HANDLER ===
  // Creates a response handler that captures tool events into assistantMessages.
  // When isXmlMode=true, also captures tool_result events for interleaved ordering.
  function createResponseHandler() {
    return (chunk: string | PrintModeEvent) => {
      if (typeof chunk !== 'string') {
        if (chunk.type === 'error') {
          hadToolCallError = true
          errorMessages.push(
            userMessage({
              content: withSystemTags(
                `Error during tool call: ${chunk.message}. Please check the tool name and arguments and try again.`,
              ),
              tags: ['TOOL_CALL_ERROR'],
            }),
          )
        }
      }
      return onResponseChunk(chunk)
    }
  }

  // === TOOL EXECUTION ===
  // Unified callback factory for both native and custom tools.
  function createToolExecutionCallback(toolName: string, isXmlMode: boolean) {
    const responseHandler = createResponseHandler()
    return {
      onTagStart: () => { },
      onTagEnd: async (
        _: string,
        input: Record<string, string>,
        providerOptions?: ProviderMetadata,
      ) => {
        sawToolCall = true
        if (signal.aborted || responseCutOff()) {
          return
        }
        toolCallsInResponse++
        if (toolCallsInResponse > MAX_TOOL_CALLS_PER_RESPONSE) {
          toolCallLimitHit = true
          logger.warn(
            {
              metric: 'tool_call_limit_hit',
              toolName,
              limit: MAX_TOOL_CALLS_PER_RESPONSE,
              model: agentTemplate.model,
              agentId: agentTemplate.id,
              userId,
              runId,
            },
            'Response made more tool calls than the per-response cap; cutting it off',
          )
          return
        }
        if (FOLLOWUP_SUGGESTION_TOOL_NAMES.has(toolName)) {
          followupSuggestionCalls++
          if (
            followupSuggestionCalls > MAX_FOLLOWUP_SUGGESTION_CALLS_PER_RESPONSE
          ) {
            // Neither executed nor surfaced, so no card renders for it; the
            // consumption loop sees the flag and stops reading the response.
            followupSuggestionLimitHit = true
            logger.warn(
              {
                metric: 'followup_suggestion_limit_hit',
                toolName,
                limit: MAX_FOLLOWUP_SUGGESTION_CALLS_PER_RESPONSE,
                model: agentTemplate.model,
                agentId: agentTemplate.id,
                userId,
                runId,
              },
              'Response repeated a follow-up suggestion tool past the cap; cutting it off',
            )
            return
          }
        }
        const toolCallId = generateCompactId()
        if (providerOptions) {
          toolCallProviderOptions.set(toolCallId, providerOptions)
        }
        const isNativeTool = toolNames.includes(toolName as ToolName)

        // Check if this is an agent tool call that should be transformed to spawn_agents
        const transformed = !isNativeTool
          ? tryTransformAgentToolCall({
            toolName,
            input,
            spawnableAgents: agentTemplate.spawnableAgents,
          })
          : null
        const isSpawnCall =
          Boolean(transformed) ||
          toolName === 'spawn_agents' ||
          toolName === 'spawn_agent_inline'
        const currentAssistantMessages = isSpawnCall
          ? assistantMessages.filter(
              (message) => !claimedByInlineAgent.has(message),
            )
          : []
        const parsedInlineCall =
          toolName === 'spawn_agent_inline'
            ? parseRawToolCall({
                rawToolCall: { toolName, toolCallId, input },
              })
            : null
        // A refused inline spawn runs nothing, so it replaces no history and
        // must not claim this response's messages either.
        const inlineWillConsumeHistory = Boolean(
          parsedInlineCall &&
          !('error' in parsedInlineCall) &&
          agentTemplate.toolNames.includes('spawn_agent_inline') &&
          !rootOnlySpawnRefusal({
            rootOnlySpawning: params.rootOnlySpawning,
            agentState: params.agentState,
            toolName,
            inlineAgentType: (parsedInlineCall.input as Record<string, unknown>)
              .agent_type,
          }),
        )
        if (inlineWillConsumeHistory) {
          currentAssistantMessages.forEach((message) =>
            claimedByInlineAgent.add(message),
          )
        }

        // Read previousToolCallFinished at execution time to ensure proper sequential chaining.
        // For XML mode, if this is the first tool call (still pointing to streamDonePromise),
        // start with a resolved promise so we don't wait for the stream to complete.
        const previousPromise =
          isXmlMode && previousToolCallFinished === streamDonePromise
            ? Promise.resolve()
            : previousToolCallFinished

        // A batched response reads many files; adjacent reads run side by side.
        // Anything else waits for them, and their results keep call order.
        const concurrentRead =
          !isXmlMode && isNativeTool && CONCURRENT_READ_TOOLS.has(toolName)
        if (!concurrentRead || readsBehindGate >= MAX_CONCURRENT_READS) {
          readGate = null
          readsBehindGate = 0
        }
        if (concurrentRead) {
          readGate ??= previousPromise
          readsBehindGate++
        }

        // Determine which executor to use and with what parameters
        let toolPromise: Promise<void>
        if (isNativeTool || transformed) {
          // Use executeToolCall for native tools or transformed agent calls
          toolPromise = executeToolCall({
            ...params,
            toolName: transformed
              ? transformed.toolName
              : (toolName as ToolName),
            input: transformed ? transformed.input : input,
            fromHandleSteps: false,

            fileProcessingState,
            currentAssistantMessages: isSpawnCall
              ? structuredClone(currentAssistantMessages)
              : undefined,
            fullResponse: fullResponseChunks.join(''),
            previousToolCallFinished: previousPromise,
            readyToRun: readGate ?? undefined,
            toolCallId,
            toolCalls,
            toolCallsToAddToMessageHistory,
            toolResults,
            toolResultsToAddToMessageHistory,
            excludeToolFromMessageHistory: false,
            onCostCalculated,
            onResponseChunk: responseHandler,
          })
        } else {
          // Use executeCustomToolCall for custom/MCP tools
          toolPromise = executeCustomToolCall({
            ...params,
            toolName,
            input,

            fileProcessingState,
            fullResponse: fullResponseChunks.join(''),
            previousToolCallFinished: previousPromise,
            toolCallId,
            toolCalls,
            toolCallsToAddToMessageHistory,
            toolResults,
            toolResultsToAddToMessageHistory,
            excludeToolFromMessageHistory: false,
            onResponseChunk: responseHandler,
          })
        }

        if (inlineWillConsumeHistory) {
          toolPromise = toolPromise.catch((error) => {
            currentAssistantMessages.forEach((message) =>
              claimedByInlineAgent.delete(message),
            )
            throw error
          })
        }

        previousToolCallFinished = toolPromise

        // For XML mode, await execution so results appear inline before stream continues
        if (isXmlMode) {
          await toolPromise
        }
      },
    }
  }

  // === STREAM PROCESSING ===
  const streamWithTags = processStreamWithTools({
    ...params,
    processors: Object.fromEntries([
      ...toolNames.map((name) => [
        name,
        createToolExecutionCallback(name, false),
      ]),
      ...Object.keys(fileContext.customToolDefinitions ?? {}).map((name) => [
        name,
        createToolExecutionCallback(name, false),
      ]),
    ]),
    defaultProcessor: (name: string) =>
      createToolExecutionCallback(name, false),
    onResponseChunk: (chunk) => {
      if (chunk.type === 'text') {
        if (chunk.text) {
          // Raw, like fullResponse: the history is where the leak evidence and
          // the thinking-only turn-end signal live.
          assistantMessages.push(assistantMessage(chunk.text))
        }
        // This event is the CONSOLIDATED fallback for consumers that did not
        // take the streamed deltas — the desktop harness renders it only when
        // nothing streamed, which is exactly the thinking-only step where every
        // delta above went to the thinking box instead. Forwarding it raw would
        // put the scaffolding back on screen through the side door.
        const visible = stripThinkScaffolding(chunk.text)
        pendingTextEvents.push(
          visible === chunk.text ? chunk : { ...chunk, text: visible },
        )
        return forwardTextEvents()
      } else if (chunk.type === 'error') {
        // do nothing
      } else {
        chunk satisfies never
        throw new Error(
          `Internal error: unhandled chunk type: ${(chunk as { type: unknown }).type}`,
        )
      }
      return onResponseChunk(chunk)
    },
    // Ends the call's streamed preview before it runs, so the preview is gone
    // before its tool_call card arrives.
    onToolCallChunk: (chunk) => toolInputs.finished(chunk),
    // Execute XML-parsed tool calls immediately during streaming
    executeXmlToolCall: async ({ toolName, input }) => {
      if (signal.aborted) {
        return
      }
      const callback = createToolExecutionCallback(toolName, true)
      await callback.onTagEnd(toolName, input as Record<string, string>)
    },
  })

  // === STREAM CONSUMPTION LOOP ===
  let messageId: string | null = null

  // Wrap in try/finally so that the finalization (message history update) always
  // runs even when the stream throws an AbortError mid-iteration.
  try {
    while (true) {
      if (signal.aborted) {
        break
      }
      const { value: chunk, done } = await streamWithTags.next()
      if (responseCutOff() && !done) {
        // Stop reading the runaway response and cancel the request behind it;
        // the rest of this step (tool completion, history) proceeds normally.
        stopStream?.()
        break
      }
      if (done) {
        // Handle PromptResult: extract value if success, null if aborted
        if (chunk && typeof chunk === 'object' && 'aborted' in chunk) {
          messageId = chunk.aborted ? null : chunk.value
        } else {
          messageId = chunk
        }
        break
      }

      // The turn's first token, whatever kind (turn-kpis.ts).
      if (chunk.type !== 'error') noteTurnFirstToken(agentState)

      if (chunk.type === 'reasoning') {
        if (
          INCLUDE_REASONING_IN_MESSAGE_HISTORY &&
          (chunk.text || chunk.providerOptions)
        ) {
          const last = assistantMessages[assistantMessages.length - 1]
          const lastPart =
            last?.role === 'assistant' && Array.isArray(last.content)
              ? last.content[last.content.length - 1]
              : undefined
          if (
            lastPart &&
            lastPart.type === 'reasoning' &&
            !claimedByInlineAgent.has(last)
          ) {
            lastPart.text += chunk.text
            if (chunk.providerOptions) {
              lastPart.providerOptions = chunk.providerOptions
            }
          } else {
            assistantMessages.push(
              assistantMessage({
                type: 'reasoning',
                text: chunk.text,
                ...(chunk.providerOptions
                  ? { providerOptions: chunk.providerOptions }
                  : {}),
              }),
            )
          }
        }
        if (chunk.text) {
          // A lane that populates the native reasoning field is by definition
          // not putting the thought in `content`, so this step is not leaking
          // and anything held on speculation is the answer.
          await emitThinkSegments(thinkTagStream.disarmImplicitOpen())
          await onResponseChunk({
            type: 'reasoning_delta',
            text: chunk.text,
            ancestorRunIds,
            runId,
            agentId: agentState.agentId,
          })
        }
      } else if (chunk.type === 'text') {
        // Deliberately the RAW text into fullResponse and the message history:
        // isThinkOnlyResponse reads it to keep a thinking-only step from ending
        // the turn, and historyLeaksThinkTags reads it to arm the next step.
        // Stripping it here would erase both signals.
        await emitThinkSegments(thinkTagStream.push(chunk.text))
        fullResponseChunks.push(chunk.text)
        if (chunk.text) toolInputs.text()
      } else if (chunk.type === 'tool-input') {
        await toolInputs.delta(chunk)
      } else if (chunk.type === 'error') {
        await onResponseChunk(chunk)
        if (chunk.source) {
          const recovery = RECOVERY_BY_SOURCE[chunk.source]
          sawStreamRecovery = true
          const { count: priorRecoveries } = trailingStreamRecoveryStreak(
            agentState.messageHistory,
          )
          // Every attempt is failing the same way (not the one-off
          // deploy/network blip or thinking overrun this retry exists for).
          // Fail the turn with a clear message instead of burning up to
          // maxAgentSteps (200) requests.
          if (priorRecoveries >= MAX_CONSECUTIVE_STREAM_RECOVERIES) {
            logger.error(
              {
                metric: 'stream_recovery_gave_up',
                source: chunk.source,
                model: agentTemplate.model,
                agentId: agentTemplate.id,
                userId,
                runId,
                consecutive: priorRecoveries + 1,
              },
              'Giving up after repeated stream recoveries',
            )
            // The last failure's own words, when there are any: "the provider
            // kept failing" alone hides the 502/429 support needs to see.
            throw new Error(
              chunk.detail
                ? `${recovery.giveUpMessage}\n\nLast error: ${chunk.detail}`
                : recovery.giveUpMessage,
            )
          }
          // Setting hadToolCallError makes run-agent-step force another step
          // instead of ending the turn — that next step IS the retry: the
          // model sees its partial output plus this note and continues. (No
          // per-retry telemetry: detection in promptAiSdkStream already logs
          // one stream_recovery_detected per occurrence.)
          hadToolCallError = true
          errorMessages.push(
            userMessage({
              content: withSystemTags(chunk.message),
              tags: [recovery.tag],
            }),
          )
        } else {
          hadToolCallError = true
          errorMessages.push(
            userMessage({
              content: withSystemTags(
                `Error during tool call: ${chunk.message}. Please check the tool name and arguments and try again.`,
              ),
              tags: ['TOOL_CALL_ERROR'],
            }),
          )
        }
      } else if (chunk.type === 'tool-call') {
      } else {
        chunk satisfies never
        // A chunk type this runtime predates carries nothing it needs.
        logger.warn(
          { chunkType: (chunk as { type: unknown }).type },
          'Skipping unknown stream chunk type',
        )
      }
    }
    await toolInputs.endAll()

    if (followupSuggestionLimitHit) {
      // Not a tool error: it must not force another step, since a response of
      // nothing but suggestions should still end the turn.
      errorMessages.push(
        userMessage({
          content: withSystemTags(FOLLOWUP_SUGGESTION_LIMIT_MESSAGE),
          tags: [FOLLOWUP_SUGGESTION_LIMIT_TAG],
        }),
      )
    }
    if (toolCallLimitHit) {
      // The calls that ran return results, so the turn continues on its own;
      // this tells the model why its response stopped.
      errorMessages.push(
        userMessage({
          content: withSystemTags(TOOL_CALL_LIMIT_MESSAGE),
          tags: [TOOL_CALL_LIMIT_TAG],
        }),
      )
    }

    // The step's content is complete: release anything the split still holds,
    // before the tool-completion await below, so a released head keeps its
    // place ahead of this step's tool events. `flush` is idempotent, so the
    // safety-net call in `finally` is a no-op on this path.
    //
    // A `<think>` still open here was the reply if the model ended the step
    // itself with nothing else to show, and a truncated thought if the step
    // was cut off. A `length` finish after visible content raises no
    // recovery, so it is checked here. A step that called a tool is not
    // replying yet, so its open block stays a thought.
    const finishReason = streamFinishReason?.()
    await emitThinkSegments(
      thinkTagStream.flush({
        stepCompleted:
          !signal.aborted &&
          !sawStreamRecovery &&
          !sawToolCall &&
          !responseCutOff() &&
          finishReason !== undefined &&
          finishReason !== 'length',
      }),
    )

    // Retry-outcome signal: this step streamed to completion (no new
    // recovery, no user abort) while the history tail still carries a
    // recovery streak — meaning the forced-step retry rescued the turn.
    // Checked before finalization appends this step's messages, so the count
    // is the streak being recovered from.
    if (!sawStreamRecovery && !signal.aborted) {
      const { count: recoveredFrom, lastSource } = trailingStreamRecoveryStreak(
        agentState.messageHistory,
      )
      if (recoveredFrom > 0) {
        logger.info(
          {
            // See common/src/util/axiom-only-log.ts: without axiomEvent,
            // info-level fields below ship to Axiom as a shape summary, not
            // real values.
            axiomEvent: STREAM_RECOVERY_EVENT,
            metric: 'stream_recovery_rescued',
            // The kind resolved by this step specifically; a streak can mix
            // both kinds, so this is the last note before the success, not
            // necessarily every note in the streak.
            source: lastSource,
            model: agentTemplate.model,
            agentId: agentTemplate.id,
            userId,
            runId,
            consecutive: recoveredFrom,
          },
          'Stream-interruption retry succeeded; turn continued normally',
        )
      }
    }

    if (!signal.aborted) {
      resolveStreamDonePromise()
      await previousToolCallFinished
    }
  } finally {
    // === FINALIZATION ===
    // A stream that threw or was aborted leaves no call to finish.
    await toolInputs.endAll().catch(() => {})
    // Release anything the think-tag split is still holding — a partial tag
    // that never completed, or a head held for an orphan `</think>` that never
    // came. Runs on the abort paths too, so speculation can never lose text.
    await emitThinkSegments(thinkTagStream.flush())

    // Trigger cleanup of the processStreamWithTools generator so it flushes any
    // remaining buffered text to assistantMessages before we build the history.
    // On path B (AbortError thrown mid-stream) the generator is already completed
    // so .return() is a no-op. On path A (cooperative signal.aborted break) the
    // generator is still suspended and .return() triggers its finally → flush().
    try {
      await streamWithTags.return({ aborted: true })
    } catch {
      // Generator cleanup failed; assistantMessages may be incomplete but
      // we must not swallow the original error.
    }

    // This runs even when the stream throws (e.g., AbortError mid-iteration).
    // Build message history from the current agentState.messageHistory so that
    // inline agent modifications (e.g. set_messages) are preserved, while
    // tool_calls and tool_results are still appended in deterministic order.
    //
    // When the signal was aborted, tool calls are added synchronously but tool
    // results arrive asynchronously via .then(). Because we skip awaiting
    // previousToolCallFinished on abort, some tool calls may not have matching
    // tool results yet. Including orphaned tool calls in the message history
    // causes provider errors ("unexpected tool_use_id found in tool_result
    // blocks"). Filter them out so every tool_call has a corresponding
    // tool_result.
    const completedToolCallIds = new Set(
      toolResultsToAddToMessageHistory.map((r) => r.toolCallId),
    )
    const filteredToolCalls =
      toolCallsToAddToMessageHistory.filter((tc) =>
        completedToolCallIds.has(tc.toolCallId),
      )

    agentState.messageHistory = buildArray<Message>([
      ...agentState.messageHistory,
      ...assistantMessages.filter(
        (message) => !claimedByInlineAgent.has(message),
      ),
      ...filteredToolCalls.map((toolCall) => {
        const providerOptions = toolCallProviderOptions.get(toolCall.toolCallId)
        return assistantMessage({
          ...toolCall,
          type: 'tool-call',
          ...(providerOptions ? { providerOptions } : {}),
        })
      }),
      ...toolResultsToAddToMessageHistory,
      ...errorMessages,
    ])
  }

  if (signal.aborted) {
    throw new AbortError()
  }

  return {
    fullResponse: fullResponseChunks.join(''),
    fullResponseChunks,
    hadToolCallError,
    messageId,
    toolCalls,
    toolResults,
  }
}
