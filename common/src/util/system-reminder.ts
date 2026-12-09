import {
  BASE3_BATCHING_STEP_PROMPT,
  BASE3_BATCHING_STEP_PROMPT_PREVIOUS,
  BASE3_WRITING_TURN_PROMPT,
  BASE3_WRITING_TURN_PROMPT_PREVIOUS,
} from '../constants/base3-step-prompt'
import { TURN_ENDING_NOTE } from '../constants/turn-ending-rule'

/**
 * How the agent runtime frames an agent's step prompt: a user message of its
 * own, wrapped so the model does not read it as the user speaking again
 * (packages/agent-runtime/src/templates/strings.ts).
 */
export function withSystemReminderTags(text: string): string {
  return `<system_reminder>${text}</system_reminder>`
}

/** base3's per-turn instructions on the models that also get TURN_ENDING_NOTE (agents/base3.ts). */
export const TURN_ENDING_NOTE_WITH_WRITING_REMINDER = `${TURN_ENDING_NOTE}\n\n${withSystemReminderTags(BASE3_WRITING_TURN_PROMPT)}`

/** The same, with older clients' writing reminders too. */
export const TURN_ENDING_NOTES_WITH_WRITING_REMINDER: readonly string[] = [
  BASE3_WRITING_TURN_PROMPT,
  ...BASE3_WRITING_TURN_PROMPT_PREVIOUS,
].map((text) => `${TURN_ENDING_NOTE}\n\n${withSystemReminderTags(text)}`)

/** Our roots' step reminders, as they arrive, older clients' texts included. */
const ROOT_STEP_REMINDERS: ReadonlySet<string> = new Set(
  [
    BASE3_BATCHING_STEP_PROMPT,
    ...BASE3_BATCHING_STEP_PROMPT_PREVIOUS,
    BASE3_WRITING_TURN_PROMPT,
    ...BASE3_WRITING_TURN_PROMPT_PREVIOUS,
  ].map(
    withSystemReminderTags,
  ),
)

/**
 * A user message that is exactly one of our roots' step reminders: the last
 * message of every request on base3 batching (agents/base3.ts), and never the
 * user's own words. Matched by its whole text, never by its tags alone, so a
 * prompt cannot pass for one by wrapping itself in them.
 */
export function isRootStepReminderMessage(message: unknown): boolean {
  const { role, content } = (message ?? {}) as {
    role?: unknown
    content?: unknown
  }
  if (role !== 'user') return false
  let text: string
  if (typeof content === 'string') {
    text = content
  } else if (Array.isArray(content)) {
    const parts = content as { type?: unknown; text?: unknown }[]
    if (!parts.every((part) => part?.type === 'text')) return false
    text = parts.map((part) => String(part.text ?? '')).join('')
  } else {
    return false
  }
  return ROOT_STEP_REMINDERS.has(text.trim())
}
