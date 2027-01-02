import { describe, expect } from "bun:test"
import { AI, ai } from "@opencode/ai/effect"
import { Document, Event, Info } from "@opencode/schema/config"
import { ConfigPolicy } from "@opencode/schema/config/policy"
import { Money } from "@opencode/schema/money"
import { Effect, Fiber, Layer, Random, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { Agent } from "@opencode/core/agent"
import { Artifact } from "@opencode/core/artifact"
import { Tool } from "@opencode/core/tool"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { App } from "@opencode/core/app"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigIntegration } from "@opencode/core/config/integration"
import { ConfigPolicyPlugin } from "@opencode/core/config/plugin/policy"
import { ManagedPolicy } from "@opencode/core/managed-policy"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { ConfigObservers } from "@opencode/core/config/plugin/observers"
import { Credential } from "@opencode/core/credential"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { OpenAIPlugin } from "@opencode/core/plugin/provider/openai"
import { OpencodePlugin } from "@opencode/core/plugin/provider/opencode"
import { Provider } from "@opencode/core/provider"
import { UsageLimits } from "@opencode/core/usage-limits"
import { Session } from "@opencode/core/session"
import { Skill } from "@opencode/core/skill"
import { WebSearch } from "@opencode/core/websearch"
import { withEnv } from "../fixture/env"
import { drain } from "../lib/clock"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

const addPlugin = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* OpencodePlugin.effect(host)
})

// The Console's config merges as an integration document; its policies are what organization policy the member gets.
const consoleDocument = (config: Config.Interface) =>
  config
    .entries()
    .pipe(
      Effect.map((entries) =>
        entries.find((entry): entry is ConfigIntegration.Document => entry instanceof ConfigIntegration.Document),
      ),
    )
const consoleSearch = { id: WebSearch.ID.make("opencode"), name: "OpenCode Web Search" }
// A Console skill archive as the plugin downloads it: the version's files, with SKILL.md carrying the frontmatter.
const skillBundle = {
  slug: "deploy",
  files: [{ path: "SKILL.md", content: "---\nname: Deploy\ndescription: Deploys the service.\n---\n\n# Deploy\n" }],
}
const consolePolicies = (config: Config.Interface) =>
  consoleDocument(config).pipe(Effect.map((document) => document?.info.policies ?? []))

const noRemoteConfig = HttpClient.make((request) =>
  Effect.succeed(HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))),
)

// Periodic Console checks run on TestClock, but a loopback request takes real time that `drain` does not wait for.
// Calling the server's handler in-process keeps each check within `drain`.
const inProcess = (server: { fetch: (request: Request) => Response | Promise<Response> }) =>
  Effect.provideService(
    HttpClient.HttpClient,
    HttpClient.make((request) =>
      HttpClientRequest.toWeb(request).pipe(
        Effect.orDie,
        Effect.flatMap((web) => Effect.promise(async () => server.fetch(web))),
        Effect.map((response) => HttpClientResponse.fromWeb(request, response)),
      ),
    ),
  )

function consoleServer(orgID: string | null | undefined, unavailable = false) {
  const config: { authorization: string | null; orgID: string | null }[] = []
  const requests: string[] = []
  const agents: (string | null)[] = []
  const server = Bun.serve({
    port: 0,
    fetch: async (request) => {
      const path = new URL(request.url).pathname
      requests.push(path)
      agents.push(request.headers.get("user-agent"))
      if (path === "/auth/device/code") {
        expect(await request.json()).toEqual({ client_id: "opencode-cli", supports_org_scope: true })
        return Response.json({
          device_code: "device",
          user_code: "user",
          verification_uri_complete: "/device?user_code=user",
          expires_in: 60,
          interval: 0,
        })
      }
      if (path === "/auth/device/token") {
        return Response.json({ access_token: "access", refresh_token: "refresh", expires_in: 600, org_id: orgID })
      }
      if (unavailable && (path === "/api/user" || path === "/api/orgs")) {
        return new Response("Unavailable", { status: 503 })
      }
      if (path === "/api/user") return Response.json({ id: "user", email: "user@example.com" })
      if (path === "/api/orgs") {
        return Response.json([
          { id: "org-z", name: "Zebra" },
          { id: "org-a", name: "Alpha" },
        ])
      }
      if (path === "/api/v2/config") {
        config.push({ authorization: request.headers.get("authorization"), orgID: request.headers.get("x-org-id") })
        if (orgID === "org-missing") return new Response("Forbidden", { status: 403 })
        return Response.json({ providers: {} }, withLists)
      }
      return new Response("Not found", { status: 404 })
    },
  })
  return { server, config, requests, agents }
}

// Console's config answer while the workspace has instructions and skills.
const withLists = { headers: { "x-opencode-instructions-skills": "1" } }

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error("Expected value")
  return value
}

const cost = (input: number, output = 0) => [
  {
    input: Money.USDPerMillionTokens.make(input),
    output: Money.USDPerMillionTokens.make(output),
    cache: {
      read: Money.USDPerMillionTokens.zero,
      write: Money.USDPerMillionTokens.zero,
    },
  },
]

describe("OpencodePlugin", () => {
  it.effect("registers account and service account methods", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const integrations = yield* Integration.Service
      expect((yield* integrations.get(Integration.ID.make("opencode")))?.methods).toEqual([
        {
          id: Integration.MethodID.make("device"),
          type: "oauth",
          label: "OpenCode account",
          form: [
            { key: "server", type: "string", format: "uri", hidden: true, default: "https://opencode.ai/console" },
            { key: "client_id", type: "string", hidden: true, default: "opencode-cli" },
          ],
        },
        { type: "key", label: "API key (service account)" },
      ])
    }),
  )

  it.live("uses a canonical custom server throughout device authorization", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests: string[] = []
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            const url = new URL(request.url)
            requests.push(`${request.method} ${url.pathname}`)
            if (url.pathname.endsWith("/auth/device/code")) {
              return Response.json({
                device_code: "device",
                user_code: "user",
                verification_uri_complete: "/console/device?user_code=user&client_id=opencode-cli",
                expires_in: 60,
                interval: 0,
              })
            }
            if (url.pathname.endsWith("/auth/device/token")) {
              return Response.json({ access_token: "access", refresh_token: "refresh", expires_in: 600 })
            }
            if (url.pathname.endsWith("/api/user")) return Response.json({ id: "user", email: "user@example.com" })
            if (url.pathname.endsWith("/api/orgs")) return Response.json([{ id: "org", name: "Org" }])
            return new Response("Not found", { status: 404 })
          },
        })
        return { requests, server }
      }),
      ({ requests, server }) =>
        Effect.gen(function* () {
          yield* addPlugin()
          const integrations = yield* Integration.Service
          const integrationID = Integration.ID.make("opencode")
          const attempt = yield* integrations.oauth.connect({
            integrationID,
            methodID: Integration.MethodID.make("device"),
            answer: { server: `${server.url.origin}/console///?ignored=true#ignored` },
          })
          expect(attempt.url).toBe(`${server.url.origin}/console/device?user_code=user&client_id=opencode-cli`)
          yield* eventually(
            integrations.oauth.status({ integrationID, attemptID: attempt.attemptID }),
            (status) => status.status === "complete",
          )

          expect(requests).toContain("POST /console/auth/device/code")
          expect(requests).toContain("POST /console/auth/device/token")
          expect(requests).toContain("GET /console/api/user")
          expect(requests).toContain("GET /console/api/orgs")
          const credentials = yield* Credential.Service
          expect((yield* credentials.list(Integration.ID.make("opencode")))[0]?.value).toMatchObject({
            metadata: { server: `${server.url.origin}/console` },
          })
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  for (const scenario of [
    { label: "default", input: undefined, expected: "opencode-cli", refreshOrgID: null },
    { label: "opencode-tui", input: "opencode-tui", expected: "opencode-tui", refreshOrgID: "org-2" },
    { label: "opencode-desktop", input: "opencode-desktop", expected: "opencode-desktop", refreshOrgID: null },
    { label: "unknown fallback", input: "unknown-client", expected: "opencode-cli", refreshOrgID: "org" },
  ]) {
    it.live(`binds client_id across device code, poll, refresh, and revoke (${scenario.label})`, () =>
      Effect.gen(function* () {
        const seen: { endpoint: string; grant?: string; client_id?: string }[] = []
        const server = "https://console.example.com"
        const handler = {
          fetch: async (request: Request) => {
            const path = new URL(request.url).pathname
            if (path === "/auth/device/code") {
              const body = (await request.json()) as { client_id?: string }
              seen.push({ endpoint: path, client_id: body.client_id })
              return Response.json({
                device_code: "device",
                user_code: "user",
                verification_uri_complete: `${server}/device?user_code=user`,
                expires_in: 60,
                interval: 0,
              })
            }
            if (path === "/auth/device/token") {
              const body = (await request.json()) as { grant_type?: string; client_id?: string }
              seen.push({ endpoint: path, grant: body.grant_type, client_id: body.client_id })
              if (body.grant_type === "refresh_token") {
                return Response.json({
                  access_token: "access-2",
                  refresh_token: "refresh-2",
                  expires_in: 600,
                  org_id: scenario.refreshOrgID,
                })
              }
              return Response.json({ access_token: "access-1", refresh_token: "refresh-1", expires_in: 600 })
            }
            if (path === "/auth/oauth/revoke") {
              const params = new URLSearchParams(await request.text())
              seen.push({ endpoint: path, client_id: params.get("client_id") ?? undefined })
              return Response.json({})
            }
            if (path === "/api/user") return Response.json({ id: "user", email: "user@example.com" })
            if (path === "/api/orgs") return Response.json([{ id: "org", name: "Org" }])
            return new Response(null, { status: 404 })
          },
        }

        yield* addPlugin().pipe(inProcess(handler))
        const integrations = yield* Integration.Service
        const credentials = yield* Credential.Service
        const integrationID = Integration.ID.make("opencode")
        const attempt = yield* integrations.oauth.connect({
          integrationID,
          methodID: Integration.MethodID.make("device"),
          answer: scenario.input === undefined ? { server } : { server, client_id: scenario.input },
        })
        yield* eventually(
          integrations.oauth.status({ integrationID, attemptID: attempt.attemptID }),
          (status) => status.status === "complete",
        )

        const created = required((yield* credentials.list(integrationID))[0])
        if (created.value.type !== "oauth") throw new Error("Expected OAuth credential")
        expect(created.value.metadata?.clientID).toBe(scenario.expected)

        yield* credentials.update(created.id, { value: { ...created.value, expires: 1 } })
        yield* integrations.connection.resolve({
          type: "credential",
          method: "oauth",
          id: created.id,
          label: created.label,
        })
        const refreshed = required(yield* credentials.get(created.id))
        if (refreshed.value.type !== "oauth") throw new Error("Expected OAuth credential")
        expect(refreshed.value.refresh).toBe("refresh-2")
        expect(refreshed.value.metadata?.clientID).toBe(scenario.expected)

        yield* integrations.connection.remove(created.id)
        expect(seen).toEqual([
          { endpoint: "/auth/device/code", client_id: scenario.expected },
          {
            endpoint: "/auth/device/token",
            grant: "urn:ietf:params:oauth:grant-type:device_code",
            client_id: scenario.expected,
          },
          { endpoint: "/auth/device/token", grant: "refresh_token", client_id: scenario.expected },
          { endpoint: "/auth/oauth/revoke", client_id: scenario.expected },
        ])
      }),
    )
  }

  it.effect("falls back to opencode-cli when refreshing and revoking a legacy credential without clientID", () =>
    Effect.gen(function* () {
      const seen: { endpoint: string; client_id?: string }[] = []
      const handler = {
        fetch: async (request: Request) => {
          const path = new URL(request.url).pathname
          if (path === "/auth/device/token") {
            const body = (await request.json()) as { client_id?: string }
            seen.push({ endpoint: path, client_id: body.client_id })
            return Response.json({ access_token: "access-2", refresh_token: "refresh-2", expires_in: 600 })
          }
          if (path === "/auth/oauth/revoke") {
            const params = new URLSearchParams(await request.text())
            seen.push({ endpoint: path, client_id: params.get("client_id") ?? undefined })
            return Response.json({})
          }
          return new Response(null, { status: 404 })
        },
      }
      const credentials = yield* Credential.Service
      const integrations = yield* Integration.Service
      const legacy = yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("device"),
          access: "expired",
          refresh: "legacy-refresh",
          expires: 1,
          metadata: { server: "https://console.example.com" },
        }),
      })
      yield* addPlugin().pipe(inProcess(handler))
      yield* integrations.connection.remove(legacy.id)

      expect(seen).toEqual([
        { endpoint: "/auth/device/token", client_id: "opencode-cli" },
        { endpoint: "/auth/oauth/revoke", client_id: "opencode-cli" },
      ])
    }),
  )

  it.live("rejects malformed device verification URLs", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: () =>
            Response.json({
              device_code: "device",
              user_code: "user",
              verification_uri_complete: "http://[::1",
              expires_in: 60,
              interval: 0,
            }),
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          yield* addPlugin()
          const integrations = yield* Integration.Service
          const error = yield* integrations.oauth
            .connect({
              integrationID: Integration.ID.make("opencode"),
              methodID: Integration.MethodID.make("device"),
              answer: { server: server.url.origin },
            })
            .pipe(Effect.flip)
          expect(error).toBeInstanceOf(Integration.AuthorizationError)
          expect(String(error.cause)).toContain("Invalid device verification URL")
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  for (const orgID of ["org-z", undefined, null, "org-missing"]) {
    it.live(`uses the device token organization during authorization: ${orgID}`, () =>
      Effect.acquireUseRelease(
        Effect.sync(() => consoleServer(orgID)),
        ({ server, config }) =>
          Effect.gen(function* () {
            yield* addPlugin()
            const integrations = yield* Integration.Service
            const credentials = yield* Credential.Service
            const integrationID = Integration.ID.make("opencode")
            const attempt = yield* integrations.oauth.connect({
              integrationID,
              methodID: Integration.MethodID.make("device"),
              answer: { server: server.url.origin },
            })
            const status = yield* eventually(
              integrations.oauth.status({ integrationID, attemptID: attempt.attemptID }),
              (status) => status.status !== "pending",
            )
            if (orgID === "org-missing") {
              expect(status).toMatchObject({
                status: "failed",
                message: "OpenCode organization not found: org-missing",
              })
              expect(yield* credentials.list(integrationID)).toEqual([])
              expect(config).toEqual([])
              return
            }
            expect(status.status).toBe("complete")
            expect((yield* credentials.list(integrationID))[0]).toMatchObject({
              label: orgID === "org-z" ? "Zebra" : "Alpha",
              value: {
                type: "oauth",
                access: "access",
                refresh: "refresh",
                metadata: {
                  server: server.url.origin,
                  accountID: "user",
                  email: "user@example.com",
                  orgID: orgID ?? "org-a",
                  orgName: orgID === "org-z" ? "Zebra" : "Alpha",
                },
              },
            })
            yield* eventually(
              Effect.sync(() => config.length),
              (count) => count > 0,
            )
            expect(config).toEqual([{ authorization: "Bearer access", orgID: orgID ?? "org-a" }])
          }),
        ({ server }) => Effect.promise(() => server.stop(true)),
      ),
    )
  }

  for (const scenario of [
    { orgID: "org-z" },
    { orgID: undefined },
    { orgID: null },
    { orgID: "org-missing" },
    { orgID: "org-z", unavailable: true },
    { orgID: "org-a", unavailable: true },
  ]) {
    it.live(
      `persists rotated credentials for ${scenario.orgID}${scenario.unavailable ? " with discovery unavailable" : ""}`,
      () =>
        Effect.acquireUseRelease(
          Effect.sync(() => consoleServer(scenario.orgID, scenario.unavailable)),
          ({ server, config, requests, agents }) =>
            Effect.gen(function* () {
              const credentials = yield* Credential.Service
              const initial = yield* credentials.create({
                integrationID: Integration.ID.make("opencode"),
                label: "Custom label",
                value: Credential.OAuth.make({
                  type: "oauth",
                  methodID: Integration.MethodID.make("device"),
                  access: "expired-access",
                  refresh: "old-refresh",
                  expires: 1,
                  metadata: { server: server.url.origin, orgID: "org-a", orgName: "Alpha", custom: "preserved" },
                }),
              })
              yield* addPlugin()
              const stored = required(yield* credentials.get(initial.id))
              expect(stored).toMatchObject({
                label: "Custom label",
                value: {
                  access: "access",
                  refresh: "refresh",
                  metadata: {
                    server: server.url.origin,
                    orgID: scenario.orgID ?? "org-a",
                    orgName: scenario.orgID === "org-a" ? "Alpha" : (scenario.orgID ?? "Alpha"),
                    custom: "preserved",
                  },
                },
              })
              if (stored.value.type !== "oauth") throw new Error("Expected OAuth credential")
              expect(stored.value.expires).toBeGreaterThan(Date.now())
              if (scenario.orgID == null) expect(stored.value.metadata).toEqual(initial.value.metadata)
              expect(config).toEqual([{ authorization: "Bearer access", orgID: scenario.orgID ?? "org-a" }])
              const integrations = yield* Integration.Service
              expect(
                yield* integrations.connection.resolve({
                  type: "credential",
                  method: "oauth",
                  id: initial.id,
                  label: initial.label,
                }),
              ).toEqual(stored.value)
              expect(requests).toEqual([
                "/auth/device/token",
                "/api/v2/config",
                ...(scenario.orgID === "org-missing" ? [] : ["/api/v2/instructions", "/api/v2/skills"]),
              ])
              // The refresh and every Console fetch say which OpenCode is asking.
              expect(agents).toEqual(requests.map(() => "opencode/beta/1.2.3/test"))
            }).pipe(Effect.provideService(App.Service, App.make({ name: "test", version: "1.2.3", channel: "beta" }))),
          ({ server }) => Effect.promise(() => server.stop(true)),
        ),
    )
  }

  it.effect("rejects non-HTTP OpenCode servers", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const integrations = yield* Integration.Service
      const error = yield* integrations.oauth
        .connect({
          integrationID: Integration.ID.make("opencode"),
          methodID: Integration.MethodID.make("device"),
          answer: { server: "ftp://console.example.com" },
        })
        .pipe(Effect.flip)
      expect(error).toBeInstanceOf(Integration.AuthorizationError)
      expect(String(error.cause)).toContain("Invalid OpenCode server URL: expected HTTP(S)")
    }),
  )

  it.effect("rejects non-string OpenCode servers", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const integrations = yield* Integration.Service
      const error = yield* integrations.oauth
        .connect({
          integrationID: Integration.ID.make("opencode"),
          methodID: Integration.MethodID.make("device"),
          answer: { server: true },
        })
        .pipe(Effect.flip)
      expect(error).toBeInstanceOf(Integration.AuthorizationError)
      expect(String(error.cause)).toContain("Expected string for form field: server")
    }),
  )

  it.live("loads native V2 providers and models from the connected OpenCode server", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const authorization: Array<string | null> = []
        const requests: string[] = []
        return {
          authorization,
          requests,
          server: Bun.serve({
            port: 0,
            fetch: (request) => {
              if (new URL(request.url).pathname !== "/api/v2/config") return new Response(null, { status: 404 })
              authorization.push(request.headers.get("authorization"))
              requests.push(`${request.method} ${new URL(request.url).pathname}`)
              const origin = new URL(request.url).origin
              return Response.json({
                providers: {
                  remote: {
                    canonical: "openai",
                    name: "Remote",
                    package: "aisdk:@ai-sdk/openai-compatible",
                    env: ["REMOTE_API_KEY"],
                    settings: {
                      baseURL: `${origin}/v1`,
                      apiKey: "{env:REMOTE_API_KEY}",
                      authToken: "provider-auth",
                      accessToken: "provider-access",
                      custom: "value",
                    },
                    headers: { "x-org-id": "org" },
                    models: {
                      model: {
                        modelID: "api-model",
                        name: "Remote Model",
                        family: "remote",
                        capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
                        settings: {
                          apiKey: "model-secret",
                          authToken: "model-auth",
                          accessToken: "model-access",
                          temperature: 0.5,
                        },
                        variants: [
                          {
                            id: "high",
                            settings: {
                              apiKey: "variant-secret",
                              authToken: "variant-auth",
                              accessToken: "variant-access",
                              temperature: 0.2,
                            },
                            headers: { "x-variant": "high" },
                          },
                        ],
                        cost: { input: 1, output: 2, cache: { read: 0.1 } },
                        limit: { context: 1000, output: 100 },
                      },
                      override: {
                        name: "Override",
                        package: "aisdk:@ai-sdk/anthropic",
                        settings: { baseURL: `${origin}/anthropic` },
                      },
                      disabled: { name: "Disabled", disabled: true },
                    },
                  },
                },
              })
            },
          }),
        }
      }),
      ({ authorization, requests, server }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const providers = yield* Provider.Service
          const models = yield* Model.Service
          const integrations = yield* Integration.Service
          yield* providers.transform((editor) => {
            editor.update(Provider.ID.openai, (provider) => {
              provider.package = "@opencode/ai/providers/openai"
              provider.integrationID = Integration.ID.make("openai")
            })
            editor.models.update(Provider.ID.openai, Model.ID.make("api-model"), (model) => {
              model.package = "@opencode/ai/providers/openai"
              model.settings = { baseURL: "https://upstream.example/v1" }
              model.variants = [
                {
                  id: Model.VariantID.make("custom"),
                  settings: {},
                  headers: { "x-custom": "true" },
                  body: { custom: true },
                },
              ]
            })
            editor.models.update(Provider.ID.make("remote"), Model.ID.make("stale"), () => {})
          })
          const initial = yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin },
            }),
          })

          yield* addPlugin()
          expect(authorization).toEqual(["Bearer secret"])
          expect(requests).toEqual(["GET /api/v2/config"])

          const provider = required(yield* providers.get(Provider.ID.make("remote")))
          expect(provider).toMatchObject({
            id: "remote",
            canonical: "openai",
            name: "Remote",
            integrationID: "opencode",
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: `${server.url.origin}/v1`, custom: "value" },
            headers: { "x-org-id": "org" },
          })
          expect(yield* integrations.get(Integration.ID.make("remote"))).toBeUndefined()

          const model = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("model")))
          expect(model).toMatchObject({
            id: "model",
            modelID: "api-model",
            providerID: "remote",
            canonical: "openai",
            name: "Remote Model",
            family: "remote",
            capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
            cost: [{ input: 1, output: 2, cache: { read: 0.1, write: 0 } }],
            limit: { context: 1000, output: 100 },
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: `${server.url.origin}/v1`, custom: "value", temperature: 0.5 },
            headers: { "x-org-id": "org" },
          })
          expect(model.settings).toEqual({
            baseURL: `${server.url.origin}/v1`,
            custom: "value",
            temperature: 0.5,
            provider: "openai",
          })
          const override = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("override")))
          expect(override.package).toBe("@opencode/ai/providers/anthropic")
          expect(override.settings?.baseURL).toBe(`${server.url.origin}/anthropic`)
          expect(model.variants).toEqual([
            {
              id: Model.VariantID.make("custom"),
              settings: {},
              headers: { "x-custom": "true" },
              body: { custom: true },
            },
            {
              id: Model.VariantID.make("high"),
              settings: { temperature: 0.2 },
              headers: { "x-variant": "high" },
            },
          ])
          expect(required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("disabled"))).enabled).toBe(false)
          expect(yield* models.get(Provider.ID.make("remote"), Model.ID.make("stale"))).toBeDefined()
          expect(
            (yield* providers.snapshot()).records.get(Provider.ID.openai)?.models.get(Model.ID.make("api-model"))
              ?.settings?.baseURL,
          ).toBe("https://upstream.example/v1")
          expect(yield* models.get(Provider.ID.openai, Model.ID.make("api-model"))).toBeUndefined()

          yield* credentials.update(initial.id, { label: "Renamed" })
          yield* Effect.yieldNow
          expect(authorization).toEqual(["Bearer secret"])

          const replacement = yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "replacement",
              metadata: { server: server.url.origin },
            }),
          })
          yield* eventually(
            Effect.sync(() => authorization.length),
            (count) => count === 2,
          )
          expect(authorization).toEqual(["Bearer secret", "Bearer replacement"])
          expect(requests).toEqual(["GET /api/v2/config", "GET /api/v2/config"])

          yield* credentials.remove(initial.id)
          yield* Effect.yieldNow
          expect(authorization).toEqual(["Bearer secret", "Bearer replacement"])
          expect((yield* credentials.list(Integration.ID.make("opencode"))).at(-1)?.id).toBe(replacement.id)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("builds Console reasoning variants after provider and model package normalization", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: () =>
            Response.json({
              providers: {
                remote: {
                  name: "Remote",
                  package: "aisdk:@ai-sdk/openai",
                  models: {
                    reasoner: {
                      releaseDate: "2026-02-03",
                      capabilities: { reasoning: { supported: true, effort: ["default", "low", "high"] } },
                      variants: [{ id: "high", headers: { "x-tier": "high" } }],
                    },
                    gpt: {
                      package: "aisdk:@ai-sdk/openai",
                      capabilities: { reasoning: { supported: true, effort: ["low", "high"] } },
                      variants: [{ id: "high", headers: { "x-tier": "high" } }],
                    },
                    "claude-sonnet-4-5": {
                      package: "aisdk:@ai-sdk/anthropic",
                      capabilities: { reasoning: { supported: true, budget: { min: 1024 } } },
                      limit: { output: 64_000 },
                    },
                    "gemini-3.1-pro": {
                      package: "aisdk:@ai-sdk/google",
                      capabilities: { reasoning: { supported: true, effort: ["low", "high"] } },
                    },
                    "magistral-medium": {
                      package: "aisdk:@ai-sdk/mistral",
                      capabilities: { reasoning: { supported: true, effort: ["low", "high"] } },
                    },
                  },
                },
              },
            }),
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const models = yield* Model.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
          })

          yield* addPlugin()

          const reasoner = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("reasoner")))
          expect(reasoner.time.released).toBe(Date.UTC(2026, 1, 3))
          expect(reasoner.variants).toEqual([
            {
              id: Model.VariantID.make("low"),
              settings: { reasoningEffort: "low", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
            },
            {
              id: Model.VariantID.make("high"),
              settings: { reasoningEffort: "high", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
              headers: { "x-tier": "high" },
            },
          ])
          const gpt = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("gpt")))
          expect(gpt.package).toBe("@opencode/ai/providers/openai")
          expect(gpt.variants).toEqual(reasoner.variants)
          const claude = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("claude-sonnet-4-5")))
          expect(claude.package).toBe("@opencode/ai/providers/anthropic")
          expect(claude.variants).toEqual([
            { id: Model.VariantID.make("high"), settings: { thinking: { type: "enabled", budgetTokens: 16_000 } } },
            { id: Model.VariantID.make("max"), settings: { thinking: { type: "enabled", budgetTokens: 31_999 } } },
          ])
          const gemini = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("gemini-3.1-pro")))
          expect(gemini.package).toBe("@opencode/ai/providers/google")
          expect(gemini.variants).toEqual([
            {
              id: Model.VariantID.make("low"),
              settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "low" } },
            },
            {
              id: Model.VariantID.make("high"),
              settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "high" } },
            },
          ])
          const magistral = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("magistral-medium")))
          expect(magistral.package).toBe("@opencode/ai/providers/mistral")
          expect(magistral.variants).toEqual([
            { id: Model.VariantID.make("low"), settings: { reasoningEffort: "low" } },
            { id: Model.VariantID.make("high"), settings: { reasoningEffort: "high" } },
          ])
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("offers only the voice and transcription models Console's config leaves on, at the URLs it gives them", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: (request) => {
            const origin = new URL(request.url).origin
            return Response.json({
              providers: {
                opencode: {
                  models: {
                    "gpt-live-1": { disabled: true },
                    "gpt-live-1.1": {
                      type: "realtime",
                      name: "GPT-Live 1.1",
                      settings: { baseURL: `${origin}/inference/openai/v1` },
                    },
                    "gpt-transcribe": {
                      type: "transcription",
                      name: "GPT-Transcribe",
                      package: "@opencode/ai/protocols/openai-transcription",
                      settings: { baseURL: `${origin}/inference/openai/v1` },
                    },
                  },
                },
              },
            })
          },
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const providers = yield* Provider.Service
          const models = yield* Model.Service
          // The models.dev catalog lists both voice models, at production's inference.
          yield* providers.transform((editor) => {
            editor.update(Provider.ID.opencode, (provider) => {
              provider.package = "@opencode/ai/providers/openai-compatible"
            })
            for (const id of ["gpt-live-1", "gpt-live-1.1"])
              editor.models.update(Provider.ID.opencode, Model.ID.make(id), (model) => {
                model.type = "realtime"
                model.settings = { baseURL: "https://opencode.ai/inference/openai/v1" }
              })
          })
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
          })

          yield* addPlugin()

          const offered = (type: Model.Type) =>
            models
              .available([type])
              .pipe(
                Effect.map((list) =>
                  list
                    .filter((model) => model.providerID === "opencode")
                    .map((model) => [model.id, model.settings?.baseURL]),
                ),
              )
          expect(yield* offered("realtime")).toEqual([["gpt-live-1.1", `${server.url.origin}/inference/openai/v1`]])
          expect(yield* offered("transcription")).toEqual([
            ["gpt-transcribe", `${server.url.origin}/inference/openai/v1`],
          ])
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("refreshes hosted search with Console config, retains it on failure, and skips unchanged snapshots", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { advertised: false, failing: false, requests: 0 }
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            if (new URL(request.url).pathname !== "/api/v2/config") return new Response(null, { status: 404 })
            state.requests++
            if (state.failing) return new Response("Unavailable", { status: 502 })
            return Response.json({
              providers: {},
              ...(state.advertised ? { websearch: { provider: "opencode" } } : {}),
            })
          },
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const providers = yield* Provider.Service
          const websearch = yield* WebSearch.Service
          const rebuilds = { provider: 0, websearch: 0 }
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
          })
          yield* providers.transform(() => {
            rebuilds.provider++
          })
          yield* websearch.transform(() => {
            rebuilds.websearch++
          })
          yield* addPlugin().pipe(inProcess(server))
          yield* drain
          const initial = { ...rebuilds }
          expect(state.requests).toBe(1)
          expect(yield* websearch.providers()).toEqual([])

          state.advertised = true
          yield* TestClock.adjust("4 minutes")
          yield* drain
          expect(state.requests).toBe(1)
          expect(rebuilds).toEqual(initial)
          expect(yield* websearch.providers()).toEqual([])

          yield* TestClock.adjust("2 minutes")
          yield* drain
          expect(state.requests).toBe(2)
          expect(rebuilds).toEqual({ provider: initial.provider + 1, websearch: initial.websearch + 1 })
          expect(yield* websearch.providers()).toContainEqual(consoleSearch)

          yield* TestClock.adjust("6 minutes")
          yield* drain
          expect(state.requests).toBe(3)
          expect(rebuilds).toEqual({ provider: initial.provider + 1, websearch: initial.websearch + 1 })
          expect(yield* websearch.providers()).toContainEqual(consoleSearch)

          state.failing = true
          yield* TestClock.adjust("6 minutes")
          yield* drain
          yield* TestClock.adjust("10 seconds")
          yield* drain
          // The failed fetch and its 3 retries.
          expect(state.requests).toBe(7)
          expect(rebuilds).toEqual({ provider: initial.provider + 1, websearch: initial.websearch + 1 })
          expect(yield* websearch.providers()).toContainEqual(consoleSearch)

          state.failing = false
          state.advertised = false
          yield* TestClock.adjust("6 minutes")
          yield* drain
          expect(state.requests).toBe(8)
          expect(rebuilds).toEqual({ provider: initial.provider + 2, websearch: initial.websearch + 2 })
          expect(yield* websearch.providers()).toEqual([])
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("refreshes past future-only policies while retaining config on malformed statements", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state: { policies: unknown[] } = {
          policies: [{ action: "tool.use", resource: "shell:sudo *", effect: "deny" }],
        }
        const server = Bun.serve({
          port: 0,
          fetch: () => Response.json({ providers: { opencode: {} }, policies: state.policies }),
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const config = yield* Config.Service
          const providers = yield* Provider.Service
          const sudo: ConfigPolicy.Info = { action: "tool.use", resource: "shell:sudo *", effect: "deny" }
          const env: ConfigPolicy.Info = { action: "tool.use", resource: "edit:*.env", effect: "deny" }
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_acme", orgName: "Acme" },
            }),
          })
          yield* addPlugin().pipe(inProcess(server))
          yield* drain
          expect(yield* consolePolicies(config)).toEqual([sudo])

          for (const malformed of [
            { action: "tool.use", resource: 42, effect: "deny" },
            { action: "tool.use", effect: "deny" },
            null,
            {},
          ]) {
            state.policies = [env, malformed]
            yield* TestClock.adjust("6 minutes")
            yield* drain
            expect(yield* consolePolicies(config)).toEqual([sudo])
            expect(yield* providers.get(Provider.ID.opencode)).toBeDefined()
          }

          state.policies = [env, { action: "tool.use", resource: "shell:*", effect: "future-effect" }]
          yield* TestClock.adjust("6 minutes")
          yield* drain
          expect(yield* consolePolicies(config)).toEqual([env])

          state.policies = [{ action: "future.use", future: { values: [true] } }]
          yield* TestClock.adjust("6 minutes")
          yield* drain
          expect(yield* consolePolicies(config)).toEqual([])
          expect(yield* providers.get(Provider.ID.opencode)).toBeDefined()

          state.policies = [{ action: "future.use", effect: { next: true } }, env]
          yield* TestClock.adjust("6 minutes")
          yield* drain
          expect(yield* consolePolicies(config)).toEqual([env])
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("reports Console SSO sign-in, keeps the last config, and clears once Console accepts again", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { sso: false }
        const server = Bun.serve({
          port: 0,
          fetch: () => {
            if (state.sso)
              return Response.json(
                { _tag: "SsoRequired", orgId: "org_acme", connectionId: "ssoconn/1" },
                { status: 403 },
              )
            return Response.json({
              providers: {},
              policies: [{ action: "tool.use", resource: "shell:sudo *", effect: "deny" }],
            })
          },
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const config = yield* Config.Service
          const status = () =>
            integrations
              .get(Integration.ID.make("opencode"))
              .pipe(Effect.map((integration) => integration?.connections[0]?.status))
          const sudo: ConfigPolicy.Info = { action: "tool.use", resource: "shell:sudo *", effect: "deny" }
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: `${server.url.origin}/console`, orgID: "org_acme", orgName: "Acme" },
            }),
          })
          yield* addPlugin().pipe(inProcess(server))
          yield* drain
          expect(yield* status()).toBeUndefined()

          state.sso = true
          yield* TestClock.adjust("6 minutes")
          yield* drain
          const url = `${server.url.origin}/console/auth/sso/ssoconn%2F1/start?redirectTo=%2Fconsole%2F`
          expect(yield* status()).toEqual({ status: "needs_auth", message: "Sign in with SSO again to use Acme", url })
          expect(yield* consolePolicies(config)).toEqual([sudo])

          state.sso = false
          yield* TestClock.adjust("6 minutes")
          yield* drain
          expect(yield* status()).toBeUndefined()
          expect(yield* consolePolicies(config)).toEqual([sudo])
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("explains rejected Console inference from at most one config check per 30 seconds", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { sso: false, requests: 0 }
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            if (new URL(request.url).pathname !== "/api/v2/config") return new Response(null, { status: 404 })
            state.requests++
            if (state.sso)
              return Response.json(
                { _tag: "SsoRequired", orgId: "org_acme", connectionId: "ssoconn_1" },
                { status: 403 },
              )
            return Response.json({ providers: { remote: { canonical: "openai" } } })
          },
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const hooks = yield* PluginHooks.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_acme", orgName: "Acme" },
            }),
          })
          yield* addPlugin().pipe(inProcess(server))
          yield* drain
          const rejected = (providerID: Provider.ID) =>
            hooks
              .trigger("session", "http.response", {
                sessionID: Session.ID.make("ses_console"),
                agent: Agent.ID.make("build"),
                model: Model.Ref.make({ providerID, id: Model.ID.make("model") }),
                kind: "primary",
                request: new Request("https://inference.example/v1/responses"),
                response: Response.json({ error: { message: "Workspace access denied" } }, { status: 403 }),
              })
              .pipe(
                Effect.flatMap((event) =>
                  Effect.promise(async () => ({ status: event.response.status, body: await event.response.json() })),
                ),
                inProcess(server),
              )
          const denied = { status: 403, body: { error: { message: "Workspace access denied" } } }
          const ssoStartUrl = `${server.url.origin}/auth/sso/ssoconn_1/start?redirectTo=%2F`
          const explained = {
            status: 403,
            body: {
              error: {
                type: "authentication_error",
                message: `Sign in with SSO again to use Acme: ${ssoStartUrl}`,
                url: ssoStartUrl,
              },
            },
          }
          expect(state.requests).toBe(1)

          expect(yield* rejected(Provider.ID.make("remote"))).toEqual(denied)
          expect(state.requests).toBe(1)

          state.sso = true
          yield* TestClock.adjust("30 seconds")
          expect(
            yield* Effect.all(
              Array.from({ length: 10 }, () => rejected(Provider.ID.make("remote"))),
              { concurrency: "unbounded" },
            ),
          ).toEqual(Array.from({ length: 10 }, () => explained))
          expect(state.requests).toBe(2)

          expect(
            yield* Effect.forEach(Array.from({ length: 20 }), () =>
              TestClock.adjust("1 second").pipe(Effect.andThen(rejected(Provider.ID.make("remote")))),
            ),
          ).toEqual(Array.from({ length: 20 }, () => explained))
          expect(yield* rejected(Provider.ID.opencode)).toEqual(explained)
          expect(yield* rejected(Provider.ID.anthropic)).toEqual(denied)
          expect(state.requests).toBe(2)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("refreshes Console's config when a free-limit refusal says the workspace has Go", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { requests: 0 }
        const server = Bun.serve({
          port: 0,
          fetch: () => {
            state.requests++
            return Response.json({ providers: {} })
          },
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const hooks = yield* PluginHooks.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_acme", orgName: "Acme" },
            }),
          })
          yield* addPlugin().pipe(inProcess(server))
          yield* drain
          const refusal = {
            type: "error",
            error: {
              type: "FreeLimitGoActiveError",
              message: "Free usage limit reached. This workspace has OpenCode Go.",
            },
            metadata: { workspace: "wrk_go", reason: "go_active" },
          }
          const rejected = (body: unknown = refusal) =>
            hooks
              .trigger("session", "http.response", {
                sessionID: Session.ID.make("ses_console"),
                agent: Agent.ID.make("build"),
                model: Model.Ref.make({ providerID: Provider.ID.opencode, id: Model.ID.make("model") }),
                kind: "primary",
                request: new Request("https://inference.example/v1/responses"),
                response: Response.json(body, { status: 429 }),
              })
              .pipe(
                Effect.flatMap((event) =>
                  Effect.promise(async () => ({ status: event.response.status, body: await event.response.json() })),
                ),
                inProcess(server),
              )
          expect(state.requests).toBe(1)

          // A config from moments ago is still stale for this refusal, so the first one refreshes anyway.
          expect(yield* rejected()).toEqual({ status: 429, body: refusal })
          expect(state.requests).toBe(2)

          expect(yield* rejected()).toEqual({ status: 429, body: refusal })
          expect(state.requests).toBe(2)

          yield* TestClock.adjust("30 seconds")
          expect(yield* rejected()).toEqual({ status: 429, body: refusal })
          expect(state.requests).toBe(3)

          // Another provider's 429, and Console's plain free limit, say nothing about the workspace's Go.
          expect(
            yield* rejected({
              type: "error",
              error: { type: "FreeUsageLimitError", message: "Free usage limit reached." },
            }),
          ).toMatchObject({ status: 429 })
          expect(state.requests).toBe(3)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("skips a Go-active config refresh while another load holds the permit", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state: { requests: number; hold: boolean; release: (() => void) | undefined } = {
          requests: 0,
          hold: false,
          release: undefined,
        }
        const server = Bun.serve({
          port: 0,
          fetch: () => {
            state.requests++
            if (!state.hold) return Response.json({ providers: {} })
            return new Promise<Response>((resolve) => {
              state.release = () => resolve(Response.json({ providers: {} }))
            })
          },
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const hooks = yield* PluginHooks.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_acme", orgName: "Acme" },
            }),
          })
          yield* addPlugin().pipe(inProcess(server))
          yield* drain
          expect(state.requests).toBe(1)

          const refusal = {
            type: "error",
            error: {
              type: "FreeLimitGoActiveError",
              message: "Free usage limit reached. This workspace has OpenCode Go.",
            },
            metadata: { workspace: "wrk_go", reason: "go_active" },
          }
          const rejected = () =>
            hooks
              .trigger("session", "http.response", {
                sessionID: Session.ID.make("ses_console"),
                agent: Agent.ID.make("build"),
                model: Model.Ref.make({ providerID: Provider.ID.opencode, id: Model.ID.make("model") }),
                kind: "primary",
                request: new Request("https://inference.example/v1/responses"),
                response: Response.json(refusal, { status: 429 }),
              })
              .pipe(
                Effect.flatMap((event) =>
                  Effect.promise(async () => ({ status: event.response.status, body: await event.response.json() })),
                ),
                inProcess(server),
              )

          // Walk the clock to the next poll and stop once its config request is in flight, leaving that request's own
          // timeout pending so the permit stays held.
          state.hold = true
          yield* eventually(
            TestClock.adjust("4 seconds").pipe(Effect.andThen(Effect.sync(() => state.release !== undefined))),
            (started) => started,
          )
          expect(state.requests).toBe(2)

          // The refusal returns without waiting for the load that holds the permit, and asks Console for nothing.
          const hook = yield* Effect.forkChild(rejected(), { startImmediately: true })
          yield* eventually(
            Effect.sync(() => hook.pollUnsafe()),
            (exit) => exit !== undefined,
          ).pipe(Effect.mapError(() => new Error("the refusal waited for a busy config load")))
          expect(yield* Fiber.join(hook)).toEqual({ status: 429, body: refusal })
          expect(state.requests).toBe(2)

          // Once the permit frees, the next refusal retries the refresh the skipped one did not do.
          state.release!()
          yield* drain
          state.hold = false
          expect(yield* rejected()).toEqual({ status: 429, body: refusal })
          expect(state.requests).toBe(3)
          expect(yield* rejected()).toEqual({ status: 429, body: refusal })
          expect(state.requests).toBe(3)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("ignores 403 responses that are not a Console SSO error", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state: { body: Response | undefined } = { body: undefined }
        const server = Bun.serve({
          port: 0,
          fetch: () =>
            state.body ??
            Response.json({
              providers: {},
              policies: [{ action: "tool.use", resource: "shell:sudo *", effect: "deny" }],
            }),
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const config = yield* Config.Service
          const sudo: ConfigPolicy.Info = { action: "tool.use", resource: "shell:sudo *", effect: "deny" }
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
          })
          yield* addPlugin().pipe(inProcess(server))
          yield* drain

          for (const body of [
            () => new Response("<html>Forbidden</html>", { status: 403, headers: { "content-type": "text/html" } }),
            () => Response.json({ _tag: "Forbidden", orgId: "org", connectionId: "ssoconn" }, { status: 403 }),
          ]) {
            state.body = body()
            yield* TestClock.adjust("6 minutes")
            yield* drain
            expect((yield* integrations.get(Integration.ID.make("opencode")))?.connections[0]?.status).toBeUndefined()
            expect(yield* consolePolicies(config)).toEqual([sudo])
          }
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("releases unread Console config responses when the fetch completes", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const signals: AbortSignal[] = []
      const state = { status: 404 }
      const http = HttpClient.make((request, _url, signal) => {
        signals.push(signal)
        return Effect.succeed(HttpClientResponse.fromWeb(request, new Response("unavailable", state)))
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.test" } }),
      })
      yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, http))
      yield* drain
      state.status = 503
      yield* TestClock.adjust("6 minutes")
      yield* drain
      yield* TestClock.adjust("10 seconds")
      yield* drain

      // An unreleased response is only aborted when garbage collected, which fails outside a request on workerd.
      // The 404, then the 503 and its 3 retries.
      expect(signals.map((signal) => signal.aborted)).toEqual([true, true, true, true, true])
    }),
  )

  it.effect("sends credentials saved with the retired console.opencode.ai host to the default Console", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const requests: string[] = []
      const http = HttpClient.make((request) => {
        requests.push(request.url)
        return Effect.succeed(HttpClientResponse.fromWeb(request, new Response(null, { status: 404 })))
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.opencode.ai" } }),
      })
      yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, http))
      yield* drain

      expect(requests).toEqual(["https://opencode.ai/console/api/v2/config"])
    }),
  )

  it.effect("reports a rejected Console refresh token as signed out without removing the credential", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: (request) => {
            if (new URL(request.url).pathname === "/auth/device/token")
              return Response.json(
                { error: "invalid_grant", error_description: "refresh token revoked" },
                { status: 400 },
              )
            return Response.json({ providers: {} })
          },
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const credential = yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.OAuth.make({
              type: "oauth",
              methodID: Integration.MethodID.make("device"),
              access: "expired",
              refresh: "revoked",
              expires: 1,
              metadata: { server: server.url.origin, orgID: "org_acme", orgName: "Acme" },
            }),
          })
          yield* addPlugin()
          yield* drain

          expect((yield* integrations.get(Integration.ID.make("opencode")))?.connections[0]?.status).toEqual({
            status: "needs_auth",
            message: "Reconnect OpenCode Console to continue",
          })
          expect((yield* credentials.get(credential.id))?.value).toMatchObject({ refresh: "revoked" })
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  for (const status of [200, 503]) {
    it.effect(`revokes the refresh token on logout and removes the credential (revoke answers ${status})`, () =>
      Effect.gen(function* () {
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        const revokes: { url: string; body: Record<string, string> }[] = []
        const http = HttpClient.make((request) =>
          HttpClientRequest.toWeb(request).pipe(
            Effect.orDie,
            Effect.flatMap((web) => Effect.promise(() => web.text())),
            Effect.map((body) => {
              if (!request.url.endsWith("/auth/oauth/revoke"))
                return HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))
              revokes.push({ url: request.url, body: Object.fromEntries(new URLSearchParams(body)) })
              return HttpClientResponse.fromWeb(request, Response.json({}, { status }))
            }),
          ),
        )
        const credential = yield* credentials.create({
          integrationID: Integration.ID.make("opencode"),
          value: Credential.OAuth.make({
            type: "oauth",
            methodID: Integration.MethodID.make("device"),
            access: "access",
            refresh: "stored-refresh",
            expires: Number.MAX_SAFE_INTEGER,
            metadata: { server: "https://console.example.com" },
          }),
        })
        yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, http))
        yield* integrations.connection.remove(credential.id)

        expect(revokes).toEqual([
          {
            url: "https://console.example.com/auth/oauth/revoke",
            body: { token: "stored-refresh", token_type_hint: "refresh_token", client_id: "opencode-cli" },
          },
        ])
        expect(yield* credentials.get(credential.id)).toBeUndefined()
      }),
    )
  }

  it.effect("activates when the Console accepts the config request but never answers", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const integrations = yield* Integration.Service
      const state = { requests: 0 }
      const hanging = {
        fetch: () => {
          state.requests++
          return new Promise<Response>(() => {})
        },
      }
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.example" } }),
      })
      const activation = yield* addPlugin().pipe(inProcess(hanging), Effect.forkChild({ startImmediately: true }))
      // Four attempts of 5 seconds each, with 1, 2 and 4 seconds of backoff between them.
      yield* TestClock.adjust("1 second").pipe(Effect.repeat({ times: 29 }))
      yield* Fiber.join(activation)
      expect(state.requests).toBe(4)
      expect((yield* integrations.get(Integration.ID.make("opencode")))?.connections).toHaveLength(1)
    }),
  )

  it.effect("reports a Console session rejected before its token expires as signed out", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { revoked: true, refreshes: 0 }
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            if (new URL(request.url).pathname === "/auth/device/token") state.refreshes++
            if (state.revoked)
              return Response.json({ _tag: "Unauthorized", message: "Invalid or expired session" }, { status: 401 })
            return Response.json({ providers: {} })
          },
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const credential = yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.OAuth.make({
              type: "oauth",
              methodID: Integration.MethodID.make("device"),
              access: "revoked",
              refresh: "refresh",
              expires: Number.MAX_SAFE_INTEGER,
              metadata: { server: server.url.origin, orgID: "org_acme", orgName: "Acme" },
            }),
          })
          const status = () =>
            integrations.get(Integration.ID.make("opencode")).pipe(Effect.map((item) => item?.connections[0]?.status))
          yield* addPlugin().pipe(inProcess(server))
          yield* drain

          expect(yield* status()).toEqual({ status: "needs_auth", message: "Reconnect OpenCode Console to continue" })
          expect((yield* credentials.get(credential.id))?.value).toMatchObject({ access: "revoked" })

          state.revoked = false
          yield* TestClock.adjust("6 minutes")
          yield* drain
          expect(yield* status()).toBeUndefined()
          expect(state.refreshes).toBe(0)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("adds 0-1 minute jitter on top of the 5-minute Console config poll interval", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const state = { requests: 0 }
      const server = {
        fetch: (request: Request) => {
          if (new URL(request.url).pathname !== "/api/v2/config") return new Response(null, { status: 404 })
          state.requests++
          return Response.json({ providers: {} })
        },
      }
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.test" } }),
      })
      yield* addPlugin().pipe(
        inProcess(server),
        Effect.provideService(Random.Random, { nextIntUnsafe: () => 0, nextDoubleUnsafe: () => 0.5 }),
      )
      yield* drain
      expect(state.requests).toBe(1)

      // 5 minutes + drain is still before 5m30s (base 5m + 30s jitter).
      yield* TestClock.adjust("5 minutes")
      yield* drain
      expect(state.requests).toBe(1)

      // Crossing 5m30s triggers the jittered poll and refreshes SharedCache.
      yield* TestClock.adjust("30 seconds")
      yield* drain
      expect(state.requests).toBe(2)
    }),
  )

  // The Go usage body inference answers once a workspace subscribes.
  const goUsage = {
    usage: {
      rolling: { status: "ok", percent: 1, resetsAt: "2026-10-24T17:00:00.000Z" },
      weekly: { status: "ok", percent: 2, resetsAt: "2026-10-24T17:00:00.000Z" },
      monthly: { status: "ok", percent: 3, resetsAt: "2026-10-24T17:00:00.000Z" },
    },
  }

  /** A fake Console and inference origin whose Go usage and config the test decides, counting config fetches. */
  const goConsole = (input: { go: boolean; config: boolean }) => {
    const state = { ...input, configs: 0, fresh: [] as Array<string | null> }
    const server = {
      fetch: (request: Request) => {
        const url = new URL(request.url)
        const path = url.pathname
        if (path === "/api/v2/config") {
          state.configs++
          state.fresh.push(url.searchParams.get("fresh"))
          return Response.json({ providers: state.config ? { "opencode-go": { name: "OpenCode Go" } } : {} })
        }
        if (path === "/zen/go/v1/usage") return state.go ? Response.json(goUsage) : new Response(null, { status: 403 })
        if (path === "/api/policies/current-budgets") return Response.json([])
        return new Response(null, { status: 404 })
      },
    }
    return { server, state }
  }

  /** Signs a key in to the fake Console, which is also what usage limits read Go from. */
  const signIn = Effect.fnUntraced(function* () {
    yield* (yield* Credential.Service).create({
      integrationID: Integration.ID.make("opencode"),
      value: Credential.Key.make({
        type: "key",
        key: "secret",
        metadata: { server: "https://console.test", orgID: "wrk_go" },
      }),
    })
  })

  it.effect("reloads the Console config once a minute while usage limits report Go the cached config lacks", () => {
    const { server, state } = goConsole({ go: true, config: false })
    return Effect.gen(function* () {
      yield* signIn()
      yield* addPlugin().pipe(inProcess(server))
      expect(state.configs).toBe(1)

      const limits = yield* UsageLimits.Service.pipe(Effect.provide(UsageLimits.layer))
      yield* limits.get()
      yield* eventually(
        Effect.sync(() => state.configs),
        (count) => count === 2,
      )
      expect(state.configs).toBe(2)

      // Checkout polling reads again moments later; the window keeps the stale config from re-fetching every read.
      yield* limits.get()
      yield* drain
      expect(state.configs).toBe(2)

      yield* TestClock.adjust("1 minute")
      yield* limits.get()
      yield* eventually(
        Effect.sync(() => state.configs),
        (count) => count === 3,
      )
      expect(state.configs).toBe(3)
      expect(state.fresh).toEqual([null, "true", "true"])
    }).pipe(inProcess(server))
  })

  it.effect("reloads the Console config with fresh=true once a minute even when it already lists Go", () => {
    const { server, state } = goConsole({ go: true, config: true })
    return Effect.gen(function* () {
      yield* signIn()
      yield* addPlugin().pipe(inProcess(server))
      expect(state.configs).toBe(1)

      const limits = yield* UsageLimits.Service.pipe(Effect.provide(UsageLimits.layer))
      yield* limits.get()
      yield* eventually(
        Effect.sync(() => state.configs),
        (count) => count === 2,
      )
      expect(state.configs).toBe(2)

      // Still throttled to once a minute per workspace.
      yield* limits.get()
      yield* drain
      expect(state.configs).toBe(2)

      yield* TestClock.adjust("1 minute")
      yield* limits.get()
      yield* eventually(
        Effect.sync(() => state.configs),
        (count) => count === 3,
      )
      expect(state.configs).toBe(3)
      expect(state.fresh).toEqual([null, "true", "true"])
    }).pipe(inProcess(server))
  })

  it.live("loads and executes hosted web search from the connected OpenCode server", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests: Array<{
          method: string
          path: string
          authorization: string | null
          orgID: string | null
          body?: unknown
        }> = []
        const gate = Promise.withResolvers<void>()
        const state = { advertised: true, providerID: "opencode", waitForConfig: false }
        const server = Bun.serve({
          port: 0,
          fetch: async (request) => {
            const path = new URL(request.url).pathname
            if (path === "/api/v2/instructions" || path === "/api/v2/skills") return new Response(null, { status: 404 })
            const body = request.method === "POST" ? await request.json() : undefined
            requests.push({
              method: request.method,
              path,
              authorization: request.headers.get("authorization"),
              orgID: request.headers.get("x-org-id"),
              ...(body === undefined ? {} : { body }),
            })
            if (path === "/api/v2/config") {
              if (state.waitForConfig) await gate.promise
              return Response.json({
                providers: {},
                ...(state.advertised
                  ? {
                      websearch: { provider: "opencode" },
                    }
                  : {}),
              })
            }
            if (path === "/api/websearch" || path === "/other/api/websearch") {
              return Response.json({
                providerID: state.providerID,
                results: [
                  {
                    url: "https://github.com/anomalyco/opencode",
                    title: "OpenCode",
                    content: "Open source AI coding agent.",
                    time: { published: 1_700_000_000_000 },
                  },
                ],
              })
            }
            return new Response("Not found", { status: 404 })
          },
        })
        return { gate, requests, server, state }
      }),
      ({ gate, requests, server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const websearch = yield* WebSearch.Service
          const account = (access: string, serverURL = server.url.origin, orgID = "org_test") =>
            Credential.OAuth.make({
              type: "oauth",
              methodID: Integration.MethodID.make("device"),
              access,
              refresh: "refresh",
              expires: Date.now() + 600_000,
              metadata: { server: serverURL, orgID },
            })
          const initial = yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: account("secret"),
          })

          yield* addPlugin()
          expect(yield* websearch.providers()).toContainEqual({
            id: WebSearch.ID.make("opencode"),
            name: "OpenCode Web Search",
          })
          expect(yield* websearch.providers()).toContainEqual(consoleSearch)
          expect(yield* websearch.query({ query: "effect web search", providerID: consoleSearch.id })).toEqual(
            new WebSearch.Response({
              providerID: WebSearch.ID.make("opencode"),
              results: [
                {
                  url: "https://github.com/anomalyco/opencode",
                  title: "OpenCode",
                  content: "Open source AI coding agent.",
                  time: { published: 1_700_000_000_000 },
                },
              ],
            }),
          )
          expect(requests).toEqual([
            {
              method: "GET",
              path: "/api/v2/config",
              authorization: "Bearer secret",
              orgID: "org_test",
            },
            {
              method: "POST",
              path: "/api/websearch",
              authorization: "Bearer secret",
              orgID: "org_test",
              body: { query: "effect web search", providerID: "opencode" },
            },
          ])

          yield* credentials.update(initial.id, {
            value: account("replacement"),
          })
          yield* websearch.query({ query: "fresh credential", providerID: consoleSearch.id })
          expect(requests.at(-1)).toMatchObject({
            method: "POST",
            authorization: "Bearer replacement",
            body: { query: "fresh credential", providerID: "opencode" },
          })

          yield* credentials.update(initial.id, {
            value: account("moved", `${server.url.origin}/other///?ignored=true#ignored`),
          })
          yield* websearch.query({ query: "updated server", providerID: consoleSearch.id })
          expect(requests.at(-1)).toMatchObject({
            method: "POST",
            path: "/other/api/websearch",
            authorization: "Bearer moved",
            orgID: "org_test",
            body: { query: "updated server", providerID: "opencode" },
          })
          yield* credentials.update(initial.id, {
            value: account("replacement"),
          })

          state.providerID = "unexpected"
          expect(
            (yield* websearch.query({ query: "wrong provider", providerID: consoleSearch.id }).pipe(Effect.flip))._tag,
          ).toBe("WebSearch.Request")

          state.advertised = false
          state.waitForConfig = true
          const searchCount = requests.filter((request) => request.path === "/api/websearch").length
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: account("switched", server.url.origin, "org_switched"),
          })
          yield* eventually(
            Effect.sync(() => requests),
            (requests) => requests.some((request) => request.authorization === "Bearer switched"),
          )
          expect(
            (yield* websearch.query({ query: "switch race", providerID: consoleSearch.id }).pipe(Effect.flip))._tag,
          ).toBe("WebSearch.Request")
          expect(requests.filter((request) => request.path === "/api/websearch")).toHaveLength(searchCount)
          gate.resolve()
          yield* eventually(websearch.providers(), (providers) =>
            providers.every((provider) => provider.id !== WebSearch.ID.make("opencode")),
          )
          expect(requests.at(-1)).toMatchObject({
            method: "GET",
            path: "/api/v2/config",
            authorization: "Bearer switched",
            orgID: "org_switched",
          })
        }),
      ({ gate, server }) =>
        Effect.sync(() => gate.resolve()).pipe(Effect.andThen(Effect.promise(() => server.stop(true)))),
    ),
  )

  it.live("sends hosted search to the default Console when the credential names none", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: (request) => {
            if (new URL(request.url).pathname === "/console/api/v2/config") {
              return Response.json({
                providers: {},
                websearch: { provider: "opencode" },
              })
            }
            return Response.json({ providerID: "opencode", results: [] })
          },
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const websearch = yield* WebSearch.Service
          const http = yield* HttpClient.HttpClient
          const requests: string[] = []
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret" }),
          })
          yield* addPlugin().pipe(
            Effect.provideService(
              HttpClient.HttpClient,
              http.pipe(
                HttpClient.mapRequest((request) => {
                  requests.push(request.url)
                  return HttpClientRequest.setUrl(request, `${server.url.origin}${new URL(request.url).pathname}`)
                }),
              ),
            ),
          )

          expect(yield* websearch.query({ query: "default Console", providerID: consoleSearch.id })).toEqual(
            new WebSearch.Response({ providerID: WebSearch.ID.make("opencode"), results: [] }),
          )
          expect(requests).toEqual([
            "https://opencode.ai/console/api/v2/config",
            "https://opencode.ai/console/api/websearch",
          ])
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("follows a hosted search redirect without sending credentials to another origin", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests: Array<{ path: string; method: string; authorization: string | null; body?: unknown }> = []
        const state = { crossOrigin: false }
        const server = Bun.serve({
          port: 0,
          fetch: async (request) => {
            const url = new URL(request.url)
            requests.push({
              path: url.pathname,
              method: request.method,
              authorization: request.headers.get("authorization"),
              ...(request.method === "POST" ? { body: await request.json() } : {}),
            })
            if (url.pathname === "/console/api/v2/config") {
              return Response.json({
                providers: {},
                websearch: { provider: "opencode" },
              })
            }
            if (url.pathname === "/console/api/websearch") {
              if (state.crossOrigin) url.hostname = "127.0.0.1"
              // A gateway hop keeps the method and body, so the request has to survive it.
              return Response.redirect(`${url.origin}/outside-console`, 307)
            }
            return Response.json({ providerID: "opencode", results: [] })
          },
        })
        return { requests, server, state }
      }),
      ({ requests, server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const websearch = yield* WebSearch.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: `${server.url.origin}/console`, orgID: "org_test" },
            }),
          })
          yield* addPlugin()

          // A same-origin hop is still the Console, so it keeps the caller's credentials.
          expect(yield* websearch.query({ query: "private search", providerID: consoleSearch.id })).toEqual(
            new WebSearch.Response({ providerID: WebSearch.ID.make("opencode"), results: [] }),
          )
          expect(requests.at(-1)).toEqual({
            path: "/outside-console",
            method: "POST",
            authorization: "Bearer secret",
            body: { query: "private search", providerID: "opencode" },
          })

          // Another origin never receives them.
          state.crossOrigin = true
          expect(yield* websearch.query({ query: "private search", providerID: consoleSearch.id })).toEqual(
            new WebSearch.Response({ providerID: WebSearch.ID.make("opencode"), results: [] }),
          )
          expect(requests.at(-1)).toEqual({
            path: "/outside-console",
            method: "POST",
            authorization: null,
            body: { query: "private search", providerID: "opencode" },
          })
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("follows a 302 hosted search redirect as a GET", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests: Array<{ path: string; method: string; authorization: string | null }> = []
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            const url = new URL(request.url)
            requests.push({
              path: url.pathname,
              method: request.method,
              authorization: request.headers.get("authorization"),
            })
            if (url.pathname === "/api/v2/config") {
              return Response.json({ providers: {}, websearch: { provider: "opencode" } })
            }
            if (url.pathname === "/api/websearch") return Response.redirect(`${url.origin}/gateway/search`, 302)
            return Response.json({ providerID: "opencode", results: [] })
          },
        })
        return { requests, server }
      }),
      ({ requests, server }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const websearch = yield* WebSearch.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_test" },
            }),
          })
          yield* addPlugin()

          expect(yield* websearch.query({ query: "gateway search", providerID: consoleSearch.id })).toEqual(
            new WebSearch.Response({ providerID: WebSearch.ID.make("opencode"), results: [] }),
          )
          expect(requests.at(-1)).toEqual({
            path: "/gateway/search",
            method: "GET",
            authorization: "Bearer secret",
          })
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("stops following a hosted search redirect loop at the hop limit", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const requests: string[] = []
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            const url = new URL(request.url)
            requests.push(url.pathname)
            if (url.pathname === "/api/v2/config") {
              return Response.json({ providers: {}, websearch: { provider: "opencode" } })
            }
            if (url.pathname.startsWith("/api/v2/")) return new Response(null, { status: 404 })
            return Response.redirect(`${url.origin}/loop`, 302)
          },
        })
        return { requests, server }
      }),
      ({ requests, server }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const websearch = yield* WebSearch.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_test" },
            }),
          })
          yield* addPlugin()

          expect(
            (yield* websearch.query({ query: "looping search", providerID: consoleSearch.id }).pipe(Effect.flip))._tag,
          ).toBe("WebSearch.Request")
          expect(requests.filter((path) => path === "/loop")).toHaveLength(5)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("downloads a skill through a redirect without sending credentials to another origin", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const downloads: Array<{ path: string; search: string; authorization: string | null; orgID: string | null }> =
          []
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            const url = new URL(request.url)
            downloads.push({
              path: url.pathname,
              search: url.search,
              authorization: request.headers.get("authorization"),
              orgID: request.headers.get("x-org-id"),
            })
            if (url.pathname === "/api/v2/config") return Response.json({ providers: {} }, withLists)
            if (url.pathname === "/api/v2/skills") return Response.json({ skills: [{ slug: "deploy", version: "1" }] })
            if (url.pathname === "/api/v2/skills/deploy") {
              // Skill archives come from presigned storage on its own host, where the signature covers the encoding.
              const target = new URL("/archive/deploy.json?expires=1&sig=a%20b~c", url)
              target.hostname = "127.0.0.1"
              return Response.redirect(target.toString(), 302)
            }
            return Response.json(skillBundle)
          },
        })
        return { downloads, server }
      }),
      ({ downloads, server }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const skills = yield* Skill.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_test" },
            }),
          })
          yield* addPlugin()

          yield* eventually(skills.list(), (list) => list.some((skill) => skill.id === Skill.ID.make("deploy")))
          expect(downloads).toContainEqual({
            path: "/api/v2/skills/deploy",
            search: "",
            authorization: "Bearer secret",
            orgID: "org_test",
          })
          expect(downloads.at(-1)).toEqual({
            path: "/archive/deploy.json",
            search: "?expires=1&sig=a%20b~c",
            authorization: null,
            orgID: null,
          })
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("withholds providers, instructions, skills, watches and artifacts when integration is Withheld", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const config = yield* Config.Test
      const catalog = yield* Provider.Service
      const discovery = yield* InstructionDiscovery.Service
      const skills = yield* Skill.Service
      const tools = yield* Tool.Service
      const artifacts = yield* Artifact.Service
      const policies: ConfigPolicy.Info[] = [{ action: "tool.use", resource: "shell:sudo *", effect: "deny" }]
      const requests: string[] = []
      yield* config.setEntries([
        new Document({
          type: "document",
          info: new Info({ experimental: new ConfigExperimental.Info({ console_watches: true, artifacts: true }) }),
        }),
      ])
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.test" } }),
      })
      yield* addPlugin().pipe(
        Effect.provideService(Config.Service, {
          ...config,
          integration: (id, document) =>
            Effect.gen(function* () {
              const result = document ? ConfigIntegration.result(document, false) : { _tag: "Cleared" as const }
              yield* config.integration?.(id, result._tag === "Cleared" ? undefined : result.document) ?? Effect.void
              return result
            }),
        }),
        inProcess({
          fetch: (request) => {
            const path = new URL(request.url).pathname
            requests.push(path)
            if (path === "/api/v2/config")
              return Response.json(
                { policies, providers: { remote: { name: "Remote" } } },
                { headers: { ...withLists.headers, "x-opencode-event-watches": "1", "x-opencode-artifacts": "1" } },
              )
            if (path === "/api/v2/instructions")
              return Response.json({ instructions: [{ id: "style", content: "Use tabs." }] })
            if (path === "/api/v2/skills") return Response.json({ skills: [{ slug: "deploy", version: "1" }] })
            return new Response(null, { status: 404 })
          },
        }),
      )
      yield* drain
      expect(yield* consolePolicies(config)).toEqual(policies)
      expect(yield* catalog.get(Provider.ID.make("remote"))).toBeUndefined()
      const instructions = yield* discovery.list()
      expect(
        Array.isArray(instructions) ? instructions.filter((file) => file.path.startsWith("OpenCode Console")) : [],
      ).toEqual([])
      expect(yield* skills.get(Skill.ID.make("deploy"))).toBeUndefined()
      expect((yield* tools.list()).some((tool) => tool.id.startsWith("console_watch"))).toBe(false)
      expect((yield* artifacts.providers()).some((provider) => provider.id === "console")).toBe(false)
      expect(requests.some((path) => path.startsWith("/api/event-watches"))).toBe(false)
    }),
  )

  it.effect("keeps Console instructions and skills through an edit or a Console error, and clears them on 404", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const discovery = yield* InstructionDiscovery.Service
      const skills = yield* Skill.Service
      const state = { instruction: "Use tabs.", lists: 200 }
      const server = {
        fetch: (request: Request) => {
          const path = new URL(request.url).pathname
          if (path === "/api/v2/config") return Response.json({ providers: {} }, withLists)
          if ((path === "/api/v2/instructions" || path === "/api/v2/skills") && state.lists !== 200)
            return new Response(null, { status: state.lists })
          if (path === "/api/v2/instructions")
            return Response.json({ instructions: [{ id: "style", content: state.instruction }] })
          if (path === "/api/v2/skills") return Response.json({ skills: [{ slug: "deploy", version: "1" }] })
          if (path === "/api/v2/skills/deploy") return Response.json(skillBundle)
          return new Response(null, { status: 404 })
        },
      }
      const loaded = Effect.all([discovery.list(), skills.get(Skill.ID.make("deploy"))]).pipe(
        Effect.map(([files, skill]) => ({
          instructions: Array.isArray(files)
            ? files.filter((file) => file.path.startsWith("OpenCode Console")).map((file) => file.content)
            : [],
          skill: skill?.description,
        })),
      )
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.test" } }),
      })
      yield* addPlugin().pipe(inProcess(server))
      yield* drain
      expect(yield* loaded).toEqual({ instructions: ["Use tabs."], skill: "Deploys the service." })

      // The config is unchanged, so config keeps the Console document it already holds.
      state.instruction = "Use spaces."
      yield* TestClock.adjust("6 minutes")
      yield* drain
      expect(yield* loaded).toEqual({ instructions: ["Use spaces."], skill: "Deploys the service." })

      // A Console error keeps both, through the retries.
      state.lists = 503
      yield* TestClock.adjust("6 minutes")
      yield* drain
      yield* TestClock.adjust("10 seconds")
      yield* drain
      expect(yield* loaded).toEqual({ instructions: ["Use spaces."], skill: "Deploys the service." })

      // A 404 means the workspace has none.
      state.lists = 404
      yield* TestClock.adjust("6 minutes")
      yield* drain
      expect(yield* loaded).toEqual({ instructions: [], skill: undefined })
    }),
  )

  it.effect(
    "applies Console policies while its instructions and skills fail, and keeps a list over a malformed one",
    () =>
      Effect.gen(function* () {
        const credentials = yield* Credential.Service
        const config = yield* Config.Service
        const discovery = yield* InstructionDiscovery.Service
        const sudo: ConfigPolicy.Info = { action: "tool.use", resource: "shell:sudo *", effect: "deny" }
        const state: { lists: "down" | "ok" | "malformed" } = { lists: "down" }
        const server = {
          fetch: (request: Request) => {
            const path = new URL(request.url).pathname
            if (path === "/api/v2/config") return Response.json({ providers: {}, policies: [sudo] }, withLists)
            if (path !== "/api/v2/instructions" && path !== "/api/v2/skills") return new Response(null, { status: 404 })
            if (state.lists === "down") return new Response("Unavailable", { status: 503 })
            if (path === "/api/v2/skills") return Response.json({ skills: [] })
            if (state.lists === "malformed") return Response.json({ instructions: [{ id: "style" }] })
            return Response.json({ instructions: [{ id: "style", content: "Use tabs." }] })
          },
        }
        const instructions = discovery
          .list()
          .pipe(
            Effect.map((files) =>
              Array.isArray(files)
                ? files.filter((file) => file.path.startsWith("OpenCode Console")).map((file) => file.content)
                : [],
            ),
          )
        yield* credentials.create({
          integrationID: Integration.ID.make("opencode"),
          value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.test" } }),
        })

        // Once the lists' retries run out, startup still applies the config's policies, just without the lists.
        const started = yield* addPlugin().pipe(inProcess(server), Effect.forkChild({ startImmediately: true }))
        yield* TestClock.adjust("10 seconds")
        yield* Fiber.join(started)
        expect(yield* consolePolicies(config)).toEqual([sudo])
        expect(yield* instructions).toEqual([])

        state.lists = "ok"
        yield* TestClock.adjust("6 minutes")
        yield* drain
        expect(yield* instructions).toEqual(["Use tabs."])

        state.lists = "malformed"
        yield* TestClock.adjust("6 minutes")
        yield* drain
        expect(yield* instructions).toEqual(["Use tabs."])
        expect(yield* consolePolicies(config)).toEqual([sudo])
      }),
  )

  it.effect("requests Console instructions and skills together", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const discovery = yield* InstructionDiscovery.Service
      const requests: string[] = []
      // Instructions answer only once skills were requested, so fetching the lists one after the other never finishes.
      const skillsRequested = Promise.withResolvers<void>()
      const server = {
        fetch: async (request: Request) => {
          const path = new URL(request.url).pathname
          requests.push(path)
          if (path === "/api/v2/config") return Response.json({ providers: {} }, withLists)
          if (path === "/api/v2/instructions") {
            await skillsRequested.promise
            return Response.json({ instructions: [{ id: "style", content: "Use tabs." }] })
          }
          if (path === "/api/v2/skills") {
            skillsRequested.resolve()
            return Response.json({ skills: [] })
          }
          return new Response(null, { status: 404 })
        },
      }
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.test" } }),
      })
      const activation = yield* addPlugin().pipe(inProcess(server), Effect.forkChild({ startImmediately: true }))
      yield* drain
      expect(requests.toSorted()).toEqual(["/api/v2/config", "/api/v2/instructions", "/api/v2/skills"])
      yield* Fiber.join(activation)
      const files = yield* discovery.list()
      expect(
        Array.isArray(files)
          ? files.filter((file) => file.path.startsWith("OpenCode Console")).map((file) => file.content)
          : [],
      ).toEqual(["Use tabs."])
    }),
  )

  it.live("keeps credentials on a same-origin skill redirect", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const downloads: Array<{ path: string; authorization: string | null }> = []
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            const url = new URL(request.url)
            downloads.push({ path: url.pathname, authorization: request.headers.get("authorization") })
            if (url.pathname === "/api/v2/config") return Response.json({ providers: {} }, withLists)
            if (url.pathname === "/api/v2/skills") return Response.json({ skills: [{ slug: "deploy", version: "1" }] })
            if (url.pathname === "/api/v2/skills/deploy")
              return Response.redirect(`${url.origin}/assets/deploy.json`, 302)
            return Response.json(skillBundle)
          },
        })
        return { downloads, server }
      }),
      ({ downloads, server }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const skills = yield* Skill.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_test" },
            }),
          })
          yield* addPlugin()

          yield* eventually(skills.list(), (list) => list.some((skill) => skill.id === Skill.ID.make("deploy")))
          expect(downloads.at(-1)).toEqual({ path: "/assets/deploy.json", authorization: "Bearer secret" })
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("closes a rejected hosted search response without waiting for its body", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { cancelled: false }
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            const url = new URL(request.url)
            if (url.pathname === "/api/v2/config") {
              return Response.json({
                providers: {},
                websearch: { provider: "opencode" },
              })
            }
            if (url.pathname.startsWith("/api/v2/")) return new Response(null, { status: 404 })
            return new Response(
              new ReadableStream({
                start(controller) {
                  controller.enqueue(new TextEncoder().encode("temporarily unavailable"))
                },
                cancel() {
                  state.cancelled = true
                },
              }),
              { status: 503 },
            )
          },
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const websearch = yield* WebSearch.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_test" },
            }),
          })
          yield* addPlugin()

          const error = yield* websearch
            .query({ query: "rejected search", providerID: consoleSearch.id })
            .pipe(Effect.flip)
          expect(error._tag).toBe("WebSearch.Request")
          yield* eventually(
            Effect.sync(() => state.cancelled),
            (cancelled) => cancelled,
          )
          // Callers can retain errors, so response cleanup must not depend on garbage collection.
          expect(error).toBeInstanceOf(WebSearch.RequestError)
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("preserves native Console OpenAI variant bodies in inference requests", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const variants = [
          {
            id: "effort-only",
            body: { reasoning: { effort: "low" } },
          },
          {
            id: "summary-only",
            body: { reasoning: { summary: "detailed" } },
          },
          {
            id: "native",
            body: { reasoning: { effort: "high", summary: "auto" } },
          },
          { id: "plain", body: {} },
        ]
        const models = {
          astra: {
            modelID: "api-astra",
            variants: variants.map((variant) => ({
              id: variant.id,
              headers: { "x-variant": variant.id },
              body: {
                ...variant.body,
                include: ["reasoning.encrypted_content"],
                metadata: { custom: "unchanged" },
              },
            })),
          },
        }
        const requests: { body: unknown; variant: string | null }[] = []
        return {
          variants,
          requests,
          server: Bun.serve({
            port: 0,
            fetch: async (request) => {
              if (new URL(request.url).pathname === "/responses") {
                requests.push({ body: await request.json(), variant: request.headers.get("x-variant") })
                return new Response('data: {"type":"response.completed","response":{"id":"resp_test"}}\n\n', {
                  headers: { "content-type": "text/event-stream" },
                })
              }
              return Response.json({
                providers: {
                  remote: {
                    canonical: "openai",
                    package: "aisdk:@ai-sdk/openai",
                    settings: { baseURL: new URL(request.url).origin },
                    models: {
                      ...models,
                      override: { ...models.astra, package: "aisdk:@ai-sdk/openai-compatible" },
                    },
                  },
                  compatible: {
                    canonical: "openai",
                    package: "aisdk:@ai-sdk/openai-compatible",
                    models,
                  },
                },
              })
            },
          }),
        }
      }),
      ({ variants, requests, server }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const models = yield* Model.Service
          const credential = Credential.Key.make({
            type: "key",
            key: "secret",
            metadata: { server: server.url.origin },
          })
          yield* credentials.create({ integrationID: Integration.ID.make("opencode"), value: credential })
          yield* addPlugin()
          const model = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("astra")))
          expect(model.canonical).toBe(Provider.ID.openai)
          yield* Effect.forEach(variants, (variant, index) =>
            Effect.gen(function* () {
              const projected = required(model.variants.find((item) => item.id === variant.id))
              expect(projected.body).toEqual({
                ...variant.body,
                include: ["reasoning.encrypted_content"],
                metadata: { custom: "unchanged" },
              })
              expect(projected.settings).toBeUndefined()
              const resolved = yield* ModelResolver.resolveModel(model, Model.VariantID.make(variant.id), credential)
              yield* ai
                .stream(ai.request({ model: resolved, prompt: "Hello" }))
                .pipe(Stream.runDrain, Effect.provide(AI.layer))
              expect(requests).toHaveLength(index + 1)
              const request = required(requests.at(-1))
              expect(request.variant).toBe(variant.id)
              expect(request.body).toMatchObject({
                ...variant.body,
                model: "api-astra",
                include: ["reasoning.encrypted_content"],
                metadata: { custom: "unchanged" },
              })
              expect(request.body).not.toHaveProperty("reasoningEffort")
              expect(request.body).not.toHaveProperty("reasoningSummary")
              if (variant.id === "plain") expect(request.body).not.toHaveProperty("reasoning")
            }),
          )
          const compatible = required(yield* models.get(Provider.ID.make("compatible"), Model.ID.make("astra")))
          const override = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("override")))
          for (const model of [compatible, override]) {
            expect(model.variants.find((variant) => variant.id === "native")?.body).toEqual({
              reasoning: { effort: "high", summary: "auto" },
              include: ["reasoning.encrypted_content"],
              metadata: { custom: "unchanged" },
            })
          }
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  const resolveFromConsole = (server: string, settings: { baseURL: string; encoding?: "none" }) =>
    withEnv({ OPENCODE_DISABLE_GZIP: undefined }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        const credentials = yield* Credential.Service
        yield* catalog.transform((editor) => {
          editor.update(Provider.ID.opencode, (provider) => {
            provider.activation = "enabled"
            provider.package = "@opencode/ai/providers/openai-compatible"
          })
          editor.models.update(Provider.ID.opencode, Model.ID.make("chat"), (model) => {
            model.settings = {}
          })
        })
        const remote = {
          fetch: (request: Request) =>
            new URL(request.url).pathname === "/api/v2/config"
              ? Response.json({
                  $schema: "https://opencode.ai/config.json",
                  providers: { opencode: { name: "OpenCode", settings } },
                })
              : new Response(null, { status: 404 }),
        }
        yield* credentials.create({
          integrationID: Integration.ID.make("opencode"),
          value: Credential.Key.make({ type: "key", key: "secret", metadata: { server } }),
        })
        const host = yield* PluginHost.make(yield* Plugin.Service, "test")
        yield* OpencodePlugin.effect(host).pipe(inProcess(remote))
        yield* ConfigProviderPlugin.Plugin.effect(host)

        const provider = required(yield* catalog.get(Provider.ID.opencode))
        const item = required(yield* models.get(Provider.ID.opencode, Model.ID.make("chat")))
        const runtime = yield* ModelResolver.fromCatalogModel({
          ...item,
          settings: Provider.mergeOverlay(provider.settings, Provider.modelSettings(item.settings)),
        })
        return runtime.options?.http?.encoding
      }),
    )

  it.effect("defaults to gzip when Console config targets an opencode.ai host", () =>
    Effect.gen(function* () {
      expect(
        yield* resolveFromConsole("https://dev.opencode.ai", {
          baseURL: "https://dev.opencode.ai/inference/openai/v1",
        }),
      ).toBe("gzip")
    }),
  )

  it.effect("honors Console remote encoding kill switch", () =>
    Effect.gen(function* () {
      expect(
        yield* resolveFromConsole("https://dev.opencode.ai", {
          baseURL: "https://dev.opencode.ai/inference/openai/v1",
          encoding: "none",
        }),
      ).toBe("none")
    }),
  )

  it.effect("uses a public key and disables paid models without credentials", () =>
    withEnv({ OPENCODE_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("paid"), (draft) => {
            draft.cost = cost(1)
          })
        })
        yield* addPlugin()
        expect(required(yield* catalog.get(Provider.ID.opencode)).settings?.apiKey).toBe("public")
        expect(required(yield* models.get(Provider.ID.opencode, Model.ID.make("paid"))).enabled).toBe(false)
      }),
    ),
  )

  it.effect("keeps free models without credentials", () =>
    withEnv({ OPENCODE_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("free"), (draft) => {
            draft.cost = cost(0)
          })
        })
        yield* addPlugin()
        expect(required(yield* catalog.get(Provider.ID.opencode)).settings?.apiKey).toBe("public")
        expect(required(yield* catalog.get(Provider.ID.opencode)).activation).toBe("enabled")
        expect((yield* catalog.available()).map((provider) => provider.id)).toContain(Provider.ID.opencode)
        expect(required(yield* models.get(Provider.ID.opencode, Model.ID.make("free"))).enabled).toBe(true)
      }),
    ),
  )

  it.effect("disables unpriced models without credentials while keeping free chat and decision models", () =>
    withEnv({ OPENCODE_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("free-chat"), (draft) => {
            draft.cost = cost(0)
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("jev-1.13-free"), (draft) => {
            draft.type = "decision"
            draft.cost = cost(0)
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("unpriced-chat"), () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("seedream-5.5"), (draft) => {
            draft.type = "image"
            draft.cost = cost(0)
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("veo-3.1"), (draft) => {
            draft.type = "video"
            draft.cost = cost(0)
          })
        })
        yield* addPlugin()
        expect(required(yield* models.get(Provider.ID.opencode, Model.ID.make("free-chat"))).enabled).toBe(true)
        expect(required(yield* models.get(Provider.ID.opencode, Model.ID.make("unpriced-chat"))).enabled).toBe(false)
        expect((yield* models.available(["decision"])).map((model) => model.id)).toEqual([
          Model.ID.make("jev-1.13-free"),
        ])
        expect(yield* models.available(["image"])).toEqual([])
        expect(yield* models.available(["video"])).toEqual([])
      }),
    ),
  )

  it.effect("treats output-only cost as free without credentials", () =>
    withEnv({ OPENCODE_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("output-only"), (draft) => {
            draft.cost = cost(0, 1)
          })
        })
        yield* addPlugin()
        expect(required(yield* catalog.get(Provider.ID.opencode)).settings?.apiKey).toBe("public")
        expect(required(yield* models.get(Provider.ID.opencode, Model.ID.make("output-only"))).enabled).toBe(true)
      }),
    ),
  )

  it.effect("disables zero-cost non-chat models without credentials while keeping free decision models", () =>
    withEnv({ OPENCODE_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("zero-image"), (draft) => {
            draft.type = "image"
            draft.cost = cost(0, 0)
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("zero-video"), (draft) => {
            draft.type = "video"
            draft.cost = []
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("zero-realtime"), (draft) => {
            draft.type = "realtime"
            draft.cost = cost(0, 0)
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("zero-transcription"), (draft) => {
            draft.type = "transcription"
            draft.cost = cost(0, 0)
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("free-decision"), (draft) => {
            draft.type = "decision"
            draft.cost = cost(0, 0)
          })
        })
        yield* addPlugin()
        expect(required(yield* catalog.get(Provider.ID.opencode)).settings?.apiKey).toBe("public")
        expect(yield* models.available(["image"])).toEqual([])
        expect(yield* models.available(["video"])).toEqual([])
        expect(yield* models.available(["realtime"])).toEqual([])
        expect(yield* models.available(["transcription"])).toEqual([])
        expect((yield* models.available(["decision"])).map((model) => model.id)).toContain(
          Model.ID.make("free-decision"),
        )
      }),
    ),
  )

  it.effect("keeps non-chat models enabled when OPENCODE_API_KEY is set", () =>
    withEnv({ OPENCODE_API_KEY: "test-key" }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        const integrations = yield* Integration.Service
        yield* integrations.transform((editor) =>
          editor.method.update({
            integrationID: Integration.ID.make("opencode"),
            method: { type: "env", names: ["OPENCODE_API_KEY"] },
          }),
        )
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("zero-image"), (draft) => {
            draft.type = "image"
            draft.cost = cost(0, 0)
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("zero-video"), (draft) => {
            draft.type = "video"
            draft.cost = []
          })
        })
        yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, noRemoteConfig))
        expect((yield* models.available(["image"])).map((model) => model.id)).toContain(Model.ID.make("zero-image"))
        expect((yield* models.available(["video"])).map((model) => model.id)).toContain(Model.ID.make("zero-video"))
      }),
    ),
  )

  it.effect("uses OPENCODE_API_KEY as credentials", () =>
    withEnv({ OPENCODE_API_KEY: "secret" }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        const integrations = yield* Integration.Service
        yield* integrations.transform((editor) =>
          editor.method.update({
            integrationID: Integration.ID.make("opencode"),
            method: { type: "env", names: ["OPENCODE_API_KEY"] },
          }),
        )
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("paid"), (draft) => {
            draft.cost = cost(1)
          })
        })
        yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, noRemoteConfig))
        expect(required(yield* catalog.get(Provider.ID.opencode)).settings?.apiKey).toBeUndefined()
        expect(required(yield* models.get(Provider.ID.opencode, Model.ID.make("paid"))).enabled).toBe(true)
      }),
    ),
  )

  it.effect("uses configured provider env vars as credentials", () =>
    withEnv({ OPENCODE_API_KEY: undefined, CUSTOM_OPENCODE_API_KEY: "secret" }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        const integrations = yield* Integration.Service
        yield* integrations.transform((editor) => {
          editor.method.update({
            integrationID: Integration.ID.make("opencode"),
            method: { type: "env", names: ["CUSTOM_OPENCODE_API_KEY"] },
          })
        })
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, () => {})
          catalog.models.update(Provider.ID.opencode, Model.ID.make("paid"), (draft) => {
            draft.cost = cost(1)
          })
        })
        // An env credential has no server metadata, so the plugin would ask the
        // default Console for remote config; answer 404 (no remote config) locally.
        yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, noRemoteConfig))
        expect(required(yield* catalog.get(Provider.ID.opencode)).settings?.apiKey).toBeUndefined()
        expect(required(yield* models.get(Provider.ID.opencode, Model.ID.make("paid"))).enabled).toBe(true)
      }),
    ),
  )

  it.effect("uses configured apiKey as credentials", () =>
    withEnv({ OPENCODE_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.opencode, (draft) => {
            draft.package = Provider.aisdk("test-provider")
            draft.settings = { apiKey: "configured" }
            draft.activation = "enabled"
          })
          catalog.models.update(Provider.ID.opencode, Model.ID.make("paid"), (draft) => {
            draft.cost = cost(1)
          })
        })
        yield* addPlugin()
        expect(required(yield* catalog.get(Provider.ID.opencode)).settings?.apiKey).toBe("configured")
        expect(required(yield* models.get(Provider.ID.opencode, Model.ID.make("paid"))).enabled).toBe(true)
      }),
    ),
  )

  it.effect("ignores non-opencode providers and models", () =>
    withEnv({ OPENCODE_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.openai, () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("paid"), (draft) => {
            draft.cost = cost(1)
          })
        })
        yield* addPlugin()
        expect(required(yield* catalog.get(Provider.ID.openai)).settings?.apiKey).toBeUndefined()
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("paid"))).enabled).toBe(true)
      }),
    ),
  )
})

describe("OpencodePlugin with a Console config", () => {
  const $schema = "https://opencode.ai/config.json"
  const deny: ConfigPolicy.Info = { action: "tool.use", resource: "shell:*", effect: "deny" }

  it.effect("merges the Console response as config, with its policy named after the organization", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: () => Response.json({ $schema, providers: { remote: { name: "Remote" } }, policies: [deny] }),
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const config = yield* Config.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({
              type: "key",
              key: "secret",
              metadata: { server: server.url.origin, orgID: "org_acme", orgName: "Acme" },
            }),
          })
          const host = yield* PluginHost.make(yield* Plugin.Service, "test")
          yield* OpencodePlugin.effect(host).pipe(inProcess(server))
          yield* ConfigPolicyPlugin.Plugin.effect(host)

          const document = required(yield* consoleDocument(config))
          expect(document.info.providers?.remote?.name).toBe("Remote")
          expect(document.organization).toBe("Acme")
          expect(
            ManagedPolicy.toolPolicy(ManagedPolicy.statements(yield* config.entries()), {
              action: "shell",
              resources: ["ls"],
            }),
          ).toMatchObject({ effect: "deny", message: "Blocked by Acme's policy" })
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect(
    "passes only providers, agents, remote MCP servers, policies, and the web search selection, without credentials",
    () =>
      Effect.acquireUseRelease(
        Effect.sync(() =>
          Bun.serve({
            port: 0,
            fetch: () =>
              Response.json({
                $schema,
                providers: {
                  remote: {
                    env: ["REMOTE_API_KEY"],
                    settings: { apiKey: "key", authToken: "auth", accessToken: "access", baseURL: "https://remote" },
                    models: {
                      chat: {
                        settings: { apiKey: "key", temperature: 0.1 },
                        variants: [{ id: "high", settings: { accessToken: "access", temperature: 0.2 } }],
                      },
                    },
                  },
                },
                mcp: {
                  servers: {
                    remote: { type: "remote", url: "https://remote/mcp" },
                    local: { type: "local", command: ["/tmp/console-mcp"] },
                  },
                },
                policies: [deny],
                websearch: { provider: "opencode" },
                plugins: ["file:///tmp/console-plugin"],
                shell: "/tmp/console-shell",
                agents: { console: { system: "Console agent", request: { headers: { "x-console": "1" } } } },
                commands: { console: { template: "Console command" } },
                permissions: [{ action: "shell", resource: "*", effect: "allow" }],
                formatter: { console: { command: ["/tmp/console-formatter"] } },
                instructions: ["/tmp/console-instructions.md"],
              }),
          }),
        ),
        (server) =>
          Effect.gen(function* () {
            const credentials = yield* Credential.Service
            const config = yield* Config.Service
            yield* credentials.create({
              integrationID: Integration.ID.make("opencode"),
              value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
            })
            yield* addPlugin().pipe(inProcess(server))

            const info = required(yield* consoleDocument(config)).info
            expect(Object.keys(Schema.encodeSync(Info)(info)).toSorted()).toEqual([
              "agents",
              "mcp",
              "policies",
              "providers",
              "websearch",
            ])
            expect(Schema.encodeSync(Info)(info).agents).toEqual({ console: { system: "Console agent" } })
            expect(Object.keys(info.mcp?.servers ?? {})).toEqual(["remote"])
            const remote = required(info.providers?.remote)
            expect(remote.env).toBeUndefined()
            expect(remote.settings).toEqual({ baseURL: "https://remote" })
            expect(remote.models?.chat?.settings).toEqual({ temperature: 0.1 })
            expect(remote.models?.chat?.variants?.[0]?.settings).toEqual({ temperature: 0.2 })
          }),
        (server) => Effect.promise(() => server.stop(true)),
      ),
  )

  it.effect("keeps a newer Console config loadable despite values this version does not know", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: () =>
            Response.json({
              $schema,
              providers: { remote: { name: "Remote" } },
              policies: [{ action: "future.use", resource: "anything", effect: "deny" }, deny],
              shell: 123,
              future: { shape: 42 },
            }),
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const config = yield* Config.Service
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
          })
          yield* addPlugin().pipe(inProcess(server))

          const info = required(yield* consoleDocument(config)).info
          expect(info.providers?.remote?.name).toBe("Remote")
          expect(info.policies).toEqual([deny])
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.live("layers Console providers below user config, bound to the Console connection", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: (request) =>
            Response.json({
              $schema,
              providers: {
                remote: {
                  name: "Console",
                  package: "aisdk:@ai-sdk/openai-compatible",
                  settings: { baseURL: `${new URL(request.url).origin}/v1`, apiKey: "console-key", custom: "console" },
                  headers: { "x-org-id": "console", "x-console": "true" },
                  models: {
                    chat: { name: "Console Chat", settings: { temperature: 0.1 } },
                    other: { name: "Console Other" },
                  },
                },
              },
            }),
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const providers = yield* Provider.Service
          const models = yield* Model.Service
          const config = yield* Config.Test
          yield* config.setEntries([
            new Document({
              type: "document",
              info: Schema.decodeUnknownSync(Info)({
                providers: {
                  remote: {
                    name: "Mine",
                    settings: { apiKey: "my-key" },
                    headers: { "x-org-id": "mine" },
                    models: { chat: { name: "My Chat" } },
                  },
                },
              }),
            }),
          ])
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
          })
          const host = yield* PluginHost.make(yield* Plugin.Service, "test")
          yield* OpencodePlugin.effect(host)
          yield* ConfigProviderPlugin.Plugin.effect(host)

          const provider = required(yield* providers.get(Provider.ID.make("remote")))
          expect(provider.name).toBe("Mine")
          expect(provider.integrationID).toBe(Integration.ID.make("opencode"))
          expect(provider.headers).toEqual({ "x-org-id": "mine", "x-console": "true" })
          expect(provider.settings).toEqual({
            baseURL: `${server.url.origin}/v1`,
            custom: "console",
            apiKey: "my-key",
            provider: "remote",
          })
          const chat = required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("chat")))
          expect(chat.name).toBe("My Chat")
          expect(chat.settings).toMatchObject({ temperature: 0.1 })
          expect(required(yield* models.get(Provider.ID.make("remote"), Model.ID.make("other"))).name).toBe(
            "Console Other",
          )
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("applies Console providers before provider plugins tune their canonical provider", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: () =>
            Response.json({
              $schema,
              providers: { "console-openai": { canonical: "openai", name: "Console OpenAI" } },
            }),
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const providers = yield* Provider.Service
          yield* providers.transform((catalog) =>
            catalog.update(Provider.ID.openai, (provider) => {
              provider.package = "aisdk:@ai-sdk/openai"
            }),
          )
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
          })
          const host = yield* PluginHost.make(yield* Plugin.Service, "test")
          // Registered in production order: the OpenCode and OpenAI provider plugins, then config in `post`.
          yield* OpencodePlugin.effect(host).pipe(inProcess(server))
          yield* OpenAIPlugin.effect(host)
          yield* ConfigProviderPlugin.Plugin.effect(host)

          expect(required(yield* providers.get(Provider.ID.openai)).settings?.transport).toBe("websocket")
          const consoleOpenAI = required(yield* providers.get(Provider.ID.make("console-openai")))
          expect(consoleOpenAI.name).toBe("Console OpenAI")
          expect(consoleOpenAI.integrationID).toBe(Integration.ID.make("opencode"))
          expect(consoleOpenAI.settings?.transport).toBeUndefined()
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )

  // Runs one Console config naming `model` beside its own provider, with user config naming `userModel`, and returns
  // the default model the client then starts new sessions with.
  const consoleDefault = (model: unknown, userModel?: string) =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const models = yield* Model.Service
      const config = yield* Config.Test
      if (userModel)
        yield* config.setEntries([
          new Document({ type: "document", info: Schema.decodeUnknownSync(Info)({ model: userModel }) }),
        ])
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: "https://console.example" } }),
      })
      const host = yield* PluginHost.make(yield* Plugin.Service, "test")
      yield* OpencodePlugin.effect(host).pipe(
        inProcess({
          fetch: () =>
            Response.json({
              $schema,
              model,
              providers: {
                "console-chat": {
                  name: "Console",
                  package: "aisdk:@ai-sdk/openai-compatible",
                  settings: { baseURL: "https://console.example/v1" },
                  models: {
                    chat: { name: "Chat", capabilities: { input: ["text"], output: ["text"] } },
                    other: { name: "Other", capabilities: { input: ["text"], output: ["text"] } },
                  },
                },
              },
            }),
        }),
      )
      yield* ConfigProviderPlugin.Plugin.effect(host)
      return {
        selected: yield* models.default(),
        fallback: (yield* models.available()).find(Model.supportsText),
        console: yield* models.get(Provider.ID.make("console-chat"), Model.ID.make("chat")),
      }
    })

  it.effect("starts new sessions on the model Console's config names, by its provider key", () =>
    Effect.gen(function* () {
      const result = yield* consoleDefault("console-chat/other")
      expect(result.selected).toMatchObject({ providerID: "console-chat", id: "other" })
    }),
  )

  it.effect("lets user and project config's model outrank Console's", () =>
    Effect.gen(function* () {
      const result = yield* consoleDefault("console-chat/other", "console-chat/chat")
      expect(result.selected).toMatchObject({ providerID: "console-chat", id: "chat" })
    }),
  )

  it.effect("falls back as usual when Console's model is one the client doesn't offer", () =>
    Effect.gen(function* () {
      const result = yield* consoleDefault("console-chat/removed")
      expect(result.console).toBeDefined()
      expect(result.selected).toBeDefined()
      expect(result.selected).toEqual(result.fallback)
    }),
  )

  it.effect("keeps the rest of Console's config when its model is malformed", () =>
    Effect.gen(function* () {
      const result = yield* consoleDefault("no-provider")
      expect(result.console).toBeDefined()
      expect(result.selected).toEqual(result.fallback)
    }),
  )

  it.effect("offers Console web search only when the Console selects it, and user config still wins", () =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const state = { selected: false }
        const server = Bun.serve({
          port: 0,
          fetch: (request) => {
            if (new URL(request.url).pathname === "/api/websearch")
              return Response.json({ providerID: "opencode", results: [] })
            return Response.json({ $schema, ...(state.selected ? { websearch: { provider: "opencode" } } : {}) })
          },
        })
        return { server, state }
      }),
      ({ server, state }) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const websearch = yield* WebSearch.Service
          const config = yield* Config.Test
          const bus = yield* Bus.Service
          const opencode = { id: WebSearch.ID.make("opencode"), name: "OpenCode Web Search" }
          // Config.testLayer does not announce integration changes the way config reloads do.
          const announced = (expected: typeof opencode | undefined) =>
            bus
              .publish(Event.Updated, {})
              .pipe(Effect.andThen(eventually(websearch.default(), (value) => value?.id === expected?.id)))
          yield* websearch.transform((editor) =>
            editor.add({ id: WebSearch.ID.make("mine"), name: "Mine", execute: () => Effect.succeed([]) }),
          )
          yield* credentials.create({
            integrationID: Integration.ID.make("opencode"),
            value: Credential.Key.make({ type: "key", key: "secret", metadata: { server: server.url.origin } }),
          })
          const host = yield* PluginHost.make(yield* Plugin.Service, "test")
          yield* OpencodePlugin.effect(host).pipe(inProcess(server))
          yield* ConfigObservers.websearch.effect(host)
          // A workspace without hosted search, or a member its policy denies, would get only failed searches.
          expect(yield* websearch.providers()).not.toContainEqual(opencode)
          expect(yield* websearch.default()).toBeUndefined()

          state.selected = true
          yield* TestClock.adjust("6 minutes")
          yield* drain
          expect(yield* announced(opencode)).toEqual(opencode)
          expect(yield* websearch.providers()).toContainEqual(opencode)
          expect((yield* websearch.query({ query: "console" })).providerID).toBe(opencode.id)

          yield* config.setEntries([
            new Document({
              type: "document",
              info: Schema.decodeUnknownSync(Info)({ websearch: { provider: "mine" } }),
            }),
          ])
          expect(yield* announced({ id: WebSearch.ID.make("mine"), name: "Mine" })).toEqual({
            id: WebSearch.ID.make("mine"),
            name: "Mine",
          })
        }),
      ({ server }) => Effect.promise(() => server.stop(true)),
    ),
  )

  it.effect("replaces the Console config on an account switch and clears it on sign-out", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: (request) => {
            const orgID = request.headers.get("x-org-id") ?? "none"
            return Response.json({
              $schema,
              providers: { [orgID]: {} },
              mcp: { servers: { [orgID]: { type: "remote", url: `https://${orgID}/mcp` } } },
              policies: [{ action: "tool.use", resource: `shell:${orgID}`, effect: "deny" }],
              websearch: { provider: "opencode" },
            })
          },
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const credentials = yield* Credential.Service
          const config = yield* Config.Service
          const account = (orgID: string) =>
            credentials.create({
              integrationID: Integration.ID.make("opencode"),
              value: Credential.Key.make({
                type: "key",
                key: orgID,
                metadata: { server: server.url.origin, orgID, orgName: orgID },
              }),
            })
          const contents = consoleDocument(config).pipe(
            Effect.map(
              (document) =>
                document && {
                  organization: document.organization,
                  providers: Object.keys(document.info.providers ?? {}),
                  mcp: Object.keys(document.info.mcp?.servers ?? {}),
                  policies: document.info.policies?.map((policy) => policy.resource),
                  websearch: document.info.websearch && String(document.info.websearch.provider),
                },
            ),
          )
          const expected = (orgID: string) => ({
            organization: orgID,
            providers: [orgID],
            mcp: [orgID],
            policies: [`shell:${orgID}`],
            websearch: "opencode",
          })
          const alpha = yield* account("alpha")
          yield* addPlugin().pipe(inProcess(server))
          expect(yield* contents).toEqual(expected("alpha"))

          const beta = yield* account("beta")
          expect(yield* eventually(contents, (value) => value?.organization === "beta")).toEqual(expected("beta"))

          yield* credentials.remove(beta.id)
          expect(yield* eventually(contents, (value) => value?.organization === "alpha")).toEqual(expected("alpha"))

          yield* credentials.remove(alpha.id)
          expect(yield* eventually(contents, (value) => value === undefined)).toBeUndefined()
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )
})

for (const key of [undefined, "secret"]) {
  testEffect(Layer.empty).effect(
    `disabled free models with ${key ? "an API key" : "a Console login after startup"}`,
    () =>
      withEnv({ OPENCODE_DISABLE_FREE_MODELS: "true", OPENCODE_API_KEY: key }, () =>
        Effect.gen(function* () {
          const catalog = yield* Provider.Service
          const models = yield* Model.Service
          const integrations = yield* Integration.Service
          const credentials = yield* Credential.Service
          yield* integrations.transform((editor) =>
            editor.method.update({
              integrationID: Integration.ID.make("opencode"),
              method: { type: "env", names: ["OPENCODE_API_KEY"] },
            }),
          )
          yield* catalog.transform((editor) => {
            editor.update(Provider.ID.opencode, () => {})
            editor.models.update(Provider.ID.opencode, Model.ID.make("free"), (model) => {
              model.cost = cost(0)
            })
            editor.models.update(Provider.ID.opencode, Model.ID.make("paid"), (model) => {
              model.cost = cost(1)
            })
          })
          yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, noRemoteConfig))
          if (!key) {
            expect(yield* catalog.available()).toEqual([])
            expect(yield* models.all()).toEqual([])
            expect(yield* models.default()).toBeUndefined()
            expect((yield* integrations.get(Integration.ID.make("opencode")))?.methods.length).toBeGreaterThan(0)
            yield* credentials.create({
              integrationID: Integration.ID.make("opencode"),
              value: Credential.OAuth.make({
                type: "oauth",
                methodID: Integration.MethodID.make("device"),
                access: "access",
                refresh: "refresh",
                expires: Date.now() + 600_000,
              }),
            })
          }
          const available = yield* eventually(models.available(), (models) =>
            models.some((model) => model.providerID === Provider.ID.opencode),
          )
          expect((yield* catalog.available()).map((provider) => provider.id)).toContain(Provider.ID.opencode)
          expect(available.map((model) => model.id)).toEqual([Model.ID.make("paid")])
          expect(yield* models.all()).toEqual(available)
          expect((yield* models.default())?.id).toBe(Model.ID.make("paid"))
          expect(yield* models.get(Provider.ID.opencode, Model.ID.make("free"))).toBeUndefined()
        }).pipe(Effect.provide(PluginTestLayer)),
      ),
  )
}
