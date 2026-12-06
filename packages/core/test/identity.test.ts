import { describe, expect } from "bun:test"
import path from "node:path"
import { Document, Info } from "@opencode/schema/config"
import { Config } from "@opencode/core/config"
import { ConfigIdentityPlugin } from "@opencode/core/config/plugin/identity"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Flag } from "@opencode/core/flag"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { Effect, Exit, Schedule, Schema } from "effect"
import { tmpdir } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { makePluginTestLayer } from "./plugin/fixture"

const it = testEffect(
  makePluginTestLayer(undefined, undefined, [Flag.node.replace(Flag.testLayer([], { overrides: "identities" }))]),
)
const off = testEffect(makePluginTestLayer(undefined, undefined, [Flag.node.replace(Flag.testLayer([]))]))

const decode = Schema.decodeUnknownSync(Info)
const document = (info: unknown) => new Document({ type: "document", info: decode(info) })
const acme = Integration.ID.make("acme")

/** Loads config documents and starts the identity and provider config plugins on them. */
const configure = Effect.fn(function* (...infos: unknown[]) {
  yield* (yield* Config.Test).setEntries(infos.map(document))
  const host = yield* PluginHost.make(yield* Plugin.Service, "test")
  yield* ConfigIdentityPlugin.Plugin.effect(host)
  yield* ConfigProviderPlugin.Plugin.effect(host)
})

const failure = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  Effect.exit(effect).pipe(
    Effect.map((exit) => {
      if (Exit.isSuccess(exit)) throw new Error(`Expected a failure, got ${JSON.stringify(exit.value)}`)
      return exit.cause
    }),
    Effect.map((cause) => String(cause)),
  )

const jwt = (claims: Record<string, unknown>) =>
  ["{}", JSON.stringify(claims), "sig"].map((part) => Buffer.from(part).toString("base64url")).join(".")

/** An OpenID Connect provider: discovery, an authorization endpoint that approves at once, and a token endpoint. */
const identityProvider = () => {
  const state = {
    challenges: [] as string[],
    tokens: [] as URLSearchParams[],
    refresh: "issue" as "issue" | "reject",
    expiresIn: 3600,
    issued: 0,
  }
  const server = Bun.serve({
    port: 0,
    async fetch(request) {
      const url = new URL(request.url)
      const origin = url.origin
      if (url.pathname === "/.well-known/openid-configuration")
        return Response.json({
          issuer: origin,
          authorization_endpoint: `${origin}/authorize`,
          token_endpoint: `${origin}/token`,
          jwks_uri: `${origin}/jwks`,
          response_types_supported: ["code"],
          subject_types_supported: ["public"],
          id_token_signing_alg_values_supported: ["RS256"],
          code_challenge_methods_supported: ["S256"],
        })
      if (url.pathname === "/authorize") {
        state.challenges.push(url.searchParams.get("code_challenge") ?? "")
        const redirect = new URL(url.searchParams.get("redirect_uri") ?? "")
        redirect.searchParams.set("code", "code-1")
        redirect.searchParams.set("state", url.searchParams.get("state") ?? "")
        return Response.redirect(redirect.toString(), 302)
      }
      if (url.pathname === "/token" && request.method === "POST") {
        const body = new URLSearchParams(await request.text())
        state.tokens.push(body)
        if (body.get("grant_type") === "refresh_token" && state.refresh === "reject")
          return Response.json({ error: "invalid_grant", error_description: "Session not active" }, { status: 400 })
        state.issued++
        return Response.json({
          access_token: `access-${state.issued}`,
          id_token: jwt({ sub: "user", exp: Math.floor(Date.now() / 1000) + 3600 }),
          refresh_token: `refresh-${state.issued}`,
          token_type: "Bearer",
          expires_in: state.expiresIn,
        })
      }
      return new Response(null, { status: 404 })
    },
  })
  return { server, state, issuer: server.url.origin }
}

/** Signs in to an identity through its integration, as /connect does, with a browser that follows the redirects. */
const signIn = Effect.fn(function* (integrationID: Integration.ID) {
  const integrations = yield* Integration.Service
  const attempt = yield* integrations.oauth.connect({ integrationID, methodID: Identity.METHOD })
  const page = yield* Effect.promise(() => fetch(attempt.url).then((response) => response.text()))
  const status = yield* integrations.oauth
    .status({ integrationID, attemptID: attempt.attemptID })
    .pipe(Effect.repeat({ until: (value) => value.status !== "pending", schedule: Schedule.spaced("5 millis") }))
  return { attempt, page, status }
})

const oidc = (issuer: string, fields: Record<string, unknown> = {}) => ({
  identities: {
    acme: { type: "oidc", name: "Acme SSO", issuer, client_id: "opencode", scope: "openid offline_access", ...fields },
  },
})

describe("Identity", () => {
  it.effect("decodes oidc and command identities and the providers and MCP servers that name them", () =>
    Effect.gen(function* () {
      const info = decode({
        identities: {
          acme: { type: "oidc", name: "Acme SSO", issuer: "https://sso.acme.test", client_id: "abc", token: "id" },
          vault: { type: "command", name: "Vault", command: ["vault", "token"] },
        },
        providers: { "acme-ai": { identity: "acme", headers: { "x-key": "{identity:vault}" } } },
        mcp: { servers: { jira: { type: "remote", url: "https://mcp.acme.test", identity: "acme" } } },
      })
      expect(info.identities?.acme).toMatchObject({ type: "oidc", token: "id", client_id: "abc" })
      expect(info.identities?.vault).toMatchObject({ type: "command", command: ["vault", "token"] })
      expect(info.providers?.["acme-ai"]?.identity).toBe("acme")
      expect(info.providers?.["acme-ai"]?.headers).toEqual({ "x-key": "{identity:vault}" })
      expect(info.mcp?.servers?.jira).toMatchObject({ identity: "acme" })
      expect(() => decode({ identities: { acme: { type: "saml", name: "Acme" } } })).toThrow()
      expect(() => decode({ identities: { acme: { type: "oidc", name: "Acme", issuer: "https://x" } } })).toThrow()
    }),
  )

  it.live("signs in through the identity's integration and renews the token before it expires", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer), {
        providers: { "acme-ai": { package: "@opencode/ai/providers/openai-compatible", identity: "acme" } },
      })
      const identities = yield* Identity.Service
      const integrations = yield* Integration.Service
      const providers = yield* Provider.Service

      // One integration for the identity, with one OAuth method; the provider has no integration of its own.
      const integration = yield* integrations.get(acme)
      expect(integration).toMatchObject({ name: "Acme SSO", methods: [{ type: "oauth", id: "oidc" }] })
      expect(yield* integrations.get(Integration.ID.make("acme-ai"))).toBeUndefined()
      expect((yield* providers.get(Provider.ID.make("acme-ai")))?.integrationID).toBe(acme)

      expect(yield* failure(identities.token("acme"))).toContain("Sign in to Acme SSO in /connect.")

      idp.state.expiresIn = 10
      const signed = yield* signIn(acme)
      expect(signed.status.status).toBe("complete")
      expect(signed.page).toContain("Acme SSO")
      const authorize = new URL(signed.attempt.url)
      expect(authorize.searchParams.get("scope")).toBe("openid offline_access")
      expect(authorize.searchParams.get("code_challenge_method")).toBe("S256")
      expect(authorize.searchParams.has("resource")).toBe(false)
      expect(idp.state.tokens[0]?.get("code_verifier")).toBeTruthy()

      // Ten seconds is inside the renewal window, so the first use already renews it.
      expect(yield* identities.token("acme")).toBe("access-2")
      expect(idp.state.tokens.at(-1)?.get("grant_type")).toBe("refresh_token")
      expect(idp.state.tokens.at(-1)?.get("refresh_token")).toBe("refresh-1")

      idp.state.expiresIn = 3600
      expect(yield* identities.token("acme")).toBe("access-3")
      expect(yield* identities.token("acme")).toBe("access-3")
      expect(idp.state.tokens).toHaveLength(3)
    }),
  )

  it.live("sends the ID token when asked, and signs out when the refresh token is refused", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer, { token: "id" }))
      const identities = yield* Identity.Service
      const credentials = yield* Credential.Service

      yield* signIn(acme)
      const token = yield* identities.token("acme")
      expect(token.split(".")).toHaveLength(3)
      expect(JSON.parse(Buffer.from(token.split(".")[1] ?? "", "base64url").toString())).toMatchObject({ sub: "user" })

      const [saved] = yield* credentials.list(acme)
      if (saved?.value.type !== "oauth") throw new Error("Expected an OAuth credential")
      yield* credentials.update(saved.id, { value: { ...saved.value, expires: 1 } })
      idp.state.refresh = "reject"
      expect(yield* failure(identities.token("acme"))).toContain(
        "The sign-in expired. Sign in to Acme SSO in /connect.",
      )
      expect(yield* credentials.list(acme)).toHaveLength(0)
    }),
  )

  it.live("runs a command identity and keeps its token until it expires", () =>
    Effect.gen(function* () {
      const directory = yield* Effect.acquireRelease(
        Effect.promise(() => tmpdir()),
        (dir) => Effect.promise(() => dir[Symbol.asyncDispose]()),
      )
      const runs = path.join(directory.path, "runs")
      // Prints its output and appends a line to `runs` each time it runs.
      const command = (output: string) => [
        process.execPath,
        "-e",
        `require("fs").appendFileSync(${JSON.stringify(runs)}, "x\\n"); process.stdout.write(${JSON.stringify(output)})`,
      ]
      const count = () =>
        Effect.promise(() =>
          Bun.file(runs)
            .text()
            .then((text) => text.split("\n").length - 1),
        )
      const later = Math.floor(Date.now() / 1000) + 3600
      yield* configure({
        identities: {
          bare: { type: "command", name: "Bare", command: command("bare-token\n") },
          json: {
            type: "command",
            name: "Json",
            command: command(JSON.stringify({ token: "json-token", expires_at: later })),
          },
          due: {
            type: "command",
            name: "Due",
            command: command(
              JSON.stringify({ token: "due-token", expires_at: new Date(Date.now() + 5000).toISOString() }),
            ),
          },
          broken: {
            type: "command",
            name: "Broken",
            command: [process.execPath, "-e", "console.error('no session'); process.exit(3)"],
          },
        },
      })
      const identities = yield* Identity.Service

      expect(yield* identities.token("bare")).toBe("bare-token")
      expect(yield* identities.token("bare")).toBe("bare-token")
      expect(yield* identities.token("json")).toBe("json-token")
      expect(yield* identities.token("json")).toBe("json-token")
      expect(yield* count()).toBe(2)
      // A token within 30 seconds of its expiry is not reused.
      expect(yield* identities.token("due")).toBe("due-token")
      expect(yield* identities.token("due")).toBe("due-token")
      expect(yield* count()).toBe(4)
      expect(yield* failure(identities.token("broken"))).toContain("Could not get a token for Broken: no session")
      expect(yield* failure(identities.token("missing"))).toContain('Identity "missing" is not configured')
    }),
  )

  it.live("replaces {identity:<id>} in headers with the identity's current token", () =>
    Effect.gen(function* () {
      yield* configure({
        identities: {
          vault: { type: "command", name: "Vault", command: [process.execPath, "-e", "process.stdout.write('t1')"] },
        },
      })
      const identities = yield* Identity.Service
      expect(
        yield* identities.headers({
          "x-portkey-api-key": "{identity:vault}",
          other: "Bearer {identity:vault}",
          plain: "x",
        }),
      ).toEqual({ "x-portkey-api-key": "t1", other: "Bearer t1", plain: "x" })
      expect(Identity.bearer({ authorization: "Bearer old", accept: "json" }, "t1")).toEqual({
        accept: "json",
        Authorization: "Bearer t1",
      })
    }),
  )

  off.effect("does nothing while the identities flag is off", () =>
    Effect.gen(function* () {
      yield* configure(oidc("https://sso.acme.test"), {
        providers: { "acme-ai": { package: "@opencode/ai/providers/openai-compatible", identity: "acme" } },
      })
      const identities = yield* Identity.Service
      const integrations = yield* Integration.Service
      const providers = yield* Provider.Service
      expect(yield* identities.get("acme")).toBeUndefined()
      expect(yield* identities.headers({ key: "{identity:acme}" })).toEqual({ key: "{identity:acme}" })
      expect(yield* integrations.get(acme)).toBeUndefined()
      expect((yield* integrations.get(Integration.ID.make("acme-ai")))?.methods).toEqual([
        { type: "key", label: "Manually enter API Key" },
      ])
      expect((yield* providers.get(Provider.ID.make("acme-ai")))?.integrationID).toBeUndefined()
    }),
  )
})
