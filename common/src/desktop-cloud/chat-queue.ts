import { z } from 'zod/v4'

import { artifactViewContextSchema } from './artifact-view-context'
import { chatAttachmentSchema, CHAT_ATTACHMENT_MAX_COUNT } from './chat-attachments'
import { CLOUD_DOCUMENT_MAX_COUNT, cloudDocumentSchema } from './documents'
import { CLOUD_PROMPT_MAX_CHARS } from './runtime-move'

/**
 * A Cloud chat's message queue, as each device holding one last reported it.
 *
 * A queue stays its device's own: that device drains it and edits its rows.
 * `freebuff_cloud_run_active` allows one queued or running run per chat, so a
 * server-held queue could be drained by two clients at once, or by one that is
 * gone. Cloud keeps each device's newest report only so that:
 *
 * - another device can show what is waiting (`GET chats/:id/queue`), and
 * - a turn that ends with more queued behind it holds its `chat_finished`
 *   push (desktop-cloud/store.ts `raiseAttention`) until the next row starts,
 *   which makes the push stale, or `CHAT_QUEUE_HOLD_MS` passes without one, so
 *   a queue that cannot drain (a phone in a pocket) still tells the user.
 *
 * A report is never a source of truth, so one older than `CHAT_QUEUE_STALE_MS`
 * is ignored. A device re-sends while it holds rows (`CHAT_QUEUE_REPORT_MS`),
 * and an empty report removes its row.
 */
export const CHAT_QUEUE_MAX_ITEMS = 20
/** A row only needs its opening for a one-line lane. */
export const CHAT_QUEUE_PROMPT_MAX = 200
export const CHAT_QUEUE_MAX_CLIENTS = 8
/** A report older than this counts nowhere. */
export const CHAT_QUEUE_STALE_MS = 15 * 60_000
/** How often a device holding rows re-sends its report, well inside the stale window. */
export const CHAT_QUEUE_REPORT_MS = 5 * 60_000
/**
 * How long a finished turn's push waits for the queue's next row. A visible
 * page drains within seconds; a hidden one's timers can run once a minute.
 */
export const CHAT_QUEUE_HOLD_MS = 2 * 60_000
/** The largest report body: 20 rows of 200 characters, even all JSON-escaped. */
export const CHAT_QUEUE_BODY_MAX = 32_768

export const chatQueueItemSchema = z.object({
  id: z.string().min(1).max(120),
  /**
   * The row's opening, for the lane; empty for a row of images only. Clients
   * cut it to `CHAT_QUEUE_PROMPT_MAX` in their own units (Swift counts
   * characters, not UTF-16), so the bound is looser and Cloud cuts again.
   */
  prompt: z.string().max(CHAT_QUEUE_PROMPT_MAX * 5),
  /** The composer mode it runs in, for the row's icon. */
  mode: z.string().max(20).optional(),
})

/** What a device sends: its own waiting rows, and whether its queue is held. */
export const chatQueueReportSchema = z.object({
  client: z.string().min(1).max(64).regex(/^[a-zA-Z0-9_-]+$/),
  items: z.array(chatQueueItemSchema).max(CHAT_QUEUE_MAX_ITEMS),
  paused: z.boolean().optional(),
})

export type ChatQueueItem = z.infer<typeof chatQueueItemSchema>
export type ChatQueueReport = z.infer<typeof chatQueueReportSchema>
/** Each device's fresh report, newest first, as another device reads it. */
export type ChatQueueReports = {
  reports: Array<{ client: string; items: ChatQueueItem[] }>
}

/** A row's prompt as reported: its opening, at most `CHAT_QUEUE_PROMPT_MAX`. */
export function chatQueuePrompt(prompt: string): string {
  return prompt.slice(0, CHAT_QUEUE_PROMPT_MAX)
}

/*
 * The shared queue: one per chat, the same on every device, replacing the
 * reports above once every client reads it (`GET`/`PATCH chats/:id/queue/shared`).
 * Devices send its rows as ordinary sends. What a client must do:
 *
 * - Write the whole document at the revision it read. A 409 means another
 *   device or Cloud wrote first: reread, apply the change to that, write again.
 *   Never write back a list kept from before.
 * - Send a row with the row's id as the run id. The accepted run takes the row
 *   out; a send refused as "Run id already used" means another device sent it.
 * - A send or Resume writes `paused: false`. Cloud pauses it itself, once, when
 *   a turn fails (not for its own interruptions) or is stopped.
 * - `model` is the catalog key, which every platform resolves.
 * - Images are uploaded when queued (`POST cloud/attachments`) and read back
 *   and inlined at send time; documents are the `cloud/documents` references
 *   a send already carries.
 *
 * Who uses it is decided per account (`GET cloud/history/shared-queue-access`),
 * so every device of an account agrees; the rest keep their own queue.
 */
export const SHARED_QUEUE_MAX_ROWS = 50
/** A whole document: 50 rows, prompts of any length a send allows, attachments as references. */
export const SHARED_QUEUE_BODY_MAX = 2 * 1024 * 1024

export const sharedQueueRowSchema = z.object({
  /** The run id the row is sent as. */
  id: z.string().regex(/^[a-zA-Z0-9_-]{1,120}$/),
  prompt: z.string().max(CLOUD_PROMPT_MAX_CHARS),
  model: z.string().max(200),
  /** The composer mode it is sent in (build, plan, mission, chat). */
  mode: z.string().max(20),
  effort: z.string().max(30).optional(),
  serviceTier: z.enum(['fast', 'ultrafast']).optional(),
  /** Images, uploaded when queued: a row carries references, never bytes. */
  attachments: z.array(chatAttachmentSchema).max(CHAT_ATTACHMENT_MAX_COUNT).optional(),
  documents: z.array(cloudDocumentSchema).max(CLOUD_DOCUMENT_MAX_COUNT).optional(),
  /** The open artifact's view when queued (web): "this slide" means what was on screen then. */
  artifactContext: artifactViewContextSchema.optional(),
  /** Epoch ms. */
  createdAt: z.number(),
})
  // An unknown field is refused, not dropped: inline image bytes must never reach the document.
  .strict()

/** The document; a device writes it with the revision it read. */
export const sharedQueueSchema = z.object({
  revision: z.number().int().nonnegative(),
  paused: z.boolean(),
  items: z.array(sharedQueueRowSchema).max(SHARED_QUEUE_MAX_ROWS),
}).strict()

export type SharedQueueRow = z.infer<typeof sharedQueueRowSchema>
export type SharedQueue = z.infer<typeof sharedQueueSchema>
