import { createHash } from "node:crypto"
import { describe, expect } from "bun:test"
import { Cause, Duration, Effect, Exit, Fiber, Layer } from "effect"
import { TestClock } from "effect/testing"
import { eq } from "drizzle-orm"
import { Artifact } from "@opencode/core/artifact"
import { ArtifactProgress } from "@opencode/core/artifact/progress"
import { ArtifactTable } from "@opencode/core/artifact/sql"
import { Credential } from "@opencode/core/credential"
import { Database } from "@opencode/core/database/database"
import { Flag } from "@opencode/core/flag"
import { Integration } from "@opencode/core/integration"
import { Job } from "@opencode/core/job"
import type { Progress } from "@opencode/schema/job"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { OpencodePlugin } from "@opencode/core/plugin/provider/opencode"
import { OpencodeArtifacts } from "@opencode/core/plugin/provider/opencode-artifacts"
import { OpencodeWatches } from "@opencode/core/plugin/provider/opencode-watches"
import { ArtifactConformance } from "../lib/artifact-conformance"
import { advance } from "../lib/clock"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer.pipe(Layer.provide(Layer.succeed(Flag.Overrides, "artifacts,console_watches"))))

/** Console's artifact routes, in-process: it stores blobs by digest and answers `prepare` with the ones it lacks. */
function fakeConsole() {
  const state = {
    artifacts: true,
    watches: true,
    configs: 0,
    blobs: new Map<string, Uint8Array>(),
    blobReads: new Array<string>(),
    blobRequests: new Array<string>(),
    uploads: new Array<string>(),
    prepared: new Array<Record<string, unknown>>(),
    published: new Array<{ slug: string; body: Record<string, unknown> }>(),
    deleted: new Array<string>(),
    gone: false,
    hold: undefined as
      | ((operation: "prepare" | "upload" | "publish", slug: string) => Promise<void> | undefined)
      | undefined,
  }
  const server = Bun.serve({
    port: 0,
    fetch: async (request) => {
      const url = new URL(request.url)
      const slug = url.pathname.split("/").at(-1) ?? ""
      if (url.pathname === "/api/v2/config") {
        state.configs++
        return Response.json(
          {},
          {
            headers: {
              ...(state.artifacts ? { [OpencodeArtifacts.header]: "1" } : {}),
              ...(state.watches ? { [OpencodeWatches.header]: "1" } : {}),
            },
          },
        )
      }
      if (url.pathname === "/api/artifacts/prepare") {
        const body = (await request.json()) as { files: { sha256: string }[] }
        state.prepared.push(body)
        await state.hold?.("prepare", slug)
        return Response.json({ missing: body.files.map((file) => file.sha256).filter((sha) => !state.blobs.has(sha)) })
      }
      if (url.pathname.startsWith("/api/artifacts/blobs/")) {
        const bytes = new Uint8Array(await request.arrayBuffer())
        state.blobRequests.push(slug)
        await state.hold?.("upload", slug)
        state.uploads.push(slug)
        state.blobs.set(slug, bytes)
        return Response.json({ sha256: slug, bytes: bytes.byteLength })
      }
      // Lists the last published revision, inlining only index.html so other files download as blobs.
      if (url.pathname.endsWith("/files")) {
        if (state.gone) return new Response("Not found", { status: 404 })
        const published = state.published.at(-1)?.body as { files: { path: string; sha256: string }[] }
        return Response.json({
          revision: state.published.length,
          files: published.files.map((file) => ({
            ...file,
            ...(file.path === "index.html" ? { text: new TextDecoder().decode(state.blobs.get(file.sha256)) } : {}),
          })),
        })
      }
      if (url.pathname.includes("/blobs/")) {
        state.blobReads.push(`${slug}?${url.searchParams}`)
        return new Response(state.blobs.get(slug))
      }
      if (url.pathname.startsWith("/api/artifacts/") && request.method === "PUT") {
        const body = (await request.json()) as Record<string, unknown>
        state.published.push({ slug, body })
        await state.hold?.("publish", slug)
        return Response.json({ url: `https://opencode.ai/console/org_1/artifacts/${slug}`, watching: false })
      }
      if (url.pathname.startsWith("/api/artifacts/") && request.method === "DELETE") {
        state.deleted.push(slug)
        return new Response(null, { status: 204 })
      }
      return new Response("Not found", { status: 404 })
    },
  })
  return { server, state }
}

function gate() {
  let release!: () => void
  const promise = new Promise<void>((resolve) => {
    release = resolve
  })
  return { promise, release }
}

const withConsole = <A, E, R>(use: (console: ReturnType<typeof fakeConsole>) => Effect.Effect<A, E, R>) =>
  Effect.acquireUseRelease(Effect.sync(fakeConsole), use, (console) => Effect.promise(() => console.server.stop(true)))

/** Signs in to the fake Console and starts the plugin. */
const start = Effect.fnUntraced(function* (
  console: ReturnType<typeof fakeConsole>,
  metadata: Record<string, unknown> = { orgID: "org_1" },
) {
  const credentials = yield* Credential.Service
  yield* credentials.create({
    integrationID: Integration.ID.make("opencode"),
    value: Credential.Key.make({
      type: "key",
      key: "secret",
      metadata: { server: console.server.url.origin, ...metadata },
    }),
  })
  const host = yield* PluginHost.make(yield* Plugin.Service, "test")
  yield* OpencodePlugin.effect(host)
  return host
})

const defaultProvider = Effect.gen(function* () {
  const artifacts = yield* Artifact.Service
  return (yield* artifacts.providers()).find((provider) => provider.default)?.id
})

const files = { "index.html": "<h1>Hi</h1>", "app.js": "console.log(1)" }

describe("OpencodePlugin artifacts", () => {
  it.effect("adds no Console provider while the Console config doesn't advertise artifacts", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        console.state.artifacts = false
        yield* start(console)
        expect(yield* defaultProvider).toBe(Artifact.LocalProviderID)
      }),
    ),
  )

  it.effect("makes Console the default provider while advertised, and removes it when the header goes", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        expect(yield* artifacts.providers()).toContainEqual(
          Artifact.Provider.make({
            id: Artifact.ProviderID.make("console"),
            name: "OpenCode Console",
            capabilities: ["static"],
            audiences: ["private"],
            defaultAudience: "private",
            default: true,
          }),
        )
        expect((yield* artifacts.prompts()).defaultProvider.prompt).toContain("Comments wake this session.")

        console.state.artifacts = false
        const before = console.state.configs
        yield* TestClock.adjust("5 minutes")
        yield* advance(() => console.state.configs > before)
        const providers = yield* eventually(artifacts.providers(), (list) => list.length === 1)
        expect(providers.map((provider) => [provider.id, provider.default])).toEqual([[Artifact.LocalProviderID, true]])
      }),
    ),
  )

  it.effect(
    "publishes with the session and returns Console's URL; an update keeps the slug and uploads only new files",
    () =>
      withConsole((console) =>
        Effect.gen(function* () {
          const artifacts = yield* Artifact.Service
          const session = yield* (yield* start(console)).session.create({})
          const created = yield* artifacts.create({ title: "Q3 Report!", files, sessionID: session.id })
          const slug = console.state.published[0]?.slug ?? ""
          expect(slug).toMatch(/^q3-report-[a-z0-9]{6}$/)
          expect(created).toMatchObject({
            provider: "console",
            url: `https://opencode.ai/console/org_1/artifacts/${slug}`,
            visibility: "private",
          })
          const database = yield* Database.Service
          expect(
            (yield* database.db.select().from(ArtifactTable).where(eq(ArtifactTable.id, created.id)).get())
              ?.destination,
          ).toBe(`console:${console.server.url.host}:org_1`)
          expect(console.state.uploads).toHaveLength(2)
          expect(console.state.prepared[0]).not.toHaveProperty("replace")
          expect(console.state.published[0]).toMatchObject({
            slug,
            body: { title: "Q3 Report!", sessionID: session.id },
          })

          const updated = yield* artifacts.update(created.id, {
            title: "Q4 Report",
            files: { ...files, "index.html": "<h1>Bye</h1>" },
          })
          expect(updated.url).toBe(`https://opencode.ai/console/org_1/artifacts/${slug}`)
          expect(console.state.uploads).toHaveLength(3)
          expect(console.state.prepared[1]).toMatchObject({ slug, replace: true })
          expect(console.state.published[1]).toMatchObject({
            slug,
            body: { title: "Q4 Report", replace: true },
          })

          yield* artifacts.remove(created.id)
          expect(console.state.deleted).toEqual([slug])
        }),
      ),
  )

  it.effect(
    "publishes a subagent's artifact with its root session, so comments wake the session a person talks to",
    () =>
      withConsole((console) =>
        Effect.gen(function* () {
          const artifacts = yield* Artifact.Service
          const host = yield* start(console)
          const root = yield* host.session.create({})
          const subagent = yield* host.session.create({ parentID: root.id })
          yield* artifacts.create({ title: "Screens", files, sessionID: subagent.id })
          expect(console.state.published[0]?.body).toMatchObject({ sessionID: root.id })
        }),
      ),
  )

  it.effect("reads the files back, downloading the ones Console doesn't inline from the listed revision", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        const created = yield* artifacts.create({ title: "Report", files })
        const content = yield* artifacts.get(created.id)
        expect(content.files).toEqual(files)
        expect(console.state.blobReads).toEqual([expect.stringMatching(/^[0-9a-f]{64}\?revision=1$/)])
      }),
    ),
  )

  it.effect("says Console has no such artifact when it was deleted there", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        const created = yield* artifacts.create({ title: "Report", files })
        console.state.gone = true
        const error = yield* Effect.flip(artifacts.get(created.id))
        expect(String(error)).toContain(`OpenCode Console has no artifact named ${console.state.published[0]?.slug}`)
      }),
    ),
  )

  it.effect("gives two artifacts with one title their own Console artifacts", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        yield* artifacts.create({ title: "Report", files })
        yield* artifacts.create({ title: "Report", files })
        const slugs = console.state.published.map((item) => item.slug)
        expect(slugs[0]).toMatch(/^report-[a-z0-9]{6}$/)
        expect(new Set(slugs).size).toBe(2)
      }),
    ),
  )

  it.effect("without event watches, publishes without the session and promises no wake", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        console.state.watches = false
        const artifacts = yield* Artifact.Service
        const session = yield* (yield* start(console)).session.create({})
        expect((yield* artifacts.prompts()).defaultProvider.prompt).not.toContain("wake")
        yield* artifacts.create({ title: "Demo", files, sessionID: session.id })
        expect(console.state.published[0]?.body).not.toHaveProperty("sessionID")
      }),
    ),
  )

  it.effect("meets the Console provider's pinned conformance matrix", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        yield* start(console)
        yield* ArtifactConformance.run(
          {
            provider: Artifact.ProviderID.make("console"),
            fetch: (info, filePath) =>
              Effect.sync(() => {
                const slug = info.url.split("/").at(-1) ?? ""
                if (console.state.deleted.includes(slug)) return undefined
                const published = console.state.published.findLast((item) => item.slug === slug)?.body as
                  | { files: { path: string; sha256: string }[] }
                  | undefined
                const file = published?.files.find((item) => item.path === filePath)
                return file && console.state.blobs.get(file.sha256)
              }),
            calls: () =>
              console.state.prepared.length +
              console.state.uploads.length +
              console.state.published.length +
              console.state.deleted.length,
          },
          ArtifactConformance.expected.console,
        )
      }),
    ),
  )

  it.effect("pins a key's fingerprint, never the key, when the sign-in names no workspace", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        const database = yield* Database.Service
        yield* start(console, {})
        const created = yield* artifacts.create({ title: "Report", files })
        const row = yield* database.db.select().from(ArtifactTable).where(eq(ArtifactTable.id, created.id)).get()
        expect(row?.destination).toBe(
          `console:${console.server.url.host}:key-${createHash("sha256").update("secret").digest("hex").slice(0, 12)}`,
        )
      }),
    ),
  )

  it.effect("adopts a destination for an artifact published before pinning only once Console has it", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        const database = yield* Database.Service
        yield* start(console)
        const created = yield* artifacts.create({ title: "Report", files })
        const pin = (destination: string | null) =>
          database.db.update(ArtifactTable).set({ destination }).where(eq(ArtifactTable.id, created.id)).run()
        yield* pin(null)
        console.state.gone = true
        const refused = yield* artifacts.update(created.id, { files }).pipe(Effect.flip)
        expect(refused).toBeInstanceOf(Artifact.InvalidError)
        expect(refused.message).toContain(`couldn't confirm artifact ${created.id}`)
        expect(yield* artifacts.remove(created.id).pipe(Effect.flip)).toBeInstanceOf(Artifact.InvalidError)
        expect(console.state.deleted).toEqual([])
        expect((yield* artifacts.info(created.id)).id).toBe(created.id)

        console.state.gone = false
        yield* artifacts.update(created.id, { files })
        const row = yield* database.db.select().from(ArtifactTable).where(eq(ArtifactTable.id, created.id)).get()
        expect(row?.destination).toBe(`console:${console.server.url.host}:org_1`)
      }),
    ),
  )

  it.effect("refreshes only the public files from Console's live copy, keeping artifact.json", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        const created = yield* artifacts.create({
          title: "Site",
          files: { "artifact.json": JSON.stringify({ assets: "public" }), "public/index.html": "<h1>Hi</h1>" },
        })
        expect(console.state.published[0]?.body).toMatchObject({ files: [{ path: "index.html" }] })
        const content = yield* artifacts.get(created.id)
        expect(content).toMatchObject({ source: "live" })
        expect(Object.keys(content.files).toSorted()).toEqual(["artifact.json", "public/index.html"])
      }),
    ),
  )

  it.effect("reports job progress through prepare, upload, and publish", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        const jobs = yield* Job.Service
        const session = yield* (yield* start(console)).session.create({})
        const prepareGate = gate()
        const uploadGate = gate()
        const publishGate = gate()
        let uploadHeld = false
        console.state.hold = (operation) => {
          if (operation === "prepare") return prepareGate.promise
          if (operation === "publish") return publishGate.promise
          if (uploadHeld) return undefined
          uploadHeld = true
          return uploadGate.promise
        }
        const job = yield* jobs.start({
          id: "cm_artifact_progress",
          type: "codemode",
          title: "Script",
          run: Effect.never,
        })
        const reported: Progress[] = []
        const fiber = yield* artifacts
          .create({
            title: "Progress",
            files: { "index.html": "aaaa", "app.js": "bbbb" },
            sessionID: session.id,
          })
          .pipe(
            Effect.provideService(ArtifactProgress.Report, (update) =>
              Effect.sync(() => {
                reported.push(update)
              }),
            ),
            Effect.provideService(Job.BlockingParent, job.id),
            Effect.forkChild({ startImmediately: true }),
          )
        yield* Effect.gen(function* () {
          yield* eventually(
            Effect.sync(() => console.state.prepared.length),
            (length) => length === 1,
          )
          expect((yield* jobs.get(job.id))?.progress).toMatchObject({ phase: "preparing" })
          prepareGate.release()
          yield* eventually(
            Effect.sync(() => console.state.blobRequests.length),
            (length) => length === 2,
          )
          yield* eventually(
            jobs.get(job.id).pipe(Effect.map((info) => info?.progress)),
            (progress) => progress?.progress === 4,
          )
          expect((yield* jobs.get(job.id))?.progress).toMatchObject({
            phase: "uploading",
            progress: 4,
            total: 8,
            message: "Uploading 1 of 2 files (4 B of 8 B)",
          })
          uploadGate.release()
          yield* eventually(
            Effect.sync(() => console.state.uploads.length),
            (length) => length === 2,
          )
          yield* eventually(
            Effect.sync(() => console.state.published.length),
            (length) => length === 1,
          )
          expect((yield* jobs.get(job.id))?.progress).toMatchObject({
            phase: "publishing",
            message: "Publishing artifact",
          })
          publishGate.release()
          const created = yield* Fiber.join(fiber)
          expect(created.url).toBe(`https://opencode.ai/console/org_1/artifacts/${console.state.published[0]?.slug}`)
          expect(reported).toMatchObject([
            { phase: "preparing" },
            { phase: "uploading", progress: 0, total: 8 },
            { phase: "uploading", progress: 4, total: 8 },
            { phase: "uploading", progress: 8, total: 8 },
            { phase: "publishing" },
          ])
        }).pipe(
          Effect.onExit(() =>
            Effect.sync(() => {
              prepareGate.release()
              uploadGate.release()
              publishGate.release()
            }),
          ),
        )
      }),
    ),
  )

  it.effect("times out a stalled upload with progress details and publishes nothing", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        const uploadGate = gate()
        let uploadsAllowed = 1
        console.state.hold = (operation) => {
          if (operation !== "upload") return undefined
          if (uploadsAllowed > 0) {
            uploadsAllowed--
            return undefined
          }
          return uploadGate.promise
        }
        const fiber = yield* artifacts
          .create({ title: "Stuck", files: { "index.html": "0123456789abcd", "app.js": "abcdefghijklmn" } })
          .pipe(Effect.exit, Effect.forkChild({ startImmediately: true }))
        yield* Effect.gen(function* () {
          yield* eventually(
            Effect.sync(() => [console.state.blobRequests.length, console.state.uploads.length] as const),
            ([requests, uploads]) => requests === 2 && uploads === 1,
          )
          const limit = OpencodeArtifacts.transferTimeout(14)
          yield* TestClock.adjust(limit)
          const exit = yield* Fiber.join(fiber)
          expect(Exit.isFailure(exit)).toBe(true)
          const failure = Exit.isFailure(exit) ? Cause.pretty(exit.cause) : ""
          expect(failure).toContain(
            `OpenCode Console artifact upload timed out after ${Duration.format(limit)} while uploading files (1 of 2 files uploaded, 14 B of 28 B).`,
          )
          expect(failure).toContain("publish again to resume")
          expect(yield* artifacts.list()).toEqual([])
          expect(console.state.published).toEqual([])
        }).pipe(
          Effect.onExit(() =>
            Effect.sync(() => {
              uploadGate.release()
            }),
          ),
        )
      }),
    ),
  )

  it.effect("scales the publish deadline with bytes and bounds slow upload waves", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        const prepareGate = gate()
        const uploadGates = [gate(), gate()]
        let uploadRequests = 0
        console.state.hold = (operation) => {
          if (operation === "prepare") return prepareGate.promise
          if (operation !== "upload") return undefined
          return uploadGates[Math.floor(uploadRequests++ / 4)]?.promise
        }
        const fileBytes = 64 * 1024
        const files = Object.fromEntries(
          Array.from({ length: 8 }, (_, index) => [
            index === 0 ? "index.html" : `f${index}.txt`,
            String(index).padEnd(fileBytes, "x"),
          ]),
        )
        const fiber = yield* artifacts
          .create({ title: "Slow", files })
          .pipe(Effect.exit, Effect.forkChild({ startImmediately: true }))
        yield* Effect.gen(function* () {
          // Stay under prepare and per-file limits so only the 2m + 8s whole-publish deadline can fire.
          yield* eventually(
            Effect.sync(() => console.state.prepared.length),
            (length) => length === 1,
          )
          yield* TestClock.adjust(Duration.seconds(50))
          prepareGate.release()
          yield* eventually(
            Effect.sync(() => console.state.blobRequests.length),
            (length) => length === 4,
          )
          yield* TestClock.adjust(Duration.seconds(60))
          uploadGates[0]!.release()
          yield* eventually(
            Effect.sync(() => console.state.blobRequests.length),
            (length) => length === 8,
          )
          yield* TestClock.adjust(Duration.seconds(20))
          const exit = yield* Fiber.join(fiber)
          expect(Exit.isFailure(exit)).toBe(true)
          const failure = Exit.isFailure(exit) ? Cause.pretty(exit.cause) : ""
          expect(failure).toContain(
            `OpenCode Console artifact upload timed out after ${Duration.format(OpencodeArtifacts.transferTimeout(8 * fileBytes))} while uploading files (4 of 8 files uploaded, 256 KiB of 512 KiB).`,
          )
          expect(failure).toContain("publish again to resume")
          expect(yield* artifacts.list()).toEqual([])
        }).pipe(
          Effect.onExit(() =>
            Effect.sync(() => {
              prepareGate.release()
              uploadGates.forEach((item) => item.release())
            }),
          ),
        )
      }),
    ),
  )

  it.effect("bounds a stalled prepare request before any upload starts", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        const prepareGate = gate()
        console.state.hold = (operation) => (operation === "prepare" ? prepareGate.promise : undefined)
        const fiber = yield* artifacts
          .create({ title: "Stuck", files: { "index.html": "<h1>Stuck</h1>" } })
          .pipe(Effect.exit, Effect.forkChild({ startImmediately: true }))
        yield* Effect.gen(function* () {
          yield* eventually(
            Effect.sync(() => console.state.prepared.length),
            (length) => length === 1,
          )
          yield* TestClock.adjust(OpencodeArtifacts.REQUEST_TIMEOUT)
          const exit = yield* Fiber.join(fiber)
          expect(Exit.isFailure(exit)).toBe(true)
          const failure = Exit.isFailure(exit) ? Cause.pretty(exit.cause) : ""
          expect(failure).toContain(
            "OpenCode Console artifact upload timed out after 1m while preparing the upload (1 file, 14 B).",
          )
          expect(failure).not.toContain("publish again to resume")
          expect(yield* artifacts.list()).toEqual([])
          expect(console.state.blobRequests).toEqual([])
        }).pipe(
          Effect.onExit(() =>
            Effect.sync(() => {
              prepareGate.release()
            }),
          ),
        )
      }),
    ),
  )
})
