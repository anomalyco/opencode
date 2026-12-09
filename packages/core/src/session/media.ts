export * as SessionMedia from "./media.js"

import { and, asc, eq, inArray, lt, or, sql } from "drizzle-orm"
import type { SQLiteColumn } from "drizzle-orm/sqlite-core"
import { Effect } from "effect"
import type { Attachment } from "@opencode/schema/prompt"
import type { Session } from "@opencode/schema/session"
import type { SessionMedia } from "@opencode/schema/session-media"
import { fileURL, locationPath, mediaKind, mediaMime, mentionedVideos, pathFlavor } from "@opencode/util/media"
import { Database } from "../database/database.js"
import { FileSystem } from "../filesystem.js"
import { RelativePath } from "../schema.js"
import { SessionBlob } from "./blob.js"
import { SessionHistory } from "./history.js"
import { SessionInbox } from "./inbox.js"
import type { SessionMessage } from "./message.js"
import { SessionMessageTable, SessionPartTable } from "./sql.js"

/**
 * Every image and video the transcript shows, in order, as `collectSessionMedia` in the TUI collects them: user
 * attachments, tool file content, finished image generation notices, and the existing videos a finished reply names.
 * Nothing at or after a staged revert counts, nor a queued prompt. Rows that can hold none are skipped in SQLite
 * before any is decoded, and inline files are described by their hash instead of their bytes.
 */
export const list = Effect.fn("SessionMedia.list")(function* (session: Session.Info) {
  const { db } = yield* Database.Service
  const fs = yield* FileSystem.Service
  const revert = session.revert
  const boundary = revert
    ? yield* db
        .select({ seq: SessionMessageTable.seq })
        .from(SessionMessageTable)
        .where(and(eq(SessionMessageTable.session_id, session.id), eq(SessionMessageTable.id, revert.messageID)))
        .get()
        .pipe(Effect.orDie)
    : undefined
  const parts = db
    .select({ id: SessionPartTable.message_id })
    .from(SessionPartTable)
    .where(
      and(
        eq(SessionPartTable.session_id, session.id),
        or(
          and(eq(SessionPartTable.type, "tool"), file(SessionPartTable.data)),
          and(eq(SessionPartTable.type, "text"), video(SessionPartTable.data)),
        ),
      ),
    )
  const rows = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, session.id),
        // As in the transcript, a revert whose message is gone hides no message.
        boundary ? lt(SessionMessageTable.seq, boundary.seq) : undefined,
        or(
          and(eq(SessionMessageTable.type, "user"), sql`instr(${SessionMessageTable.data}, '"files":[{')`),
          and(
            eq(SessionMessageTable.type, "synthetic"),
            sql`instr(${SessionMessageTable.data}, '"experimental_image_generate"')`,
          ),
          and(
            eq(SessionMessageTable.type, "assistant"),
            // Rows written before parts were split keep their content inline.
            or(file(SessionMessageTable.data), video(SessionMessageTable.data), inArray(SessionMessageTable.id, parts)),
          ),
        ),
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  const messages = yield* SessionHistory.decodeMessageRowsWithRefs(db, rows)
  // The transcript shows steered prompts before delivery, and a staged revert hides them with everything after it.
  const pending = revert
    ? []
    : (yield* SessionInbox.listWithRefs(db, session.id)).filter((item) => item.delivery === "steer")
  const directory = session.location.directory
  // Only a file inside the session's directory is checked, as the file routes confine reads to it.
  const exists = (file: string) => {
    const relative = locationPath(file, directory)
    return relative === undefined
      ? Effect.succeed(false)
      : fs.read({ path: RelativePath.make(relative) }).pipe(
          Effect.as(true),
          Effect.orElseSucceed(() => false),
        )
  }
  const assistantMedia = Effect.fnUntraced(function* (message: SessionMessage.Assistant) {
    const texts = message.content.filter((part) => part.type === "text")
    // A file the reply names again keeps its first tile.
    const named = new Set<string>()
    const items: SessionMedia.Item[] = []
    for (const part of message.content) {
      if (part.type === "tool" && (part.state.status === "completed" || part.state.status === "error"))
        items.push(
          ...(part.state.content ?? []).flatMap((content, index) =>
            content.type === "file" &&
            ((content.uri.startsWith("data:") && !content.uri.endsWith(",")) || content.uri.startsWith("media:"))
              ? media(`${message.id}:tool:${part.id}:${index}`, message.id, content.mime, content.uri, content.name)
              : [],
          ),
        )
      // Text is read once the reply is finished, not while it streams.
      if (part.type !== "text" || message.time.completed === undefined) continue
      for (const [index, video] of mentionedVideos(part.text, directory).entries()) {
        if (named.has(video.file)) continue
        named.add(video.file)
        if (!(yield* exists(video.file))) continue
        items.push({
          id: `${message.id}:text:${texts.indexOf(part)}:${index}`,
          messageID: message.id,
          kind: "video",
          mime: video.mime,
          name: pathFlavor(video.file).basename(video.file),
          uri: fileURL(video.file),
        })
      }
    }
    return items
  })
  const items: SessionMedia.Item[] = []
  for (const message of messages) {
    if (message.type === "user") items.push(...userMedia(message.id, message.files ?? []))
    if (message.type === "synthetic") items.push(...generated(message.id, message.text, message.metadata))
    if (message.type === "assistant") items.push(...(yield* assistantMedia(message)))
  }
  for (const item of pending) {
    if (item.type === "user") items.push(...userMedia(item.id, item.payload.files ?? []))
    if (item.type === "synthetic") items.push(...generated(item.id, item.payload.text, item.payload.metadata))
  }
  return items
})

const file = (data: SQLiteColumn) => sql`instr(${data}, '"type":"file"')`
// LIKE folds ASCII case, as the TUI matches `.MP4` too.
const video = (data: SQLiteColumn) => sql`(${data} like '%.mp4%' or ${data} like '%.mov%' or ${data} like '%.m4v%')`

/** A user message's images and videos, each visible image once, as `deduplicateVisibleImages` keeps them. */
function userMedia(messageID: SessionMedia.Item["messageID"], files: ReadonlyArray<Attachment>) {
  const seen = new Set<string>()
  return files.flatMap((file, index) => {
    const payload = "uri" in file ? file.uri : file.data
    if (file.mime.startsWith("image/") && file.source.type === "inline" && file.mention?.text) {
      const key = JSON.stringify([file.mime, file.name ?? null, file.description ?? null, file.mention.text, payload])
      if (seen.has(key)) return []
      seen.add(key)
    }
    const source = file.source.type === "uri" && /^file:/i.test(file.source.uri) ? file.source.uri : undefined
    return media(
      `${messageID}:file:${index}`,
      messageID,
      file.mime,
      "uri" in file ? file.uri : `data:${file.mime};base64,${file.data}`,
      file.name,
      source,
    )
  })
}

// The metadata's path lacks the extension; the notice names the saved file, a POSIX or Windows server path.
function generated(
  messageID: SessionMedia.Item["messageID"],
  text: string,
  metadata: Readonly<Record<string, unknown>> | undefined,
): SessionMedia.Item[] {
  if (metadata?.source !== "experimental_image_generate" || metadata.state !== "completed") return []
  const file = /Saved image: (.+) \([^()\r\n]+\)\./.exec(text)?.[1]
  if (!file || !/^(?:\/|[a-z]:[\\/])/i.test(file)) return []
  return [
    {
      id: `${messageID}:generated`,
      messageID,
      kind: "image",
      mime: mediaMime(file) ?? "image/png",
      name: pathFlavor(file).basename(file),
      uri: fileURL(file),
    },
  ]
}

// An inline file's bytes stay out of the list: the client reads them from the message, and dedupes by their hash.
function media(
  id: string,
  messageID: SessionMedia.Item["messageID"],
  mime: string,
  uri: string,
  name?: string,
  source?: string,
): SessionMedia.Item[] {
  const kind = mediaKind(mime, name)
  if (kind === "other") return []
  const inline = uri.startsWith("data:")
  return [
    {
      id,
      messageID,
      kind,
      mime,
      name,
      source,
      uri: inline ? undefined : uri,
      contentHash: inline ? SessionBlob.hashBytes(Buffer.from(uri.slice(uri.indexOf(",") + 1), "base64")) : undefined,
    },
  ]
}
