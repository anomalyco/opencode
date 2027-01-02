export * as SessionTransfer from "./transfer.js"

import { SessionTransfer } from "@opencode/schema/session-transfer"
import { SessionError } from "@opencode/schema/session-error"
import { Tool } from "@opencode/schema/tool"
import { Skill } from "@opencode/schema/skill"
import { eq, inArray } from "drizzle-orm"
import { Clock, Context, DateTime, Effect, Layer, Schema } from "effect"
import { map } from "effect/Array"
import path from "path"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { App } from "../app.js"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { DatabaseBatch } from "../database/batch.js"
import { Instance } from "../instance/service.js"
import { Location } from "../location.js"
import { Project } from "../project.js"
import { upsertProject } from "../project/sql.js"
import { AbsolutePath, RelativePath } from "../schema.js"
import { Session } from "../session.js"
import { Slug } from "../util/slug.js"
import { SessionBlob } from "./blob.js"
import { SessionEvent } from "./event.js"
import { SessionMessage } from "./message.js"
import { SessionProjector } from "./projector.js"
import { SessionMessageTable, SessionTable } from "./sql.js"

export const Data = SessionTransfer.Data
export type Data = SessionTransfer.Data

export class ImportConflictError extends Schema.TaggedError<ImportConflictError>()(
  "SessionTransfer.ImportConflictError",
  { sessionID: Session.ID },
) {}

/** Some imported message IDs are already taken or repeat in the payload; the destination session row was never created. */
export class MessageConflictError extends Schema.TaggedError<MessageConflictError>()(
  "SessionTransfer.MessageConflictError",
  { sessionID: Session.ID },
) {}

export interface Interface {
  readonly export: (input: {
    sessionID: Session.ID
    sanitize?: boolean
  }) => Effect.Effect<Data, Session.NotFoundError | Session.MessageDecodeError>
  readonly import: (input: {
    data: Data
    location: Location.Ref
  }) => Effect.Effect<Session.Info, ImportConflictError | MessageConflictError | Session.NotFoundError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionTransfer") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const app = yield* App.Service
    const bus = yield* Bus.Service
    const { db } = yield* Database.Service
    const instances = yield* Instance.Service
    const projects = yield* Project.Service
    const sessions = yield* Session.Service
    const encodeMessage = Schema.encodeSync(SessionMessage.Info)

    return Service.of({
      export: Effect.fn("SessionTransfer.export")(function* (input) {
        const data = {
          info: yield* sessions.get(input.sessionID),
          messages: (yield* sessions.messages({ sessionID: input.sessionID, order: "asc" })).filter(isSettled),
        }
        return input.sanitize ? sanitize(data) : data
      }),
      import: Effect.fn("SessionTransfer.import")(function* (input) {
        const sessionID = input.data.info.id
        const recorded = yield* db
          .select({ id: SessionTable.id })
          .from(SessionTable)
          .where(eq(SessionTable.id, sessionID))
          .get()
          .pipe(Effect.orDie)
        if (recorded) return yield* new ImportConflictError({ sessionID })
        const settled = input.data.messages.filter(isSettled)
        const messageIDs = settled.map((message) => message.id)
        if (new Set(messageIDs).size !== messageIDs.length)
          return yield* new MessageConflictError({ sessionID })
        for (const batch of batches(messageIDs)) {
          const taken = yield* db
            .select({ id: SessionMessageTable.id })
            .from(SessionMessageTable)
            .where(inArray(SessionMessageTable.id, batch))
            .get()
            .pipe(Effect.orDie)
          if (taken) return yield* new MessageConflictError({ sessionID })
        }
        if (input.data.info.parentID) yield* sessions.get(input.data.info.parentID)
        const project = yield* projects.resolve(input.location.directory, {
          local: input.location.workspaceID === undefined,
          workspaceID: input.location.workspaceID,
        })
        yield* upsertProject(db, project, input.location.workspaceID === undefined).pipe(Effect.orDie)
        const importedAt = yield* Clock.currentTimeMillis
        const subpath = RelativePath.make(
          path.relative(project.directory, input.location.directory).replaceAll("\\", "/"),
        )
        const messages = settled.map((message, index) => {
          const encoded = encodeMessage(message)
          const { id: _, type, ...data } = encoded
          return {
            id: message.id,
            session_id: sessionID,
            type,
            seq: index + 1,
            time_created: DateTime.toEpochMillis(message.time.created),
            data,
          }
        })
        // Only inline media the import carries becomes blobs, and only its blobs get refs: refs it carried in
        // could otherwise keep or expose blobs it never held. The destination's config is loaded only when needed.
        const split = messages.map((message) => SessionBlob.split(message.data))
        const media =
          split.some((row) => row.moved) &&
          (yield* SessionBlob.enabledFor(instances, {
            ...input.data.info,
            projectID: project.id,
            location: input.location,
            subpath,
          }))
        // Staged before the transaction, so its write lock isn't held while every file is written.
        if (media) yield* Effect.forEach(split, (row) => SessionBlob.save(row.blobs), { discard: true })
        yield* bus
          .publish(
            SessionEvent.Created,
            {
              sessionID,
              parentID: input.data.info.parentID,
              slug: Slug.create(),
              version: app.version,
              projectID: project.id,
              location: input.location,
              subpath,
              title: input.data.info.title,
              agent: input.data.info.agent,
              model: input.data.info.model,
              metadata: input.data.info.metadata,
              permissions: input.data.info.permissions,
            },
            {
              location: input.location,
              commit: (seq) =>
                Effect.gen(function* () {
                  if (messages.length > 0) {
                    if (media) yield* Effect.forEach(split, (row) => SessionBlob.save(row.blobs), { discard: true })
                    const stored = media
                      ? messages.map((message, i) => ({ ...message, data: split[i]!.data }))
                      : messages
                    for (const batch of DatabaseBatch.insertBatches(SessionMessageTable, stored))
                      yield* db.insert(SessionMessageTable).values(batch).run().pipe(Effect.orDie)
                    if (media)
                      yield* Effect.forEach(
                        stored,
                        (message, i) =>
                          SessionBlob.recordRefs(
                            db,
                            { sessionID, messageID: message.id, seq: message.seq },
                            message.data,
                            new Set(split[i]!.blobs.map((blob) => blob.hash)),
                          ),
                        { discard: true },
                      )
                    yield* Bus.reserveSequence(db, sessionID, seq + messages.length)
                  }
                  yield* db
                    .update(SessionTable)
                    .set({
                      fork_session_id: input.data.info.fork?.sessionID ?? null,
                      fork_boundary: input.data.info.fork?.boundary ?? null,
                      cost: input.data.info.cost,
                      tokens_input: input.data.info.tokens.input,
                      tokens_output: input.data.info.tokens.output,
                      tokens_reasoning: input.data.info.tokens.reasoning,
                      tokens_cache_read: input.data.info.tokens.cache.read,
                      tokens_cache_write: input.data.info.tokens.cache.write,
                      time_created: DateTime.toEpochMillis(input.data.info.time.created),
                      time_updated: importedAt,
                      time_busy:
                        input.data.info.time.idle && input.data.info.time.busy
                          ? Math.min(
                              DateTime.toEpochMillis(input.data.info.time.idle),
                              DateTime.toEpochMillis(input.data.info.time.busy),
                            )
                          : null,
                      time_idle: input.data.info.time.idle ? DateTime.toEpochMillis(input.data.info.time.idle) : null,
                      time_viewed:
                        input.data.info.time.idle && input.data.info.time.viewed
                          ? Math.min(
                              DateTime.toEpochMillis(input.data.info.time.idle),
                              DateTime.toEpochMillis(input.data.info.time.viewed),
                            )
                          : null,
                      idle_outcome: input.data.info.time.idle ? (input.data.info.outcome ?? null) : null,
                      time_archived: input.data.info.time.archived
                        ? DateTime.toEpochMillis(input.data.info.time.archived)
                        : null,
                    })
                    .where(eq(SessionTable.id, sessionID))
                    .run()
                    .pipe(Effect.orDie)
                }),
            },
          )
          .pipe(
            Effect.catchDefect((defect) =>
              defect instanceof SessionProjector.SessionAlreadyProjected
                ? Effect.fail(new ImportConflictError({ sessionID }))
                : Effect.die(defect),
            ),
          )
        return yield* sessions.get(sessionID).pipe(Effect.orDie)
      }),
    })
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [App.node, Bus.node, Database.node, Instance.node, Project.node, Session.node],
})

function isSettled(message: SessionMessage.Info) {
  if (message.type === "assistant") return message.time.completed !== undefined
  if (message.type === "shell" || message.type === "compaction") return message.status !== "running"
  return true
}

function batches<T>(items: T[]) {
  return Array.from({ length: Math.ceil(items.length / 500) }, (_, index) => items.slice(index * 500, (index + 1) * 500))
}

function redact(kind: string, id: string, value: string) {
  return value.trim() ? `[redacted:${kind}:${id}]` : value
}

function metadata(kind: string, id: string, value: Readonly<Record<string, unknown>> | undefined) {
  if (!value) return value
  return Object.keys(value).length > 0 ? { redacted: `${kind}:${id}` } : value
}

function sanitize(data: Data): Data {
  return {
    info: {
      ...data.info,
      title: data.info.title === undefined ? undefined : redact("session-title", data.info.id, data.info.title),
      metadata:
        data.info.metadata && Object.keys(data.info.metadata).length > 0
          ? { redacted: `session-metadata:${data.info.id}` }
          : data.info.metadata,
      location: {
        ...data.info.location,
        directory: AbsolutePath.make(`/${redact("session-directory", data.info.id, data.info.location.directory)}`),
      },
      revert: data.info.revert
        ? {
            ...data.info.revert,
            files: data.info.revert.files?.map((file, index) => ({
              ...file,
              file: redact("revert-file", String(index), file.file),
              patch: redact("revert-patch", String(index), file.patch),
            })),
          }
        : undefined,
    },
    messages: data.messages.map(sanitizeMessage),
  }
}

function sanitizeMessage(message: SessionMessage.Info): SessionMessage.Info {
  const meta = metadata("message-metadata", message.id, message.metadata)
  if (message.type === "user")
    return {
      ...message,
      metadata: meta,
      text: redact("text", message.id, message.text),
      files: message.files?.map((file, index) => ({
        ...file,
        data: "",
        source: { type: "inline" },
        name: file.name === undefined ? undefined : redact("file-name", String(index), file.name),
        description:
          file.description === undefined ? undefined : redact("file-description", String(index), file.description),
        mention: file.mention
          ? { ...file.mention, text: redact("file-mention", String(index), file.mention.text) }
          : undefined,
      })),
      agents: message.agents?.map((agent, index) => ({
        ...agent,
        name: redact("agent-name", String(index), agent.name),
        mention: agent.mention
          ? { ...agent.mention, text: redact("agent-mention", String(index), agent.mention.text) }
          : undefined,
      })),
      skills: message.skills?.map((skill, index) => ({
        ...skill,
        name: Skill.Name.make(redact("skill-name", String(index), skill.name)),
        text: skill.text === undefined ? undefined : redact("skill", String(index), skill.text),
        mention: skill.mention
          ? { ...skill.mention, text: redact("skill-mention", String(index), skill.mention.text) }
          : undefined,
      })),
    }
  if (message.type === "synthetic")
    return {
      ...message,
      metadata: meta,
      text: redact("synthetic", message.id, message.text),
      description:
        message.description === undefined
          ? undefined
          : redact("synthetic-description", message.id, message.description),
    }
  if (message.type === "system")
    return {
      ...message,
      metadata: meta,
      text: redact("system", message.id, message.text),
      description:
        message.description === undefined ? undefined : redact("system-description", message.id, message.description),
    }
  if (message.type === "skill") return { ...message, metadata: meta, text: redact("skill", message.id, message.text) }
  if (message.type === "shell")
    return {
      ...message,
      metadata: meta,
      command: redact("shell-command", message.id, message.command),
      output: message.output
        ? { ...message.output, output: redact("shell-output", message.id, message.output.output) }
        : undefined,
    }
  if (message.type === "assistant")
    return {
      ...message,
      metadata: meta,
      content: message.content.map((content) => {
        if (content.type === "text")
          return {
            ...content,
            text: redact("text", message.id, content.text),
            native: content.native ? { redacted: `text-native:${message.id}` } : undefined,
          }
        if (content.type === "reasoning")
          return {
            ...content,
            text: redact("reasoning", message.id, content.text),
            native: content.native ? { redacted: `reasoning-native:${message.id}` } : undefined,
          }
        return {
          ...content,
          native: content.native ? { redacted: `tool-native:${message.id}` } : undefined,
          state: sanitizeToolState(message.id, content.state),
        }
      }),
      snapshot: message.snapshot
        ? {
            ...message.snapshot,
            files: message.snapshot.files?.map((file, index) =>
              RelativePath.make(redact("snapshot-file", String(index), file)),
            ),
          }
        : undefined,
      native: metadata("assistant-native", message.id, message.native),
      error: message.error ? sanitizeError(message.id, message.error) : undefined,
      retry: message.retry ? { ...message.retry, error: sanitizeError(message.id, message.retry.error) } : undefined,
    }
  if (message.type === "compaction") {
    if (message.status === "failed")
      return {
        ...message,
        metadata: meta,
        error: sanitizeError(message.id, message.error),
      }
    return {
      ...message,
      metadata: meta,
      summary: redact("compaction-summary", message.id, message.summary),
      ...(message.status === "completed" ? { native: metadata("compaction-native", message.id, message.native) } : {}),
    }
  }
  if (message.type === "location-switched")
    return {
      ...message,
      metadata: meta,
      ...sanitizePlacement("location", message.id, message),
      previous: message.previous
        ? { ...message.previous, ...sanitizePlacement("previous-location", message.id, message.previous) }
        : undefined,
    }
  if (message.type === "idle")
    return { ...message, metadata: meta, error: message.error ? sanitizeError(message.id, message.error) : undefined }
  return { ...message, metadata: meta }
}

/** Keeps the type, HTTP status and retry delay, which say what failed without quoting the session. */
function sanitizeError(id: string, error: SessionError.Error): SessionError.Error {
  return {
    ...error,
    message: redact("error-message", id, error.message),
    response: error.response ? { body: redact("error-response", id, error.response.body) } : undefined,
  }
}

function sanitizePlacement(kind: string, id: string, input: { location: Location.Ref; subpath?: RelativePath }) {
  return {
    location: {
      ...input.location,
      directory: AbsolutePath.make(`/${redact(`${kind}-directory`, id, input.location.directory)}`),
    },
    subpath: input.subpath === undefined ? undefined : RelativePath.make(redact(`${kind}-subpath`, id, input.subpath)),
  }
}

function sanitizeToolState(id: string, state: SessionMessage.ToolState): SessionMessage.ToolState {
  if (state.status === "streaming") return { ...state, input: redact("tool-input", id, state.input) }
  if (state.status === "running")
    return {
      ...state,
      input: { redacted: `tool-input:${id}` },
      metadata: { redacted: `tool-metadata:${id}` },
      data: state.data === undefined ? undefined : { redacted: `tool-data:${id}` },
    }
  const meta = state.metadata === undefined ? undefined : { redacted: `tool-metadata:${id}` }
  if (state.status === "completed")
    return {
      ...state,
      input: { redacted: `tool-input:${id}` },
      content: map(state.content, (item) => sanitizeToolContent(id, item)),
      metadata: meta,
    }
  return {
    ...state,
    input: { redacted: `tool-input:${id}` },
    error: sanitizeError(id, state.error),
    content: state.content ? map(state.content, (item) => sanitizeToolContent(id, item)) : undefined,
    metadata: meta,
  }
}

function sanitizeToolContent(id: string, content: Tool.Content): Tool.Content {
  if (content.type === "text") return { ...content, text: redact("tool-output", id, content.text) }
  return {
    ...content,
    uri: redact("tool-file-uri", id, content.uri),
    name: content.name === undefined ? undefined : redact("tool-file-name", id, content.name),
  }
}
