/** Presentation only. Never persisted, used as context, or treated as a response receipt. */
export type CloudPreviewPart = { kind: 'text' | 'reasoning'; text: string }
/** A tool call the model is still writing: its streamed name and argument
 *  text so far. Display only, like the parts; the call's durable `tool_call`
 *  event replaces it. `agentId` is set for a subagent's call. */
export type CloudPreviewToolInput = {
  id: string
  toolName: string
  input: string
  agentId?: string
}
export type CloudPreview = {
  base: string
  attempt: string
  parts: CloudPreviewPart[]
  /** Optional and validated apart from `parts`, so a reader that predates it
   *  ignores it and one that finds it malformed still draws the parts. */
  tools?: CloudPreviewToolInput[]
}
export const CLOUD_PREVIEW_MAX_CHARS = 64 * 1024
/** Each call's argument text is cut to its head past this: the head holds the
 *  fields a row is labelled by, and the preview is resent whole each time.
 *  With the parts' cap, a full preview stays well under the realtime entry
 *  limit (256 KB), past which the whole preview, text included, is dropped. */
export const CLOUD_PREVIEW_TOOL_INPUT_MAX_CHARS = 8 * 1024
export const CLOUD_PREVIEW_MAX_TOOLS = 4

/** The preview's tool calls being written, or none when absent or malformed. */
export function cloudPreviewToolInputs(
  preview: CloudPreview | undefined,
): CloudPreviewToolInput[] {
  const tools: unknown = preview?.tools
  if (!Array.isArray(tools) || tools.length > CLOUD_PREVIEW_MAX_TOOLS) return []
  const valid = tools.every(
    (tool) =>
      tool &&
      typeof tool.id === 'string' &&
      typeof tool.toolName === 'string' &&
      typeof tool.input === 'string' &&
      tool.input.length <= CLOUD_PREVIEW_TOOL_INPUT_MAX_CHARS &&
      (tool.agentId === undefined || typeof tool.agentId === 'string'),
  )
  return valid ? (tools as CloudPreviewToolInput[]) : []
}

function validPreviewParts(parts: unknown): parts is CloudPreviewPart[] {
  return (
    Array.isArray(parts) &&
    parts.length <= 128 &&
    parts.every(
      (part) =>
        part &&
        ['text', 'reasoning'].includes(part.kind) &&
        typeof part.text === 'string',
    ) &&
    parts.reduce((n, part) => n + part.text.length, 0) <= CLOUD_PREVIEW_MAX_CHARS
  )
}

export function validCloudPreview(value: unknown): value is CloudPreview {
  if (!value || typeof value !== 'object') return false
  const preview = value as CloudPreview
  return (
    typeof preview.base === 'string' &&
    /^[1-9][0-9]{0,18}$/.test(preview.base) &&
    typeof preview.attempt === 'string' &&
    /^[1-9][0-9]{0,18}$/.test(preview.attempt) &&
    validPreviewParts(preview.parts)
  )
}

/**
 * Text a Claude Code or Codex turn on the user's computer has streamed but not yet written to
 * its journal, which takes a line a second. Desktop reports it as the progress of a
 * `harness_read`, so the chat shows the answer as it is written.
 *
 * `after` is the journal size the text follows. Whoever shows it must hold every line up to
 * there and none past it, or the text prints twice or out of order.
 */
export type DeviceLivePreview = { after: number; parts: CloudPreviewPart[] }

export function validDeviceLivePreview(value: unknown): value is DeviceLivePreview {
  if (!value || typeof value !== 'object') return false
  const preview = value as DeviceLivePreview
  return (
    Number.isSafeInteger(preview.after) &&
    preview.after >= 0 &&
    validPreviewParts(preview.parts)
  )
}
