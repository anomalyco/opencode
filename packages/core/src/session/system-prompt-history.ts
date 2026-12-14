export * as SystemPromptHistory from "./system-prompt-history.js"

import { and, asc, desc, eq, inArray } from "drizzle-orm"
import { Effect } from "effect"
import { Hash } from "@opencode/util/hash"
import type { Database } from "../database/database.js"
import type { SessionSchema } from "./schema.js"
import type { SessionMessage } from "./message.js"
import { SessionSystemPromptTable } from "./sql.js"

// Run inside the Step.Started commit. This is local export data, not another message or a bus event.
export function capture(
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
  parts: readonly string[],
) {
  return Effect.fnUntraced(function* (seq: number) {
    const hash = Hash.sha256(JSON.stringify(parts))
    const last = yield* db
      .select({ hash: SessionSystemPromptTable.hash })
      .from(SessionSystemPromptTable)
      .where(eq(SessionSystemPromptTable.session_id, sessionID))
      .orderBy(desc(SessionSystemPromptTable.seq))
      .limit(1)
      .get()
      .pipe(Effect.orDie)
    if (last?.hash === hash) return
    yield* db
      .insert(SessionSystemPromptTable)
      .values({ session_id: sessionID, message_id: messageID, seq, hash, parts })
      .run()
      .pipe(Effect.orDie)
  })
}

export const list = Effect.fnUntraced(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
  ids: readonly SessionMessage.ID[],
) {
  if (!ids.length) return []
  // Bound SQL parameters for full exports; paged exports only read this page's prompts.
  const page = ids.length <= 500
  const recorded = yield* db
    .select({ messageID: SessionSystemPromptTable.message_id, parts: SessionSystemPromptTable.parts })
    .from(SessionSystemPromptTable)
    .where(
      and(
        eq(SessionSystemPromptTable.session_id, sessionID),
        page ? inArray(SessionSystemPromptTable.message_id, ids) : undefined,
      ),
    )
    .orderBy(asc(SessionSystemPromptTable.seq))
    .all()
    .pipe(Effect.orDie)
  if (page) return recorded
  const included = new Set(ids)
  return recorded.filter((prompt) => included.has(prompt.messageID))
})
