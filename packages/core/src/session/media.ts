export * as SessionMedia from "./media.js"

import { and, asc, eq, inArray, lt, or, sql } from "drizzle-orm"
import type { SQLiteColumn } from "drizzle-orm/sqlite-core"
import { Cause, Effect, Schema } from "effect"
import { isSqlError } from "effect/sql/SqlError"
import type { Attachment } from "@opencode/schema/prompt"
import type { Session } from "@opencode/schema/session"
import type { SessionMedia } from "@opencode/schema/session-media"
import {
  fileURL,
  locationPath,
  mediaKind,
  mediaMime,
  mentionedVideos,
  pathFlavor,
  PLAYABLE_EXTENSION,
} from "@opencode/util/media"
import { Database } from "../database/database.js"
import { Environment } from "../environment/index.js"
import { FileSystem } from "../filesystem.js"
import { Instance } from "../instance/service.js"
import { RelativePath } from "../schema.js"
import { SessionBlob } from "./blob.js"
import { SessionHistory } from "./history.js"
import { SessionInbox } from "./inbox.js"
import type { SessionMessage } from "./message.js"
import { SessionMessageTable, SessionPartTable } from "./sql.js"
import { SessionStored } from "./stored.js"

/**
 * Every image and video the transcript shows, in order, as `collectSessionMedia` in the TUI collects them: user
 * attachments, tool file content, finished image generation notices, and the existing videos a finished reply names.
 * Nothing at or after a staged revert counts, nor a queued prompt. Rows that can hold none are skipped in SQLite
 * before any is decoded, and inline files are described by their hash instead of their bytes.
 */
export const list = Effect.fn("SessionMedia.list")(function* (session: Session.Info) {
  const { db } = yield* Database.Service
  const instances = yield* Instance.Service
  const revert = session.revert
  // One snapshot, so a prompt delivered meanwhile is read from either the messages or the inbox. DEFERRED takes no
  // write lock.
  const read = yield* db
    .transaction(
      () =>
        Effect.gen(function* () {
          const boundary = revert
            ? yield* db
                .select({ seq: SessionMessageTable.seq })
                .from(SessionMessageTable)
                .where(
                  and(eq(SessionMessageTable.session_id, session.id), eq(SessionMessageTable.id, revert.messageID)),
                )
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
                    or(
                      sql`instr(${SessionMessageTable.data}, '"generate_image"')`,
                      sql`instr(${SessionMessageTable.data}, '"experimental_image_generate"')`,
                    ),
                  ),
                  and(
                    eq(SessionMessageTable.type, "assistant"),
                    // Rows written before parts were split keep their content inline.
                    or(
                      file(SessionMessageTable.data),
                      video(SessionMessageTable.data),
                      inArray(SessionMessageTable.id, parts),
                    ),
                  ),
                ),
              ),
            )
            .orderBy(asc(SessionMessageTable.seq))
            .all()
            .pipe(Effect.orDie)
          return {
            messages: yield* SessionHistory.decodeMessageRowsWithRefs(db, rows),
            // The transcript shows steered prompts before delivery, and a staged revert hides them with everything
            // after it.
            pending: revert
              ? []
              : (yield* SessionInbox.listWithRefs(db, session.id)).filter((item) => item.delivery === "steer"),
          }
        }),
      { behavior: "deferred" },
    )
    .pipe(Effect.catchIf(isSqlError, Effect.die))
  const directory = session.location.directory
  const texts = read.messages.flatMap((message) =>
    message.type === "assistant" && message.time.completed !== undefined
      ? message.content.flatMap((part) =>
          part.type === "text" && PLAYABLE_EXTENSION.test(part.text) ? [part.text] : [],
        )
      : [],
  )
  // Only a reply that names a video starts the Location to check it; one that can't start, as when its directory is
  // gone, has none.
  const videos =
    texts.length === 0
      ? { found: new Set<string>() }
      : yield* existing(texts, directory).pipe(
          instances.provide(session),
          Effect.catchCause((cause) =>
            Cause.hasInterrupts(cause) ? Effect.interrupt : Effect.succeed({ found: new Set<string>() }),
          ),
        )
  return [
    ...read.messages.flatMap((message) => {
      if (message.type === "user") return userMedia(message.id, message.files ?? [])
      if (message.type === "synthetic") return generated(message.id, message.text, message.metadata)
      if (message.type === "assistant") return assistantMedia(message, directory, videos)
      return []
    }),
    ...read.pending
      .flatMap((item) => {
        if (item.type === "user") return userMedia(item.id, item.payload.files ?? [])
        if (item.type === "synthetic") return generated(item.id, item.payload.text, item.payload.metadata)
        return []
      })
      .map((item) => ({ ...item, pending: true })),
  ]
})

type Videos = { readonly home?: string; readonly found: ReadonlySet<string> }

/**
 * The files `texts` name that exist. Only a file inside the session's directory is checked, as the file routes confine
 * reads to it, and each once.
 */
const existing = Effect.fnUntraced(function* (texts: ReadonlyArray<string>, directory: string) {
  const environment = yield* Environment.Service
  const fs = yield* FileSystem.Service
  const home = environment.home ? yield* environment.home.pipe(Effect.orElseSucceed(() => undefined)) : undefined
  const files = new Set(texts.flatMap((text) => mentionedVideos(text, directory, home).map((video) => video.file)))
  const found = yield* Effect.filter(
    files,
    (file) => {
      const relative = locationPath(file, directory)
      if (relative === undefined) return Effect.succeed(false)
      // A path the filesystem rejects, as one too long or unreadable, fails as a defect, and names no file either.
      return fs.read({ path: RelativePath.make(relative) }).pipe(
        Effect.as(true),
        Effect.catchCause((cause) => (Cause.hasInterrupts(cause) ? Effect.interrupt : Effect.succeed(false))),
      )
    },
    { concurrency: 8 },
  )
  return { home, found: new Set(found) } satisfies Videos
})

const file = (data: SQLiteColumn) => sql`instr(${data}, '"type":"file"')`
// LIKE folds ASCII case, as the TUI matches `.MP4` too.
const video = (data: SQLiteColumn) => sql`(${data} like '%.mp4%' or ${data} like '%.mov%' or ${data} like '%.m4v%')`
const isRef = Schema.is(SessionStored.Ref)

function assistantMedia(message: SessionMessage.Assistant, directory: string, videos: Videos) {
  const texts = message.content.filter((part) => part.type === "text")
  // A file the reply names again keeps its first tile.
  const named = new Set<string>()
  return message.content.flatMap((part): SessionMedia.Item[] => {
    if (part.type === "tool" && (part.state.status === "completed" || part.state.status === "error"))
      return (part.state.content ?? []).flatMap((content, index) =>
        content.type === "file" &&
        ((content.uri.startsWith("data:") && !content.uri.endsWith(",")) || isRef(content.uri))
          ? media(`${message.id}:tool:${part.id}:${index}`, message.id, content.mime, content.uri, content.name)
          : [],
      )
    // Text is read once the reply is finished, not while it streams.
    if (part.type !== "text" || message.time.completed === undefined) return []
    return mentionedVideos(part.text, directory, videos.home).flatMap((video, index) => {
      if (named.has(video.file)) return []
      named.add(video.file)
      if (!videos.found.has(video.file)) return []
      return [
        {
          id: `${message.id}:text:${texts.indexOf(part)}:${index}`,
          messageID: message.id,
          kind: "video",
          mime: video.mime,
          name: pathFlavor(video.file).basename(video.file),
          uri: fileURL(video.file),
        },
      ]
    })
  })
}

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

// The metadata's path lacks the extension; the notice names the saved file, a POSIX or Windows server path. The tool
// was named `experimental_image_generate` before `generate_image`.
function generated(
  messageID: SessionMedia.Item["messageID"],
  text: string,
  metadata: Readonly<Record<string, unknown>> | undefined,
): SessionMedia.Item[] {
  if (metadata?.source !== "generate_image" && metadata?.source !== "experimental_image_generate") return []
  if (metadata.state !== "completed") return []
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

// An inline file's bytes stay out of the list: the client reads them from the message, and dedupes by the hash of a
// base64 payload, the one a `media:` ref to the same bytes names.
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
      contentHash: /^data:[^,]*;base64,/i.test(uri)
        ? SessionBlob.hashBytes(Buffer.from(uri.slice(uri.indexOf(",") + 1), "base64"))
        : undefined,
    },
  ]
}
