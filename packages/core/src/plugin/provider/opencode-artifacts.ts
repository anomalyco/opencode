export * as OpencodeArtifacts from "./opencode-artifacts.js"

import { createHash } from "node:crypto"
import type { ArtifactPublishInput } from "@opencode/plugin/effect/artifact"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Artifact } from "@opencode/schema/artifact"
import { Session } from "@opencode/schema/session"
import { Effect, Option, Schema } from "effect"
import { type HttpClient, HttpClientResponse } from "effect/http"
import { ConsoleAccess } from "../../console-access.js"
import type { Credential } from "../../credential.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { OpencodeWatches } from "./opencode-watches.js"

/** The `GET /api/v2/config` response header Console sends while the caller may share artifacts. */
export const header = "x-opencode-artifacts"
const providerID = "console"

type Connection = NonNullable<Effect.Success<ReturnType<Context["integration"]["connection"]["active"]>>>

const Prepared = Schema.Struct({ missing: Schema.Array(Schema.String) })
// `id`, `originUrl` and `visibility` are absent from a Console before artifact apps.
const Published = Schema.Struct({
  url: Schema.String,
  id: Schema.optionalKey(Schema.String),
  originUrl: Schema.optionalKey(Schema.String),
  visibility: Schema.optionalKey(Artifact.Visibility),
})
/** `adopted` marks one opened by name or link, which this OpenCode didn't publish. */
const Receipt = Schema.Struct({ slug: Schema.String, adopted: Schema.optionalKey(Schema.Literal(true)) })
const adopted = (receipt: unknown) =>
  Option.exists(Schema.decodeUnknownOption(Receipt)(receipt), (saved) => saved.adopted === true)
const Resolved = Schema.Struct({
  slug: Schema.String,
  title: Schema.String,
  url: Schema.String,
  originUrl: Schema.optionalKey(Schema.String),
  visibility: Artifact.Visibility,
  manifest: Schema.optionalKey(Artifact.Manifest),
})
/** What `header` advertises as compact JSON. `1`, from a Console before artifact apps, is static private pages. */
const Advertised = Schema.fromJsonString(
  Schema.Struct({
    capabilities: Schema.Array(Schema.String),
    audiences: Schema.Array(Artifact.Visibility),
    defaultAudience: Artifact.Visibility,
  }),
)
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
  let current: { readonly connection: Connection; readonly wakes: boolean; readonly advertised: string } | undefined
  // Console names an artifact by slug; it comes from the title once, so a retitled update stays the same artifact.
  const slugKey = (id: string) => `artifact-slug:${id}`

  yield* ctx.experimental.artifact.transform((editor) => {
    if (!current) return
    const connection = current.connection
    const wakes = current.wakes
    const advertised = Schema.decodeUnknownOption(Advertised)(current.advertised).pipe(
      Option.getOrElse((): typeof Advertised.Type => ({
        capabilities: ["static"],
        audiences: ["private"],
        defaultAudience: "private",
      })),
    )
    const capabilities = advertised.capabilities.filter(Schema.is(Artifact.Capability))
    // Uploads only the files Console doesn't store yet, then publishes them as the artifact `slug`.
    const publish = Effect.fnUntraced(function* (slug: string, input: ArtifactPublishInput, replace: boolean) {
      // Console opens an artifact at its root index.html or index.md, so refuse any other entry before uploading. Server
      // code alone answers at its own paths.
      if (
        (input.manifest.server === undefined || Object.keys(input.assets).length > 0) &&
        input.entry !== "index.html" &&
        input.entry !== "index.md"
      )
        return yield* Effect.fail(
          new Error(`OpenCode Console opens artifacts at index.html or index.md, not ${input.entry}`),
        )
      const send = yield* sender(ctx, http, connection, slug)
      const hashed = (path: string, bytes: Uint8Array) => ({
        path,
        bytes,
        sha256: createHash("sha256").update(bytes).digest("hex"),
      })
      const files = Object.entries(input.assets).map(([path, file]) => hashed(path, file.bytes))
      const serverFiles = Object.entries(input.serverFiles).map(([path, bytes]) => hashed(path, bytes))
      const sized = (file: (typeof files)[number]) => ({
        path: file.path,
        sha256: file.sha256,
        bytes: file.bytes.length,
      })
      // An update keeps the visibility the artifact has in Console, which a member may have changed there.
      const deploys = { manifest: input.manifest, ...(replace ? { replace } : { visibility: input.visibility }) }
      const prepared = yield* send("POST", "/api/artifacts/prepare", {
        slug,
        files: files.map(sized),
        serverFiles: serverFiles.map(sized),
        ...deploys,
      }).pipe(Effect.flatMap(HttpClientResponse.schemaBodyJson(Prepared)))
      const sessionID =
        wakes && input.sessionID ? yield* OpencodeWatches.rootSession(ctx, Session.ID.make(input.sessionID)) : undefined
      const missing = new Set(prepared.missing)
      // Files with the same bytes upload once.
      yield* Effect.forEach(
        new Map(
          [...files, ...serverFiles]
            .filter((file) => missing.has(file.sha256))
            .map((file) => [file.sha256, file.bytes]),
        ),
        ([sha256, bytes]) => send("PUT", `/api/artifacts/blobs/${sha256}`, bytes),
        { concurrency: 4, discard: true },
      )
      const published = yield* send("PUT", `/api/artifacts/${slug}`, {
        title: input.title.slice(0, 200).trim(),
        files: files.map((file) => ({ path: file.path, sha256: file.sha256 })),
        serverFiles: serverFiles.map((file) => ({ path: file.path, sha256: file.sha256 })),
        ...deploys,
        ...(sessionID ? { sessionID } : {}),
      }).pipe(Effect.flatMap(HttpClientResponse.schemaBodyJson(Published)))
      // A public artifact or an app opens at its own address; a private page opens in Console's page. Console's answer
      // has the visibility a member may have changed there since.
      return {
        url:
          (published.visibility ?? input.visibility) === "public" || input.manifest.server !== undefined
            ? (published.originUrl ?? published.url)
            : published.url,
        receipt: { slug, ...published, ...(adopted(input.receipt) ? { adopted: true } : {}) },
      }
    }, Effect.scoped)
    const slugOf = (id: string, receipt: unknown) =>
      Option.match(Schema.decodeUnknownOption(Receipt)(receipt), {
        onSome: (saved) => Effect.succeed(saved.slug),
        // Artifacts published before receipts kept their slug in plugin storage.
        onNone: () =>
          ctx.storage
            .get(slugKey(id))
            .pipe(
              Effect.flatMap((slug) =>
                typeof slug === "string"
                  ? Effect.succeed(slug)
                  : Effect.fail(new Error(`No OpenCode Console artifact for ${id}`)),
              ),
            ),
      })

    editor.add({
      id: providerID,
      name: "OpenCode Console",
      capabilities,
      audiences: advertised.audiences,
      defaultAudience: advertised.defaultAudience,
      prompt:
        `Artifacts are ${advertised.audiences.join(" or ")} pages the workspace's members open and comment on inside OpenCode Console.` +
        (capabilities.includes("server-code")
          ? " Each needs an index.html or index.md at its root, unless artifact.json declares server code alone. Set an app's secrets with `npx @opencode/console artifact secret set <name> <SECRET>`; they read as env.<SECRET>. Its server code runs untrusted, which blocks `caches.default`; `caches.open()` works."
          : " Each needs an index.html or index.md at its root.") +
        (wakes ? " Comments wake this session." : ""),
      destination: () => ctx.integration.connection.resolve(connection).pipe(Effect.flatMap(workspaceOf)),
      create: (input) =>
        Effect.gen(function* () {
          // A suffix from the ID, so two artifacts with one title never publish over each other.
          const slug = `${slugify(input.title)?.slice(0, 47).replace(/-+$/, "") ?? "artifact"}-${input.id.slice(-6).toLowerCase()}`
          return yield* publish(slug, input, false)
        }),
      // It's the same artifact, so it shares over the name whoever shared it last.
      update: (id, input) => slugOf(id, input.receipt).pipe(Effect.flatMap((slug) => publish(slug, input, true))),
      // Console inlines UTF-8 text files up to a limit; the rest download as blobs of the same revision.
      read: (id, receipt) =>
        Effect.gen(function* () {
          const slug = yield* slugOf(id, receipt)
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
      delete: (id, receipt) =>
        Effect.gen(function* () {
          const slug = yield* slugOf(id, receipt)
          if (adopted(receipt))
            return yield* Effect.fail(
              new Error(
                `${slug} was opened here by name or link, so delete it in OpenCode Console or with \`npx @opencode/console artifact delete ${slug}\``,
              ),
            )
          const send = yield* sender(ctx, http, connection, slug)
          yield* send("DELETE", `/api/artifacts/${slug}`)
          yield* ctx.storage.remove(slugKey(id))
        }).pipe(Effect.scoped),
      // Console finds any of the workspace's artifacts by slug, share link, Console page or origin URL.
      resolve: (reference) =>
        Effect.gen(function* () {
          const send = yield* sender(ctx, http, connection, reference)
          const found = yield* send("GET", `/api/artifacts/resolve?ref=${encodeURIComponent(reference)}`).pipe(
            Effect.flatMap(HttpClientResponse.schemaBodyJson(Resolved)),
          )
          return {
            key: found.slug,
            title: found.title,
            url:
              found.visibility === "public" || found.manifest?.server !== undefined
                ? (found.originUrl ?? found.url)
                : found.url,
            visibility: found.visibility,
            ...(found.manifest ? { manifest: found.manifest } : {}),
            receipt: { slug: found.slug, adopted: true },
          }
        }).pipe(Effect.scoped),
      key: (receipt) =>
        Schema.decodeUnknownOption(Receipt)(receipt).pipe(
          Option.map((saved) => saved.slug),
          Option.getOrUndefined,
        ),
    })
    editor.default.set(providerID)
  })

  /** Offers the provider `advertised` (`header`'s value) through `connection`, or removes it when either is undefined. */
  const sync = Effect.fnUntraced(function* (
    connection: Connection | undefined,
    wakes: boolean,
    advertised: string | undefined,
  ) {
    const next = connection && advertised !== undefined ? { connection, wakes, advertised } : undefined
    if (
      IntegrationConnection.key(next?.connection) === IntegrationConnection.key(current?.connection) &&
      next?.wakes === current?.wakes &&
      next?.advertised === current?.advertised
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
