import { createHash } from "node:crypto"
import { tmpdir } from "node:os"
import path from "node:path"
import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { TestClock } from "effect/testing"
import { eq } from "drizzle-orm"
import { Artifact } from "@opencode/core/artifact"
import { ArtifactTable } from "@opencode/core/artifact/sql"
import { Credential } from "@opencode/core/credential"
import { Database } from "@opencode/core/database/database"
import { Flag } from "@opencode/core/flag"
import { Integration } from "@opencode/core/integration"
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

const it = testEffect(PluginTestLayer.pipe(Layer.provide(Layer.succeed(Flag.Overrides, "console_watches"))))

/** Console's artifact routes, in-process: it stores blobs by digest and answers `prepare` with the ones it lacks. */
function fakeConsole() {
  const state = {
    artifacts: true,
    advertised: "1",
    watches: true,
    configs: 0,
    blobs: new Map<string, Uint8Array>(),
    blobReads: new Array<string>(),
    uploads: new Array<string>(),
    prepared: new Array<Record<string, unknown>>(),
    published: new Array<{ slug: string; body: Record<string, unknown> }>(),
    // Each artifact's visibility, as created or as a member later set it.
    visibilities: new Map<string, unknown>(),
    deleted: new Array<string>(),
    gone: false,
    // What `/api/artifacts/resolve` answers for each ref, and the refs it was asked for.
    resolvable: new Map<string, Record<string, unknown>>(),
    resolves: new Array<string>(),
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
              ...(state.artifacts ? { [OpencodeArtifacts.header]: state.advertised } : {}),
              ...(state.watches ? { [OpencodeWatches.header]: "1" } : {}),
            },
          },
        )
      }
      if (url.pathname === "/api/artifacts/resolve") {
        const ref = url.searchParams.get("ref") ?? ""
        state.resolves.push(ref)
        const resolved = state.resolvable.get(ref)
        return resolved ? Response.json(resolved) : new Response("Not found", { status: 404 })
      }
      if (url.pathname === "/api/artifacts/prepare") {
        const body = (await request.json()) as { files: { sha256: string }[]; serverFiles?: { sha256: string }[] }
        state.prepared.push(body)
        return Response.json({
          missing: [...body.files, ...(body.serverFiles ?? [])]
            .map((file) => file.sha256)
            .filter((sha) => !state.blobs.has(sha)),
        })
      }
      if (url.pathname.startsWith("/api/artifacts/blobs/")) {
        const bytes = new Uint8Array(await request.arrayBuffer())
        state.uploads.push(slug)
        state.blobs.set(slug, bytes)
        return Response.json({ sha256: slug, bytes: bytes.byteLength })
      }
      // Lists the last published revision, inlining only index.html so other files download as blobs.
      if (url.pathname.endsWith("/files")) {
        if (state.gone) return new Response("Not found", { status: 404 })
        const published = state.published.findLast((item) => item.slug === url.pathname.split("/").at(-2))?.body as {
          files: { path: string; sha256: string }[]
        }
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
        if (body.visibility !== undefined) state.visibilities.set(slug, body.visibility)
        // A Console before artifact apps answers without `id`, `originUrl` and `visibility`.
        return Response.json({
          url: `https://opencode.ai/console/org_1/artifacts/${slug}`,
          watching: false,
          ...(state.advertised === "1"
            ? {}
            : {
                id: `art_${slug}`,
                originUrl: `https://${slug}.artifacts.test/`,
                visibility: state.visibilities.get(slug),
              }),
        })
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
const logo = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x00, 0xff])
const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex")
const teamNotes = {
  slug: "team-notes",
  title: "Team notes",
  url: "https://opencode.ai/console/org_1/artifacts/team-notes",
  originUrl: "https://team-notes.artifacts.test/",
  visibility: "public",
}

/** A teammate's artifact in Console, which this OpenCode didn't publish, found by each of `refs`. */
function seed(
  console: ReturnType<typeof fakeConsole>,
  resolved: { readonly slug: string } & Record<string, unknown>,
  published: Record<string, string | Uint8Array>,
  refs: readonly string[],
) {
  const listed = Object.entries(published).map(([path, content]) => {
    const bytes = typeof content === "string" ? new TextEncoder().encode(content) : content
    console.state.blobs.set(sha256(bytes), bytes)
    return { path, sha256: sha256(bytes) }
  })
  console.state.published.push({ slug: resolved.slug, body: { files: listed } })
  for (const ref of refs) console.state.resolvable.set(ref, resolved)
}
/** What a workspace with artifact apps and public publishing advertises, with a capability this OpenCode doesn't know. */
const apps = JSON.stringify({
  capabilities: ["static", "spa", "server-code", "sqlite", "kv", "blob", "teleport"],
  audiences: ["public", "private"],
  defaultAudience: "public",
})

/** Serves what the fake Console last published as `info`'s artifact: its public files, else its server code's answer. */
const conformance = (console: ReturnType<typeof fakeConsole>): ArtifactConformance.Subject => ({
  provider: Artifact.ProviderID.make("console"),
  fetch: (info, filePath) =>
    Effect.promise(async () => {
      const url = new URL(info.url)
      const slug = url.pathname.split("/").at(-1) || url.hostname.split(".")[0]
      if (console.state.deleted.includes(slug ?? "")) return undefined
      const published = console.state.published.findLast((item) => item.slug === slug)?.body as {
        files: { path: string; sha256: string }[]
        serverFiles?: { path: string; sha256: string }[]
        manifest?: { server?: string }
      }
      const asset = published.files.find((item) => item.path === filePath)
      if (asset) return console.state.blobs.get(asset.sha256)
      const server = published.serverFiles?.find((item) => item.path === published.manifest?.server)
      if (!server) return undefined
      // Named by digest, so each version of the bundle loads as its own module.
      const file = path.join(tmpdir(), `console-artifact-${server.sha256}.mjs`)
      await Bun.write(file, console.state.blobs.get(server.sha256) ?? "")
      const module = await import(file)
      const response: Response = await module.default.fetch(new Request(new URL(filePath, url).href))
      return new Uint8Array(await response.arrayBuffer())
    }),
  calls: () =>
    console.state.prepared.length +
    console.state.uploads.length +
    console.state.published.length +
    console.state.deleted.length,
})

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
        yield* ArtifactConformance.run(conformance(console), ArtifactConformance.expected.console)
      }),
    ),
  )

  it.effect("meets the full app matrix, but cron, where Console advertises apps and public artifacts", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        console.state.advertised = apps
        yield* start(console)
        yield* ArtifactConformance.run(conformance(console), {
          ...ArtifactConformance.expected.console,
          "spa-index": "accept",
          "fetch-echo": "accept",
          sqlite: "accept",
          blob: "accept",
        })
      }),
    ),
  )

  it.effect("offers what Console's header advertises, ignoring unknown capabilities, and reloads when it changes", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        yield* start(console)
        expect((yield* artifacts.prompts()).defaultProvider.prompt).not.toContain("secret set")
        console.state.advertised = apps
        const before = console.state.configs
        yield* TestClock.adjust("5 minutes")
        yield* advance(() => console.state.configs > before)
        const provider = yield* eventually(
          artifacts.providers().pipe(Effect.map((list) => list.find((item) => item.id === "console"))),
          (item) => item?.audiences.length === 2,
        )
        expect(provider).toMatchObject({
          capabilities: ["static", "spa", "server-code", "sqlite", "kv", "blob"],
          audiences: ["public", "private"],
          defaultAudience: "public",
        })
        const prompt = (yield* artifacts.prompts()).defaultProvider.prompt
        expect(prompt).toContain("public or private pages")
        expect(prompt).toContain("npx @opencode/console artifact secret set")
        expect(prompt).toContain("caches.open()")
      }),
    ),
  )

  it.effect("publishes a server-only app with its manifest and server files, at its own address", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        console.state.advertised = apps
        const artifacts = yield* Artifact.Service
        const database = yield* Database.Service
        yield* start(console)
        const manifest = { server: "server.js", bindings: [{ name: "DB", kind: "sqlite" }] }
        const created = yield* artifacts.create({
          title: "Notes API",
          files: { "artifact.json": JSON.stringify(manifest), "server.js": "export default {}" },
        })
        const slug = console.state.published[0]?.slug ?? ""
        expect(created).toMatchObject({ url: `https://${slug}.artifacts.test/`, visibility: "public" })
        expect(console.state.prepared[0]).toMatchObject({
          files: [],
          serverFiles: [{ path: "server.js" }],
          manifest: { ...manifest, spa: false, crons: [] },
          visibility: "public",
        })
        expect(console.state.published[0]?.body).toMatchObject({ files: [], serverFiles: [{ path: "server.js" }] })
        expect(
          (yield* database.db.select().from(ArtifactTable).where(eq(ArtifactTable.id, created.id)).get())?.receipt,
        ).toEqual({
          slug,
          url: `https://opencode.ai/console/org_1/artifacts/${slug}`,
          id: `art_${slug}`,
          originUrl: `https://${slug}.artifacts.test/`,
          visibility: "public",
        })

        // An update keeps the visibility the artifact has in Console.
        yield* artifacts.update(created.id, {
          files: { "artifact.json": JSON.stringify(manifest), "server.js": "export default { v: 2 }" },
        })
        expect(console.state.prepared[1]).toMatchObject({ slug, replace: true })
        expect(console.state.prepared[1]).not.toHaveProperty("visibility")
      }),
    ),
  )

  it.effect("links a page a member made private in Console to Console's page", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        console.state.advertised = apps
        const artifacts = yield* Artifact.Service
        yield* start(console)
        const created = yield* artifacts.create({ title: "Report", files })
        const slug = console.state.published[0]?.slug ?? ""
        expect(created.url).toBe(`https://${slug}.artifacts.test/`)
        console.state.visibilities.set(slug, "private")
        const updated = yield* artifacts.update(created.id, { files })
        expect(updated.url).toBe(`https://opencode.ai/console/org_1/artifacts/${slug}`)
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

  it.effect("opens a teammate's artifact by name or link, adopting it once with Console's metadata", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        const artifacts = yield* Artifact.Service
        const database = yield* Database.Service
        yield* start(console)
        const refs = [
          "team-notes",
          "https://share.artifacts.test/k3x9?rev=2#intro",
          "https://opencode.ai/console/org_1/artifacts/team-notes",
          "https://team-notes.artifacts.test/",
        ]
        seed(console, teamNotes, { "index.html": "<h1>Notes</h1>", "logo.png": logo }, refs)
        const read = yield* Effect.forEach(refs, (ref) => artifacts.get(ref))
        expect(console.state.resolves).toEqual(refs)
        expect(new Set(read.map((content) => content.info.id)).size).toBe(1)
        expect(read[0]).toMatchObject({
          info: { provider: "console", title: "Team notes", url: teamNotes.originUrl, visibility: "public" },
          files: { "index.html": "<h1>Notes</h1>" },
          omitted: { "logo.png": logo.length },
          source: "live",
        })
        expect(
          yield* database.db.select().from(ArtifactTable).where(eq(ArtifactTable.id, read[0]!.info.id)).get(),
        ).toMatchObject({
          destination: `console:${console.server.url.host}:org_1`,
          receipt: { slug: "team-notes", adopted: true },
        })

        // One it published itself is the artifact it already has.
        const created = yield* artifacts.create({ title: "Report", files })
        const slug = console.state.published.at(-1)?.slug ?? ""
        console.state.resolvable.set(slug, { slug, title: "Report", url: created.url, visibility: "private" })
        expect((yield* artifacts.get(slug)).info.id).toBe(created.id)

        const missing = yield* Effect.flip(artifacts.get("https://share.artifacts.test/gone"))
        expect(missing.message).toContain("OpenCode Console has no artifact named https://share.artifacts.test/gone")
      }),
    ),
  )

  it.effect(
    "updates a teammate's artifact by link, keeping the binary files a read leaves out, but never deletes it",
    () =>
      withConsole((console) =>
        Effect.gen(function* () {
          console.state.advertised = apps
          const artifacts = yield* Artifact.Service
          const database = yield* Database.Service
          yield* start(console)
          const link = "https://share.artifacts.test/k3x9"
          seed(console, teamNotes, { "index.html": "<h1>Notes</h1>", "logo.png": logo }, [link])
          const updated = yield* artifacts.update(link, { files: { "index.html": "<h1>v2</h1>" } })
          expect(console.state.prepared).toEqual([expect.objectContaining({ slug: "team-notes", replace: true })])
          expect(console.state.published.at(-1)).toMatchObject({
            slug: "team-notes",
            body: { files: expect.arrayContaining([{ path: "logo.png", sha256: sha256(logo) }]) },
          })
          expect(
            (yield* database.db.select().from(ArtifactTable).where(eq(ArtifactTable.id, updated.id)).get())?.receipt,
          ).toMatchObject({ slug: "team-notes", adopted: true })

          const refused = yield* Effect.flip(artifacts.remove(updated.id))
          expect(refused.message).toContain("npx @opencode/console artifact delete team-notes")
          expect(console.state.deleted).toEqual([])
        }),
      ),
  )

  it.effect("refuses a partial update of a teammate's app, whose server code Console doesn't send back", () =>
    withConsole((console) =>
      Effect.gen(function* () {
        console.state.advertised = apps
        const artifacts = yield* Artifact.Service
        yield* start(console)
        const manifest = { assets: "dist", spa: false, server: "server.js", bindings: [], crons: [] }
        seed(console, { ...teamNotes, slug: "notes-app", manifest }, { "index.html": "<h1>App</h1>" }, ["notes-app"])
        const refused = yield* Effect.flip(artifacts.update("notes-app", { files: { "index.html": "<h1>v2</h1>" } }))
        expect(refused).toBeInstanceOf(Artifact.InvalidError)
        expect(refused.message).toContain("artifact.json")
        expect(console.state.prepared).toEqual([])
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
})
