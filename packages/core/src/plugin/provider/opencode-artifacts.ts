export * as OpencodeArtifacts from "./opencode-artifacts.js"

import { createHash } from "node:crypto"
import type { ArtifactPublishInput } from "@opencode/plugin/effect/artifact"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { Progress } from "@opencode/schema/job"
import { Session } from "@opencode/schema/session"
import { Duration, Effect, Ref, Schema, Semaphore } from "effect"
import { type HttpClient, HttpClientResponse } from "effect/http"
import { ArtifactProgress } from "../../artifact/progress.js"
import { ConsoleAccess } from "../../console-access.js"
import type { Credential } from "../../credential.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { OpencodeWatches } from "./opencode-watches.js"

/** The `GET /api/v2/config` response header Console sends while the caller may share artifacts. */
export const header = "x-opencode-artifacts"
export const REQUEST_TIMEOUT = Duration.seconds(60)
export const TRANSFER_TIMEOUT = Duration.minutes(2)
export const TRANSFER_BYTES_PER_SECOND = 64 * 1024

/** A small transfer gets a base window; larger ones get time proportional to their bytes at 64 KiB/s. */
export function transferTimeout(bytes: number) {
  return Duration.sum(TRANSFER_TIMEOUT, Duration.seconds(Math.ceil(bytes / TRANSFER_BYTES_PER_SECOND)))
}
const providerID = "console"

type Connection = NonNullable<Effect.Success<ReturnType<Context["integration"]["connection"]["active"]>>>

const Prepared = Schema.Struct({ missing: Schema.Array(Schema.String) })
const Published = Schema.Struct({ url: Schema.String })
const Files = Schema.Struct({
  revision: Schema.Number,
  files: Schema.Array(
    Schema.Struct({ path: Schema.String, sha256: Schema.String, text: Schema.optional(Schema.String) }),
  ),
})
const Problem = Schema.Struct({ message: Schema.optional(Schema.String), owner: Schema.optional(Schema.String) })

/**
 * The `console` artifact provider for one Location, the default while `sync` is given the Console connection that may
 * share. While event watches run (`wakes`), publishing makes the session watch the artifact's comments: a subagent's
 * root session, the one a person talks to.
 */
export const make = Effect.fnUntraced(function* (ctx: Context, http: HttpClient.HttpClient) {
  let current: { readonly connection: Connection; readonly wakes: boolean } | undefined
  // Console names an artifact by slug; it comes from the title once, so a retitled update stays the same artifact.
  const slugKey = (id: string) => `artifact-slug:${id}`

  yield* ctx.experimental.artifact.transform((editor) => {
    if (!current) return
    const connection = current.connection
    const wakes = current.wakes
    // Uploads only the files Console doesn't store yet, then publishes them as the artifact `slug`.
    const publish = Effect.fnUntraced(function* (slug: string, input: ArtifactPublishInput, replace: boolean) {
      // Console opens an artifact at its root index.html or index.md, so refuse any other entry before uploading.
      if (input.entry !== "index.html" && input.entry !== "index.md")
        return yield* Effect.fail(
          new Error(`OpenCode Console opens artifacts at index.html or index.md, not ${input.entry}`),
        )
      const files = Object.entries(input.assets).map(([path, file]) => ({
        path,
        bytes: file.bytes,
        sha256: createHash("sha256").update(file.bytes).digest("hex"),
      }))
      const totalBytes = files.reduce((total, file) => total + file.bytes.length, 0)
      const deadline = transferTimeout(totalBytes)
      const state = yield* Ref.make<PublishState>({
        phase: "preparing",
        files: 0,
        totalFiles: files.length,
        bytes: 0,
        totalBytes,
      })
      const progress = yield* Semaphore.make(1)
      const timedOut = (limit: Duration.Duration) =>
        Ref.get(state).pipe(Effect.flatMap((current) => Effect.fail(new Error(timeoutMessage(limit, current)))))
      yield* ArtifactProgress.report({
        phase: "preparing",
        message: `Preparing upload of ${files.length} file${files.length === 1 ? "" : "s"} (${formatSize(totalBytes)})`,
      })
      const publishOnce = Effect.gen(function* () {
        const send = yield* sender(ctx, http, connection, slug)
        const prepared = yield* send("POST", "/api/artifacts/prepare", {
          slug,
          files: files.map((file) => ({ path: file.path, sha256: file.sha256, bytes: file.bytes.length })),
          ...(replace ? { replace } : {}),
        }).pipe(
          Effect.flatMap(HttpClientResponse.schemaBodyJson(Prepared)),
          Effect.timeoutOrElse({ duration: REQUEST_TIMEOUT, orElse: () => timedOut(REQUEST_TIMEOUT) }),
        )
        const sessionID =
          wakes && input.sessionID
            ? yield* OpencodeWatches.rootSession(ctx, Session.ID.make(input.sessionID))
            : undefined
        const missing = new Set(prepared.missing)
        // Files with the same bytes upload once.
        const uploads = Array.from(
          new Map(files.filter((file) => missing.has(file.sha256)).map((file) => [file.sha256, file.bytes])),
        )
        const uploadBytes = uploads.reduce((total, [, bytes]) => total + bytes.length, 0)
        yield* progress.withPermit(
          Ref.set(state, {
            phase: uploads.length > 0 ? "uploading" : "publishing",
            files: 0,
            totalFiles: uploads.length,
            bytes: 0,
            totalBytes: uploadBytes,
          } satisfies PublishState).pipe(
            Effect.andThen(
              uploads.length > 0
                ? ArtifactProgress.report(uploadProgress(0, uploads.length, 0, uploadBytes))
                : ArtifactProgress.report(publishingProgress),
            ),
          ),
        )
        yield* Effect.forEach(
          uploads,
          ([sha256, bytes]) =>
            send("PUT", `/api/artifacts/blobs/${sha256}`, bytes).pipe(
              Effect.timeoutOrElse({
                duration: transferTimeout(bytes.length),
                orElse: () => timedOut(transferTimeout(bytes.length)),
              }),
              Effect.andThen(
                progress.withPermit(
                  Ref.updateAndGet(state, (current) => ({
                    ...current,
                    files: current.files + 1,
                    bytes: current.bytes + bytes.length,
                  })).pipe(
                    Effect.flatMap((current) =>
                      ArtifactProgress.report(
                        uploadProgress(current.files, current.totalFiles, current.bytes, current.totalBytes),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          { concurrency: 4, discard: true },
        )
        yield* progress.withPermit(
          Ref.update(state, (current) => ({ ...current, phase: "publishing" as const })).pipe(
            Effect.andThen(ArtifactProgress.report(publishingProgress)),
          ),
        )
        return yield* send("PUT", `/api/artifacts/${slug}`, {
          title: input.title.slice(0, 200).trim(),
          files: files.map((file) => ({ path: file.path, sha256: file.sha256 })),
          ...(replace ? { replace } : {}),
          ...(sessionID ? { sessionID } : {}),
        }).pipe(
          Effect.flatMap(HttpClientResponse.schemaBodyJson(Published)),
          Effect.timeoutOrElse({ duration: REQUEST_TIMEOUT, orElse: () => timedOut(REQUEST_TIMEOUT) }),
        )
      }).pipe(Effect.scoped)
      return yield* publishOnce.pipe(Effect.timeoutOrElse({ duration: deadline, orElse: () => timedOut(deadline) }))
    }, Effect.scoped)
    const slugOf = (id: string) =>
      ctx.storage
        .get(slugKey(id))
        .pipe(
          Effect.flatMap((slug) =>
            typeof slug === "string"
              ? Effect.succeed(slug)
              : Effect.fail(new Error(`No OpenCode Console artifact for ${id}`)),
          ),
        )

    editor.add({
      id: providerID,
      name: "OpenCode Console",
      capabilities: ["static"],
      audiences: ["private"],
      defaultAudience: "private",
      prompt:
        "Artifacts are private pages the workspace's members open and comment on inside OpenCode Console. Each needs an index.html or index.md at its root." +
        (wakes ? " Comments wake this session." : ""),
      destination: () => ctx.integration.connection.resolve(connection).pipe(Effect.flatMap(workspaceOf)),
      create: (input) =>
        Effect.gen(function* () {
          // A suffix from the ID, so two artifacts with one title never publish over each other.
          const slug = `${slugify(input.title)?.slice(0, 47).replace(/-+$/, "") ?? "artifact"}-${input.id.slice(-6).toLowerCase()}`
          const published = yield* publish(slug, input, false)
          yield* ctx.storage.set(slugKey(input.id), slug)
          return { url: published.url }
        }),
      // It's the same artifact, so it shares over the name whoever shared it last.
      update: (id, input) =>
        slugOf(id).pipe(
          Effect.flatMap((slug) => publish(slug, input, true)),
          Effect.map((published) => ({ url: published.url })),
        ),
      // Console inlines UTF-8 text files up to a limit; the rest download as blobs of the same revision.
      read: (id) =>
        Effect.gen(function* () {
          const slug = yield* slugOf(id)
          const send = yield* sender(ctx, http, connection, slug)
          const listing = yield* send("GET", `/api/artifacts/${slug}/files`).pipe(
            Effect.flatMap(HttpClientResponse.schemaBodyJson(Files)),
          )
          const files = yield* Effect.forEach(
            listing.files,
            (file) =>
              file.text !== undefined
                ? Effect.succeed([file.path, new TextEncoder().encode(file.text)] as const)
                : send("GET", `/api/artifacts/${slug}/blobs/${file.sha256}?revision=${listing.revision}`).pipe(
                    Effect.flatMap((response) => response.arrayBuffer),
                    Effect.map((bytes) => [file.path, new Uint8Array(bytes)] as const),
                  ),
            { concurrency: 4 },
          )
          return Object.fromEntries(files)
        }).pipe(Effect.scoped),
      delete: (id) =>
        Effect.gen(function* () {
          const slug = yield* slugOf(id)
          const send = yield* sender(ctx, http, connection, slug)
          yield* send("DELETE", `/api/artifacts/${slug}`)
          yield* ctx.storage.remove(slugKey(id))
        }).pipe(Effect.scoped),
    })
    editor.default.set(providerID)
  })

  /** Offers the provider through `connection`, or removes it when it is undefined. */
  const sync = Effect.fnUntraced(function* (connection: Connection | undefined, wakes: boolean) {
    const next = connection && { connection, wakes }
    if (
      IntegrationConnection.key(next?.connection) === IntegrationConnection.key(current?.connection) &&
      next?.wakes === current?.wakes
    )
      return
    current = next
    yield* ctx.experimental.artifact.reload()
  })

  return { sync }
})

/**
 * The Console workspace a credential publishes to: the one its sign-in chose, or for an API key, which names none, a
 * fingerprint of the key. Another Console server is named too.
 */
function workspaceOf(credential: Credential.Value | undefined) {
  if (!credential || credential.type === "external") return Effect.fail(new Error("OpenCode Console is not connected"))
  const metadata = credential.metadata
  const workspace =
    typeof metadata?.orgID === "string"
      ? metadata.orgID
      : credential.type === "key"
        ? `key-${createHash("sha256").update(credential.key).digest("hex").slice(0, 12)}`
        : typeof metadata?.accountID === "string"
          ? `account-${metadata.accountID}`
          : undefined
  if (workspace === undefined) return Effect.fail(new Error("OpenCode Console's sign-in names no workspace"))
  const server = ConsoleAccess.server(credential)
  return Effect.succeed(
    server === ConsoleAccess.defaultServer ? `console:${workspace}` : `console:${new URL(server).host}:${workspace}`,
  )
}

type PublishPhase = "preparing" | "uploading" | "publishing"
type PublishState = {
  readonly phase: PublishPhase
  readonly files: number
  readonly totalFiles: number
  readonly bytes: number
  readonly totalBytes: number
}

const publishingProgress: Progress = { phase: "publishing", message: "Publishing artifact" }

function uploadProgress(files: number, totalFiles: number, bytes: number, totalBytes: number): Progress {
  const message = `Uploading ${files} of ${totalFiles} files (${formatSize(bytes)} of ${formatSize(totalBytes)})`
  return totalBytes > 0
    ? { phase: "uploading", progress: bytes, total: totalBytes, message }
    : { phase: "uploading", progress: files, total: totalFiles, message }
}

function timeoutMessage(limit: Duration.Duration, state: PublishState) {
  const action =
    state.phase === "preparing"
      ? "preparing the upload"
      : state.phase === "uploading"
        ? "uploading files"
        : "publishing the artifact"
  const counts =
    state.phase === "preparing"
      ? `${state.totalFiles} file${state.totalFiles === 1 ? "" : "s"}, ${formatSize(state.totalBytes)}`
      : `${state.files} of ${state.totalFiles} files uploaded, ${formatSize(state.bytes)} of ${formatSize(state.totalBytes)}`
  const resume =
    state.files > 0 || state.phase === "publishing"
      ? " OpenCode Console keeps the files already uploaded, so publish again to resume."
      : ""
  return `OpenCode Console artifact upload timed out after ${Duration.format(limit)} while ${action} (${counts}).${resume}`
}

function formatSize(bytes: number) {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KiB`
  return `${bytes} B`
}

/** Console's slug rules: lowercase letters, digits and single dashes, at most 54 characters. */
function slugify(name: string) {
  return (
    name
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, "-")
      .replace(/-+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 54)
      .replace(/-+$/, "") || undefined
  )
}

/**
 * Sends Console requests as the connection's member; a refusal fails in plain words about the artifact `slug`. Deleting
 * one Console no longer has, such as one deleted in Console, succeeds.
 */
const sender = Effect.fnUntraced(function* (
  ctx: Context,
  http: HttpClient.HttpClient,
  connection: Connection,
  slug: string,
) {
  const credential = yield* ctx.integration.connection.resolve(connection)
  if (!credential || credential.type === "external")
    return yield* Effect.fail(new Error("OpenCode Console is not connected"))
  return (method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: Uint8Array | object) =>
    ConsoleAccess.request(http, {
      url: `${ConsoleAccess.server(credential)}${path}`,
      headers: ConsoleAccess.headers(credential),
      method,
      body,
    }).pipe(
      Effect.flatMap((response) =>
        response.status < 300 || (method === "DELETE" && response.status === 404)
          ? Effect.succeed(response)
          : ConsoleAccess.problem(response, Problem).pipe(
              Effect.flatMap((problem) =>
                Effect.fail(
                  new Error(
                    problem?.owner !== undefined
                      ? `${problem.owner} already shared an OpenCode Console artifact named ${slug}; give this one another title`
                      : response.status === 404
                        ? method === "GET"
                          ? `OpenCode Console has no artifact named ${slug}`
                          : "Artifacts are off for this OpenCode Console workspace"
                        : (problem?.message ?? `OpenCode Console answered ${response.status}`),
                  ),
                ),
              ),
            ),
      ),
    )
})
