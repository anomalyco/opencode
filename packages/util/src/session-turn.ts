export * as SessionTurn from "./session-turn.js"

/** The fields of a session message that turn measurements read. Client session messages satisfy it as they are. */
export interface Message {
  readonly id: string
  readonly type: string
  readonly time: {
    readonly created: number
    /** When the provider streamed the first output token; steps recorded before this existed leave it unset. */
    readonly firstToken?: number
    readonly streamed?: number
    readonly completed?: number
  }
  readonly tokens?: {
    readonly input?: number
    readonly output: number
    readonly reasoning: number
    readonly cache?: { readonly read: number; readonly write: number }
  }
  readonly content?: readonly { readonly type: string; readonly text?: string }[]
}

export interface Options {
  /** The position of `message` in `messages`. Reactive callers should pass it so the lookup does not read every message. */
  readonly index?: number
  /**
   * Whether the session has no idle markers, so a turn ends at the next prompt. Reactive callers should pass it from a
   * shared memo: the default scans every message, which subscribes the caller to the whole history.
   */
  readonly legacy?: boolean
}

/** Milliseconds from the prompt that started the turn until `message` completed, or 0 while it runs. */
export function duration(messages: readonly Message[], message: Message, options: Options = {}) {
  if (message.time.completed === undefined) return 0
  const index = options.index ?? messages.findIndex((item) => item.id === message.id)
  const input =
    messages[inputIndex(messages, index === -1 ? messages.length : index, options.legacy ?? legacy(messages))]
  return Math.max(0, message.time.completed - (input?.time.created ?? message.time.created))
}

/**
 * The fastest rate a step's first-token window is trusted to show. Providers can deliver tokens they generated before
 * their first output event, such as a buffered tool call, in one burst; dividing those tokens by the burst alone
 * reports rates no provider decodes at.
 */
const MAX_DECODE_TOKENS_PER_SECOND = 3_000

/**
 * Streamed reasoning text shorter than this per reported reasoning token means the provider reasoned out of view, as
 * with hidden or summarized thinking. Full reasoning streams at roughly 1.5 to 4 characters per token.
 */
const MIN_REASONING_CHARACTERS_PER_TOKEN = 1

/**
 * Output and reasoning tokens per second while the provider streamed them, or undefined until every step has streamed.
 *
 * Each step counts from its first streamed token to the end of the response body, so the wait for that first token
 * (time to first token) is not divided into the output rate. A step counts from request dispatch instead when some of
 * its tokens were generated before its first output event, because it reasoned out of view or its tokens could not
 * have been decoded in that window, and so do steps recorded before `time.firstToken` existed.
 */
export function tokensPerSecond(messages: readonly Message[], message: Message, options: Options = {}) {
  const steps = turnSteps(messages, message, options)
  const durations = steps.flatMap((step) => {
    if (step.time.streamed === undefined) return []
    const request = Math.max(0, step.time.streamed - step.time.created)
    if (step.time.firstToken === undefined || hiddenReasoning(step)) return [request]
    const decode = Math.max(0, step.time.streamed - step.time.firstToken)
    return [stepTokens(step) > (decode / 1_000) * MAX_DECODE_TOKENS_PER_SECOND ? request : decode]
  })
  if (steps.length === 0 || durations.length !== steps.length) return
  const output = steps.reduce((total, step) => total + stepTokens(step), 0)
  const total = durations.reduce((sum, value) => sum + value, 0)
  if (output <= 0 || total <= 0) return
  // Aggregate before dividing so each step is weighted by its provider-active duration.
  return output / (total / 1_000)
}

/**
 * Prompt cache hit percentage `cache.read / (input + cache.read + cache.write) * 100`,
 * or undefined when the step has no prompt tokens. Keeps one decimal between 99% and 100%
 * (e.g. `99.9`) so near-full warm cache hits stay visibly distinct from 100%.
 */
export function cacheHitPercent(
  tokens:
    | {
        readonly input?: number
        readonly cache?: { readonly read: number; readonly write: number }
      }
    | undefined,
): number | undefined {
  if (!tokens?.cache) return undefined
  const read = Math.max(0, tokens.cache.read)
  const write = Math.max(0, tokens.cache.write)
  const input = Math.max(0, tokens.input ?? 0)
  const prompt = input + read + write
  if (prompt <= 0) return undefined
  const raw = (read / prompt) * 100
  if (raw >= 99 && raw < 100) return Math.floor(raw * 10) / 10
  return Math.round(raw)
}

function hiddenReasoning(step: Message) {
  const reasoning = step.tokens?.reasoning ?? 0
  if (reasoning <= 0 || step.content === undefined) return false
  const streamed = step.content.reduce(
    (total, part) => total + (part.type === "reasoning" ? (part.text?.length ?? 0) : 0),
    0,
  )
  return streamed < reasoning * MIN_REASONING_CHARACTERS_PER_TOKEN
}

function stepTokens(step: Message) {
  return (step.tokens?.output ?? 0) + (step.tokens?.reasoning ?? 0)
}

export function legacy(messages: readonly Message[]) {
  return !messages.some((message) => message.type === "idle")
}

function turnSteps(messages: readonly Message[], message: Message, options: Options) {
  const index = options.index ?? messages.findIndex((item) => item.id === message.id)
  const end = index === -1 ? messages.length : index + 1
  const start = inputIndex(messages, end, options.legacy ?? legacy(messages))
  return messages.slice(start + 1, end).filter((item) => item.type === "assistant")
}

function inputIndex(messages: readonly Message[], end: number, legacy: boolean) {
  // Reading a sliced prefix subscribes every caller to unrelated historical messages, so walk
  // back only as far as the turn boundary: the nearest input in legacy sessions, otherwise the
  // first input after the previous idle marker.
  let input = -1
  for (let index = end - 1; index >= 0; index--) {
    const message = messages[index]
    if (message.type === "idle") return input
    if (message.type !== "user" && message.type !== "synthetic") continue
    if (legacy) return index
    input = index
  }
  return input
}

/** The minimum a message needs for step numbering: its identity and kind. */
export interface Positioned<Id extends string = string> {
  readonly id: Id
  readonly type: string
}

export interface StepPosition {
  /** 1-based position of the step inside its turn. */
  readonly ordinal: number
  /** 1-based position of the step's turn inside the session. */
  readonly turn: number
  /** How many steps that turn holds, so a lone step can be rendered without a marker. */
  readonly total: number
}

/**
 * Numbers every assistant message in `messages`: each one is exactly one model inference step, so a
 * step's identity is its message ID. This is the single authoritative boundary definition — the
 * backend numbers rollback targets with it and the TUI numbers what it draws with it, so a step the
 * user selects and the step the server reverts can never drift apart.
 *
 * Turns follow {@link duration} and {@link tokensPerSecond}: with idle markers a turn runs until the
 * next marker, so prompts steered in while it was busy stay in the same turn; without any marker the
 * history predates markers and each prompt opens a turn.
 */
export function steps<Id extends string>(messages: readonly Positioned<Id>[]): Map<Id, StepPosition> {
  const isLegacy = !messages.some((message) => message.type === "idle")
  const positions = new Map<Id, StepPosition>()
  const turns: Id[][] = []
  let current: Id[] | undefined
  for (const message of messages) {
    if (message.type === "idle") {
      current = undefined
      continue
    }
    if (isLegacy && (message.type === "user" || message.type === "synthetic")) {
      current = undefined
      continue
    }
    if (message.type !== "assistant") continue
    if (current === undefined) {
      current = []
      turns.push(current)
    }
    current.push(message.id)
  }
  turns.forEach((ids, index) =>
    ids.forEach((id, ordinal) => positions.set(id, { ordinal: ordinal + 1, turn: index + 1, total: ids.length })),
  )
  return positions
}

/** A step's parts, as far as a deterministic summary reads them. */
export interface SummarizedPart {
  readonly type: string
  readonly text?: string
  readonly name?: string
}

/**
 * A one-line description of what a step did, derived only from what the step already recorded. No
 * model request is made for it, so it is stable across reads and cheap enough to render per row.
 */
export function summarize(step: { readonly content?: readonly SummarizedPart[] }, limit = 72): string {
  const content = step.content ?? []
  const tools = content.flatMap((part) => (part.type === "tool" && part.name ? [part.name] : []))
  if (tools.length > 0) {
    const counts = new Map<string, number>()
    for (const name of tools) counts.set(name, (counts.get(name) ?? 0) + 1)
    return truncate(
      [...counts].map(([name, count]) => (count === 1 ? name : `${name} ×${count}`)).join(", "),
      limit,
    )
  }
  const text = content.find((part) => part.type === "text" && part.text?.trim())?.text?.trim()
  if (text) return truncate(text.split("\n", 1)[0]!.trim(), limit)
  if (content.some((part) => part.type === "reasoning" && part.text?.trim())) return "Reasoning only"
  return "No visible output"
}

function truncate(value: string, limit: number) {
  if (value.length <= limit) return value
  return value.slice(0, Math.max(1, limit - 1)).trimEnd() + "…"
}
