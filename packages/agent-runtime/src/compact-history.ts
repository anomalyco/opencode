/**
 * Deterministic context compaction.
 *
 * This is the same algorithm the `context-pruner` agent runs, lifted out of
 * that agent's `handleSteps` body so the runtime can call it directly. It costs
 * no model call: the history is rewritten mechanically into a condensed
 * `<conversation_summary>` message.
 *
 * That matters twice over. An LLM summarization pass is a full extra request
 * over the whole (already oversized) history, and its output is a lossy prose
 * retelling. The mechanical pass keeps the concrete details — files read or
 * edited, commands run, and the user's messages — up to its budgets, which is
 * what a coding agent actually needs to resume. The runtime's pass keeps the
 * user's earlier requests and the newest to-do list out of their own budget
 * (USER_MEMORY_TOKENS) before older tool history competes for the rest.
 *
 * The runtime's own pass (`compactRequestHistory`, not the shared summary)
 * adds a working set on top: the newest unedited file reads, re-provided after
 * the live request, and an outline stub for every other file read. See
 * compaction-working-set.ts.
 *
 * `agents/context-pruner.ts` cannot import this module: its `handleSteps` is
 * serialized with `toString()` and re-evaluated standalone, and `agents/` is
 * bundled at build time into the CLI binary, the desktop app and the freebuff
 * web server separately — so a shared import (or a runtime-injected helper)
 * would break on any artifact that has not been rebuilt. The pruner therefore
 * keeps its own inlined copy. Treat this file as the source of truth and port
 * changes across: `__tests__/context-pruner-parity.test.ts` runs both over the
 * same histories and fails when they drift.
 */

import { CONTEXT_COMPACTION_COMPLETED_EVENT } from '@codebuff/common/util/axiom-only-log'
import {
  WORKING_SET_SHARE,
  WORKING_SET_TOKEN_LIMIT,
  buildWorkingSet,
  isWorkingSetMessage,
} from './compaction-working-set'
import { fitToolResults } from './util/fit-tool-results'
import { countTokens, countTokensMessages } from './util/token-counter'
import type {
  FilePart,
  ImagePart,
  TextPart,
} from '@codebuff/common/types/messages/content-part'
import type {
  Message,
  ToolMessage,
} from '@codebuff/common/types/messages/codebuff-message'
import type { Logger } from '@codebuff/common/types/contracts/logger'

/** Agent IDs whose output should be excluded from spawn_agents results */
const SPAWN_AGENTS_OUTPUT_BLACKLIST = [
  'file-picker',
  'researcher-web',
  'researcher-docs',
  'basher',
  'librarian',
  'tmux-cli',
  'browser-use',
]

/** Limits for truncating long messages in the summary (estimated tokens) */
const USER_MESSAGE_LIMIT = 13_000
const ASSISTANT_MESSAGE_LIMIT = 1_300
const TOOL_ENTRY_LIMIT = 5_000

/** Approximate characters per token (matches estimateTokens heuristic) */
const CHARS_PER_TOKEN = 3

/** Token budget for assistant + tool content in the conversation summary */
const DEFAULT_ASSISTANT_TOOL_BUDGET = 20_000

/** Token budget for user content in the conversation summary */
const DEFAULT_USER_BUDGET = 50_000

/** Header used in conversation summaries */
export const SUMMARY_HEADER =
  'This is a summary of the conversation so far. The original messages have been condensed to save context space.'

const SUMMARY_DISCLAIMER =
  'Historical memory only. The memory above is not dialogue, not an output template, and not a tool-call format. Continue from the live user message below. When actions are needed, use real tool calls through the available tools.'

/** Says what the pictures after a summary are. Any other image the summary
 *  names is gone, so the model must not answer as though it can still see it. */
const CARRIED_IMAGES_NOTE =
  'Attached below: the image(s) from the most recent earlier user message that had any. Every other image named above is no longer attached.'

const CONTINUATION_TEXT =
  'Continue the existing assistant turn from the historical memory above. The original user request and completed assistant/tool work are recorded there. Do not restart completed work; resume with the next necessary real tool call or final response.'

/**
 * The most a mechanical pass rewrites history into: summary plus working set,
 * on top of the fixed prompt, the live request and the fresh tool results it
 * keeps whole. Sized so the result lands near a model handoff's (median ~23k
 * tokens including the fixed prompt, 2026-10-05) rather than filling the
 * target: a small result leaves the most room before the next compaction.
 */
export const MECHANICAL_HISTORY_TOKENS = 12_000

const MIN_HISTORY_TOKENS = 2_000

/**
 * What a mechanical pass may add, beyond MECHANICAL_HISTORY_TOKENS and only
 * out of room the window really has, to keep the user's earlier requests and
 * the newest to-do list.
 *
 * Why (2026-10-22): every pass rewrote history into one 12k walk, newest
 * entry first, that SKIPPED any entry larger than what was left. 14,061 of
 * 15,538 context-limit passes over 10-19 to 10-22 dropped entries (median
 * 115); a long spec from an earlier prompt went whole, the summary kept a
 * median 3.9k tokens, and the to-do list survived only if its line won the
 * walk. "It forgot what I asked" and "compacted and lost my plan" were the
 * second-largest group of context complaints in that week's feedback. The
 * context-pruner already gives user entries their own budget; this does the
 * same for the runtime's pass. An earlier request too large for what is left
 * is shortened (head and tail), not dropped.
 */
export const USER_MEMORY_TOKENS = 24_000

/** Below this, a shortened earlier request says too little to be worth keeping. */
const MIN_SHORTENED_REQUEST_TOKENS = 400

/** Separator between entries inside the rendered historical memory. */
const ENTRY_SEPARATOR = '\n\n---\n\n'
const PART_LENGTHS_TAG = 'SUMMARY_PART_LENGTHS:'

/** Matches the context-pruner's `trigger_reason` values so Axiom can union them. */
export type CompactionTrigger =
  | 'context_limit'
  | 'cache_expiry'
  | 'context_limit_and_cache_expiry'

type SummaryEntry = {
  role: 'user' | 'assistant_tool'
  parts: string[]
}

/**
 * Truncates long text with 80% from the beginning and 20% from the end.
 */
function truncateLongText(text: string, limit: number): string {
  if (text.length <= limit) {
    return text
  }
  const availableChars = limit - 50 // 50 chars for the truncation notice
  const prefixLength = Math.floor(availableChars * 0.8)
  const suffixLength = availableChars - prefixLength
  const prefix = text.slice(0, prefixLength)
  const suffix = text.slice(-suffixLength)
  const truncatedChars = text.length - prefixLength - suffixLength
  return `${prefix}\n\n[...truncated ${truncatedChars} chars...]\n\n${suffix}`
}

/**
 * Extracts text content from a message.
 */
function getTextContent(message: Message): string {
  const content = message.content as unknown
  if (typeof content === 'string') {
    return content
  }
  if (Array.isArray(content)) {
    return content
      .filter(
        (part: Record<string, unknown>) =>
          part.type === 'text' && typeof part.text === 'string',
      )
      .map((part: Record<string, unknown>) => part.text as string)
      .join('\n')
  }
  return ''
}

/**
 * Summarizes a tool call into a human-readable description.
 */
function summarizeToolCall(
  toolName: string,
  input: Record<string, unknown>,
): string {
  switch (toolName) {
    case 'read_files': {
      const paths = (input.paths as unknown[] | undefined)?.map((entry) =>
        typeof entry === 'string'
          ? entry
          : ((entry as { path?: string })?.path ?? ''),
      )
      if (paths && paths.length > 0) {
        return `inspected files: ${paths.join(', ')}`
      }
      return 'inspected files'
    }
    case 'write_file': {
      const path = input.path as string | undefined
      return path ? `wrote file: ${path}` : 'wrote a file'
    }
    case 'str_replace': {
      const path = input.path as string | undefined
      return path ? `edited file: ${path}` : 'edited a file'
    }
    case 'propose_write_file': {
      const path = input.path as string | undefined
      return path ? `proposed writing: ${path}` : 'proposed a file write'
    }
    case 'propose_str_replace': {
      const path = input.path as string | undefined
      return path ? `proposed editing: ${path}` : 'proposed a file edit'
    }
    case 'read_subtree': {
      const paths = input.paths as string[] | undefined
      if (paths && paths.length > 0) {
        return `inspected subtrees: ${paths.join(', ')}`
      }
      return 'inspected a subtree'
    }
    case 'code_search': {
      const pattern = input.pattern as string | undefined
      const flags = input.flags as string | undefined
      if (pattern && flags) {
        return `code search for "${pattern}" (${flags})`
      }
      return pattern ? `code search for "${pattern}"` : 'code search'
    }
    case 'glob': {
      const pattern = input.pattern as string | undefined
      return pattern ? `glob search for ${pattern}` : 'glob search'
    }
    case 'cloud_read_image': {
      const path = input.path as string | undefined
      return path ? `opened image: ${path}` : 'opened an image'
    }
    case 'list_directory': {
      const path = input.path as string | undefined
      return path ? `listed directory: ${path}` : 'listed a directory'
    }
    case 'find_files': {
      const prompt = input.prompt as string | undefined
      return prompt
        ? `file-finding request: "${prompt}"`
        : 'file-finding request'
    }
    case 'run_terminal_command': {
      const command = input.command as string | undefined
      if (command) {
        const shortCmd =
          command.length > 50 ? command.slice(0, 50) + '...' : command
        return `ran command: ${shortCmd}`
      }
      return 'ran a terminal command'
    }
    case 'spawn_agents':
    case 'spawn_agent_inline': {
      const agents = input.agents as
        | Array<{
            agent_type: string
            prompt?: string
            params?: Record<string, unknown>
          }>
        | undefined
      const agentType = input.agent_type as string | undefined
      const prompt = input.prompt as string | undefined
      const agentParams = input.params as Record<string, unknown> | undefined

      if (agents && agents.length > 0) {
        const agentDetails = agents.map((a) => {
          let detail = a.agent_type
          const extras: string[] = []
          if (a.prompt) {
            const truncatedPrompt =
              a.prompt.length > 1000
                ? a.prompt.slice(0, 1000) + '...'
                : a.prompt
            extras.push(`prompt: "${truncatedPrompt}"`)
          }
          if (a.params && Object.keys(a.params).length > 0) {
            const paramsStr = JSON.stringify(a.params)
            const truncatedParams =
              paramsStr.length > 1000
                ? paramsStr.slice(0, 1000) + '...'
                : paramsStr
            extras.push(`params: ${truncatedParams}`)
          }
          if (extras.length > 0) {
            detail += ` (${extras.join(', ')})`
          }
          return detail
        })
        return `delegated agents:\n${agentDetails.map((d) => `- ${d}`).join('\n')}`
      }
      if (agentType) {
        const extras: string[] = []
        if (prompt) {
          const truncatedPrompt =
            prompt.length > 1000 ? prompt.slice(0, 1000) + '...' : prompt
          extras.push(`prompt: "${truncatedPrompt}"`)
        }
        if (agentParams && Object.keys(agentParams).length > 0) {
          const paramsStr = JSON.stringify(agentParams)
          const truncatedParams =
            paramsStr.length > 1000
              ? paramsStr.slice(0, 1000) + '...'
              : paramsStr
          extras.push(`params: ${truncatedParams}`)
        }
        if (extras.length > 0) {
          return `delegated agent ${agentType} (${extras.join(', ')})`
        }
        return `delegated agent ${agentType}`
      }
      return 'delegated agent work'
    }
    case 'write_todos': {
      const todos = input.todos as
        | Array<{ task: string; completed: boolean }>
        | undefined
      if (todos) {
        const completed = todos.filter((t) => t.completed).length
        const incomplete = todos.filter((t) => !t.completed)
        if (incomplete.length === 0) {
          return `Todos: ${completed}/${todos.length} complete (all done!)`
        }
        const remainingTasks = incomplete.map((t) => `- ${t.task}`).join('\n')
        return `Todos: ${completed}/${todos.length} complete. Remaining:\n${remainingTasks}`
      }
      return 'Updated todos'
    }
    case 'ask_questions':
    case 'ask_user': {
      const questions = input.questions as
        | Array<{ question: string }>
        | undefined
      if (questions && questions.length > 0) {
        const questionTexts = questions.map((q) => q.question).join('; ')
        const truncated =
          questionTexts.length > 200
            ? questionTexts.slice(0, 200) + '...'
            : questionTexts
        return `Asked user: ${truncated}`
      }
      return 'Asked user question'
    }
    case 'suggest_followups':
      return 'Suggested followups'
    case 'web_search': {
      const query = input.query as string | undefined
      return query ? `web search for "${query}"` : 'web search'
    }
    case 'read_url': {
      const url = input.url as string | undefined
      return url ? `read URL: ${url}` : 'read a URL'
    }
    case 'gravity_index': {
      const query = input.query as string | undefined
      const action = input.action as string | undefined
      if (query) {
        return `Gravity Index ${action ?? 'search'} for "${query}"`
      }
      return action ? `Gravity Index ${action}` : 'Gravity Index use'
    }
    case 'read_docs': {
      const libraryTitle = input.libraryTitle as string | undefined
      const topic = input.topic as string | undefined
      if (libraryTitle && topic) {
        return `consulted docs: ${libraryTitle} - ${topic}`
      }
      return libraryTitle ? `consulted docs: ${libraryTitle}` : 'consulted docs'
    }
    case 'set_output':
      return 'set structured output'
    case 'set_messages':
      return 'updated message history'
    default:
      return `used tool ${toolName}`
  }
}

const SCAFFOLDING_TAGS = [
  'INSTRUCTIONS_PROMPT',
  'STEP_PROMPT',
  'SUBAGENT_SPAWN',
]

/**
 * Recognizes a memory artifact this module (or the context-pruner) produced.
 *
 * Both markers are required, and that is the point. A summary is dropped from
 * the history and re-parsed into entries, so anything mistaken for one is
 * silently eaten — and the bare `<conversation_summary>` tag is a string a user
 * can easily send, most obviously when asking about this very code. Requiring
 * the header too means only text that reproduces our envelope qualifies.
 *
 * The context-pruner matches on the tag alone. That is a deliberate divergence
 * (see the parity test): it matters much more here, because the cache-expiry
 * trigger compacts on ordinary idle turns rather than only near the context
 * limit, so a user message can meet a compaction pass within minutes.
 */
function isConversationSummary(message: Message): boolean {
  if (message.role !== 'user') return false
  const text = getTextContent(message)
  return (
    text.includes('<conversation_summary>') && text.includes(SUMMARY_HEADER)
  )
}

/**
 * Real conversation, as opposed to per-step scaffolding the runtime re-adds
 * anyway or a summary this pass is about to rebuild. Both are excluded from the
 * historical memory, and neither counts as evidence that the assistant has
 * started working on the live prompt.
 */
function isRealHistory(message: Message): boolean {
  return (
    !message.tags?.some((tag) => SCAFFOLDING_TAGS.includes(tag)) &&
    !isConversationSummary(message)
  )
}

/** A file part counts only when it is a picture: a PDF is not one. */
function isImagePart(part: Record<string, unknown>): boolean {
  return (
    part.type === 'image' ||
    part.type === 'media' ||
    (part.type === 'file' &&
      typeof part.mediaType === 'string' &&
      part.mediaType.startsWith('image/'))
  )
}

/** The images on the most recent user message that had any. */
function lastUserImageParts(messages: Message[]): Array<ImagePart | FilePart> {
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i]
    if (message.role !== 'user' || !Array.isArray(message.content)) continue
    const imageParts = message.content.filter(isImagePart)
    if (imageParts.length > 0) return imageParts as Array<ImagePart | FilePart>
  }
  return []
}

/** The history's note for a user message's images, with any file names. */
function userImageNote(message: Message): string {
  if (!Array.isArray(message.content)) return ''
  const images = (message.content as Array<Record<string, unknown>>).filter(
    isImagePart,
  )
  if (images.length === 0) return ''
  const names = images.flatMap((part) =>
    typeof part.filename === 'string' && part.filename ? [part.filename] : [],
  )
  return names.length > 0
    ? ` [image(s) were attached: ${names.join(', ')}]`
    : ' [image(s) were attached]'
}

/**
 * The history's note for a tool result that held an image. A read_files result
 * names its images; any other tool's call, one entry up, says what it opened.
 * Pixels the model saw must not read as text it can consult, and a read that
 * returned no pixels must not read as a look at the image.
 */
function toolImageNote(toolMessage: ToolMessage): string | undefined {
  if (!Array.isArray(toolMessage.content)) return undefined
  const paths: string[] = []
  let attached = false
  for (const part of toolMessage.content) {
    if (part.type === 'media') attached = true
    if (
      toolMessage.toolName !== 'read_files' ||
      part.type !== 'json' ||
      !Array.isArray(part.value)
    )
      continue
    for (const file of part.value as Array<Record<string, unknown>>) {
      if (
        typeof file?.path === 'string' &&
        typeof file?.content === 'string' &&
        file.content.startsWith('[IMAGE]')
      )
        paths.push(file.path)
    }
  }
  const named = paths.length > 0 ? `: ${paths.join(', ')}` : ''
  if (attached)
    return `Image(s) shown by ${toolMessage.toolName}${named}. These were pictures, not text, and are no longer attached; open them again to look.`
  return paths.length > 0 ? `Image(s) not shown${named}` : undefined
}

/** Pulls the historical memory back out of a summary message. */
function extractSummaryContent(message: Message): string {
  const text = getTextContent(message)
  const match = text.match(
    /<conversation_summary>([\s\S]*)<\/conversation_summary>/,
  )
  if (!match) return ''
  let content = match[1].trim()
  if (content.startsWith(SUMMARY_HEADER)) {
    content = content.slice(SUMMARY_HEADER.length).trim()
  }
  const memoryMatch = content.match(
    /<historical_memory>([\s\S]*)<\/historical_memory>/,
  )
  if (memoryMatch) {
    // Strip only the envelope's newlines, so stored part lengths still match.
    content = memoryMatch[1].replace(/^\n|\n$/g, '')
  }
  return content
}

/** A literal Markdown divider can also straddle the end of a part. Keep the
 * original boundaries in message metadata only when splitting is ambiguous. */
function summaryPartTags(parts: string[]): { tags?: string[] } {
  if (!parts.some((part) => /\n\n---(?:\n\n|\n?$)/.test(part))) return {}
  const lengths = parts.map((part) => part.length).join(',')
  return { tags: [PART_LENGTHS_TAG + lengths] }
}

function splitSummaryParts(summaryText: string, tags?: string[]): string[] {
  const tag = tags?.find((tag) => tag.startsWith(PART_LENGTHS_TAG))
  if (tag) {
    const lengths = tag.slice(PART_LENGTHS_TAG.length).split(',')
    const parts: string[] = []
    let start = 0
    for (const length of lengths) {
      const end = start + Number(length)
      if (!Number.isSafeInteger(end) || end <= start || end > summaryText.length)
        break
      if (end < summaryText.length && !summaryText.startsWith(ENTRY_SEPARATOR, end))
        break
      parts.push(summaryText.slice(start, end))
      start = end + ENTRY_SEPARATOR.length
    }
    if (
      parts.length === lengths.length &&
      start === summaryText.length + ENTRY_SEPARATOR.length
    ) return parts
  }
  // Older persisted summaries have just the rendered text.
  return summaryText.split(ENTRY_SEPARATOR)
}

/**
 * Parses a previous summary text blob back into role-tagged entries, so a
 * second compaction can re-apply the budgets over old and new history alike.
 */
function parseSummaryIntoEntries(
  summaryText: string,
  tags?: string[],
): SummaryEntry[] {
  if (!summaryText.trim()) return []

  const chunks = splitSummaryParts(summaryText, tags).filter((part) =>
    part.trim(),
  )
  return chunks.map((chunk) => {
    const trimmed = chunk.trim()
    const isUser =
      trimmed.startsWith('[USER]') ||
      trimmed.startsWith('User request') ||
      trimmed.startsWith('User message') ||
      trimmed.startsWith('Current unresolved user request')
    return {
      role: isUser ? ('user' as const) : ('assistant_tool' as const),
      parts: [trimmed],
    }
  })
}

/**
 * Condenses each message into a role-tagged entry. Tool calls become one-line
 * descriptions, tool results retain user answers, errors and edit outcomes,
 * and long text is truncated head-and-tail.
 */
function summarizeMessagesIntoEntries(messages: Message[]): SummaryEntry[] {
  const entries: SummaryEntry[] = []

  for (const message of messages) {
    if (message.role === 'user') {
      let text = getTextContent(message).trim()
      const imageNote = userImageNote(message)
      if (!text && !imageNote) continue
      text = truncateLongText(text, USER_MESSAGE_LIMIT * CHARS_PER_TOKEN)
      entries.push({
        role: 'user',
        parts: [text ? `[USER]${imageNote}\n${text}` : `[USER]${imageNote}`],
      })
    } else if (message.role === 'assistant') {
      const textParts: string[] = []
      const toolSummaries: string[] = []

      if (Array.isArray(message.content)) {
        for (const part of message.content) {
          if (part.type === 'text' && typeof part.text === 'string') {
            const textWithoutThinkTags = part.text
              .replace(/<think>[\s\S]*?<\/think>/g, '')
              .trim()
            if (textWithoutThinkTags) {
              textParts.push(textWithoutThinkTags)
            }
          } else if (part.type === 'tool-call') {
            const input = (part.input as Record<string, unknown>) || {}
            toolSummaries.push(summarizeToolCall(part.toolName, input))
          }
        }
      }

      const parts: string[] = []
      if (textParts.length > 0) {
        const combinedText = truncateLongText(
          textParts.join('\n'),
          ASSISTANT_MESSAGE_LIMIT * CHARS_PER_TOKEN,
        )
        parts.push(`Progress note:\n${combinedText}`)
      }
      if (toolSummaries.length > 0) {
        parts.push(toolSummaries.join('\n'))
      }

      if (parts.length > 0) {
        entries.push({ role: 'assistant_tool', parts })
      }
    } else if (message.role === 'tool') {
      const entryParts = summarizeToolResult(message as ToolMessage)
      if (entryParts.length > 0) {
        entries.push({
          role: 'assistant_tool',
          parts: [
            truncateLongText(
              entryParts.join('\n\n'),
              TOOL_ENTRY_LIMIT * CHARS_PER_TOKEN,
            ),
          ],
        })
      }
    }
  }

  return entries
}

/**
 * Tool results are dropped wholesale except for the parts an agent still needs
 * after the fact: errors, non-zero exit codes, user answers, edit outcomes and
 * non-blacklisted subagent output.
 */
function summarizeToolResult(toolMessage: ToolMessage): string[] {
  const entryParts: string[] = []

  const imageNote = toolImageNote(toolMessage)
  if (imageNote) entryParts.push(imageNote)

  if (Array.isArray(toolMessage.content)) {
    for (const part of toolMessage.content) {
      if (part.type === 'json' && part.value) {
        const value = part.value as Record<string, unknown>

        if (value.errorMessage || value.error) {
          let errorText = String(value.errorMessage || value.error)
          if (errorText.length > 100) {
            errorText = errorText.slice(0, 100) + '...'
          }
          entryParts.push(
            `Tool error from ${toolMessage.toolName}: ${errorText}`,
          )
        }

        if (
          toolMessage.toolName === 'run_terminal_command' &&
          'exitCode' in value
        ) {
          const exitCode = value.exitCode as number
          if (exitCode !== 0) {
            entryParts.push(`Command failed with exit code: ${exitCode}`)
          }
        }

        // Desktop's question tool returns question/answer pairs, unlike the
        // older ask_user selectedOption/otherText shape. Keep the pairing so
        // answers such as "Yes" still have meaning after compaction.
        if (toolMessage.toolName === 'ask_questions') {
          if (value.skipped) {
            entryParts.push('User skipped question')
          } else if (Array.isArray(value.answers)) {
            for (const answer of value.answers as Array<{
              question: string
              answers: string[]
            }>) {
              entryParts.push(
                `User answered:\nQuestion: ${answer.question}\nAnswer: ${answer.answers.join('; ') || '(no answer)'}`,
              )
            }
          }
        }

        if (toolMessage.toolName === 'ask_user') {
          if (value.skipped) {
            entryParts.push('User skipped question')
          } else if ('answers' in value) {
            const answers = value.answers as
              | Array<{
                  selectedOption?: string
                  selectedOptions?: string[]
                  otherText?: string
                }>
              | undefined
            if (answers && answers.length > 0) {
              const answerTexts = answers
                .map((a) => {
                  if (a.otherText) return a.otherText
                  if (a.selectedOptions) return a.selectedOptions.join(', ')
                  if (a.selectedOption) return a.selectedOption
                  return '(no answer)'
                })
                .join('; ')
              const truncated =
                answerTexts.length > 10_000
                  ? answerTexts.slice(0, 10_000) + '...'
                  : answerTexts
              entryParts.push(`User answered: ${truncated}`)
            }
          }
        }

        if (
          toolMessage.toolName === 'str_replace' ||
          toolMessage.toolName === 'propose_str_replace' ||
          toolMessage.toolName === 'write_file' ||
          toolMessage.toolName === 'propose_write_file'
        ) {
          const resultStr = JSON.stringify(value)
          const truncatedResult =
            resultStr.length > 2000
              ? resultStr.slice(0, 2000) + '...'
              : resultStr
          entryParts.push(
            `Edit result from ${toolMessage.toolName}:\n${truncatedResult}`,
          )
        }
      }
    }
  }

  if (
    toolMessage.toolName === 'spawn_agents' &&
    Array.isArray(toolMessage.content)
  ) {
    for (const part of toolMessage.content) {
      if (part.type === 'json' && Array.isArray(part.value)) {
        const agentResults = part.value as Array<{
          agentName?: string
          agentType?: string
          // Plain text, or an AgentOutput (structured output, older histories).
          value?: string | { type?: string; value?: unknown }
        }>
        const includedResults = agentResults.filter(
          (r) =>
            r.agentType && !SPAWN_AGENTS_OUTPUT_BLACKLIST.includes(r.agentType),
        )
        if (includedResults.length > 0) {
          const resultSummaries = includedResults.map((r) => {
            const output =
              typeof r.value === 'string' ? r.value : r.value?.value
            let outputStr = ''
            if (output !== undefined && output !== null) {
              outputStr =
                typeof output === 'string' ? output : JSON.stringify(output)
              outputStr = outputStr
                .replace(/<think>[\s\S]*?<\/think>/g, '')
                .trim()
              if (
                outputStr.length >
                ASSISTANT_MESSAGE_LIMIT * CHARS_PER_TOKEN
              ) {
                outputStr =
                  outputStr.slice(
                    0,
                    ASSISTANT_MESSAGE_LIMIT * CHARS_PER_TOKEN,
                  ) + '...'
              }
            }
            return `- ${r.agentType}: ${outputStr || '(no output)'}`
          })
          entryParts.push(`Agent results:\n${resultSummaries.join('\n')}`)
        }
      }
    }
  }

  return entryParts
}

/**
 * Walks entries newest-first and keeps what fits. The two roles have separate
 * budgets on purpose: exhausting the assistant/tool budget must not evict user
 * prompts, and vice versa. The newest entry is always kept even when it alone
 * blows its budget.
 */
function selectEntriesWithinBudget(
  entries: SummaryEntry[],
  budgets: { assistantToolBudget: number; userBudget: number },
): {
  /** Chronological order. */
  includedEntries: SummaryEntry[]
  newestEntryForced: boolean
} {
  let assistantToolTokens = 0
  let userTokens = 0
  let assistantToolBudgetExhausted = false
  let userBudgetExhausted = false
  const reverseIncluded: SummaryEntry[] = []

  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i]
    const entryText = entry.parts.join(ENTRY_SEPARATOR)
    const entryTokens = Math.ceil(entryText.length / CHARS_PER_TOKEN)

    if (entry.role === 'user') {
      if (userBudgetExhausted) continue
      if (userTokens + entryTokens > budgets.userBudget) {
        userBudgetExhausted = true
        continue
      }
      userTokens += entryTokens
    } else {
      if (assistantToolBudgetExhausted) continue
      if (assistantToolTokens + entryTokens > budgets.assistantToolBudget) {
        assistantToolBudgetExhausted = true
        continue
      }
      assistantToolTokens += entryTokens
    }

    reverseIncluded.push(entry)
  }

  const newestEntry = entries[entries.length - 1]
  let newestEntryForced = false
  if (newestEntry && !reverseIncluded.includes(newestEntry)) {
    reverseIncluded.unshift(newestEntry)
    newestEntryForced = true
  }

  return { includedEntries: reverseIncluded.reverse(), newestEntryForced }
}

/** Renders chronological entries into the historical memory blob. */
function renderSummaryText(entries: SummaryEntry[]): string {
  return entries.flatMap((entry) => entry.parts).join(ENTRY_SEPARATOR)
}

/** Wraps the historical memory in the message the model actually sees. */
function buildSummaryMessage(
  summaryText: string,
  imageParts: Array<ImagePart | FilePart>,
  sentAt: number,
): Message {
  const textPart: TextPart = {
    type: 'text',
    text: `<conversation_summary>
${SUMMARY_HEADER}

<historical_memory>
${summaryText}
</historical_memory>
</conversation_summary>

${SUMMARY_DISCLAIMER}${imageParts.length > 0 ? `\n\n${CARRIED_IMAGES_NOTE}` : ''}`,
  }
  return {
    role: 'user',
    content: [textPart, ...imageParts],
    sentAt,
  }
}

export type CompactionResult = {
  messages: Message[]
  summaryText: string
  /**
   * Snake_case on purpose: these go straight into the Axiom event, under the
   * same field names the context-pruner logs, so both agents' compactions can
   * be queried as one series.
   */
  stats: {
    mid_turn: boolean
    user_budget: number
    assistant_tool_budget: number
    previous_summary_entry_count: number
    user_entry_count: number
    dropped_user_entry_count: number
    assistant_tool_entry_count: number
    dropped_assistant_tool_entry_count: number
    newest_entry_forced: boolean
    live_user_prompt_found: boolean
    summary_estimated_tokens: number
  }
}

/**
 * Rewrites `messages` into `[summary, instructionsPrompt?, livePromptOrContinuation]`.
 * Pure and synchronous — no model call.
 */
export function compactMessages(params: {
  messages: Message[]
  assistantToolBudget?: number
  userBudget?: number
  now?: number
}): CompactionResult {
  const {
    messages,
    assistantToolBudget = DEFAULT_ASSISTANT_TOOL_BUDGET,
    userBudget = DEFAULT_USER_BUDGET,
    now = Date.now(),
  } = params

  // The live instructions prompt is scaffolding, not history: hold onto it and
  // re-append it after the summary so the agent keeps its standing orders.
  const instructionsPromptMessage =
    messages.findLast((message) =>
      message.tags?.includes('INSTRUCTIONS_PROMPT'),
    ) ?? null

  const previousSummary = messages.findLast(isConversationSummary)

  // If compaction happens before the assistant has started responding to the
  // current user prompt, preserve that prompt as a real message after the
  // memory artifact. Mid-turn, the prompt goes into the memory alongside the
  // work that followed it and a synthetic continuation prompt takes its place.
  const livePromptIndex = messages.findLastIndex((message) =>
    message.tags?.includes('USER_PROMPT'),
  )
  const livePrompt = livePromptIndex === -1 ? null : messages[livePromptIndex]
  const isMidTurn =
    livePrompt !== null &&
    messages.slice(livePromptIndex + 1).some(isRealHistory)

  const messagesToSummarize = messages.filter(
    (message, index) =>
      isRealHistory(message) && (isMidTurn || index !== livePromptIndex),
  )

  const previousSummaryEntries = parseSummaryIntoEntries(
    previousSummary ? extractSummaryContent(previousSummary) : '',
    previousSummary?.tags,
  )
  const entries = [
    ...previousSummaryEntries,
    ...summarizeMessagesIntoEntries(messagesToSummarize),
  ]
  const { includedEntries, newestEntryForced } = selectEntriesWithinBudget(
    entries,
    { assistantToolBudget, userBudget },
  )
  const summaryParts = includedEntries.flatMap((entry) => entry.parts)
  const summaryText = summaryParts.join(ENTRY_SEPARATOR)

  // Images cannot survive as text, so carry the most recent set forward.
  const imageParts = lastUserImageParts(messagesToSummarize)

  const finalMessages: Message[] = [
    {
      ...buildSummaryMessage(summaryText, imageParts, now),
      ...summaryPartTags(summaryParts),
    },
  ]
  if (instructionsPromptMessage) {
    // Refresh sentAt so downstream cache-expiry checks see a live timestamp.
    finalMessages.push({ ...instructionsPromptMessage, sentAt: now })
  }
  finalMessages.push(
    isMidTurn || !livePrompt
      ? {
          role: 'user',
          content: [{ type: 'text', text: CONTINUATION_TEXT }],
          sentAt: now,
        }
      : { ...livePrompt, sentAt: now },
  )

  const countUsers = (list: SummaryEntry[]) =>
    list.filter((entry) => entry.role === 'user').length
  const userEntries = countUsers(entries)
  const includedUserEntries = countUsers(includedEntries)
  const assistantToolEntries = entries.length - userEntries
  const includedAssistantToolEntries =
    includedEntries.length - includedUserEntries

  return {
    messages: finalMessages,
    summaryText,
    stats: {
      mid_turn: isMidTurn,
      user_budget: userBudget,
      assistant_tool_budget: assistantToolBudget,
      previous_summary_entry_count: previousSummaryEntries.length,
      user_entry_count: userEntries,
      dropped_user_entry_count: userEntries - includedUserEntries,
      assistant_tool_entry_count: assistantToolEntries,
      dropped_assistant_tool_entry_count:
        assistantToolEntries - includedAssistantToolEntries,
      newest_entry_forced: newestEntryForced,
      live_user_prompt_found: livePrompt !== null,
      summary_estimated_tokens: Math.ceil(summaryText.length / CHARS_PER_TOKEN),
    },
  }
}

/** The last unconsumed assistant/tool exchange, including parallel tool calls.
 * Stream parsing appends assistant messages, then the whole tool-result batch.
 * A later assistant response means that batch has already been consumed.
 */
function latestToolExchangeStart(messages: Message[]): number {
  const lastTool = messages.findLastIndex((message) => message.role === 'tool')
  if (
    lastTool < 0 ||
    messages.slice(lastTool + 1).some((message) => message.role === 'assistant')
  ) {
    return messages.length
  }
  let start = lastTool
  while (start > 0 && messages[start - 1].role === 'tool') start--
  const resultIds = new Set(
    messages
      .slice(start, lastTool + 1)
      .flatMap((message) =>
        message.role === 'tool' ? [message.toolCallId] : [],
      ),
  )
  const calls = new Set<string>()
  while (start > 0 && messages[start - 1].role === 'assistant') {
    start--
    const message = messages[start]
    if (message.role === 'assistant') {
      for (const part of message.content) {
        if (part.type === 'tool-call') calls.add(part.toolCallId)
      }
    }
  }
  // Do not preserve orphan results (interrupted histories are cleaned by the
  // request builder), or cut a call away from another result in its batch.
  return calls.size === resultIds.size &&
    [...calls].every((id) => resultIds.has(id))
    ? start
    : messages.length
}

/**
 * The most tool calls of the newest exchange a pass keeps verbatim; any older
 * calls in the same batch, with their results, go to the summary instead.
 *
 * Why (2026-10-23): a runaway response (3,539 to 12,146 calls, 10-22) left a
 * batch whose calls alone were 150k-330k tokens and whole was up to ~9M.
 * The pass kept the batch whole, `fitToolResults` can clip results but not
 * calls, so it threw on every later turn and the chat stayed stuck at the 400k
 * budget error. Matches the per-response cap in tools/stream-parser.ts.
 */
export const MAX_PROTECTED_TOOL_CALLS = 100

/** Splits an oversized newest exchange: the newest calls (and every result of
 *  a kept message) stay; the rest are returned to be summarized. */
export function capProtectedToolBatch(batch: Message[]): {
  kept: Message[]
  spilled: Message[]
} {
  const callIds = batch.flatMap((message) =>
    message.role === 'assistant' && Array.isArray(message.content)
      ? message.content.flatMap((part) =>
          part.type === 'tool-call' ? [part.toolCallId] : [],
        )
      : [],
  )
  if (callIds.length <= MAX_PROTECTED_TOOL_CALLS) return { kept: batch, spilled: [] }
  const newest = new Set(callIds.slice(-MAX_PROTECTED_TOOL_CALLS))
  const keptIds = new Set<string>()
  const keptAssistant = new Set<Message>()
  for (const message of batch) {
    if (message.role !== 'assistant' || !Array.isArray(message.content)) continue
    const ids = message.content.flatMap((part) =>
      part.type === 'tool-call' ? [part.toolCallId] : [],
    )
    if (ids.some((id) => newest.has(id))) {
      keptAssistant.add(message)
      ids.forEach((id) => keptIds.add(id))
    }
  }
  const keep = (message: Message) =>
    message.role === 'tool'
      ? keptIds.has(message.toolCallId)
      : message.role === 'assistant'
        ? keptAssistant.has(message)
        : true
  return {
    kept: batch.filter(keep),
    spilled: batch.filter((message) => !keep(message)),
  }
}

/** Runtime-only request budgeting around the shared historical summarizer.
 * The serialized context-pruner still uses compactMessages' summary algorithm;
 * it does not own the parent's live model request or its fixed token overhead.
 *
 * `tokenBudget` is hard: the live request and the fresh tool results must fit
 * it, clipped if they must. `targetBudget` is soft: the working set and the
 * summary stop there, so aiming low shrinks only what this pass rewrites and
 * never clips a result the model has not read yet.
 */
function compactRequestHistory(
  messages: Message[],
  tokenBudget: number,
  targetBudget = tokenBudget,
  historyBudget = Number.POSITIVE_INFINITY,
) {
  const tailStart = latestToolExchangeStart(messages)
  let promptStart = messages
    .slice(0, tailStart)
    .findLastIndex((message) => message.tags?.includes('USER_PROMPT'))
  // Several steering prompts may have arrived together; keep all of them.
  while (
    promptStart > 0 &&
    messages[promptStart - 1].tags?.includes('USER_PROMPT')
  )
    promptStart--
  const instructionIndex = messages.findLastIndex((message) =>
    message.tags?.includes('INSTRUCTIONS_PROMPT'),
  )
  const livePrompts = messages
    .slice(Math.max(0, promptStart), tailStart)
    .filter(
      (message) => promptStart >= 0 && message.tags?.includes('USER_PROMPT'),
    )
  const prefix: Message[] = [
    ...(instructionIndex >= 0 && instructionIndex < tailStart
      ? [messages[instructionIndex]]
      : []),
    ...livePrompts,
  ]
  if (!prefix.some((message) => message.tags?.includes('USER_PROMPT'))) {
    prefix.push({
      role: 'user',
      content: [{ type: 'text', text: CONTINUATION_TEXT }],
      sentAt: Date.now(),
    })
  }
  const { kept: fresh, spilled } = capProtectedToolBatch(
    messages
      .slice(tailStart)
      .filter((message) => !message.tags?.includes('STEP_PROMPT')),
  )
  const protectedMessages = new Set([...prefix, ...fresh])
  const older = [
    ...messages
      .slice(0, tailStart)
      .filter((message) => !protectedMessages.has(message)),
    // An oversized batch's older calls are history now, after everything else.
    ...spilled,
  ]
  // A previous pass's working set is reads, not conversation: it feeds this
  // pass's working set and stays out of the summary's tool log.
  const result = compactMessages({
    messages: older.filter((message) => !isWorkingSetMessage(message)),
  })
  const entries = parseSummaryIntoEntries(
    result.summaryText,
    result.messages[0].tags,
  )
  const now = Date.now()
  // Old persisted compactions put the current request inside the summary and
  // remove USER_PROMPT tags. Reserve that request as historical memory rather
  // than letting a large fresh read squeeze the task itself out of context.
  const historicalRequest =
    livePrompts.length === 0 &&
    !fresh.some((message) => message.tags?.includes('USER_PROMPT'))
      ? entries.findLast(
          (entry) =>
            entry.role === 'user' &&
            !entry.parts.includes(`[USER]\n${CONTINUATION_TEXT}`),
        )
      : undefined
  const reservedMemory = historicalRequest
    ? countTokensMessages([
        buildSummaryMessage(renderSummaryText([historicalRequest]), [], now),
      ])
    : 0
  const prefixTokens = countTokensMessages(prefix)
  if (prefixTokens + reservedMemory > tokenBudget) {
    throw new Error(
      'The current request and agent instructions exceed the configured context window. Shorten the request/project instructions or configure a larger context window supported by your provider.',
    )
  }
  const fitted = fitToolResults(
    fresh,
    tokenBudget - prefixTokens - reservedMemory,
  )
  const fittedTokens = countTokensMessages(fitted)
  const hardRemaining = tokenBudget - prefixTokens - fittedTokens
  // Optional content stops at the target, but never squeezes out the request
  // reserved above.
  const optionalTokens = Math.max(
    Math.min(
      hardRemaining,
      Math.max(targetBudget - prefixTokens - fittedTokens, MIN_HISTORY_TOKENS),
      historyBudget,
    ),
    reservedMemory,
  )
  const workingSet = buildWorkingSet({
    older,
    fresh,
    tokenBudget: Math.min(
      WORKING_SET_TOKEN_LIMIT,
      Math.floor((optionalTokens - reservedMemory) * WORKING_SET_SHARE),
    ),
    noteBudget: hardRemaining - reservedMemory,
    now,
  })
  const workingSetTokens = workingSet
    ? countTokensMessages(workingSet.messages)
    : 0
  const remainingTokens = Math.max(
    optionalTokens - workingSetTokens,
    Math.min(MIN_HISTORY_TOKENS, hardRemaining - workingSetTokens),
  )

  // Keep the newest historical entries that fit the actual remainder. The
  // 50k/20k summary budgets are ceilings, never permission to exceed a BYOK
  // window. Count the envelope and images too, not just summary text.
  const selected = new Set<SummaryEntry>(
    historicalRequest ? [historicalRequest] : [],
  )
  let images = result.messages[0].content.filter(
    (part): part is ImagePart | FilePart => isImagePart(part),
  )
  if (
    countTokensMessages([
      buildSummaryMessage(renderSummaryText([...selected]), images, now),
    ]) > remainingTokens
  )
    images = []
  const entryTokens = (entry: SummaryEntry) =>
    countTokens(entry.parts.join(ENTRY_SEPARATOR) + ENTRY_SEPARATOR)
  // The user's earlier requests and the newest to-do list first, out of their
  // own allowance (USER_MEMORY_TOKENS), newest first; a request too large for
  // what is left is shortened rather than skipped.
  const reserved = new Set<SummaryEntry>(selected)
  const shortened = new Map<SummaryEntry, SummaryEntry>()
  // Only out of room under the pass's own target as well as the window, so a
  // pass still lands well below its trigger and does not compact again at once.
  const userAllowance = Math.max(
    0,
    Math.min(
      USER_MEMORY_TOKENS,
      Math.min(hardRemaining, targetBudget - prefixTokens - fittedTokens) -
        workingSetTokens -
        remainingTokens,
    ),
  )
  let userAvailable = userAllowance
  const newestTodos = entries.findLast(
    (entry) =>
      entry.role !== 'user' &&
      entry.parts.some((part) => part.includes('Todos: ')),
  )
  const reserveFirst = [
    ...(newestTodos ? [newestTodos] : []),
    ...entries.filter((entry) => entry.role === 'user').reverse(),
  ]
  for (const entry of reserveFirst) {
    if (selected.has(entry)) continue
    const tokens = entryTokens(entry)
    if (tokens <= userAvailable) {
      selected.add(entry)
      reserved.add(entry)
      userAvailable -= tokens
      continue
    }
    if (entry.role !== 'user' || userAvailable < MIN_SHORTENED_REQUEST_TOKENS)
      continue
    const text = entry.parts.join(ENTRY_SEPARATOR)
    const short: SummaryEntry = {
      role: entry.role,
      parts: [truncateLongText(text, Math.floor(text.length * (userAvailable / tokens) * 0.9))],
    }
    const shortTokens = entryTokens(short)
    if (shortTokens > userAvailable) continue
    shortened.set(entry, short)
    selected.add(entry)
    reserved.add(entry)
    userAvailable -= shortTokens
  }
  const summaryLimit = remainingTokens + (userAllowance - userAvailable)
  let available =
    remainingTokens -
    countTokensMessages([
      buildSummaryMessage(
        renderSummaryText(
          [...selected].filter((entry) => !reserved.has(entry) || entry === historicalRequest),
        ),
        images,
        now,
      ),
    ])
  for (let i = entries.length - 1; i >= 0; i--) {
    if (selected.has(entries[i])) continue
    const tokens = entryTokens(entries[i])
    if (tokens > available) continue
    selected.add(entries[i])
    available -= tokens
  }
  const kept = entries
    .filter((entry) => selected.has(entry))
    .map((entry) => shortened.get(entry) ?? entry)
  const isReserved = (entry: SummaryEntry) =>
    reserved.has(entry) || [...shortened.values()].includes(entry)
  let summary = buildSummaryMessage(renderSummaryText(kept), images, now)
  while (kept.length && countTokensMessages([summary]) > summaryLimit) {
    // Older tool history goes first; the reserved requests only if that is not enough.
    let removable = kept.findIndex((entry) => !isReserved(entry))
    if (removable < 0)
      removable = kept.findIndex((entry) => entry !== historicalRequest)
    if (removable < 0) break
    kept.splice(removable, 1)
    summary = buildSummaryMessage(renderSummaryText(kept), images, now)
  }
  const summaryInstalled = countTokensMessages([summary]) <= summaryLimit
  const output = [
    ...(summaryInstalled
      ? [{ ...summary, ...summaryPartTags(kept.flatMap((entry) => entry.parts)) }]
      : []),
    ...prefix.map((message) => ({ ...message, sentAt: now })),
    // After the live request, as if the turn had opened by reading them.
    ...(workingSet?.messages ?? []),
    // On resume, the preserved exchange can include the old assistant and the
    // new user prompt. Reset their idle gap too, or crossing the token floor
    // after this pass triggers another cache-expiry compaction mid-work.
    ...fitted.map((message) =>
      message.sentAt === undefined ? message : { ...message, sentAt: now },
    ),
  ]
  if (countTokensMessages(output) > tokenBudget) {
    throw new Error(
      'Unable to fit the latest tool results into the configured context window. Request smaller outputs or configure a larger supported context window.',
    )
  }
  return {
    ...result,
    messages: output,
    // What the installed summary message actually carries, after the budget
    // walk — not the untrimmed text `compactMessages` produced.
    summaryText: summaryInstalled ? renderSummaryText(kept) : '',
    stats: {
      ...result.stats,
      mid_turn: fresh.length > 0,
      live_user_prompt_found: livePrompts.length > 0,
      summary_estimated_tokens: Math.ceil(
        renderSummaryText(kept).length / CHARS_PER_TOKEN,
      ),
      budget_dropped_summary_parts: entries.length - kept.length,
      preserved_fresh_messages: fitted.length,
      working_set_files: workingSet?.files ?? 0,
      working_set_stubs: workingSet?.stubs ?? 0,
      working_set_tokens: workingSetTokens,
    },
  }
}

/**
 * Compact once, on demand, whatever the triggers say.
 *
 * The mechanical pass — protected prefix, fresh tool exchange, budget walk —
 * with no decision attached: the caller has already decided to compact.
 *
 * Since #5502 the rewritten part (summary plus working set) stops at
 * `historyTokens`, MECHANICAL_HISTORY_TOKENS (12k) by default, however much
 * room `maxContextLength` leaves; the live request and fresh tool results are
 * kept whole on top. Before, it filled the budget.
 *
 * Returns null when the pass would not make the history smaller. That is not a
 * failure, it is the honest answer for a short conversation: rewriting it would
 * break the provider's prompt cache and hand back an envelope around the same
 * content. The caller reports it as a no-op rather than a compaction.
 *
 * Throws what `compactRequestHistory` throws — the live request alone over
 * budget — with its user-presentable sentence intact.
 */
export function compactHistoryNow(params: {
  messages: Message[]
  maxContextLength: number
  /** System prompt, tool schemas and next step's scaffolding, outside history. */
  fixedTokenCount?: number
  /** Where the rewritten part should stop, below `maxContextLength`; see
   * `compactRequestHistory`. Defaults to `maxContextLength`. */
  targetTokens?: number
  /** The most the rewritten history (summary plus working set) may take.
   * Defaults to MECHANICAL_HISTORY_TOKENS. */
  historyTokens?: number
  /** Why the caller compacted; a forced pass is `manual`. */
  trigger?: CompactionTrigger | 'manual'
  /** Abandon a pass that would still leave `maxPostTokens` tokens behind
   * (`fixedTokenCount` included). What a pass cannot shrink — the fixed
   * prefix, the live request and the fresh tool exchange it keeps whole — can
   * be most of an automatic trigger's threshold, and then the pass lands back
   * at that threshold and the next tool result compacts its own summary. The
   * caller hears about it through `onAbandoned` and nothing is logged as a
   * compaction, because none happened. */
  maxPostTokens?: number
  onAbandoned?: (postTokens: number) => void
  logger?: Logger
  runId?: string
}): {
  messages: Message[]
  /** Text of the installed summary message; '' when none fit. */
  summaryText: string
  previousTokens: number
  nextTokens: number
} | null {
  const { messages, maxContextLength, logger, runId } = params
  const fixedTokenCount = params.fixedTokenCount ?? 0
  const result = compactRequestHistory(
    messages,
    maxContextLength - fixedTokenCount,
    Math.min(params.targetTokens ?? maxContextLength, maxContextLength) -
      fixedTokenCount,
    params.historyTokens ?? MECHANICAL_HISTORY_TOKENS,
  )
  const previousTokens = countTokensMessages(messages)
  const nextTokens = countTokensMessages(result.messages)
  if (nextTokens >= previousTokens) return null
  if (
    params.maxPostTokens !== undefined &&
    nextTokens + fixedTokenCount > params.maxPostTokens
  ) {
    params.onAbandoned?.(nextTokens + fixedTokenCount)
    return null
  }

  // Telemetry is best-effort and must never block the compaction itself.
  try {
    logger?.info(
      {
        axiomEvent: CONTEXT_COMPACTION_COMPLETED_EVENT,
        agent_run_id: runId,
        trigger_reason: params.trigger ?? 'manual',
        context_token_count: previousTokens + fixedTokenCount,
        max_context_length: maxContextLength,
        message_count: messages.length,
        ...result.stats,
        post_tokens: nextTokens + fixedTokenCount,
      },
      'Context compaction completed',
    )
  } catch {
    // Ignore logging failures.
  }

  return {
    messages: result.messages,
    summaryText: result.summaryText,
    previousTokens,
    nextTokens,
  }
}
