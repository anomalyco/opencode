import { describe, expect } from "bun:test"
import path from "node:path"
import { Document, Info } from "@opencode/schema/config"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigIdentityPlugin } from "@opencode/core/config/plugin/identity"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { make as makeAzurePlugin } from "@opencode/core/plugin/provider/azure"
import { Provider } from "@opencode/core/provider"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionSchema } from "@opencode/core/session/schema"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Money } from "@opencode/schema/money"
import { AI, ai } from "@opencode/ai/effect"
import { DateTime, Effect, Exit, Schedule, Schema } from "effect"
import { withEnv } from "./fixture/env"
import { identityProvider, seconds } from "./fixture/oidc"
import { tmpdir } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { makePluginTestLayer } from "./plugin/fixture"

const it = testEffect(makePluginTestLayer())

const decode = Schema.decodeUnknownSync(Info)
const document = (info: unknown) => new Document({ type: "document", info: decode(info) })
// Where the identity's credentials live, and the provider that signs in with it.
const acme = Identity.integrationID("acme")
const acmeAI = Integration.ID.make("acme-ai")
const viaAcme = Integration.MethodID.make("identity:acme")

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

const waitFor = Effect.fn(function* (integrationID: Integration.ID, attemptID: Integration.AttemptID) {
  const integrations = yield* Integration.Service
  return yield* integrations.oauth
    .status({ integrationID, attemptID })
    .pipe(Effect.repeat({ until: (value) => value.status !== "pending", schedule: Schedule.spaced("5 millis") }))
})

/** Signs in to an identity through its integration, as /connect does, with a browser that follows the redirects. */
const signIn = Effect.fn(function* (integrationID: Integration.ID = acmeAI) {
  const integrations = yield* Integration.Service
  const attempt = yield* integrations.oauth.connect({ integrationID, methodID: viaAcme })
  const page = yield* Effect.promise(() => fetch(attempt.url).then((response) => response.text()))
  const status = yield* waitFor(integrationID, attempt.attemptID)
  return { attempt, page, status }
})

const oidc = (issuer: string, fields: Record<string, unknown> = {}) => ({
  identities: {
    acme: { type: "oidc", name: "Acme SSO", issuer, client_id: "opencode", scope: "openid offline_access", ...fields },
  },
  providers: {
    "acme-ai": { name: "Acme AI", package: "@opencode/ai/providers/openai-compatible", identity: "acme" },
  },
})

/** The identity's selected credential. */
const saved = Effect.fn(function* () {
  const credential = (yield* (yield* Credential.Service).list(acme)).at(-1)
  if (credential?.value.type !== "oauth") throw new Error("Expected an OAuth credential")
  return { id: credential.id, value: credential.value }
})

/** Makes the selected credential due for renewal. */
const expire = Effect.fn(function* () {
  const credential = yield* saved()
  yield* (yield* Credential.Service).update(credential.id, { value: { ...credential.value, expires: 1 } })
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

  // A provider with an integration of its own (its key method stands for whatever it already offers).
  const gateway = Integration.ID.make("gateway")
  const withGateway = Effect.fn(function* (issuer: string) {
    const integrations = yield* Integration.Service
    yield* integrations.transform((editor) => {
      editor.update(gateway, (integration) => {
        integration.name = "Gateway"
      })
      editor.method.update({ integrationID: gateway, method: { type: "key", label: "API key" } })
    })
    yield* configure(oidc(issuer), {
      providers: { gateway: { package: "@opencode/ai/providers/openai-compatible", identity: "acme" } },
    })
  })
  const connections = Effect.fn(function* (id: Integration.ID) {
    return (yield* (yield* Integration.Service).get(id))?.connections ?? []
  })

  it.live("offers the identity's sign-in under each provider that uses it, and no entry of its own", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* withGateway(idp.issuer)
      const integrations = yield* Integration.Service
      const providers = yield* Provider.Service
      const method = { id: viaAcme, type: "oauth" as const, label: "Sign in with Acme SSO" }

      expect(yield* integrations.get(acme)).toBeUndefined()
      expect((yield* integrations.list()).map((integration) => integration.id)).not.toContain(acme)
      // A provider without an integration of its own gets one under its name, with just that method.
      expect(yield* integrations.get(acmeAI)).toMatchObject({ name: "Acme AI", methods: [method] })
      // One with its own methods offers only the identity's: its token is what the provider sends.
      expect((yield* integrations.get(gateway))?.methods).toEqual([method])
      const provider = yield* providers.get(Provider.ID.make("acme-ai"))
      expect(provider?.experimental?.identity).toBe("acme")
      expect(provider?.integrationID).toBeUndefined()
    }),
  )

  it.live("sends the token only in the header that references the identity the provider names", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      // The gateway: records each request's headers and refuses it.
      const requests: Headers[] = []
      const gatewayServer = Bun.serve({
        port: 0,
        fetch: (request) => {
          requests.push(request.headers)
          return Response.json({ error: { message: "captured" } }, { status: 400 })
        },
      })
      yield* Effect.addFinalizer(() =>
        Effect.promise(() => Promise.all([idp.server.stop(true), gatewayServer.stop(true)])),
      )
      yield* configure({
        identities: oidc(idp.issuer).identities,
        providers: {
          portkey: {
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: `${gatewayServer.url.origin}/v1` },
            headers: { "x-portkey-api-key": "{identity:acme}" },
            identity: "acme",
            models: { chat: { name: "Chat" } },
          },
        },
      })
      const portkey = Integration.ID.make("portkey")
      expect((yield* (yield* Integration.Service).get(portkey))?.methods).toEqual([
        { id: viaAcme, type: "oauth", label: "Sign in with Acme SSO" },
      ])
      expect((yield* signIn(portkey)).status.status).toBe("complete")
      expect((yield* saved()).value.metadata).toMatchObject({ issuer: idp.issuer, client_id: "opencode" })

      const selected = yield* (yield* Model.Service).get(Provider.ID.make("portkey"), Model.ID.make("chat"))
      if (!selected) throw new Error("Expected the configured model")
      const resolved = yield* ModelResolver.Service.pipe(
        Effect.flatMap((resolver) => resolver.resolveModel(selected)),
        Effect.provide(ModelResolver.layer),
      )
      yield* ai.generate({ model: resolved.model, prompt: "Hello" }).pipe(Effect.provide(AI.layer), Effect.exit)
      expect(requests).toHaveLength(1)
      expect(requests[0]?.get("x-portkey-api-key")).toBe("access-1")
      expect(requests[0]?.get("authorization")).toBeNull()
    }),
  )

  it.live("sends the identity's token to Azure and Google Vertex instead of their own credentials", () =>
    Effect.gen(function* () {
      // Azure and Vertex: records each request's headers and refuses it.
      const requests: { path: string; headers: Headers }[] = []
      const server = Bun.serve({
        port: 0,
        fetch: (request) => {
          requests.push({ path: new URL(request.url).pathname, headers: request.headers })
          return Response.json({ error: { message: "captured" } }, { status: 400 })
        },
      })
      yield* Effect.addFinalizer(() => Effect.promise(() => server.stop(true)))
      const models = { chat: { name: "Chat" } }
      const azure = { identity: "corp", settings: { baseURL: `${server.url.origin}/azure` }, models }
      const vertex = { identity: "corp", settings: { project: "p", baseURL: `${server.url.origin}/vertex` }, models }
      yield* configure({
        identities: {
          corp: {
            type: "command",
            name: "Corp",
            command: [process.execPath, "-e", "process.stdout.write('corp-token')"],
          },
        },
        providers: {
          "azure-openai": { ...azure, package: "@opencode/ai/providers/azure" },
          "azure-claude": { ...azure, package: "@opencode/ai/providers/azure/messages" },
          "vertex-gemini": { ...vertex, package: "@opencode/ai/providers/google-vertex" },
          "vertex-claude": { ...vertex, package: "@opencode/ai/providers/google-vertex/messages" },
          "vertex-header": {
            ...vertex,
            package: "@opencode/ai/providers/google-vertex",
            headers: { authorization: "Bearer {identity:corp}" },
          },
        },
      })
      const resolver = yield* ModelResolver.Service.pipe(Effect.provide(ModelResolver.layer))
      for (const id of ["azure-openai", "azure-claude", "vertex-gemini", "vertex-claude", "vertex-header"]) {
        const selected = yield* (yield* Model.Service).get(Provider.ID.make(id), Model.ID.make("chat"))
        if (!selected) throw new Error(`Expected the configured model of ${id}`)
        const resolved = yield* resolver.resolveModel(selected)
        yield* ai.generate({ model: resolved.model, prompt: "Hello" }).pipe(Effect.provide(AI.layer), Effect.exit)
      }
      expect(requests.map((request) => request.path.split("/")[1])).toEqual([
        "azure",
        "azure",
        "vertex",
        "vertex",
        "vertex",
      ])
      for (const request of requests) {
        expect(request.headers.get("authorization")).toBe("Bearer corp-token")
        expect(request.headers.get("api-key")).toBeNull()
        expect(request.headers.get("x-api-key")).toBeNull()
        expect(request.headers.get("x-goog-api-key")).toBeNull()
      }
    }),
  )

  it.live("sends the identity's token to Amazon Bedrock without AWS credentials", () =>
    withEnv(
      {
        AWS_BEARER_TOKEN_BEDROCK: "ambient-token",
        AWS_ACCESS_KEY_ID: undefined,
        AWS_SECRET_ACCESS_KEY: undefined,
        AWS_SESSION_TOKEN: undefined,
        AWS_PROFILE: undefined,
        AWS_REGION: undefined,
        AWS_DEFAULT_REGION: undefined,
      },
      () =>
        Effect.gen(function* () {
          const requests: { path: string; headers: Headers }[] = []
          const server = Bun.serve({
            port: 0,
            fetch: (request) => {
              requests.push({ path: new URL(request.url).pathname, headers: request.headers })
              return Response.json({ error: { message: "captured" } }, { status: 400 })
            },
          })
          yield* Effect.addFinalizer(() => Effect.promise(() => server.stop(true)))
          yield* configure({
            identities: {
              corp: {
                type: "command",
                name: "Corp",
                command: [process.execPath, "-e", "process.stdout.write('corp-token')"],
              },
            },
            providers: {
              "bedrock-gateway": {
                identity: "corp",
                package: "@opencode/ai/providers/amazon-bedrock",
                settings: { baseURL: `${server.url.origin}/bedrock`, region: "us-west-2" },
                models: { chat: { name: "Chat" } },
              },
            },
          })
          const selected = yield* (yield* Model.Service).get(Provider.ID.make("bedrock-gateway"), Model.ID.make("chat"))
          if (!selected) throw new Error("Expected the configured model")
          const resolved = yield* ModelResolver.Service.pipe(
            Effect.flatMap((resolver) => resolver.resolveModel(selected)),
            Effect.provide(ModelResolver.layer),
          )
          yield* ai.generate({ model: resolved.model, prompt: "Hello" }).pipe(Effect.provide(AI.layer), Effect.exit)
          expect(requests).toHaveLength(1)
          expect(requests[0]?.path).toBe("/bedrock/model/chat/converse-stream")
          expect(requests[0]?.headers.get("authorization")).toBe("Bearer corp-token")
          expect(requests[0]?.headers.get("x-amz-date")).toBeNull()
          expect(requests[0]?.headers.get("x-amz-security-token")).toBeNull()
        }),
    ),
  )

  for (const key of [false, true])
    it.live(`keeps Azure listed through the identity's sign-in ${key ? "with" : "without"} a saved key`, () =>
      Effect.gen(function* () {
        const idp = identityProvider()
        yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
        const providers = yield* Provider.Service
        yield* providers.transform((editor) => {
          editor.update(Provider.ID.azure, (provider) => {
            provider.package = "@opencode/ai/providers/azure/responses"
          })
          editor.models.update(Provider.ID.azure, Model.ID.make("gpt-5"), () => {})
        })
        if (key)
          yield* (yield* Credential.Service).create({
            integrationID: Integration.ID.make("azure"),
            value: Credential.Key.make({ type: "key", key: "sk", metadata: { resourceName: "key-resource" } }),
          })
        // Nothing listens here, so the saved key lists no deployments.
        yield* makeAzurePlugin({
          resource: () => "http://127.0.0.1:1/openai",
          management: "http://127.0.0.1:1",
        }).effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
        yield* configure({
          identities: oidc(idp.issuer).identities,
          providers: { azure: { identity: "acme", settings: { resourceName: "contoso-ai" } } },
        })
        const listed = Effect.gen(function* () {
          const available = (yield* providers.available()).some((provider) => provider.id === Provider.ID.azure)
          const models = (yield* (yield* Model.Service).available()).filter(
            (model) => model.providerID === Provider.ID.azure,
          )
          return { available, models: models.map((model): string => model.id) }
        })

        // Config names the provider, so it is listed before the sign-in too, and chat asks for one.
        expect(yield* listed).toEqual({ available: true, models: ["gpt-5"] })
        expect((yield* signIn(Integration.ID.make("azure"))).status.status).toBe("complete")
        yield* providers.reload()
        expect(yield* listed).toEqual({ available: true, models: ["gpt-5"] })
        expect((yield* providers.get(Provider.ID.azure))?.settings?.resourceName).toBe("contoso-ai")
      }),
    )

  it.live("connects every provider that uses the identity with one sign-in, and renews its token", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* withGateway(idp.issuer)
      const identities = yield* Identity.Service
      const credentials = yield* Credential.Service
      expect(yield* failure(identities.token("acme"))).toContain("Sign in to Acme SSO in /connect.")

      idp.state.expiresIn = 10
      const signed = yield* signIn(gateway)
      expect(signed.status.status).toBe("complete")
      expect(signed.page).toContain("Acme SSO")
      const authorize = new URL(signed.attempt.url)
      expect(authorize.searchParams.get("scope")).toBe("openid offline_access")
      expect(authorize.searchParams.get("code_challenge_method")).toBe("S256")
      expect(authorize.searchParams.has("resource")).toBe(false)
      expect(idp.state.tokens[0]?.get("code_verifier")).toBeTruthy()

      // Stored once, for the identity, bound to its issuer and client; both providers list it.
      expect(yield* credentials.list(gateway)).toHaveLength(0)
      expect(yield* credentials.list(acmeAI)).toHaveLength(0)
      expect((yield* saved()).value.metadata).toMatchObject({ issuer: idp.issuer, client_id: "opencode" })
      const shared = {
        type: "credential",
        label: "alice@acme.test · Acme SSO",
        method: "oauth",
        experimental: { identity: "Acme SSO" },
      }
      expect(yield* connections(gateway)).toMatchObject([shared])
      expect(yield* connections(acmeAI)).toMatchObject([shared])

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

  it.live("keeps connections made with a provider's own methods while it offers only the identity's", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      const credentials = yield* Credential.Service
      yield* credentials.create({
        integrationID: gateway,
        label: "Old key",
        value: Credential.Key.make({ type: "key", key: "sk" }),
      })
      yield* withGateway(idp.issuer)

      expect((yield* (yield* Integration.Service).get(gateway))?.methods).toEqual([
        { id: viaAcme, type: "oauth", label: "Sign in with Acme SSO" },
      ])
      expect(yield* connections(gateway)).toMatchObject([{ type: "credential", label: "Old key", method: "key" }])
    }),
  )

  it.live("asks to sign in to the identity when the selected model went with the sign-out", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* withGateway(idp.issuer)
      const models = yield* SessionRunnerModel.Service
      // The provider's models are gone, as a gateway's discovered ones are after signing out.
      const select = (providerID: string) =>
        failure(
          models.select(
            SessionSchema.Info.make({
              id: SessionSchema.ID.make("ses_identity"),
              projectID: Project.ID.global,
              cost: Money.USD.zero,
              tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
              time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
              location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
              model: Model.Ref.make({ providerID: Provider.ID.make(providerID), id: Model.ID.make("chat") }),
            }),
            () => Effect.succeed([]),
          ),
        )

      expect(yield* select("acme-ai")).toContain("Sign in to Acme SSO in /connect.")
      expect(yield* select("openai")).toContain("Model unavailable: openai/chat")
      yield* signIn()
      expect(yield* select("acme-ai")).toContain("Model unavailable: acme-ai/chat")
    }),
  )

  it.live("signs every provider out when one of them removes the identity's sign-in", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* withGateway(idp.issuer)
      const identities = yield* Identity.Service
      const integrations = yield* Integration.Service

      yield* signIn(acmeAI)
      expect(yield* identities.token("acme")).toBe("access-1")
      const [connection] = yield* connections(gateway)
      if (connection?.type !== "credential") throw new Error("Expected the shared sign-in")
      yield* integrations.connection.remove(connection.id)

      expect(yield* connections(gateway)).toEqual([])
      expect(yield* connections(acmeAI)).toEqual([])
      expect(yield* failure(identities.token("acme"))).toContain("Sign in to Acme SSO in /connect.")
    }),
  )

  it.live("asks each provider that uses the identity for a sign-in while nobody is signed in to it", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      const integrations = yield* Integration.Service
      yield* configure({ ...oidc(idp.issuer), experimental: { identity_status: true } })
      const required = { status: { status: "needs_auth" as const, message: "Sign in with Acme SSO" } }

      expect((yield* integrations.get(acmeAI))?.experimental).toEqual(required)
      expect((yield* integrations.list()).find((integration) => integration.id === acmeAI)?.experimental).toEqual(
        required,
      )
      yield* signIn()
      expect((yield* integrations.get(acmeAI))?.experimental).toBeUndefined()

      const [connection] = yield* connections(acmeAI)
      if (connection?.type !== "credential") throw new Error("Expected the shared sign-in")
      yield* integrations.connection.remove(connection.id)
      expect((yield* integrations.get(acmeAI))?.experimental).toEqual(required)
    }),
  )

  it.live("asks for no sign-in while its flag is off", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure({ ...oidc(idp.issuer), experimental: { identity_status: false } })

      expect((yield* (yield* Integration.Service).get(acmeAI))?.experimental).toBeUndefined()
    }),
  )

  it.live("asks for no sign-in for a command identity, which needs none", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      yield* integrations.transform((editor) => {
        editor.update(gateway, (integration) => {
          integration.name = "Gateway"
        })
        editor.method.update({ integrationID: gateway, method: { type: "key", label: "API key" } })
      })
      yield* configure({
        experimental: { identity_status: true },
        identities: { acme: { type: "command", name: "Acme SSO", command: ["acme-token"] } },
        providers: { gateway: { package: "@opencode/ai/providers/openai-compatible", identity: "acme" } },
      })

      // The command's token is what the provider sends, so a key entered in /connect would go unused.
      expect(yield* integrations.get(gateway)).toMatchObject({ methods: [] })
      expect((yield* integrations.get(gateway))?.experimental).toBeUndefined()
    }),
  )

  it.live("uses only a credential issued by the identity's issuer for its client", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer))
      const identities = yield* Identity.Service
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const foreign = (integrationID: Integration.ID, metadata: Record<string, unknown>) =>
        credentials.create({
          integrationID,
          value: Credential.OAuth.make({
            type: "oauth",
            methodID: Identity.METHOD,
            access: "foreign-access",
            refresh: "foreign-refresh",
            expires: 1,
            metadata,
          }),
        })

      // A provider integration that happens to share the identity's name is never read.
      yield* foreign(Integration.ID.make("acme"), { issuer: idp.issuer, client_id: "opencode" })
      expect(yield* failure(identities.token("acme"))).toContain("Sign in to Acme SSO in /connect.")

      // Credentials another definition of "acme" left behind: another issuer, or another client.
      for (const metadata of [
        { issuer: "https://elsewhere.test", client_id: "opencode" },
        { issuer: idp.issuer, client_id: "someone-else" },
      ]) {
        const credential = yield* foreign(acme, metadata)
        expect(yield* failure(identities.token("acme"))).toContain(
          "The saved sign-in is for a different identity provider. Sign in to Acme SSO in /connect.",
        )
        // Neither through the identity nor through the integration's generic refresh is its refresh token sent.
        const connection = {
          type: "credential" as const,
          id: credential.id,
          label: credential.label,
          method: "oauth" as const,
        }
        expect(yield* failure(integrations.connection.resolve(connection))).toContain("wasn't issued by")
      }
      expect(idp.state.tokens).toHaveLength(0)

      yield* signIn()
      expect(yield* identities.token("acme")).toBe("access-1")
    }),
  )

  it.live("sends the ID token only while it is valid", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer, { token: "id" }))
      const identities = yield* Identity.Service
      const claims = (token: string) => JSON.parse(Buffer.from(token.split(".")[1] ?? "", "base64url").toString())

      yield* signIn()
      expect(claims(yield* identities.token("acme"))).toMatchObject({ sub: "user", n: 1 })

      // A refresh without an ID token keeps the previous one while it is still valid.
      idp.state.idOnRefresh = false
      yield* expire()
      expect(claims(yield* identities.token("acme"))).toMatchObject({ n: 1 })
      expect(idp.state.tokens.at(-1)?.get("grant_type")).toBe("refresh_token")
    }),
  )

  it.live("asks to sign in again when a refresh brings no ID token and the old one expired", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer, { token: "id" }))
      const identities = yield* Identity.Service

      const bus = yield* Bus.Service
      const updates = new Array<unknown>()
      yield* bus.listen((event) =>
        Effect.sync(() => (event.type === Credential.Event.Updated.type ? updates.push(event.data) : undefined)),
      )

      idp.state.idExpiresIn = -10
      idp.state.idOnRefresh = false
      yield* signIn()
      const selected = yield* saved()
      updates.length = 0
      expect(yield* failure(identities.token("acme"))).toContain(
        "The sign-in expired. Sign in to Acme SSO in /connect.",
      )
      expect(idp.state.tokens.at(-1)?.get("grant_type")).toBe("refresh_token")
      // Open clients learn that the connection now needs a new sign-in, and the refresh token is not tried again.
      expect(updates).toEqual([{ integrationID: acme, credentialID: selected.id }])
      expect(yield* connections(acmeAI)).toMatchObject([
        { id: selected.id, status: { status: "needs_auth", message: "The sign-in expired" } },
      ])
      const tokens = idp.state.tokens.length
      expect(yield* failure(identities.token("acme"))).toContain("The sign-in expired")
      expect(idp.state.tokens).toHaveLength(tokens)
    }),
  )

  it.live("renews an ID token that expires before its credential", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer, { token: "id" }))
      const identities = yield* Identity.Service
      const credentials = yield* Credential.Service
      const claims = (token: string) => JSON.parse(Buffer.from(token.split(".")[1] ?? "", "base64url").toString())

      // Saved while the identity sent the access token, the credential outlives its ID token.
      idp.state.idExpiresIn = -10
      yield* signIn()
      const selected = yield* saved()
      yield* credentials.update(selected.id, { value: { ...selected.value, expires: Date.now() + 60 * 60 * 1000 } })

      idp.state.idExpiresIn = 3600
      expect(claims(yield* identities.token("acme"))).toMatchObject({ n: 2 })
      expect(idp.state.tokens.at(-1)?.get("grant_type")).toBe("refresh_token")
    }),
  )

  it.live("shows a sign-in without an ID token as needing a new one", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer, { token: "id" }))
      const credentials = yield* Credential.Service

      // As an earlier release saved a refresh that brought no ID token.
      yield* signIn()
      const selected = yield* saved()
      const { idToken: _, ...metadata } = selected.value.metadata ?? {}
      yield* credentials.update(selected.id, { value: { ...selected.value, metadata } })

      expect(yield* connections(acmeAI)).toMatchObject([
        { id: selected.id, status: { status: "needs_auth", message: "The identity provider returned no ID token" } },
      ])
    }),
  )

  it.live("keeps one sign-in per identity, and a refused one stays until a new sign-in replaces it", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer))
      const identities = yield* Identity.Service
      const credentials = yield* Credential.Service

      // Signing in again replaces the sign-in rather than adding an account.
      yield* signIn()
      yield* signIn()
      expect(yield* credentials.list(acme)).toHaveLength(1)
      const selected = yield* saved()

      yield* expire()
      idp.state.refresh = "reject"
      expect(yield* failure(identities.token("acme"))).toContain(
        "The sign-in expired. Sign in to Acme SSO in /connect.",
      )
      // Only the refused version is invalidated, in place; providers show it as needing a new sign-in.
      const after = yield* saved()
      expect(after.id).toBe(selected.id)
      expect(after.value).toMatchObject({ access: "", refresh: "", metadata: { rejected: true } })
      expect(yield* connections(acmeAI)).toMatchObject([
        { id: selected.id, status: { status: "needs_auth", message: "The sign-in expired" } },
      ])
      const refreshes = idp.state.tokens.filter((body) => body.get("grant_type") === "refresh_token")
      expect(yield* failure(identities.token("acme"))).toContain("The sign-in expired")
      expect(idp.state.tokens.filter((body) => body.get("grant_type") === "refresh_token")).toEqual(refreshes)

      idp.state.refresh = "issue"
      yield* signIn()
      expect(yield* credentials.list(acme)).toHaveLength(1)
      expect(yield* identities.token("acme")).toBe("access-3")
      expect((yield* connections(acmeAI))[0]).not.toHaveProperty("status")
    }),
  )

  it.live("renews a token without a lifetime by its JWT expiry, or hourly with a refresh token", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer))
      const hour = 60 * 60 * 1000

      idp.state.expiresIn = undefined
      idp.state.accessJwt = 600
      yield* signIn()
      expect((yield* saved()).value.expires).toBe(seconds(600) * 1000)

      idp.state.accessJwt = undefined
      const before = Date.now()
      yield* signIn()
      const opaque = (yield* saved()).value.expires
      expect(opaque).toBeGreaterThanOrEqual(before + hour)
      expect(opaque).toBeLessThanOrEqual(Date.now() + hour)

      // Without a refresh token, nothing could renew it: it is sent until the gateway refuses it.
      idp.state.refreshToken = false
      yield* signIn()
      expect((yield* saved()).value.expires).toBe(0)
    }),
  )

  it.live("ignores a callback with another sign-in's state and completes on the real one", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      yield* configure(oidc(idp.issuer))
      const integrations = yield* Integration.Service
      const attempt = yield* integrations.oauth.connect({ integrationID: acmeAI, methodID: viaAcme })
      const callback = new URL(new URL(attempt.url).searchParams.get("redirect_uri") ?? "")
      callback.searchParams.set("state", "forged")
      callback.searchParams.set("code", "forged-code")
      const forged = yield* Effect.promise(() => fetch(callback))
      expect(forged.status).toBe(400)
      expect((yield* integrations.oauth.status({ integrationID: acmeAI, attemptID: attempt.attemptID })).status).toBe(
        "pending",
      )
      expect(idp.state.tokens).toHaveLength(0)

      yield* Effect.promise(() => fetch(attempt.url))
      expect((yield* waitFor(acmeAI, attempt.attemptID)).status).toBe("complete")
    }),
  )

  it.live("refuses a redirect_uri that wouldn't reach the sign-in's listener", () =>
    Effect.gen(function* () {
      const idp = identityProvider()
      yield* Effect.addFinalizer(() => Effect.promise(() => idp.server.stop(true)))
      const integrations = yield* Integration.Service
      for (const [fields, reason] of [
        [{ redirect_uri: "https://sso-callback.acme.test/callback" }, "isn't an http:// URL"],
        [{ redirect_uri: "http://sso-callback.acme.test:8080/callback" }, "isn't on 127.0.0.1 or localhost"],
        [{ redirect_uri: "http://127.0.0.1/callback" }, "names no port"],
        [{ redirect_uri: "http://127.0.0.1:19001/callback", callback_port: 19002 }, "doesn't use callback_port 19002"],
      ] as const) {
        yield* configure(oidc(idp.issuer, fields))
        expect(yield* failure(integrations.oauth.connect({ integrationID: acmeAI, methodID: viaAcme }))).toContain(
          reason,
        )
      }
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
      const broken = yield* failure(identities.token("broken"))
      expect(broken).toContain("Could not get a token for Broken: the command exited with status 3")
      expect(broken).not.toContain("no session")
      expect(yield* failure(identities.token("missing"))).toContain('Identity "missing" isn\'t defined')
    }),
  )

  it.live("refuses a command's token that is cut off, already expired or has an expiry it can't read", () =>
    Effect.gen(function* () {
      const print = (output: string) => [process.execPath, "-e", `process.stdout.write(${output})`]
      const json = (expires_at: unknown) => print(JSON.stringify(JSON.stringify({ token: "t", expires_at })))
      yield* configure({
        identities: {
          huge: { type: "command", name: "Huge", command: print(`"x".repeat(${1024 * 1024 + 1})`) },
          expired: { type: "command", name: "Expired", command: json(Math.floor(Date.now() / 1000) - 60) },
          expiredISO: { type: "command", name: "ExpiredISO", command: json("2020-01-01T00:00:00Z") },
          unreadable: { type: "command", name: "Unreadable", command: json("soon") },
          wrongType: { type: "command", name: "WrongType", command: json(true) },
        },
      })
      const identities = yield* Identity.Service

      expect(yield* failure(identities.token("huge"))).toContain(
        "Could not get a token for Huge: the command printed more than 1 MiB",
      )
      for (const id of ["expired", "expiredISO"])
        expect(yield* failure(identities.token(id))).toContain("the command printed a token that has already expired")
      for (const id of ["unreadable", "wrongType"])
        expect(yield* failure(identities.token(id))).toContain(
          "the command printed an expires_at that is neither ISO 8601 nor Unix seconds",
        )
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
})
