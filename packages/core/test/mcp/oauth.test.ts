import { describe, expect, test } from "bun:test"
import path from "node:path"
import { OAuthError, UnauthorizedError, type AuthProvider } from "@modelcontextprotocol/client"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { Credential } from "@opencode/core/credential"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Integration } from "@opencode/core/integration"
import { McpClient } from "@opencode/core/mcp/client"
import { McpOAuth } from "@opencode/core/mcp/oauth"
import { McpTarget } from "@opencode/core/mcp/target"
import { absurd, Cause, Effect, Exit, Layer, Logger, ManagedRuntime, Result, type Scope } from "effect"
import { FetchHttpClient } from "effect/http"
import { TestClock } from "effect/testing"
import { isRecord } from "@opencode/util/record"
import { hostEnvironmentLayer } from "../fixture/environment"
import { tmpdir } from "../fixture/tmpdir"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { world } from "./harness"

// OAuth against one configurable server playing the MCP endpoint, its protected resource metadata and its
// authorization server, each row one behavior the spec or a real server requires.

const integrationID = Integration.ID.make("mcp_test")
const methodID = Integration.MethodID.make("oauth")
const id = Credential.ID.make("cred_test")

interface Options {
  /** Where the resource publishes its metadata: in its 401's header, at a well-known path, or not at all. */
  readonly prm?: "header" | "well-known" | "path" | "none"
  /** What that metadata names as the resource, relative to the origin; `/mcp` by default. */
  readonly resource?: string
  /** The authorization server's path below the origin. */
  readonly as?: string
  /** What the authorization server calls itself, relative to the origin unless absolute; its own URL by default. */
  readonly issuer?: string
  readonly metadata?: Record<string, unknown>
  readonly revocationStatus?: number
  /** Only a token of `a2` is accepted at /mcp; anything else gets a 401. */
  readonly guarded?: boolean
}

/** How the token endpoint answers. */
type Token =
  | { readonly _tag: "Issue"; readonly body: Record<string, unknown> }
  | { readonly _tag: "Unavailable" }
  | { readonly _tag: "Reject"; readonly error: "invalid_grant" | "invalid_client" }
  /** Rejects as awork does, naming the OAuth error in `code` instead of `error`. */
  | { readonly _tag: "RejectAsCode" }
  /** Refuses a refresh that names a scope, as Samokat does, and issues one that names none. */
  | { readonly _tag: "ScopeRefused" }
  | { readonly _tag: "Hang" }
  | { readonly _tag: "Html" }

interface State {
  token: Token
  issuer: string | undefined
  tokenEndpoint: string | undefined
  readonly registrations: unknown[]
  readonly tokens: URLSearchParams[]
  readonly revocations: { readonly params: URLSearchParams; readonly authorization: string | null }[]
  readonly paths: string[]
  readonly aborted: PromiseWithResolvers<true>
}

const issue = (body: Record<string, unknown> = {}): Token => ({
  _tag: "Issue",
  body: { access_token: "a2", token_type: "Bearer", refresh_token: "r2", expires_in: 3600, ...body },
})

// Where the resource publishes its metadata, for each way it can.
const metadataPaths = {
  header: "/prm",
  path: "/.well-known/oauth-protected-resource/mcp",
  "well-known": "/.well-known/oauth-protected-resource",
  none: undefined,
} as const satisfies Record<NonNullable<Options["prm"]>, string | undefined>

const answerToken = (token: Token, request: Request, state: State): Response | Promise<Response> => {
  switch (token._tag) {
    case "Issue":
      return Response.json(token.body)
    case "Hang":
      if (request.signal.aborted) state.aborted.resolve(true)
      request.signal.addEventListener("abort", () => state.aborted.resolve(true), { once: true })
      return new Promise<Response>(() => {})
    case "Unavailable":
      return new Response("upstream unavailable", { status: 503 })
    case "Html":
      return new Response("<html>secret echo of the request</html>", { status: 400 })
    case "Reject":
      return Response.json({ error: token.error, error_description: "bad_client_secret" }, { status: 400 })
    case "RejectAsCode":
      return Response.json(
        { code: "invalid_grant", description: "The specified refresh token is no longer valid." },
        { status: 400 },
      )
    case "ScopeRefused":
      return state.tokens.at(-1)?.has("scope")
        ? Response.json({ error: "invalid_scope", error_description: "scope must be omitted" }, { status: 400 })
        : answerToken(issue(), request, state)
    default:
      return absurd<Response>(token)
  }
}

const authServer = (options: Options = {}) => {
  const as = options.as ?? ""
  const state: State = {
    token: issue(),
    issuer: options.issuer,
    tokenEndpoint: undefined,
    registrations: [],
    tokens: [],
    revocations: [],
    paths: [],
    aborted: Promise.withResolvers<true>(),
  }
  const server = Bun.serve({
    port: 0,
    async fetch(request) {
      const url = new URL(request.url)
      const origin = url.origin
      state.paths.push(url.pathname)
      const prm: string | undefined = metadataPaths[options.prm ?? "none"]
      if (url.pathname === "/mcp") {
        if (options.guarded && request.headers.get("authorization") === "Bearer a2") return mcp(request)
        return new Response(null, {
          status: 401,
          headers: options.prm === "header" ? { "WWW-Authenticate": `Bearer resource_metadata="${origin}${prm}"` } : {},
        })
      }
      if (prm && url.pathname === prm)
        return Response.json({
          resource: `${origin}${options.resource ?? "/mcp"}${url.search}`,
          authorization_servers: [origin + as],
        })
      const issuer = state.issuer ?? as
      const metadata = {
        issuer: URL.canParse(issuer) ? issuer : origin + issuer,
        authorization_endpoint: `${origin}${as}/authorize`,
        token_endpoint: state.tokenEndpoint ?? `${origin}${as}/token`,
        registration_endpoint: `${origin}${as}/register`,
        response_types_supported: ["code"],
        ...options.metadata,
      }
      if (url.pathname === `/.well-known/oauth-authorization-server${as}`) return Response.json(metadata)
      if (request.method === "POST" && url.pathname === `${as}/register`) {
        state.registrations.push(await request.json())
        return Response.json({ client_id: "registered", redirect_uris: [] })
      }
      if (request.method === "POST" && url.pathname === `${as}/token`) {
        state.tokens.push(new URLSearchParams(await request.text()))
        return answerToken(state.token, request, state)
      }
      if (request.method === "POST" && url.pathname === `${as}/revoke`) {
        state.revocations.push({
          params: new URLSearchParams(await request.text()),
          authorization: request.headers.get("authorization"),
        })
        return new Response(null, { status: options.revocationStatus ?? 200 })
      }
      return new Response(null, { status: 404 })
    },
  })
  return { server, state, origin: server.url.origin, url: `${server.url.origin}/mcp` }
}

// An MCP endpoint that only lets a refreshed token in.
async function mcp(request: Request) {
  if (request.method !== "POST") return new Response(null, { status: 405 })
  const body: unknown = await request.json()
  if (!isRecord(body)) return new Response(null, { status: 400 })
  if (body.method === "server/discover")
    return Response.json({ jsonrpc: "2.0", id: body.id, error: { code: -32601, message: "Method not found" } })
  if (body.method !== "initialize") return new Response(null, { status: 202 })
  return Response.json({
    jsonrpc: "2.0",
    id: body.id,
    result: {
      protocolVersion: isRecord(body.params) ? body.params.protocolVersion : undefined,
      capabilities: {},
      serverInfo: { name: "test", version: "1" },
    },
  })
}

const target = (config: ConfigMCP.Remote) => Result.getOrThrow(McpTarget.remote("test", config))
const remote = (url: string, oauth?: ConfigMCP.OAuth) =>
  new ConfigMCP.Remote({ type: "remote", url, ...(oauth ? { oauth } : {}) })

const credential = (input: {
  access?: string
  refresh?: string
  expires?: number
  url: string
  metadata?: Record<string, unknown>
}) =>
  new Credential.Info({
    id,
    integrationID,
    label: "test",
    value: {
      type: "oauth",
      methodID,
      access: input.access ?? "a1",
      refresh: input.refresh ?? "r1",
      expires: input.expires ?? Date.now() + 3_600_000,
      metadata: { serverUrl: input.url, tokenType: "Bearer", ...input.metadata },
    },
  })

// Sign-in reads and writes the credential store; this one lives in memory.
const memoryCredentials = (initial: Credential.Info[] = []) => {
  const rows = new Map(initial.map((row) => [row.id, row]))
  const unused = () => Effect.die("unused credential method")
  return Credential.Service.of({
    refresh: unused,
    all: unused,
    create: unused,
    activate: unused,
    list: (integration) =>
      Effect.sync(() => Array.from(rows.values()).filter((row) => row.integrationID === integration)),
    get: (key) => Effect.sync(() => rows.get(key)),
    update: (key, updates) =>
      Effect.sync(() => {
        const row = rows.get(key)
        if (row) rows.set(key, new Credential.Info({ ...row, ...updates }))
      }),
    remove: (key) => Effect.sync(() => void rows.delete(key)),
  })
}

/** Starts a sign-in; the caller completes it through the loopback, a pasted URL, or not at all. */
const signIn = (url: string, oauth?: ConfigMCP.OAuth, store = memoryCredentials()) =>
  McpOAuth.authorize({ name: "test", target: target(remote(url, oauth)), integrationID, methodID }).pipe(
    Effect.map((authorization) => {
      const sent = new URL(authorization.url)
      // Where the browser lands after the user approves.
      const redirect = (code = "accepted", state = sent.searchParams.get("state") ?? "") => {
        const back = new URL(sent.searchParams.get("redirect_uri") ?? "")
        back.searchParams.set("code", code)
        back.searchParams.set("state", state)
        return back
      }
      return { authorization, sent, redirect }
    }),
    Effect.provideService(Credential.Service, store),
  )

type Server = ReturnType<typeof authServer>

const signIns: ReadonlyArray<{
  readonly name: string
  readonly server?: Options
  readonly run: (server: Server) => Effect.Effect<void, unknown, Scope.Scope>
}> = [
  {
    // Browsers reach the callback without OAuth parameters for preflights, prefetches and reloads.
    name: "completes through the loopback callback once, ignoring requests without OAuth parameters",
    run: (server) =>
      Effect.gen(function* () {
        const { authorization, redirect } = yield* signIn(server.origin + "/", { client_id: "client" })
        const bare = new URL(redirect().pathname, redirect().origin)
        expect((yield* Effect.promise(() => fetch(bare, { method: "OPTIONS" }))).status).toBe(400)
        expect((yield* Effect.promise(() => fetch(bare))).status).toBe(400)
        expect((yield* Effect.promise(() => fetch(redirect()))).status).toBe(200)
        expect((yield* Effect.promise(() => fetch(redirect()))).status).toBe(409)
        const result = yield* authorization.callback
        expect([result.access, result.refresh]).toEqual(["a2", "r2"])
        const exchange = server.state.tokens[0]
        expect([exchange?.get("grant_type"), exchange?.get("code"), exchange?.get("resource")]).toEqual([
          "authorization_code",
          "accepted",
          server.origin + "/",
        ])
        expect(exchange?.get("code_verifier")).not.toBeNull()
        expect(result.metadata?.discovery).toEqual({
          authorizationServer: server.origin + "/",
          resource: server.origin + "/",
        })
      }),
  },
  {
    name: "completes from a pasted redirect, and keeps waiting after a wrong paste",
    run: (server) =>
      Effect.gen(function* () {
        const { authorization, redirect } = yield* signIn(server.url, { client_id: "client" })
        expect((yield* Effect.flip(authorization.submit(redirect("pasted", "another-sign-in").href))).message).toBe(
          "This URL belongs to a different sign-in",
        )
        expect((yield* Effect.flip(authorization.submit("pasted"))).message).toBe(
          "Paste the full URL from the browser's address bar",
        )
        yield* authorization.submit(` ${redirect("pasted").href}\n`)
        expect((yield* authorization.callback).access).toBe("a2")
        expect(server.state.tokens.map((body) => body.get("code"))).toEqual(["pasted"])
      }),
  },
  {
    // Mobile browsers can copy the address without `http://`.
    name: "completes from a pasted redirect without its scheme, still checking the state",
    run: (server) =>
      Effect.gen(function* () {
        const { authorization, redirect } = yield* signIn(server.url, { client_id: "client" })
        const bare = (url: URL) => url.href.replace("http://", "")
        expect((yield* Effect.flip(authorization.submit(bare(redirect("pasted", "another-sign-in"))))).message).toBe(
          "This URL belongs to a different sign-in",
        )
        yield* authorization.submit(bare(redirect("pasted")))
        expect((yield* authorization.callback).access).toBe("a2")
      }),
  },
  {
    // A denial replayed from an earlier attempt fails this sign-in but isn't shown as the user cancelling.
    name: "shows a cancelled page only for a denial carrying this sign-in's state",
    run: (server) =>
      Effect.gen(function* () {
        const deny = (state?: string) =>
          Effect.gen(function* () {
            const { authorization, redirect } = yield* signIn(server.url, { client_id: "client" })
            const back = redirect()
            back.searchParams.delete("code")
            back.searchParams.set("error", "access_denied")
            if (state !== undefined) back.searchParams.set("state", state)
            const response = yield* Effect.promise(() => fetch(back))
            expect(response.status).toBe(400)
            expect((yield* Effect.flip(authorization.callback)).message).toBe("access_denied")
            return yield* Effect.promise(() => response.text())
          })
        expect(yield* deny()).toContain("Authorization cancelled")
        const stale = yield* deny("another-sign-in")
        expect(stale).toContain("Authorization failed")
        expect(stale).not.toContain("Authorization cancelled")
      }),
  },
  {
    // An empty error_description must not hide the error itself.
    name: "reports the error when error_description is empty",
    run: (server) =>
      Effect.gen(function* () {
        const denial = (back: URL) => {
          back.searchParams.delete("code")
          back.searchParams.set("error", "access_denied")
          back.searchParams.set("error_description", "")
          return back
        }
        const loopback = yield* signIn(server.url, { client_id: "client" })
        const response = yield* Effect.promise(() => fetch(denial(loopback.redirect())))
        expect(yield* Effect.promise(() => response.text())).toContain("Authorization cancelled")
        expect((yield* Effect.flip(loopback.authorization.callback)).message).toBe("access_denied")
        const pasted = yield* signIn(server.url, { client_id: "client" })
        yield* pasted.authorization.submit(denial(pasted.redirect()).href).pipe(Effect.ignore)
        expect((yield* Effect.flip(pasted.authorization.callback)).message).toBe("access_denied")
      }),
  },
  {
    name: "shows a rejected token exchange on the callback page",
    run: (server) =>
      Effect.gen(function* () {
        server.state.token = { _tag: "Reject", error: "invalid_client" }
        const { authorization, redirect } = yield* signIn(server.url, { client_id: "client" })
        const response = yield* Effect.promise(() => fetch(redirect()))
        expect(response.status).toBe(400)
        expect(yield* Effect.promise(() => response.text())).toContain("bad_client_secret")
        expect(Exit.isFailure(yield* Effect.exit(authorization.callback))).toBe(true)
      }),
  },
  {
    name: "listens on a loopback redirect, or the one configured",
    run: (server) =>
      Effect.gen(function* () {
        expect((yield* signIn(server.url, { client_id: "client" })).sent.searchParams.get("redirect_uri")).toMatch(
          /^http:\/\/127\.0\.0\.1:\d+\/callback$/,
        )
        const free = Bun.serve({ port: 0, fetch: () => new Response() })
        const fixed = `http://127.0.0.1:${free.port}/fixed-callback`
        free.stop(true)
        expect(
          (yield* signIn(server.url, { client_id: "client", redirect_uri: fixed })).sent.searchParams.get(
            "redirect_uri",
          ),
        ).toBe(fixed)
      }),
  },
  {
    name: "refuses an authorization endpoint that is not http or https",
    server: { metadata: { authorization_endpoint: "file:///tmp/authorize" } },
    run: (server) =>
      Effect.gen(function* () {
        expect(String(yield* Effect.flip(signIn(server.url)))).toContain("returned a file: authorization URL")
      }),
  },
  {
    name: "follows the 401 to the resource metadata, and names the published resource rather than the configured query",
    server: { prm: "header", as: "/as" },
    run: (server) =>
      Effect.gen(function* () {
        const { authorization, sent, redirect } = yield* signIn(`${server.url}?oauth=initialize`, {
          client_id: "client",
        })
        expect(sent.pathname).toBe("/as/authorize")
        yield* Effect.promise(() => fetch(redirect()))
        const result = yield* authorization.callback
        expect([sent.searchParams.get("resource"), server.state.tokens[0]?.get("resource")]).toEqual([
          server.url,
          server.url,
        ])
        expect(result.metadata?.discovery).toEqual({ authorizationServer: `${server.origin}/as`, resource: server.url })
      }),
  },
  {
    name: "uses configured authorization server metadata when the resource publishes none",
    run: (server) =>
      Effect.gen(function* () {
        const resource = yield* Effect.acquireRelease(
          Effect.sync(() => Bun.serve({ port: 0, fetch: () => new Response(null, { status: 404 }) })),
          (resource) => Effect.sync(() => resource.stop(true)),
        )
        const url = `${resource.url.origin}/mcp`
        const { sent } = yield* signIn(url, {
          client_id: "client",
          auth_server_metadata_url: `${server.origin}/.well-known/oauth-authorization-server`,
        })
        expect([sent.origin, sent.pathname, sent.searchParams.get("resource")]).toEqual([
          server.origin,
          "/authorize",
          url,
        ])
      }),
  },
  {
    name: "asks for offline_access without forcing consent, and keeps the scope a token response leaves out (#58319)",
    server: { metadata: { scopes_supported: ["read", "offline_access"] } },
    run: (server) =>
      Effect.gen(function* () {
        server.state.token = { _tag: "Issue", body: { access_token: "a2", token_type: "Bearer" } }
        const { authorization, sent, redirect } = yield* signIn(server.url, { client_id: "client", scope: "read" })
        expect([sent.searchParams.get("scope"), sent.searchParams.has("prompt")]).toEqual([
          "read offline_access",
          false,
        ])
        yield* Effect.promise(() => fetch(redirect()))
        expect((yield* authorization.callback).metadata?.scope).toBe("read offline_access")
      }),
  },
  {
    name: "accepts an issuer that adds a trailing slash, and nothing else (#50036)",
    server: { prm: "header", resource: "/mcp", issuer: "/" },
    run: (server) =>
      Effect.gen(function* () {
        expect((yield* signIn(server.url, { client_id: "client" })).sent.pathname).toBe("/authorize")
        server.state.issuer = "/other"
        expect(String(yield* Effect.flip(signIn(server.url, { client_id: "client" })))).toContain("Issuer mismatch")
      }),
  },
  {
    // Entra's multi-tenant authorities (common, organizations) name the literal `{tenantid}` issuer template instead of
    // the authority URL.
    name: "accepts Entra's {tenantid} issuer template on a multi-tenant authority, and nothing else (#64854)",
    server: { prm: "header", resource: "/mcp", as: "/organizations/v2.0", issuer: "/{tenantid}/v2.0" },
    run: (server) =>
      Effect.gen(function* () {
        const { authorization, sent, redirect } = yield* signIn(server.url, { client_id: "client" })
        expect(sent.pathname).toBe("/organizations/v2.0/authorize")
        yield* Effect.promise(() => fetch(redirect()))
        const result = yield* authorization.callback
        expect(result.access).toBe("a2")
        expect(result.metadata?.issuer).toBe(`${server.origin}/{tenantid}/v2.0`)
        expect(result.metadata?.discovery).toEqual({
          authorizationServer: `${server.origin}/organizations/v2.0`,
          resource: server.url,
        })
        for (const issuer of [
          "/other/v2.0",
          "/{tenant}/v2.0",
          "/{tenantid}/v1.0",
          "/{tenantid}",
          "/{tenantid}/v2.0/",
          "/{tenantid}/v2.0?x=1",
          "/{tenantid}/v2.0#x",
          "/other/../{tenantid}/v2.0",
          "https://login.example/{tenantid}/v2.0",
          `${server.origin.replace("://", "://user@")}/{tenantid}/v2.0`,
        ]) {
          server.state.issuer = issuer
          expect(String(yield* Effect.flip(signIn(server.url, { client_id: "client" })))).toContain("Issuer mismatch")
        }
      }),
  },
  {
    name: "rejects Entra's {tenantid} issuer template when the authority has no tenant segment (#64854)",
    server: { prm: "header", resource: "/mcp", issuer: "/{tenantid}" },
    run: (server) =>
      Effect.gen(function* () {
        expect(String(yield* Effect.flip(signIn(server.url, { client_id: "client" })))).toContain("Issuer mismatch")
      }),
  },
  {
    name: "asks Google for offline access so it issues a refresh token (#59820)",
    server: { metadata: { authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth" } },
    run: (server) =>
      Effect.gen(function* () {
        expect((yield* signIn(server.url, { client_id: "client" })).sent.searchParams.get("access_type")).toBe(
          "offline",
        )
      }),
  },
  {
    name: "forwards iss from the redirect to a server that advertises it",
    server: { metadata: { authorization_response_iss_parameter_supported: true } },
    run: (server) =>
      Effect.gen(function* () {
        const { authorization, redirect } = yield* signIn(server.url)
        const back = redirect()
        back.searchParams.set("iss", server.origin)
        yield* Effect.promise(() => fetch(back))
        expect((yield* authorization.callback).access).toBe("a2")
      }),
  },
  {
    name: "uses the client metadata document with a server that takes public CIMD clients",
    server: {
      metadata: { client_id_metadata_document_supported: true, token_endpoint_auth_methods_supported: ["none"] },
    },
    run: (server) =>
      Effect.gen(function* () {
        const { authorization, sent, redirect } = yield* signIn(server.url)
        expect(sent.searchParams.get("client_id")).toBe(McpOAuth.CLIENT_METADATA_URL)
        yield* Effect.promise(() => fetch(redirect()))
        const result = yield* authorization.callback
        expect(server.state.registrations).toEqual([])
        expect(server.state.tokens[0]?.get("client_id")).toBe(McpOAuth.CLIENT_METADATA_URL)
        expect(McpOAuth.clientFromCredential(result)).toEqual({
          client_id: McpOAuth.CLIENT_METADATA_URL,
          issuer: server.origin,
        })
        // A custom redirect_uri can't be in the published document, so the client registers.
        expect(
          (yield* signIn(server.url, { redirect_uri: "http://127.0.0.1:0/custom" })).sent.searchParams.get("client_id"),
        ).toBe("registered")
      }),
  },
  {
    name: "registers dynamically with a server that takes no public clients, redeeming with the redirect the browser used",
    server: {
      metadata: {
        client_id_metadata_document_supported: true,
        token_endpoint_auth_methods_supported: ["client_secret_post"],
      },
    },
    run: (server) =>
      Effect.gen(function* () {
        const { authorization, sent, redirect } = yield* signIn(server.url)
        expect(sent.searchParams.get("client_id")).toBe("registered")
        const back = redirect()
        expect(server.state.registrations).toEqual([
          expect.objectContaining({
            client_name: "opencode",
            client_uri: "https://opencode.ai",
            logo_uri: "https://opencode.ai/web-app-manifest-512x512.png",
            redirect_uris: [`http://127.0.0.1:${back.port}/callback`, `http://localhost:${back.port}/callback`],
          }),
        ])
        // Clerk's consent page rewrites 127.0.0.1 to localhost; the browser reaches the same listener.
        yield* Effect.promise(() => fetch(back, { headers: { host: `localhost:${back.port}` } }))
        yield* authorization.callback
        expect(server.state.tokens[0]?.get("redirect_uri")).toBe(`http://localhost:${back.port}/callback`)
        // A pasted localhost redirect is redeemed with it too.
        const pasted = yield* signIn(server.url)
        const localhost = pasted.redirect()
        localhost.hostname = "localhost"
        yield* pasted.authorization.submit(localhost.href)
        yield* pasted.authorization.callback
        expect(server.state.tokens[1]?.get("redirect_uri")).toBe(`http://localhost:${localhost.port}/callback`)
      }),
  },
  {
    name: "reuses the client an earlier login registered, ignoring a corrupt one",
    run: (server) =>
      Effect.gen(function* () {
        const saved = (client: unknown) => memoryCredentials([credential({ url: server.url, metadata: { client } })])
        const reused = yield* signIn(server.url, undefined, saved({ client_id: "earlier", issuer: server.origin }))
        expect([reused.sent.searchParams.get("client_id"), server.state.registrations]).toEqual(["earlier", []])
        yield* signIn(server.url, undefined, saved("corrupt"))
        expect(server.state.registrations).toHaveLength(1)
      }),
  },
  {
    name: "signs in again on the port a registered client names, or registers again when it is taken (#62331)",
    run: (server) =>
      Effect.gen(function* () {
        const free = Bun.serve({ port: 0, fetch: () => new Response(null) })
        const port = free.port
        free.stop(true)
        const client = {
          client_id: "registered-before",
          redirect_uris: [`http://127.0.0.1:${port}/callback`, `http://localhost:${port}/callback`],
        }
        const store = () => memoryCredentials([credential({ url: "unused", expires: 0, metadata: { client } })])
        const port_ = (sent: URL) => new URL(sent.searchParams.get("redirect_uri") ?? "").port
        const reused = (yield* Effect.scoped(signIn(server.url, undefined, store()))).sent
        expect([port_(reused), reused.searchParams.get("client_id"), server.state.registrations]).toEqual([
          String(port),
          "registered-before",
          [],
        ])
        const holder = yield* Effect.acquireRelease(
          Effect.sync(() => Bun.serve({ port, hostname: "127.0.0.1", fetch: () => new Response(null) })),
          (holder) => Effect.sync(() => holder.stop(true)),
        )
        void holder
        const registered = (yield* signIn(server.url, undefined, store())).sent
        expect(port_(registered)).not.toBe(String(port))
        expect([registered.searchParams.get("client_id"), server.state.registrations.length]).toEqual(["registered", 1])
      }),
  },
  {
    name: "stores the token expiry on the effect clock",
    run: (server) =>
      Effect.gen(function* () {
        server.state.token = { _tag: "Issue", body: { access_token: "a2", token_type: "Bearer", expires_in: 3600 } }
        yield* TestClock.setTime(1_000)
        const { authorization, redirect } = yield* signIn(server.url, { client_id: "client" })
        yield* authorization.submit(redirect().href)
        expect((yield* authorization.callback).expires).toBe(1_000 + 3_600_000)
      }).pipe(Effect.provide(TestClock.layer())),
  },
]

describe("MCP OAuth sign-in", () => {
  for (const row of signIns)
    test(row.name, async () => {
      const server = authServer(row.server)
      await Effect.runPromise(Effect.scoped(row.run(server))).finally(() => server.server.stop(true))
    })
})

// Two instances over one database file, each with its own connection, lock table and file lock client, like two
// OpenCode processes sharing credentials.
const instance = (file: string) =>
  ManagedRuntime.make(
    AppNodeBuilder.build(Credential.node, [Database.node.replace(Database.configured({ path: file }))]),
  )
type Instance = ReturnType<typeof instance>

const processes = async (
  url: string,
  input: { expires?: number; metadata?: Record<string, unknown>; config?: ConfigMCP.Remote } = {},
) => {
  const tmp = await tmpdir()
  const file = path.join(tmp.path, "opencode.db")
  const first = instance(file)
  const second = instance(file)
  const row = credential({ url, expires: input.expires, metadata: input.metadata })
  await first.runPromise(Credential.Service.use((credentials) => credentials.create(row)))
  const config = input.config ?? remote(url, { client_id: "client" })
  return {
    first,
    second,
    provider: (runtime: Instance = first) =>
      runtime.runPromise(
        Credential.Service.use((credentials) =>
          credentials
            .get(id)
            .pipe(
              Effect.flatMap((saved) =>
                McpOAuth.connectProvider({ server: "test", target: target(config), credential: saved }),
              ),
            ),
        ),
      ),
    /** The credential as the other instance reads it. */
    stored: async () => {
      const value = (await second.runPromise(Credential.Service.use((credentials) => credentials.get(id))))?.value
      return value?.type === "oauth" ? value : undefined
    },
    create: (value: Credential.Info["value"]) =>
      first.runPromise(Credential.Service.use((credentials) => credentials.create({ integrationID, value }))),
    remove: () => second.runPromise(Credential.Service.use((credentials) => credentials.remove(id))),
    async [Symbol.asyncDispose]() {
      await Promise.all([first.dispose(), second.dispose()])
      await tmp[Symbol.asyncDispose]()
    },
  }
}

// Loads the provider's tokens, unless it already did, then hands it a 401 as the transport would.
const unauthorized = (provider: AuthProvider, url: string, header?: string, loaded = false) =>
  Promise.resolve(loaded ? undefined : provider.token())
    .then(() =>
      provider.onUnauthorized?.({
        response: new Response(null, { status: 401, headers: header ? { "WWW-Authenticate": header } : {} }),
        serverUrl: new URL(url),
        fetchFn: fetch,
      }),
    )
    .catch((error: unknown) => error)

const connect = (provider: AuthProvider, url: string, config = remote(url, { client_id: "client" })) =>
  Effect.runPromise(
    Effect.scoped(
      McpClient.connect({ server: "test", target: target(config), directory: import.meta.dir, authProvider: provider }),
    ).pipe(Effect.provide(hostEnvironmentLayer), Effect.exit),
  )
const failure = (exit: Awaited<ReturnType<typeof connect>>) => Exit.isFailure(exit) && Cause.squash(exit.cause)

type Processes = Awaited<ReturnType<typeof processes>>

// Signed out in place: the row stays selected so no other account takes over, but holds no tokens.
const invalidated = (value: Credential.OAuth | undefined) =>
  value !== undefined && Credential.isInvalidated(value) && value.access === "" && value.refresh === ""

const refreshes: ReadonlyArray<{
  readonly name: string
  readonly server?: Options
  /** The saved credential: when it expires, and what it remembers. */
  readonly saved?: (server: Server) => { expires?: number; metadata?: Record<string, unknown> }
  readonly config?: (server: Server) => ConfigMCP.Remote
  readonly run: (server: Server, saved: Processes) => Promise<void>
}> = [
  {
    name: "refreshes a token that expires within 30 seconds with the saved discovery and granted scope (#66175), without probing the server",
    server: { as: "/as" },
    saved: (server) => ({
      expires: Date.now() + 10_000,
      metadata: {
        scope: "api://app/.default offline_access",
        discovery: { authorizationServer: `${server.origin}/as`, resource: server.url },
      },
    }),
    run: async (server, saved) => {
      expect(await (await saved.provider()).token()).toBe("a2")
      expect(server.state.tokens.map((body) => [body.get("resource"), body.get("scope")])).toEqual([
        [server.url, "api://app/.default offline_access"],
      ])
      expect(server.state.paths).not.toContain("/mcp")
      expect((await saved.stored())?.access).toBe("a2")
    },
  },
  {
    name: "sends the current token when a refresh ahead of expiry fails",
    saved: (server) => ({
      expires: Date.now() + 10_000,
      metadata: { discovery: { authorizationServer: server.origin, resource: server.url } },
    }),
    run: async (server, saved) => {
      server.state.token = { _tag: "Unavailable" }
      expect(await (await saved.provider()).token()).toBe("a1")
      expect((await saved.stored())?.access).toBe("a1")
    },
  },
  {
    name: "keeps the credential when a refresh ahead of expiry is rejected, and signs out only on the 401",
    saved: (server) => ({
      expires: Date.now() + 10_000,
      metadata: { discovery: { authorizationServer: server.origin, resource: server.url } },
    }),
    run: async (server, saved) => {
      server.state.token = { _tag: "Reject", error: "invalid_grant" }
      const provider = await saved.provider()
      expect([await provider.token(), await provider.token()]).toEqual(["a1", "a1"])
      expect(server.state.tokens).toHaveLength(1)
      expect((await saved.stored())?.access).toBe("a1")
      expect(await unauthorized(provider, server.url, undefined, true)).toBeInstanceOf(UnauthorizedError)
      expect(invalidated(await saved.stored())).toBe(true)
    },
  },
  {
    name: "refreshes the credential it was made with, not one signed in since",
    server: { guarded: true },
    run: async (server, saved) => {
      const provider = await saved.provider()
      const newer = await saved.create(credential({ access: "other", refresh: "other-refresh", url: server.url }).value)
      await provider.token()
      await unauthorized(provider, server.url)
      expect(server.state.tokens.map((body) => body.get("refresh_token"))).toEqual(["r1"])
      expect([(await saved.stored())?.access]).toEqual(["a2"])
      const untouched = await saved.second.runPromise(
        Credential.Service.use((credentials) => credentials.get(newer.id)),
      )
      expect(untouched?.value.type === "oauth" && untouched.value.access).toBe("other")
    },
  },
  {
    name: "keeps the configured URL when the metadata echoes the dialed query",
    server: { prm: "path" },
    run: async (server, saved) => {
      // The transport dials with ?codemode=false and the 401 points at metadata that echoes it.
      await unauthorized(
        await saved.provider(),
        `${server.url}?codemode=false`,
        `Bearer resource_metadata="${server.origin}/.well-known/oauth-protected-resource/mcp?codemode=false"`,
      )
      expect(server.state.tokens[0]?.get("resource")).toBe(server.url)
    },
  },
  {
    name: "names the published resource on refresh when the configured URL has a query",
    server: { prm: "well-known" },
    config: (server) => remote(`${server.url}?oauth=initialize`, { client_id: "client" }),
    run: async (server, saved) => {
      await unauthorized(
        await saved.provider(),
        `${server.url}?oauth=initialize&codemode=false`,
        `Bearer resource_metadata="${server.origin}/.well-known/oauth-protected-resource"`,
      )
      expect(server.state.tokens[0]?.get("resource")).toBe(server.url)
    },
  },
  {
    name: "follows the 401 to the resource for a login saved without discovery, and saves it",
    server: { prm: "header", resource: "/", as: "/as" },
    saved: () => ({ expires: Date.now() - 1_000 }),
    run: async (server, saved) => {
      await unauthorized(await saved.provider(), server.url, `Bearer resource_metadata="${server.origin}/prm"`)
      expect(server.state.tokens.map((body) => body.get("resource"))).toEqual([`${server.origin}/`])
      expect((await saved.stored())?.metadata?.discovery).toEqual({
        authorizationServer: `${server.origin}/as`,
        resource: `${server.origin}/`,
      })
    },
  },
  {
    // Entra's multi-tenant authorities name the literal `{tenantid}` issuer template (#64854).
    name: "rediscovers through Entra's {tenantid} issuer template after a 401 (#64854)",
    server: { prm: "header", resource: "/", as: "/organizations/v2.0", issuer: "/{tenantid}/v2.0" },
    saved: (server) => ({
      expires: Date.now() - 1_000,
      metadata: { issuer: `${server.origin}/{tenantid}/v2.0` },
    }),
    run: async (server, saved) => {
      await unauthorized(await saved.provider(), server.url, `Bearer resource_metadata="${server.origin}/prm"`)
      const stored = await saved.stored()
      expect([stored?.access, stored?.metadata?.issuer]).toEqual(["a2", `${server.origin}/{tenantid}/v2.0`])
      expect(stored?.metadata?.discovery).toEqual({
        authorizationServer: `${server.origin}/organizations/v2.0`,
        resource: `${server.origin}/`,
      })
    },
  },
  {
    name: "refreshes through a saved discovery whose issuer is Entra's {tenantid} template (#64854)",
    server: { as: "/organizations/v2.0", issuer: "/{tenantid}/v2.0" },
    saved: (server) => ({
      expires: Date.now() + 10_000,
      metadata: {
        issuer: `${server.origin}/{tenantid}/v2.0`,
        discovery: { authorizationServer: `${server.origin}/organizations/v2.0`, resource: server.url },
      },
    }),
    run: async (server, saved) => {
      expect(await (await saved.provider()).token()).toBe("a2")
      expect(server.state.tokens.map((body) => body.get("grant_type"))).toEqual(["refresh_token"])
      expect(server.state.paths).not.toContain("/mcp")
    },
  },
  {
    name: "refreshes through configured authorization server metadata",
    config: (server) =>
      remote(`${server.origin}/elsewhere`, {
        client_id: "client",
        auth_server_metadata_url: `${server.origin}/.well-known/oauth-authorization-server`,
      }),
    run: async (server, saved) => {
      await unauthorized(await saved.provider(), `${server.origin}/elsewhere`)
      expect([server.state.tokens[0]?.get("grant_type"), server.state.tokens[0]?.get("resource")]).toEqual([
        "refresh_token",
        `${server.origin}/elsewhere`,
      ])
    },
  },
  {
    name: "refreshes a refused token and retries with it, failing without signing out while the token endpoint answers 503",
    server: { guarded: true },
    run: async (server, saved) => {
      server.state.token = { _tag: "Unavailable" }
      const failed = failure(await connect(await saved.provider(), server.url))
      expect(failed).toBeInstanceOf(McpClient.ConnectError)
      expect(failed instanceof McpClient.ConnectError && [failed.refusal, failed.message]).toEqual([
        undefined,
        "Could not refresh the OAuth token: HTTP 503 (temporarily_unavailable)",
      ])
      expect((await saved.stored())?.access).toBe("a1")
      server.state.token = issue()
      expect(Exit.isSuccess(await connect(await saved.provider(), server.url))).toBe(true)
      expect(server.state.tokens.map((body) => body.get("refresh_token"))).toEqual(["r1", "r1"])
      const value = await saved.stored()
      expect([value?.access, value?.refresh, value?.metadata?.issuer]).toEqual(["a2", "r2", server.origin])
    },
  },
  {
    name: "needs a sign-in after one refresh when the server still refuses the refreshed token (#67044)",
    run: async (server, saved) => {
      const failed = failure(await connect(await saved.provider(), server.url))
      expect(failed).toBeInstanceOf(McpClient.NeedsAuthError)
      expect(server.state.tokens.map((body) => body.get("refresh_token"))).toEqual(["r1"])
    },
  },
  {
    name: "fails without signing out when the token endpoint is unreachable",
    server: { guarded: true },
    run: async (server, saved) => {
      const closed = Bun.serve({ port: 0, fetch: () => new Response(null, { status: 404 }) })
      closed.stop(true)
      server.state.tokenEndpoint = `${closed.url.origin}/token`
      const failed = failure(await connect(await saved.provider(), server.url))
      expect(failed instanceof McpClient.ConnectError && failed.refusal).toBe(undefined)
      expect((await saved.stored())?.access).toBe("a1")
      server.state.tokenEndpoint = undefined
      expect(Exit.isSuccess(await connect(await saved.provider(), server.url))).toBe(true)
    },
  },
  {
    name: "signs out when the token endpoint answers invalid_grant",
    server: { guarded: true },
    run: async (server, saved) => {
      server.state.token = { _tag: "Reject", error: "invalid_grant" }
      expect(failure(await connect(await saved.provider(), server.url))).toBeInstanceOf(McpClient.NeedsAuthError)
      expect(invalidated(await saved.stored())).toBe(true)
      // Signed out, it sends nothing until a new sign-in.
      expect(failure(await connect(await saved.provider(), server.url))).toBeInstanceOf(McpClient.NeedsAuthError)
      expect(server.state.tokens).toHaveLength(1)
    },
  },
  {
    name: "forgets a registered client the token endpoint rejects with invalid_client, so the next login registers anew (#76190)",
    server: { guarded: true },
    config: (server) => remote(server.url),
    saved: () => ({ metadata: { client: { client_id: "dcr-1", redirect_uris: ["http://127.0.0.1:1/callback"] } } }),
    run: async (server, saved) => {
      server.state.token = { _tag: "Reject", error: "invalid_client" }
      expect(failure(await connect(await saved.provider(), server.url))).toBeInstanceOf(McpClient.NeedsAuthError)
      const stored = await saved.stored()
      expect(server.state.tokens.map((body) => body.get("client_id"))).toEqual(["dcr-1"])
      expect(invalidated(stored)).toBe(true)
      expect(stored && McpOAuth.clientFromCredential(stored)).toBe(undefined)
    },
  },
  {
    name: "keeps the registered client when the token endpoint rejects only the refresh token",
    server: { guarded: true },
    config: (server) => remote(server.url),
    saved: () => ({ metadata: { client: { client_id: "dcr-1", redirect_uris: ["http://127.0.0.1:1/callback"] } } }),
    run: async (server, saved) => {
      server.state.token = { _tag: "Reject", error: "invalid_grant" }
      expect(failure(await connect(await saved.provider(), server.url))).toBeInstanceOf(McpClient.NeedsAuthError)
      const stored = await saved.stored()
      expect(invalidated(stored)).toBe(true)
      expect(stored && McpOAuth.clientFromCredential(stored)?.client_id).toBe("dcr-1")
    },
  },
  {
    name: "signs out when the token endpoint names invalid_grant in `code` instead of `error` (#71723)",
    server: { guarded: true },
    run: async (server, saved) => {
      server.state.token = { _tag: "RejectAsCode" }
      expect(failure(await connect(await saved.provider(), server.url))).toBeInstanceOf(McpClient.NeedsAuthError)
      expect(invalidated(await saved.stored())).toBe(true)
    },
  },
  {
    name: "keeps another saved account unselected when a refused refresh signs out the active one (#73776)",
    run: async (server, saved) => {
      const other = await saved.first.runPromise(
        Credential.Service.use((credentials) =>
          credentials.create({
            integrationID,
            value: credential({ access: "other", refresh: "other-refresh", url: server.url }).value,
            activate: false,
          }),
        ),
      )
      server.state.token = { _tag: "Reject", error: "invalid_grant" }
      expect(await unauthorized(await saved.provider(), server.url)).toBeInstanceOf(UnauthorizedError)
      const rows = await saved.second.runPromise(
        Credential.Service.use((credentials) => credentials.list(integrationID)),
      )
      expect(rows.map((row) => row.id).toSorted()).toEqual([id, other.id].toSorted())
      expect(rows.at(-1)?.id).toBe(id)
      expect(invalidated(await saved.stored())).toBe(true)
    },
  },
  {
    name: "refreshes again without the scope when the authorization server refuses one (#69605)",
    saved: () => ({ metadata: { scope: "mcp.read" } }),
    run: async (server, saved) => {
      server.state.token = { _tag: "ScopeRefused" }
      await unauthorized(await saved.provider(), server.url)
      expect(server.state.tokens.map((body) => body.get("scope"))).toEqual(["mcp.read", null])
      expect((await saved.stored())?.access).toBe("a2")
    },
  },
  {
    name: "signs out a credential without client information, without asking",
    config: (server) => remote(server.url),
    run: async (server, saved) => {
      expect(await unauthorized(await saved.provider(), server.url)).toBeInstanceOf(UnauthorizedError)
      expect(server.state.tokens).toEqual([])
      expect(invalidated(await saved.stored())).toBe(true)
    },
  },
  {
    name: "names only the error code of a token endpoint that answers without an OAuth error",
    run: async (server, saved) => {
      server.state.token = { _tag: "Html" }
      const error = await unauthorized(await saved.provider(), server.url)
      expect(error instanceof OAuthError && error.message).toBe("Could not refresh the OAuth token: server_error")
      expect((await saved.stored())?.access).toBe("a1")
    },
  },
  {
    name: "sends nothing to an authorization server other than the one that issued the credential",
    server: { prm: "header", resource: "/" },
    // Saved before discovery was stored: only the issuer the login found is known.
    saved: () => ({ metadata: { issuer: "https://auth.legit.example" } }),
    run: async (server, saved) => {
      const error = await unauthorized(
        await saved.provider(),
        server.url,
        `Bearer resource_metadata="${server.origin}/prm"`,
      )
      expect(error).toBeInstanceOf(UnauthorizedError)
      expect(server.state.tokens).toEqual([])
      const value = await saved.stored()
      expect([value?.access, value?.metadata?.issuer]).toEqual(["a1", "https://auth.legit.example"])
    },
  },
  {
    name: "keeps the credential when the refresh times out",
    run: async (server, saved) => {
      server.state.token = { _tag: "Hang" }
      const error = await saved.first.runPromise(
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const provider = yield* McpOAuth.connectProvider({
            server: "test",
            target: target(remote(server.url, { client_id: "client" })),
            credential: yield* credentials.get(id),
          })
          const pending = unauthorized(provider, server.url)
          while (server.state.tokens.length === 0) yield* Effect.promise(() => Bun.sleep(1))
          yield* TestClock.adjust("30 seconds")
          const error = yield* Effect.promise(() => pending)
          // The caller gave up, but the request runs on in case the server already rotated the refresh token.
          let aborted = false
          void server.state.aborted.promise.then(() => {
            aborted = true
          })
          yield* drain
          expect(aborted).toBe(false)
          yield* TestClock.adjust("5 minutes")
          return error
        }).pipe(Effect.provide(TestClock.layer())),
      )
      expect(error instanceof OAuthError && error.code).toBe("temporarily_unavailable")
      expect((await saved.stored())?.access).toBe("a1")
      expect(await server.state.aborted.promise).toBe(true)
    },
  },
  {
    name: "needs a sign-in when the server asks for more scope",
    run: async (server, saved) => {
      const scoped = Bun.serve({
        port: 0,
        fetch: () =>
          new Response(null, {
            status: 403,
            headers: { "WWW-Authenticate": 'Bearer error="insufficient_scope", scope="admin"' },
          }),
      })
      const exit = await connect(await saved.provider(), `${scoped.url.origin}/mcp`).finally(() => scoped.stop(true))
      expect(failure(exit)).toBeInstanceOf(McpClient.NeedsAuthError)
      void server
    },
  },
]

// A legacy MCP server that mints a session, which the client ends with a DELETE when it closes.
const legacyServer = () => {
  const seen: Array<{ readonly method: string; readonly token: string | null }> = []
  const server = Bun.serve({
    port: 0,
    async fetch(request) {
      seen.push({ method: request.method, token: request.headers.get("authorization") })
      if (request.method === "DELETE") return new Response(null, { status: 200 })
      if (request.method !== "POST") return new Response(null, { status: 405 })
      const message: unknown = await request.json()
      if (!isRecord(message)) return new Response(null, { status: 400 })
      if (message.id === undefined) return new Response(null, { status: 202 })
      const result =
        message.method === "initialize"
          ? {
              protocolVersion: isRecord(message.params) ? message.params.protocolVersion : undefined,
              capabilities: { tools: {} },
              serverInfo: { name: "legacy", version: "1.0.0" },
            }
          : { tools: [] }
      return Response.json({ jsonrpc: "2.0", id: message.id, result }, { headers: { "mcp-session-id": "session" } })
    },
  })
  return { url: server.url, seen, stop: (force: boolean) => server.stop(force) }
}

describe("MCP OAuth refresh", () => {
  for (const row of refreshes)
    test(row.name, async () => {
      const server = authServer(row.server)
      await using saved = await processes(server.url, { ...row.saved?.(server), config: row.config?.(server) })
      await row.run(server, saved).finally(() => server.server.stop(true))
    })

  test("asks nothing of a server that refuses a connection with no credential", async () => {
    const server = authServer()
    const provider = await Effect.runPromise(
      McpOAuth.connectProvider({
        server: "test",
        target: target(remote(server.url, { client_id: "client" })),
        credential: undefined,
      }).pipe(Effect.provideService(Credential.Service, memoryCredentials())),
    )
    const exit = await connect(provider, server.url).finally(() => server.server.stop(true))
    expect(failure(exit)).toBeInstanceOf(McpClient.NeedsAuthError)
    expect(server.state.paths.every((item) => item === "/mcp")).toBe(true)
  })

  test("ends a legacy session with the token last used instead of asking for one that could start a refresh (#71902)", async () => {
    const server = legacyServer()
    // Every call hands out a new token, as a refresh would, so a token closing asked for shows as one never sent.
    let calls = 0
    const provider: AuthProvider = { token: async () => `t${++calls}` }
    const url = `${server.url.origin}/mcp`
    const exit = await connect(
      provider,
      url,
      new ConfigMCP.Remote({ type: "remote", url, protocol: "legacy" }),
    ).finally(() => server.stop(true))
    expect(Exit.isSuccess(exit)).toBe(true)
    const ended = server.seen.filter((item) => item.method === "DELETE")
    expect(ended).toHaveLength(1)
    expect(ended[0]?.token).toBe(`Bearer t${calls}`)
    expect(calls).toBe(server.seen.length - ended.length)
  })

  test("leaves tokens with time left, without a lifetime, or saved without discovery to the 401", async () => {
    const server = authServer()
    const discovery = { authorizationServer: server.origin, resource: server.url }
    for (const saved of [
      { expires: Date.now() + 60_000, metadata: { discovery } },
      { expires: 0, metadata: { discovery } },
      { expires: Date.now() + 10_000 },
    ]) {
      await using instances = await processes(server.url, saved)
      expect(await (await instances.provider()).token()).toBe("a1")
    }
    server.server.stop(true)
    expect(server.state.tokens).toEqual([])
  })
})

describe("MCP OAuth across processes", () => {
  // A token endpoint that rotates refresh tokens and rejects reuse. The test releases each response.
  const rotating = () => {
    const state = { current: "r1", generation: 1 }
    const sent: string[] = []
    const received = Promise.withResolvers<void>()
    const release = Promise.withResolvers<void>()
    const server = Bun.serve({
      port: 0,
      async fetch(request) {
        if (request.method !== "POST" || new URL(request.url).pathname !== "/token")
          return new Response(null, { status: 404 })
        const token = new URLSearchParams(await request.text()).get("refresh_token") ?? ""
        sent.push(token)
        received.resolve()
        await release.promise
        if (token !== state.current) return Response.json({ error: "invalid_grant" }, { status: 400 })
        state.generation++
        state.current = `r${state.generation}`
        return Response.json({
          access_token: `a${state.generation}`,
          token_type: "Bearer",
          refresh_token: state.current,
          expires_in: 3600,
        })
      },
    })
    return { server, url: server.url.href, sent, received: received.promise, release: () => release.resolve() }
  }

  test("sends one refresh when two instances refresh the same credential at once", async () => {
    const endpoint = rotating()
    await using saved = await processes(endpoint.url)
    const [first, second] = await Promise.all([saved.provider(saved.first), saved.provider(saved.second)])
    const pending = unauthorized(first, endpoint.url)
    // The first instance holds the credential lock until its rotated tokens are saved.
    await endpoint.received
    const waiting = unauthorized(second, endpoint.url)
    endpoint.release()
    await Promise.all([pending, waiting]).finally(() => endpoint.server.stop(true))
    expect(endpoint.sent).toEqual(["r1"])
    expect([await first.token(), await second.token()]).toEqual(["a2", "a2"])
    expect((await saved.stored())?.refresh).toBe("r2")
  })

  test("uses the stored tokens instead of spending a refresh token another instance already spent", async () => {
    const endpoint = rotating()
    endpoint.release()
    await using saved = await processes(endpoint.url)
    const stale = await saved.provider(saved.first)
    const other = await saved.provider(saved.second)
    // Loaded before the other instance spends the refresh token.
    await stale.token()
    await unauthorized(other, endpoint.url)
    await unauthorized(stale, endpoint.url, undefined, true).finally(() => endpoint.server.stop(true))
    expect(endpoint.sent).toEqual(["r1"])
    expect(await stale.token()).toBe("a2")
  })

  test("needs a sign-in, without a request, when another instance signed out", async () => {
    const endpoint = rotating()
    endpoint.release()
    await using saved = await processes(endpoint.url)
    const provider = await saved.provider()
    await saved.remove()
    expect(await unauthorized(provider, endpoint.url).finally(() => endpoint.server.stop(true))).toBeInstanceOf(
      UnauthorizedError,
    )
    expect(endpoint.sent).toEqual([])
  })
})

describe("loggedFetch", () => {
  test("logs a warning and returns a rejected promise when injected fetch throws synchronously", async () => {
    const warnings: unknown[] = []
    const failure = new Error("sync boom")
    const throwingFetch: typeof fetch = Object.assign(
      () => {
        throw failure
      },
      { preconnect: () => {} },
    )
    const request = await Effect.runPromise(
      McpOAuth.loggedFetch({ server: "demo" }).pipe(
        Effect.provide(
          Layer.merge(
            Layer.succeed(FetchHttpClient.Fetch, throwingFetch),
            Logger.layer([
              Logger.make((entry) => {
                if (entry.logLevel === "Warn") warnings.push(entry.message)
              }),
            ]),
          ),
        ),
      ),
    )

    const pending = request("https://example.com/mcp")
    expect(pending).toBeInstanceOf(Promise)
    await expect(pending).rejects.toBe(failure)
    expect(warnings.some((message) => Array.isArray(message) && message.includes("mcp http request failed"))).toBe(true)
  })

  test("sends the server's configured headers only to its own origin", async () => {
    const sent: { url: string; headers: Headers }[] = []
    const recordingFetch: typeof fetch = Object.assign(
      async (url: string | URL | Request, init?: RequestInit) => {
        sent.push({ url: String(url), headers: new Headers(init?.headers) })
        return new Response("{}")
      },
      { preconnect: () => {} },
    )
    const request = await Effect.runPromise(
      McpOAuth.loggedFetch({
        server: "demo",
        target: target(
          new ConfigMCP.Remote({
            type: "remote",
            url: "https://mcp.example.com/mcp",
            headers: { "CF-Access-Client-Id": "id" },
          }),
        ),
      }).pipe(Effect.provide(Layer.succeed(FetchHttpClient.Fetch, recordingFetch))),
    )

    await request("https://mcp.example.com/.well-known/oauth-protected-resource/mcp", {
      headers: { accept: "application/json" },
    })
    await request(new URL("https://auth.example.com/.well-known/oauth-authorization-server"))

    expect(sent[0]?.headers.get("cf-access-client-id")).toBe("id")
    expect(sent[0]?.headers.get("accept")).toBe("application/json")
    expect(sent[1]?.headers.get("cf-access-client-id")).toBeNull()
  })
})

const it = testEffect(Layer.empty)

describe("MCP OAuth revocation", () => {
  const revoke = (input: {
    readonly url: string
    readonly oauth?: ConfigMCP.OAuth
    readonly value: Credential.OAuth
  }) => {
    const config = new ConfigMCP.Remote({
      type: "remote",
      url: input.url,
      ...(input.oauth ? { oauth: input.oauth } : {}),
    })
    return McpOAuth.revoke({
      name: "test",
      target: Result.getOrThrow(McpTarget.remote("test", config)),
      credential: input.value,
    }).pipe(Effect.provide(FetchHttpClient.layer))
  }

  test("revokes the refresh token at the published revocation_endpoint", async () => {
    const revoked: { readonly params: URLSearchParams; readonly authorization: string | null }[] = []
    const live = Bun.serve({
      port: 0,
      async fetch(request) {
        const url = new URL(request.url)
        if (url.pathname === "/.well-known/oauth-authorization-server") {
          return Response.json({
            issuer: url.origin,
            authorization_endpoint: `${url.origin}/authorize`,
            token_endpoint: `${url.origin}/token`,
            revocation_endpoint: `${url.origin}/revoke`,
            revocation_endpoint_auth_methods_supported: ["none"],
            response_types_supported: ["code"],
          })
        }
        if (request.method === "POST" && url.pathname === "/revoke") {
          revoked.push({
            params: new URLSearchParams(await request.text()),
            authorization: request.headers.get("authorization"),
          })
          return new Response(null, { status: 200 })
        }
        return new Response(null, { status: 404 })
      },
    })
    try {
      const value = Credential.OAuth.make({
        type: "oauth",
        methodID,
        access: "access-1",
        refresh: "refresh-1",
        expires: Date.now() + 3_600_000,
        metadata: {
          serverUrl: `${live.url.origin}/mcp`,
          issuer: live.url.origin,
          discovery: { authorizationServer: live.url.origin, resource: `${live.url.origin}/mcp` },
          client: { client_id: "client-1" },
        },
      })
      await Effect.runPromise(revoke({ url: `${live.url.origin}/mcp`, value }))
      expect(revoked).toHaveLength(1)
      expect(revoked[0]?.authorization).toBeNull()
      expect(revoked[0]?.params.get("token")).toBe("refresh-1")
      expect(revoked[0]?.params.get("token_type_hint")).toBe("refresh_token")
      expect(revoked[0]?.params.get("client_id")).toBe("client-1")
    } finally {
      live.stop(true)
    }
  })

  test("authenticates confidential clients according to revocation_endpoint_auth_methods_supported", async () => {
    for (const [methods, expectedAuth, expectedSecretInBody] of [
      [["client_secret_basic", "client_secret_post"], "Basic Y2xpZW50LTElM0F4OnNlY3JldCUzQXlfMQ==", null],
      [["client_secret_post"], null, "secret:y_1"],
    ] as const) {
      const revoked: { readonly params: URLSearchParams; readonly authorization: string | null }[] = []
      const live = Bun.serve({
        port: 0,
        async fetch(request) {
          const url = new URL(request.url)
          if (url.pathname === "/.well-known/oauth-authorization-server") {
            return Response.json({
              issuer: url.origin,
              authorization_endpoint: `${url.origin}/authorize`,
              token_endpoint: `${url.origin}/token`,
              revocation_endpoint: `${url.origin}/revoke`,
              revocation_endpoint_auth_methods_supported: methods,
              response_types_supported: ["code"],
            })
          }
          if (request.method === "POST" && url.pathname === "/revoke") {
            revoked.push({
              params: new URLSearchParams(await request.text()),
              authorization: request.headers.get("authorization"),
            })
            return new Response(null, { status: 200 })
          }
          return new Response(null, { status: 404 })
        },
      })
      try {
        const value = Credential.OAuth.make({
          type: "oauth",
          methodID,
          access: "access-1",
          refresh: "refresh-1",
          expires: Date.now() + 3_600_000,
          metadata: {
            discovery: { authorizationServer: live.url.origin, resource: `${live.url.origin}/mcp` },
            client: { client_id: "client-1:x", client_secret: "secret:y_1" },
          },
        })
        await Effect.runPromise(revoke({ url: `${live.url.origin}/mcp`, value }))
        expect(revoked).toHaveLength(1)
        expect(revoked[0]?.authorization).toBe(expectedAuth)
        expect(revoked[0]?.params.get("token")).toBe("refresh-1")
        expect(revoked[0]?.params.get("client_secret")).toBe(expectedSecretInBody)
      } finally {
        live.stop(true)
      }
    }
  })

  test("falls back to access_token when no refresh token exists and skips when revocation_endpoint is absent or invalidated", async () => {
    const server = authServer({ prm: "path" })
    const revoking = Bun.serve({
      port: 0,
      async fetch(request) {
        const url = new URL(request.url)
        if (url.pathname === "/.well-known/oauth-authorization-server") {
          return Response.json({
            issuer: url.origin,
            authorization_endpoint: `${url.origin}/authorize`,
            token_endpoint: `${url.origin}/token`,
            revocation_endpoint: `${url.origin}/revoke`,
            response_types_supported: ["code"],
          })
        }
        if (request.method === "POST" && url.pathname === "/revoke") {
          calls.push(new URLSearchParams(await request.text()))
          return new Response(null, { status: 200 })
        }
        return new Response(null, { status: 404 })
      },
    })
    const calls: URLSearchParams[] = []
    try {
      // No revocation_endpoint in AS metadata: completes cleanly without POST.
      await Effect.runPromise(
        revoke({
          url: server.url,
          value: Credential.OAuth.make({
            type: "oauth",
            methodID,
            access: "a1",
            refresh: "r1",
            expires: Date.now() + 3_600_000,
            metadata: { discovery: { authorizationServer: server.origin, resource: server.url } },
          }),
        }),
      )
      expect(server.state.revocations).toEqual([])

      // Invalidated credential: skips network completely.
      await Effect.runPromise(
        revoke({
          url: `${revoking.url.origin}/mcp`,
          value: Credential.invalidated(
            Credential.OAuth.make({
              type: "oauth",
              methodID,
              access: "a1",
              refresh: "r1",
              expires: Date.now() + 3_600_000,
              metadata: {
                discovery: { authorizationServer: revoking.url.origin, resource: `${revoking.url.origin}/mcp` },
              },
            }),
          ),
        }),
      )
      expect(calls).toEqual([])

      // Access-token-only OAuth credential: revokes access token cleanly.
      await Effect.runPromise(
        revoke({
          url: `${revoking.url.origin}/mcp`,
          value: Credential.OAuth.make({
            type: "oauth",
            methodID,
            access: "access-only",
            refresh: "",
            expires: Date.now() + 3_600_000,
            metadata: {
              discovery: { authorizationServer: revoking.url.origin, resource: `${revoking.url.origin}/mcp` },
            },
          }),
        }),
      )
      expect(calls.map((p) => [p.get("token"), p.get("token_type_hint")])).toEqual([["access-only", "access_token"]])

      // Discovers revocation_endpoint when saved discovery metadata is absent.
      calls.length = 0
      const undiscovered = Bun.serve({
        port: 0,
        async fetch(request) {
          const url = new URL(request.url)
          if (url.pathname === "/.well-known/oauth-protected-resource/mcp") {
            return Response.json({ resource: `${url.origin}/mcp`, authorization_servers: [url.origin] })
          }
          if (url.pathname === "/.well-known/oauth-authorization-server") {
            return Response.json({
              issuer: url.origin,
              authorization_endpoint: `${url.origin}/authorize`,
              token_endpoint: `${url.origin}/token`,
              revocation_endpoint: `${url.origin}/revoke`,
              response_types_supported: ["code"],
            })
          }
          if (request.method === "POST" && url.pathname === "/revoke") {
            calls.push(new URLSearchParams(await request.text()))
            return new Response(null, { status: 200 })
          }
          return new Response(null, { status: 404 })
        },
      })
      try {
        await Effect.runPromise(
          revoke({
            url: `${undiscovered.url.origin}/mcp`,
            oauth: new ConfigMCP.OAuth({ client_id: "legacy-client" }),
            value: Credential.OAuth.make({
              type: "oauth",
              methodID,
              access: "a-legacy",
              refresh: "r-legacy",
              expires: Date.now() + 3_600_000,
              metadata: { serverUrl: `${undiscovered.url.origin}/mcp` },
            }),
          }),
        )
        expect(calls.map((p) => [p.get("token"), p.get("token_type_hint"), p.get("client_id")])).toEqual([
          ["r-legacy", "refresh_token", "legacy-client"],
        ])

        // Mismatched issuer never receives the stored token.
        calls.length = 0
        const rejected = await Effect.runPromise(
          Effect.exit(
            revoke({
              url: `${undiscovered.url.origin}/mcp`,
              value: Credential.OAuth.make({
                type: "oauth",
                methodID,
                access: "a-other",
                refresh: "r-other",
                expires: Date.now() + 3_600_000,
                metadata: {
                  issuer: "https://different-issuer.example.com",
                  discovery: {
                    authorizationServer: undiscovered.url.origin,
                    resource: `${undiscovered.url.origin}/mcp`,
                  },
                },
              }),
            }),
          ),
        )
        expect(Exit.isFailure(rejected)).toBe(true)
        expect(calls).toEqual([])
      } finally {
        undiscovered.stop(true)
      }
    } finally {
      server.server.stop(true)
      revoking.stop(true)
    }
  })

  it.live("revokes the MCP OAuth token when removing the integration connection, even if revocation returns 500", () =>
    Effect.gen(function* () {
      const revoked: URLSearchParams[] = []
      const issued = { access: "access-1", refresh: "refresh-1" }
      let status = 200
      const server = Bun.serve({
        port: 0,
        async fetch(request) {
          const url = new URL(request.url)
          if (url.pathname === "/mcp") {
            if (request.headers.get("authorization") === `Bearer ${issued.access}`) {
              if (request.method !== "POST") return new Response(null, { status: 405 })
              const body = (await request.json()) as {
                id?: unknown
                method?: string
                params?: { protocolVersion?: string }
              }
              if (body.method === "server/discover")
                return Response.json({
                  jsonrpc: "2.0",
                  id: body.id,
                  error: { code: -32601, message: "Method not found" },
                })
              if (body.method !== "initialize") return new Response(null, { status: 202 })
              return Response.json({
                jsonrpc: "2.0",
                id: body.id,
                result: {
                  protocolVersion: body.params?.protocolVersion,
                  capabilities: {},
                  serverInfo: { name: "demo", version: "1" },
                },
              })
            }
            return new Response(null, {
              status: 401,
              headers: {
                "WWW-Authenticate": `Bearer resource_metadata="${url.origin}/.well-known/oauth-protected-resource/mcp"`,
              },
            })
          }
          if (url.pathname === "/.well-known/oauth-protected-resource/mcp") {
            return Response.json({ resource: `${url.origin}/mcp`, authorization_servers: [url.origin] })
          }
          if (url.pathname === "/.well-known/oauth-authorization-server") {
            return Response.json({
              issuer: url.origin,
              authorization_endpoint: `${url.origin}/authorize`,
              token_endpoint: `${url.origin}/token`,
              revocation_endpoint: `${url.origin}/revoke`,
              revocation_endpoint_auth_methods_supported: ["none"],
              response_types_supported: ["code"],
            })
          }
          if (url.pathname === "/authorize") {
            const redirect = new URL(url.searchParams.get("redirect_uri") ?? "")
            redirect.searchParams.set("code", "code-1")
            const state = url.searchParams.get("state")
            if (state) redirect.searchParams.set("state", state)
            return Response.redirect(redirect.href, 302)
          }
          if (request.method === "POST" && url.pathname === "/token") {
            return Response.json({
              access_token: issued.access,
              refresh_token: issued.refresh,
              token_type: "Bearer",
              expires_in: 3600,
            })
          }
          if (request.method === "POST" && url.pathname === "/revoke") {
            revoked.push(new URLSearchParams(await request.text()))
            return new Response(null, { status })
          }
          return new Response(null, { status: 404 })
        },
      })
      try {
        const place = yield* (yield* world).open({
          integration: "real",
          servers: { demo: remote(`${server.url.origin}/mcp`, { client_id: "demo-client" }) },
        })
        expect(yield* place.settled("demo")).toMatchObject({ status: "needs_auth" })
        const demoID = (yield* place.mcp.servers()).find((item) => item.name === "demo")?.integrationID
        if (!demoID) throw new Error("Expected integrationID for demo MCP server")
        const [method] = (yield* place.integrations.get(demoID))?.methods ?? []
        if (method?.type !== "oauth") throw new Error("Expected OAuth method for demo MCP server")

        const signInAndRemove = Effect.gen(function* () {
          const attempt = yield* place.integrations.oauth.connect({ integrationID: demoID, methodID: method.id })
          yield* Effect.promise(() => fetch(attempt.url))
          const done = yield* Effect.promise(async () => {
            for (let i = 0; i < 40; i++) {
              const current = await Effect.runPromise(
                place.integrations.oauth.status({ integrationID: demoID, attemptID: attempt.attemptID }),
              )
              if (current.status !== "pending") return current
              await Bun.sleep(25)
            }
            throw new Error("Timed out waiting for MCP OAuth sign-in")
          })
          expect(done.status).toBe("complete")
          const [connection] = (yield* place.integrations.get(demoID))?.connections ?? []
          if (connection?.type !== "credential") throw new Error("Expected stored MCP OAuth credential")
          yield* place.integrations.connection.remove(connection.id)
          expect((yield* place.integrations.get(demoID))?.connections).toEqual([])
        })

        yield* signInAndRemove
        expect(revoked.map((p) => [p.get("token"), p.get("token_type_hint"), p.get("client_id")])).toEqual([
          ["refresh-1", "refresh_token", "demo-client"],
        ])

        status = 500
        issued.access = "access-2"
        issued.refresh = "refresh-2"
        yield* signInAndRemove
        expect(revoked.map((p) => [p.get("token"), p.get("token_type_hint"), p.get("client_id")])).toEqual([
          ["refresh-1", "refresh_token", "demo-client"],
          ["refresh-2", "refresh_token", "demo-client"],
        ])
      } finally {
        server.stop(true)
      }
    }),
  )
})
