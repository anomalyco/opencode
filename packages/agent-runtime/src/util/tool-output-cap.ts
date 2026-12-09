import type { ToolMessage } from '@codebuff/common/types/messages/codebuff-message'
import type { AgentState } from '@codebuff/common/types/session-state'
import type { JSONValue } from '@codebuff/common/types/json'

/** The most one tool result may put in context, in characters (~2.5k tokens). */
export const TOOL_OUTPUT_CAP_CHARS = 10_000
/** What one read_tool_output call returns. */
export const TOOL_OUTPUT_PAGE_CHARS = 10_000
/** Kept per cut text: from its start to the end of the cut, at most this. */
const STORED_TEXT_CHARS = 200_000
/** Kept results: the newest only, so the saved state stays small. */
const STORED_RESULTS = 5
/** A string shorter than this is never cut. */
const MIN_CUT_CHARS = 2_000

/** The tools whose output can run long: command output and search hits. */
const CAPPED_TOOLS: ReadonlySet<string> = new Set([
  'run_terminal_command',
  'terminal',
  'code_search',
])

type Leaf = {
  path: string
  text: string
  set: (value: string) => void
}

function stringLeaves(
  value: JSONValue,
  path: string,
  set: (value: string) => void,
  out: Leaf[],
): void {
  if (typeof value === 'string') {
    out.push({ path, text: value, set })
    return
  }
  if (Array.isArray(value)) {
    value.forEach((item, i) =>
      stringLeaves(item, path ? `${path}.${i}` : `${i}`, (v) => (value[i] = v), out),
    )
    return
  }
  if (value && typeof value === 'object') {
    for (const key of Object.keys(value)) {
      stringLeaves(
        value[key] as JSONValue,
        path ? `${path}.${key}` : key,
        (v) => (value[key] = v),
        out,
      )
    }
  }
}

/** The largest per-string length that brings the total under the cap. */
function cutLength(lengths: number[], fixed: number): number {
  const sorted = [...lengths].sort((a, b) => b - a)
  let budget = TOOL_OUTPUT_CAP_CHARS - fixed
  for (let i = 0; i < sorted.length; i++) {
    // Strings i.. are each cut to `limit`; the rest are kept whole.
    const rest = sorted.slice(i + 1).reduce((sum, n) => sum + n, 0)
    const limit = Math.floor((budget - rest) / (i + 1))
    if (limit >= (sorted[i + 1] ?? 0)) return Math.max(MIN_CUT_CHARS, limit)
  }
  return MIN_CUT_CHARS
}

function lineCount(text: string): number {
  return text ? text.split('\n').length : 0
}

/**
 * Keep the start and end of a long tool result in context and store the
 * whole text on the agent state, where read_tool_output reads it. The tool
 * already ran: the note says so, so the model does not run it again.
 */
export function capToolResult(
  result: ToolMessage,
  agentState: Pick<AgentState, 'toolOutputs'>,
  /** Only agents that can read the rest get a cut. */
  toolNames: readonly string[],
): ToolMessage {
  if (!toolNames.includes('read_tool_output')) return result
  if (!CAPPED_TOOLS.has(result.toolName)) return result
  const size = result.content.reduce(
    (sum, part) =>
      sum + (part.type === 'json' ? JSON.stringify(part.value)?.length ?? 0 : 0),
    0,
  )
  if (size <= TOOL_OUTPUT_CAP_CHARS) return result

  const content = result.content.map((part) =>
    part.type === 'json' ? { ...part, value: structuredClone(part.value) } : part,
  )
  const leaves: Leaf[] = []
  content.forEach((part, i) => {
    if (part.type !== 'json') return
    stringLeaves(
      part.value,
      content.length > 1 ? `${i}` : '',
      (v) => (part.value = v),
      leaves,
    )
  })
  const long = leaves.filter((leaf) => leaf.text.length > MIN_CUT_CHARS)
  if (long.length === 0) return result
  const longChars = long.reduce((sum, leaf) => sum + leaf.text.length, 0)
  const limit = cutLength(
    long.map((leaf) => leaf.text.length),
    size - longChars,
  )

  const stored: Record<string, string> = {}
  for (const leaf of long) {
    if (leaf.text.length <= limit) continue
    const field = leaf.path || 'text'
    const headChars = Math.floor((limit * 2) / 3)
    const tailChars = limit - headChars
    const head = leaf.text.slice(0, headChars)
    const tail = leaf.text.slice(leaf.text.length - tailChars)
    const cutEnd = leaf.text.length - tailChars
    const cut = leaf.text.slice(headChars, cutEnd)
    const kept = Math.min(cutEnd, STORED_TEXT_CHARS)
    const args = JSON.stringify({
      id: result.toolCallId,
      field,
      offset: headChars,
    })
    const readable =
      kept < cutEnd ? ` Only the first ${kept - headChars} chars of them are kept.` : ''
    leaf.set(
      `${head}\n[${lineCount(cut)} lines (${cut.length} chars) cut. The tool already ran.${readable} To read them: read_tool_output ${args}]\n${tail}`,
    )
    stored[field] = leaf.text.slice(0, kept)
  }
  if (Object.keys(stored).length === 0) return result

  const outputs = { ...agentState.toolOutputs, [result.toolCallId]: stored }
  const ids = Object.keys(outputs)
  for (const id of ids.slice(0, Math.max(0, ids.length - STORED_RESULTS))) {
    delete outputs[id]
  }
  agentState.toolOutputs = outputs
  return { ...result, content }
}

/** One page of a stored text, for read_tool_output. */
export function readToolOutput(
  agentState: Pick<AgentState, 'toolOutputs'>,
  input: { id: string; field?: string; offset?: number },
): JSONValue {
  const fields = agentState.toolOutputs?.[input.id]
  if (!fields) {
    return {
      error: `No stored output for id ${input.id}. Only the newest ${STORED_RESULTS} cut results are kept. Run the tool again with a narrower request.`,
    }
  }
  const field = input.field ?? Object.keys(fields)[0]
  const text = field === undefined ? undefined : fields[field]
  if (text === undefined) {
    return {
      error: `No field ${input.field} for id ${input.id}. Fields: ${Object.keys(fields).join(', ')}.`,
    }
  }
  const offset = Math.max(0, Math.floor(input.offset ?? 0))
  const end = Math.min(text.length, offset + TOOL_OUTPUT_PAGE_CHARS)
  return {
    id: input.id,
    field,
    offset,
    totalChars: text.length,
    text: text.slice(offset, end),
    ...(end < text.length ? { nextOffset: end } : {}),
  }
}
