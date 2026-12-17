import { describe, expect } from "bun:test"
import { AI, ai, type Model as AIModel, Message } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { compileRequest } from "../../ai/test/lib/testing"
import { ConfigProvider, Effect, Exit, Layer, Scope } from "effect"
import { FetchHttpClient, HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { createOpenAICompatible } from "@ai-sdk/openai-compatible"
import { AISDKNative } from "@opencode/core/aisdk-native"
import { Credential } from "@opencode/core/credential"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Compatibility, ID, Info, Model, VariantID } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Variant } from "@opencode/core/variant"
import { ModelResolver } from "@opencode/core/model-resolver"
import { AISDK } from "@opencode/core/aisdk"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Npm } from "@opencode/util/npm"
import { withEnv } from "./fixture/env"
import { noIdentities } from "./fixture/identity"
import { it } from "./lib/effect"
import { languageModel } from "../../ai/test/lib/model"

// The request a model sends, captured before it leaves; fails when the request fails before it is sent.
const sent = Effect.fnUntraced(function* (model: AIModel) {
  const requests: Array<HttpClientRequest.HttpClientRequest> = []
  const http = Layer.succeed(
    HttpClient.HttpClient,
    HttpClient.make((request) =>
      Effect.sync(() => requests.push(request)).pipe(Effect.andThen(Effect.die("captured"))),
    ),
  )
  const exit = yield* ai
    .generate({ model, prompt: "Hello" })
    .pipe(Effect.provide(AI.layer.pipe(Layer.provide(http))), Effect.exit)
  const request = requests[0]
  if (request !== undefined) return request
  return yield* Exit.isFailure(exit) ? Effect.failCause(exit.cause) : Effect.die("no request was sent")
})

// The api-version an Azure model sends.
const azureQuery = (model: AIModel) =>
  withConfigEnv({ AZURE_OPENAI_API_KEY: "fixture" }, () => sent(model)).pipe(
    Effect.map((request) => new URL(request.url).searchParams.get("api-version")),
  )

interface RequestOptions {
  readonly providerID?: Provider.ID
  readonly canonical?: Provider.ID
  readonly modelID?: string
  readonly family?: string
  readonly compatibility?: Compatibility
  readonly settings?: Info["settings"]
  readonly headers?: Info["headers"]
  readonly body?: Info["body"]
  readonly variants?: Info["variants"]
  readonly limit?: Info["limit"]
  readonly freeform?: Info["capabilities"]["freeform"]
  readonly temperature?: boolean
}

function model(packageName: string | undefined, options: RequestOptions = {}) {
  const { supportsToolUpdates, ...compatibility } = options.compatibility ?? {}
  const info: Model.MutableInfo = {
    id: ID.make("test-model"),
    modelID: ID.make(options.modelID ?? "api-test-model"),
    providerID: options.providerID ?? Provider.ID.make("test-provider"),
    canonical: options.canonical,
    family: options.family === undefined ? undefined : Model.Family.make(options.family),
    name: "Test model",
    compatibility: options.compatibility
      ? {
          ...compatibility,
          ...(supportsToolUpdates === undefined ? {} : { supportsToolUpdates: [...supportsToolUpdates] }),
        }
      : undefined,
    package: packageName,
    settings: options.settings ?? {},
    headers: options.headers ?? { "x-test": "header" },
    body: options.body ?? { custom_extension: { enabled: true } },
    capabilities: {
      tools: true,
      input: ["text"],
      output: ["text"],
      freeform: options.freeform?.slice(),
      temperature: options.temperature,
    },
    variants: structuredClone(options.variants ?? []) as Model.MutableInfo["variants"],
    time: { released: 0 },
    cost: [],
    status: "active",
    enabled: true,
    limit: options.limit ?? { context: 100, output: 20 },
  }
  AISDKNative.rewrite(info, {
    builtins: Provider.builtinPackages,
    specifier: packageName,
    providerID: info.providerID,
    canonical: info.canonical,
    modelID: info.modelID,
  })
  return Info.make(info)
}

function withConfigEnv<A, E, R>(env: Record<string, string>, effect: () => Effect.Effect<A, E, R>) {
  return effect().pipe(Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env }))))
}

describe("ModelResolver", () => {
  it.effect("gives the AI model the catalog's freeform formats, and none when the catalog lists none", () =>
    Effect.gen(function* () {
      const formats = (freeform?: Info["capabilities"]["freeform"]) =>
        ModelResolver.fromCatalogModel(model(Provider.aisdk("@ai-sdk/openai"), { freeform })).pipe(
          Effect.map((resolved) => resolved.capabilities?.tools?.freeform),
        )
      expect(yield* formats(["text", "lark"])).toEqual(["text", "lark"])
      expect(yield* formats()).toEqual([])
    }),
  )

  it.effect("gives the AI model the catalog's temperature support", () =>
    Effect.gen(function* () {
      const temperature = (supported?: boolean) =>
        ModelResolver.fromCatalogModel(model(Provider.aisdk("@ai-sdk/openai"), { temperature: supported })).pipe(
          Effect.map((resolved) => resolved.capabilities?.temperature),
        )
      expect(yield* temperature(false)).toBe(false)
      expect(yield* temperature()).toBeUndefined()
    }),
  )

  it.effect("gives the AI model the effort and system update flags, and leaves them unset otherwise", () =>
    Effect.gen(function* () {
      const flags = (compatibility?: Compatibility) =>
        ModelResolver.fromCatalogModel(model("@opencode/ai/providers/anthropic", { compatibility })).pipe(
          Effect.map((resolved) => ({
            effort: resolved.capabilities?.reasoning?.updates,
            system: resolved.capabilities?.systemUpdates,
          })),
        )
      expect(yield* flags({ supportsEffortUpdates: true, supportsSystemUpdates: true })).toEqual({
        effort: true,
        system: true,
      })
      expect(yield* flags({ supportsSystemUpdates: false })).toEqual({ effort: undefined, system: false })
      expect(yield* flags()).toEqual({ effort: undefined, system: undefined })
    }),
  )

  it.effect("constructs native Azure requests with deployment IDs and projected resource URLs", () =>
    Effect.gen(function* () {
      const responses = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/azure"), {
          providerID: Provider.ID.azure,
          modelID: "responses-deployment",
          settings: { resourceName: "modern-resource", apiVersion: "2025-01-01-preview" },
        }),
        Credential.Key.make({ type: "key", key: "secret" }),
      )
      const chat = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/azure"), {
          providerID: Provider.ID.azure,
          modelID: "chat-deployment",
          settings: { resourceName: "modern-resource", useCompletionUrls: true },
        }),
      )
      const deployment = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/azure"), {
          providerID: Provider.ID.azure,
          modelID: "legacy-url-deployment",
          settings: {
            resourceName: "modern-resource",
            apiVersion: "2025-01-01-preview",
            useDeploymentBasedUrls: true,
          },
        }),
      )
      const compatible = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai-compatible"), {
          providerID: Provider.ID.azure,
          modelID: "legacy-deployment",
          settings: {
            resourceName: "legacy-resource",
            baseURL: "https://legacy-resource.cognitiveservices.azure.com/openai",
          },
        }),
      )

      expect(responses).toMatchObject({ id: "responses-deployment", provider: "azure" })
      expect(responses.api).toMatchObject({
        name: "responses",
        baseURL: "https://modern-resource.openai.azure.com/openai/v1",
      })
      expect(yield* azureQuery(responses)).toBe("2025-01-01-preview")
      expect(chat).toMatchObject({ id: "chat-deployment", provider: "azure" })
      expect(chat.api.name).toBe("chat-completions")
      expect(deployment).toMatchObject({ id: "legacy-url-deployment", provider: "azure" })
      expect(deployment.api.baseURL).toBe(
        "https://modern-resource.openai.azure.com/openai/deployments/legacy-url-deployment",
      )
      expect(yield* azureQuery(deployment)).toBe("2025-01-01-preview")
      expect(compatible).toMatchObject({ id: "legacy-deployment", provider: "azure" })
      expect(compatible.api.baseURL).toBe("https://legacy-resource.cognitiveservices.azure.com/openai")
    }),
  )

  it.effect("routes compatible packages to the host's dedicated package when one exists", () =>
    Effect.gen(function* () {
      // The package each host resolves to, by the protocol and `native` metadata namespace its model uses.
      const routes = {
        "alibaba-coding-plan-cn": ["alibaba-chat", "alibaba"],
        baseten: ["openai-chat", "baseten"],
        deepseek: ["openai-chat", "deepseek"],
        "fireworks-ai": ["openai-chat", "fireworks"],
        "moonshotai-cn": ["moonshot-chat", "moonshot"],
        zhipuai: ["zai-chat", "zai"],
        "zhipuai-coding-plan": ["zai-chat", "zai"],
        cerebras: ["openai-chat", "cerebras"],
        deepinfra: ["openai-chat", "deepinfra"],
        groq: ["openai-chat", "groq"],
        togetherai: ["openai-chat", "togetherai"],
      }
      for (const [providerID, [protocol, metadataKey]] of Object.entries(routes)) {
        const selected = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/openai-compatible"), {
            providerID: Provider.ID.make(providerID),
            settings: { baseURL: "https://provider.example/v1/openai", apiKey: "fixture" },
          }),
        )
        expect(String(selected.provider)).toBe(providerID)
        expect(selected.api.metadataKey).toBe(metadataKey)
        expect(selected.api.baseURL).toBe("https://provider.example/v1/openai")
        const prepared = yield* compileRequest(ai.request({ model: selected, prompt: "Hello" }))
        expect(prepared.protocol).toBe(protocol)
        expect(prepared.body.messages).toEqual([{ role: "user", content: "Hello" }])
        expect(prepared.body).not.toHaveProperty("apiKey")
      }
    }),
  )

  it.effect("resolves environment templates before native providers inspect endpoints", () =>
    withEnv({ AZURE_HOST: "resource.openai.azure.com" }, () =>
      Effect.gen(function* () {
        const resolved = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/azure"), {
            providerID: Provider.ID.azure,
            settings: { baseURL: "https://${AZURE_HOST}/openai" },
          }),
        )

        expect(resolved.api.baseURL).toBe("https://resource.openai.azure.com/openai/v1")
        expect(yield* azureQuery(resolved)).toBe("v1")
      }),
    ),
  )

  it.effect("maps Bedrock Mantle GPT-OSS models to Chat and other models to Responses", () =>
    Effect.gen(function* () {
      const credential = Credential.Key.make({ type: "key", key: "secret" })
      const responses = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/amazon-bedrock/mantle"), {
          modelID: "openai.gpt-5.5",
          settings: { region: "us-east-2" },
        }),
        credential,
      )
      const chat = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/amazon-bedrock/mantle"), {
          modelID: "openai.gpt-oss-20b",
          settings: { region: "us-east-2" },
        }),
        credential,
      )

      expect(responses.api).toMatchObject({
        name: "responses",
        baseURL: "https://bedrock-mantle.us-east-2.api.aws/v1",
      })
      expect(chat.api).toMatchObject({
        name: "chat-completions",
        baseURL: "https://bedrock-mantle.us-east-2.api.aws/v1",
      })
    }),
  )

  it.effect("resolves Bedrock Mantle catalog endpoints from the configured region", () =>
    withEnv({ AWS_REGION: undefined }, () =>
      Effect.gen(function* () {
        const catalog = model(Provider.aisdk("@ai-sdk/amazon-bedrock/mantle"), {
          providerID: Provider.ID.amazonBedrock,
          modelID: "openai.gpt-5.5",
          settings: {
            region: "us-west-2",
            baseURL: "https://bedrock-mantle.${AWS_REGION}.api.aws/openai/v1",
          },
        })
        const resolved = yield* ModelResolver.fromCatalogModel(catalog)

        expect(resolved.api).toMatchObject({
          name: "responses",
          baseURL: "https://bedrock-mantle.us-west-2.api.aws/openai/v1",
        })
        expect(catalog.settings?.baseURL).toBe("https://bedrock-mantle.us-west-2.api.aws/openai/v1")
      }),
    ),
  )

  it.effect("fills Mantle catalog URLs from the provider region", () =>
    withEnv({ AWS_REGION: undefined, AWS_DEFAULT_REGION: undefined }, () =>
      Effect.gen(function* () {
        const catalog = model(Provider.aisdk("@ai-sdk/amazon-bedrock/mantle"), {
          providerID: Provider.ID.amazonBedrock,
          modelID: "openai.gpt-5.5",
          settings: { baseURL: "https://bedrock-mantle.${AWS_REGION}.api.aws/openai/v1" },
        })
        const resolved = yield* ModelResolver.fromCatalogModel({
          ...catalog,
          settings: Provider.mergeOverlay({ region: "us-west-2" }, catalog.settings),
        })

        expect(resolved.api.baseURL).toBe("https://bedrock-mantle.us-west-2.api.aws/openai/v1")
      }),
    ),
  )

  it.effect("prefers the configured Mantle region over the environment", () =>
    withEnv({ AWS_REGION: "us-east-1" }, () =>
      Effect.gen(function* () {
        const resolved = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/amazon-bedrock/mantle"), {
            modelID: "openai.gpt-5.5",
            settings: {
              region: "us-west-2",
              baseURL: "https://bedrock-mantle.${AWS_REGION}.api.aws/openai/v1",
            },
          }),
        )

        expect(resolved.api.baseURL).toBe("https://bedrock-mantle.us-west-2.api.aws/openai/v1")
      }),
    ),
  )

  it.effect("signs AI SDK Bedrock credentials that name no region in the environment's region", () =>
    // The URL reads the region when the model is made, and signing reads it when the request is sent.
    withEnv({ AWS_REGION: "eu-west-1" }, () =>
      withConfigEnv({ AWS_REGION: "eu-west-1" }, () =>
        Effect.gen(function* () {
          const signed = Effect.fnUntraced(function* (packageName: string, modelID: string) {
            const resolved = yield* ModelResolver.fromCatalogModel(
              model(Provider.aisdk(packageName), {
                modelID,
                settings: { accessKeyId: "AKIDEXAMPLE", secretAccessKey: "secret" },
              }),
            )
            const headers = (yield* sent(resolved)).headers
            return { baseURL: resolved.api.baseURL, authorization: headers.authorization }
          })

          const converse = yield* signed("@ai-sdk/amazon-bedrock", "anthropic.claude-sonnet-4-6")
          const mantle = yield* signed("@ai-sdk/amazon-bedrock/mantle", "openai.gpt-oss-120b")

          expect(converse.baseURL).toBe("https://bedrock-runtime.eu-west-1.amazonaws.com")
          expect(converse.authorization).toMatch(/^AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE\/\d+\/eu-west-1\/bedrock\//)
          expect(mantle.baseURL).toBe("https://bedrock-mantle.eu-west-1.api.aws/v1")
          expect(mantle.authorization).toMatch(
            /^AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE\/\d+\/eu-west-1\/bedrock-mantle\//,
          )
        }),
      ),
    ),
  )

  it.effect("uses the API modelID instead of the catalog ID for native OpenAI routes", () =>
    Effect.gen(function* () {
      const catalog = model(Provider.aisdk("@ai-sdk/openai"), {
        settings: { baseURL: "https://openai.example/v1" },
        limit: { context: 100, input: 80, output: 20 },
      })
      const resolved = yield* ModelResolver.fromCatalogModel(
        catalog,
        Credential.Key.make({ type: "key", key: "secret" }),
      )

      expect(catalog.id).toBe(ID.make("test-model"))
      expect(resolved).toMatchObject({ id: "api-test-model", provider: "test-provider" })
      expect(resolved.api).toMatchObject({
        name: "responses",
        metadataKey: "openai",
        baseURL: "https://openai.example/v1",
      })
      expect(resolved.options).toMatchObject({
        http: { headers: { "x-test": "header" }, body: { custom_extension: { enabled: true } } },
      })
      const prepared = yield* compileRequest(ai.request({ model: resolved, prompt: "Hello" }))
      expect(prepared.body.max_output_tokens).toBeUndefined()
      expect(JSON.stringify(prepared.body)).not.toContain("max_output_tokens")
    }),
  )

  it.effect("keeps catalog apiKey credentials out of provider JSON", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { apiKey: "secret", baseURL: "https://openai.example/v1" },
        }),
      )
      const prepared = yield* compileRequest(ai.request({ model: resolved, prompt: "Hello" }))

      expect(JSON.stringify(prepared.body)).not.toContain("apiKey")
      expect(JSON.stringify(prepared.body)).not.toContain("secret")
    }),
  )

  it.effect("treats an empty configured API key as omitted", () =>
    withConfigEnv({ OPENAI_API_KEY: "environment-key" }, () =>
      Effect.gen(function* () {
        const resolved = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/openai"), {
            settings: { apiKey: "", baseURL: "https://openai.example/v1" },
          }),
        )
        const headers = (yield* sent(resolved)).headers

        expect(headers.authorization).toBe("Bearer environment-key")
      }),
    ),
  )

  it.effect("uses no native API-key auth for explicitly enabled providers without credentials", () => {
    const selected = model(Provider.aisdk("@ai-sdk/google"), {
      providerID: Provider.ID.make("gateway"),
      canonical: Provider.ID.google,
      settings: { baseURL: "https://gateway.example.com/v1" },
      headers: { "cf-access-token": "access-token" },
    })
    const selections = [
      selected,
      model(Provider.aisdk("@ai-sdk/mistral"), {
        providerID: Provider.ID.make("gateway"),
        settings: { baseURL: "https://mistral.example.com/v1" },
        headers: { "cf-access-token": "access-token" },
      }),
      model("@opencode/ai/providers/mistral", {
        providerID: Provider.ID.make("gateway"),
        settings: { baseURL: "https://native-mistral.example.com/v1" },
        headers: { "cf-access-token": "access-token" },
      }),
      ...["baseten", "cloudflare-ai-gateway", "cloudflare-workers-ai", "deepseek", "fireworks"].map((name) =>
        model(`@opencode/ai/providers/${name}`, {
          providerID: Provider.ID.make("gateway"),
          settings: { baseURL: `https://${name}.example.com/v1` },
          headers: { "cf-access-token": "access-token" },
        }),
      ),
    ]
    const provider = Provider.Info.make({
      ...Provider.Info.empty(selected.providerID),
      activation: "enabled",
      package: selected.package ?? "",
      settings: selected.settings,
      headers: selected.headers,
    })
    const providers = Layer.mock(Provider.Service, {
      get: () => Effect.succeed(provider),
    })
    const models = Layer.mock(Model.Service, {
      get: () => Effect.succeed(selected),
    })
    const integrations = Layer.mock(Integration.Service, {
      revision: () => 0,
      connection: {
        active: (id) => {
          expect(id).toBe(Integration.ID.make("gateway"))
          return Effect.undefined
        },
        resolve: () => Effect.die("unused"),
        key: () => Effect.die("unused"),
        external: () => Effect.die("unused"),
        activate: () => Effect.die("unused"),
        remove: () => Effect.die("unused"),
        status: () => Effect.die("unused"),
      },
      oauth: {
        connect: () => Effect.die("unused"),
        status: () => Effect.die("unused"),
        complete: () => Effect.die("unused"),
        cancel: () => Effect.die("unused"),
      },
      command: {
        connect: () => Effect.die("unused"),
        status: () => Effect.die("unused"),
        cancel: () => Effect.die("unused"),
      },
    })
    const npm = Layer.mock(Npm.Service, {
      add: () => Effect.die("unused"),
      which: () => Effect.die("unused"),
    })
    const aisdk = Layer.mock(AISDK.Service, {
      hook: {
        sdk: () => Effect.die("unused"),
        language: () => Effect.die("unused"),
      },
      model: () => Effect.die("unused"),
    })
    const layer = ModelResolver.layer.pipe(
      Layer.provide(Layer.mergeAll(providers, models, integrations, noIdentities, npm, aisdk)),
    )

    return withConfigEnv({}, () =>
      Effect.gen(function* () {
        const resolver = yield* ModelResolver.Service
        yield* Effect.forEach(selections, (selection) =>
          Effect.gen(function* () {
            const resolved = yield* resolver.resolveModel(selection)
            const headers = (yield* sent(resolved.model)).headers

            expect(resolved.limit).toEqual(selection.limit)
            expect(resolved.ref.providerID).toBe(selection.providerID)
            expect(String(resolved.model.provider)).toBe(selection.canonical ?? selection.providerID)
            expect(headers["cf-access-token"]).toBe("access-token")
            expect(headers.authorization).toBeUndefined()
            expect(headers["x-goog-api-key"]).toBeUndefined()
          }),
        )
      }).pipe(Effect.provide(layer)),
    )
  })

  describe("identities", () => {
    const unused = () => Effect.die("unused")
    const acmeProvider = (fields: Partial<Provider.Info> = {}) =>
      Provider.Info.make({
        ...Provider.Info.empty(Provider.ID.make("acme-ai")),
        activation: "enabled",
        experimental: { identity: "acme" },
        ...fields,
      })
    const integrations = (active: Integration.Interface["connection"]["active"] = unused) =>
      Layer.mock(Integration.Service, {
        revision: () => 0,
        connection: {
          active,
          resolve: unused,
          key: unused,
          external: unused,
          activate: unused,
          remove: unused,
          status: unused,
        },
        oauth: { connect: unused, status: unused, complete: unused, cancel: unused },
        command: { connect: unused, status: unused, cancel: unused },
      })
    const identities = (token: Identity.Interface["token"]) =>
      Layer.mock(Identity.Service, {
        token,
        headers: (headers) =>
          Effect.succeed(
            headers &&
              Object.fromEntries(
                Object.entries(headers).map(([key, value]) => [key, value.replace("{identity:acme}", "header-token")]),
              ),
          ),
      })
    const resolverLayer = (input: {
      readonly provider: Provider.Info
      readonly identities: Layer.Layer<Identity.Service>
      readonly integrations?: Layer.Layer<Integration.Service>
      readonly aisdk?: Layer.Layer<AISDK.Service>
    }) =>
      ModelResolver.layer.pipe(
        Layer.provideMerge(
          Layer.mergeAll(
            Layer.mock(Provider.Service, { get: () => Effect.succeed(input.provider) }),
            Layer.mock(Model.Service, {}),
            // A provider with an identity never reads a connection of its own.
            input.integrations ?? integrations(),
            input.identities,
            Layer.mock(Npm.Service, { add: unused, which: unused }),
            input.aisdk ?? Layer.mock(AISDK.Service, { hook: { sdk: unused, language: unused }, model: unused }),
          ),
        ),
      )
    const packages = [
      "@opencode/ai/providers/openai-compatible",
      "@opencode/ai/providers/anthropic",
      "@opencode/ai/providers/google",
    ]
    const native = packages.map((name) =>
      model(name, {
        providerID: Provider.ID.make("acme-ai"),
        settings: { apiKey: "configured-key", baseURL: `https://gateway.example.com/${name.split("/").at(-1)}` },
        headers: { authorization: "Bearer stale", "x-gateway-key": "header" },
      }),
    )

    it.effect("sends a provider's identity token as its bearer token, in place of any configured key", () => {
      const tokens = ["token-1", "token-2", "token-3", "token-4", "token-5", "token-6"]
      return withConfigEnv({}, () =>
        Effect.gen(function* () {
          const resolver = yield* ModelResolver.Service
          // Each resolve asks the identity again, so a renewed token is used.
          const sentHeaders = yield* Effect.forEach([...native, ...native], (selection) =>
            resolver.resolveModel(selection).pipe(Effect.flatMap((resolved) => sent(resolved.model))),
          ).pipe(Effect.map((requests) => requests.map((request) => request.headers)))
          expect(sentHeaders.map((headers) => headers.authorization)).toEqual(
            ["token-1", "token-2", "token-3", "token-4", "token-5", "token-6"].map((token) => `Bearer ${token}`),
          )
          for (const headers of sentHeaders) {
            expect(headers["x-gateway-key"]).toBe("header")
            expect(headers["x-api-key"]).toBeUndefined()
            expect(headers["x-goog-api-key"]).toBeUndefined()
          }
        }).pipe(
          Effect.provide(
            resolverLayer({
              provider: acmeProvider(),
              identities: identities(() => Effect.sync(() => tokens.shift() ?? "")),
            }),
          ),
        ),
      )
    })

    it.effect("sends the token only in a header that references the provider's identity", () =>
      withConfigEnv({}, () =>
        Effect.gen(function* () {
          const resolver = yield* ModelResolver.Service
          for (const name of packages) {
            const resolved = yield* resolver.resolveModel(
              model(name, {
                providerID: Provider.ID.make("acme-ai"),
                settings: {
                  apiKey: "configured-key",
                  baseURL: `https://gateway.example.com/${name.split("/").at(-1)}`,
                },
                headers: { "x-gateway-key": "{identity:acme}" },
              }),
            )
            const headers = (yield* sent(resolved.model)).headers
            expect(headers["x-gateway-key"]).toBe("header-token")
            expect(headers.authorization).toBeUndefined()
            expect(headers["x-api-key"]).toBeUndefined()
            expect(headers["x-goog-api-key"]).toBeUndefined()
          }
        }).pipe(
          Effect.provide(
            resolverLayer({ provider: acmeProvider(), identities: identities(() => Effect.succeed("token")) }),
          ),
        ),
      ),
    )

    it.effect("fails with the identity's message, and fails closed for an identity no config defines", () =>
      Effect.gen(function* () {
        for (const error of [
          new Identity.SignInRequiredError({ identity: "acme", name: "Acme SSO" }),
          new Identity.NotFoundError({ identity: "acme" }),
        ]) {
          const refused = yield* Effect.gen(function* () {
            const resolver = yield* ModelResolver.Service
            return yield* Effect.flip(resolver.resolveModel(native[0]))
          }).pipe(
            Effect.provide(
              resolverLayer({ provider: acmeProvider(), identities: identities(() => Effect.fail(error)) }),
            ),
          )
          expect(refused).toBeInstanceOf(Integration.AuthorizationError)
          expect(refused.message).toBe(error.message)
        }
        expect(new Identity.NotFoundError({ identity: "acme" }).message).toBe(
          'Identity "acme" isn\'t defined. Add it to "identities" in your config.',
        )
      }),
    )

    it.effect("never sends an identity's token for a provider that doesn't name the identity", () =>
      withConfigEnv({}, () =>
        Effect.gen(function* () {
          const resolver = yield* ModelResolver.Service
          const resolved = yield* resolver.resolveModel({ ...native[0], headers: { "x-gateway-key": "header" } })
          // Its own key, never the identity's token.
          expect((yield* sent(resolved.model)).headers.authorization).toBe("Bearer configured-key")
        }).pipe(
          Effect.provide(
            resolverLayer({
              // Its integration happens to share the identity's name.
              provider: acmeProvider({ integrationID: Integration.ID.make("acme"), experimental: undefined }),
              identities: identities(unused),
              integrations: integrations(() => Effect.undefined),
            }),
          ),
        ),
      ),
    )

    it.effect("sends the token as an AI SDK package's bearer auth, not where the package puts its key", () =>
      Effect.gen(function* () {
        const requests: Array<{ readonly url: string; readonly headers: Headers }> = []
        const outbound = Object.assign(
          async (input: Parameters<typeof fetch>[0], init?: RequestInit) => {
            requests.push({
              url: String(input instanceof Request ? input.url : input),
              headers: new Headers(init?.headers),
            })
            return Response.json({ error: { message: "captured" } }, { status: 400 })
          },
          { preconnect: fetch.preconnect },
        )
        const tokens = ["token-1", "token-2"]
        yield* Effect.gen(function* () {
          const aisdk = yield* AISDK.Service
          // A package that sends its key as a header and a query parameter of its own.
          yield* aisdk.hook.sdk((event) => {
            const key = String(event.options.apiKey)
            event.sdk = createOpenAICompatible({
              ...event.options,
              name: String(event.options.name),
              baseURL: String(event.options.baseURL),
              queryParams: { key, "api-version": "1" },
              headers: { ...(event.options.headers as Record<string, string>), "x-goog-api-key": key },
            })
          })
          const resolver = yield* ModelResolver.Service
          // A package with no native equivalent, so it stays on the AI SDK route.
          const selection = model(Provider.aisdk("acme-ai-sdk-provider"), {
            providerID: Provider.ID.make("acme-ai"),
            settings: { apiKey: "configured-key", baseURL: "https://gateway.example.com/v1" },
          })
          for (const _ of tokens.slice()) {
            const resolved = yield* resolver.resolveModel(selection)
            // AI SDK requests go out through the client's HTTP.
            yield* ai.generate({ model: resolved.model, prompt: "Hello" }).pipe(
              Effect.provide(
                AI.layer.pipe(
                  Layer.provide(
                    Layer.succeed(
                      HttpClient.HttpClient,
                      HttpClient.make((request) =>
                        HttpClientRequest.toWeb(request).pipe(
                          Effect.flatMap((web) => Effect.promise(() => outbound(web.url, { headers: web.headers }))),
                          Effect.map((response) => HttpClientResponse.fromWeb(request, response)),
                          Effect.orDie,
                        ),
                      ),
                    ),
                  ),
                ),
              ),
              Effect.exit,
            )
          }
        }).pipe(
          Effect.provide(
            resolverLayer({
              provider: acmeProvider(),
              identities: identities(() => Effect.sync(() => tokens.shift() ?? "")),
              aisdk: AISDK.locationLayer.pipe(Layer.provide(Layer.succeed(FetchHttpClient.Fetch, outbound))),
            }),
          ),
        )

        expect(requests.map((request) => request.headers.get("authorization"))).toEqual([
          "Bearer token-1",
          "Bearer token-2",
        ])
        for (const request of requests) {
          const url = new URL(request.url)
          expect(url.origin + url.pathname).toBe("https://gateway.example.com/v1/chat/completions")
          expect(Object.fromEntries(url.searchParams)).toEqual({ "api-version": "1" })
          expect(request.headers.get("x-goog-api-key")).toBeNull()
          expect(Array.from(request.headers.values()).join(" ")).not.toContain(AISDK.IDENTITY_KEY)
          expect(Array.from(request.headers.values()).join(" ")).not.toContain("configured-key")
        }
      }),
    )
  })

  it.effect("keeps native provider environment auth strict when no API key is configured", () =>
    withConfigEnv({}, () =>
      Effect.gen(function* () {
        const resolved = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/google"), {
            settings: { baseURL: "https://google.example.com/v1" },
          }),
        )
        const exit = yield* Effect.exit(sent(resolved))

        expect(exit._tag).toBe("Failure")
      }),
    ),
  )

  it.effect("applies AI SDK settings to native packages instead of passing them as provider options", () =>
    Effect.gen(function* () {
      const chat = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/openai-compatible", { settings: { baseURL: "https://compatible.example/v1" } }),
      )
      yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/custom", {
          settings: {
            region: "test",
            extraBody: { extra: 1, custom: false },
            includeUsage: false,
            name: "Proxy",
            strictJsonSchema: true,
            supportsStructuredOutputs: true,
          },
          body: { custom: true },
        }),
        undefined,
        {
          loadPackage: () =>
            Effect.succeed({
              model: (modelID, settings) => {
                expect(settings).toEqual({
                  region: "test",
                  headers: { "x-test": "header" },
                  body: { extra: 1, custom: true },
                })
                return languageModel({ id: modelID, provider: "package-provider", api: chat.api })
              },
            }),
        },
      )
      const usage = (options: RequestOptions) =>
        ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            ...options,
            settings: { baseURL: "https://compatible.example/v1", apiKey: "key", ...options.settings },
          }),
        ).pipe(
          Effect.flatMap(sent),
          Effect.map((request) =>
            request.body._tag === "Uint8Array" ? JSON.parse(new TextDecoder().decode(request.body.body)) : undefined,
          ),
          Effect.map((body) => body.stream_options),
        )
      expect(yield* usage({})).toEqual({ include_usage: true })
      expect(yield* usage({ settings: { includeUsage: false } })).toBeUndefined()
      expect(yield* usage({ settings: { includeUsage: false }, compatibility: { streamUsage: true } })).toEqual({
        include_usage: true,
      })
    }),
  )

  it.effect("uses merged API settings for OpenAI-compatible auth and request defaults", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai-compatible"), {
          canonical: Provider.ID.make("deepseek"),
          compatibility: {
            reasoningField: "vendor_reasoning",
            requireReasoning: true,
            maxTokensField: "max_completion_tokens",
            requireFinishReason: false,
            requireAssistantAfterTool: true,
            requireSignature: false,
          },
          settings: {
            apiKey: "settings-secret",
            baseURL: "https://compatible.example/v1",
            compatibility: "strict",
          },
          headers: {},
          body: {},
        }),
      )
      const request = ai.request({ model: resolved, prompt: "Hello", maxTokens: 10 })
      const prepared = yield* compileRequest(request)
      const headers = (yield* sent(resolved)).headers

      expect(headers.authorization).toBe("Bearer settings-secret")
      expect(resolved.api.name).toBe("chat-completions")
      expect(String(resolved.provider)).toBe("deepseek")
      expect(resolved.api.metadataKey).toBe("deepseek")
      expect(resolved.compatibility?.reasoningField).toBe("vendor_reasoning")
      expect(resolved.compatibility?.requireReasoning).toBe(true)
      expect(resolved.compatibility?.maxTokensField).toBe("max_completion_tokens")
      expect(resolved.compatibility?.requireFinishReason).toBe(false)
      expect(resolved.compatibility?.requireAssistantAfterTool).toBe(true)
      expect(resolved.compatibility?.requireSignature).toBe(false)
      expect(prepared.body).toMatchObject({ max_completion_tokens: 10 })
      expect(prepared.body).not.toHaveProperty("max_tokens")
      expect(resolved.api.baseURL).toBe("https://compatible.example/v1")
      expect(resolved.options?.http?.body).toBeUndefined()
    }),
  )

  it.effect("resolves provider URLs from environment without mutating the catalog model", () =>
    withEnv({ ACME_HOST: "api.acme.test" }, () =>
      Effect.gen(function* () {
        const catalog = model(Provider.aisdk("@ai-sdk/openai-compatible"), {
          settings: { baseURL: "https://${ACME_HOST}/v1" },
        })
        const resolved = yield* ModelResolver.fromCatalogModel(catalog)

        expect(resolved.api.baseURL).toBe("https://api.acme.test/v1")
        expect(catalog.settings?.baseURL).toBe("https://${ACME_HOST}/v1")
      }),
    ),
  )

  it.effect("rejects unresolved variables in constructed provider routes", () =>
    withEnv({ REQUIRED_HOST: undefined }, () =>
      Effect.gen(function* () {
        const failure = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/openai-compatible"), {
            settings: { baseURL: "https://${REQUIRED_HOST}/${REQUIRED_PATH}/v1" },
          }),
        ).pipe(Effect.flip)

        expect(failure).toMatchObject({
          _tag: "SessionRunnerModel.UnresolvedProviderVariablesError",
          providerID: "test-provider",
          modelID: "test-model",
          variables: ["REQUIRED_HOST", "REQUIRED_PATH"],
        })
        expect(failure.message).toBe(
          "Cannot initialize test-provider/test-model: REQUIRED_HOST, REQUIRED_PATH are required to resolve the provider endpoint",
        )
      }),
    ),
  )

  it.effect("overlays selected OpenAI variant settings and bodies", () =>
    Effect.gen(function* () {
      const catalog = model(Provider.aisdk("@ai-sdk/openai"), {
        settings: { baseURL: "https://openai.example/v1" },
        variants: [
          {
            id: VariantID.make("xhigh"),
            settings: {
              reasoningEffort: "xhigh",
              reasoningSummary: "auto",
              include: ["reasoning.encrypted_content"],
            },
            headers: { "x-variant": "high" },
            body: {
              store: false,
              service_tier: "priority",
              temperature: 0.2,
            },
          },
        ],
      })
      const resolved = yield* ModelResolver.resolveModel(
        catalog,
        VariantID.make("xhigh"),
        Credential.Key.make({ type: "key", key: "secret" }),
      )

      expect(resolved.options?.http?.headers).toMatchObject({ "x-test": "header", "x-variant": "high" })
      expect(resolved.options?.http?.body).toEqual({
        custom_extension: { enabled: true },
        store: false,
        service_tier: "priority",
        temperature: 0.2,
      })
      expect(resolved.options?.native).toEqual({
        store: false,
        reasoningEffort: "xhigh",
        reasoningSummary: "auto",
        include: ["reasoning.encrypted_content"],
      })
      const prepared = yield* compileRequest(ai.request({ model: resolved, prompt: "Hello" }))
      expect(prepared.body).toMatchObject({
        include: ["reasoning.encrypted_content"],
        reasoning: { effort: "xhigh", summary: "auto" },
      })
    }),
  )

  it.effect("sends xAI Responses effort variants with reasoning summaries", () =>
    Effect.gen(function* () {
      const base = model("@opencode/ai/providers/xai", { providerID: Provider.ID.make("xai"), modelID: "grok-4.6" })
      const catalog = Info.make({
        ...base,
        variants: Variant.resolve(base, [{ type: "effort", values: ["low", "high"] }]),
      })
      const resolved = yield* ModelResolver.resolveModel(
        catalog,
        VariantID.make("high"),
        Credential.Key.make({ type: "key", key: "secret" }),
      )
      const prepared = yield* compileRequest(ai.request({ model: resolved, prompt: "Hello" }))

      expect(resolved.api.name).toBe("responses")
      expect(prepared.body).toMatchObject({
        reasoning: { effort: "high", summary: "auto" },
        include: ["reasoning.encrypted_content"],
      })
      expect(prepared.body).not.toHaveProperty("reasoning_effort")
    }),
  )

  it.effect("overlays selected OpenAI-compatible variant bodies", () =>
    Effect.gen(function* () {
      const catalog = model(Provider.aisdk("@ai-sdk/openai-compatible"), {
        settings: { baseURL: "https://compatible.example/v1" },
        variants: [
          {
            id: VariantID.make("high"),
            settings: {},
            headers: {},
            body: { store: false, reasoning_effort: "high" },
          },
        ],
      })
      const resolved = yield* ModelResolver.resolveModel(catalog, VariantID.make("high"))

      expect(resolved.options?.http?.body).toEqual({
        custom_extension: { enabled: true },
        store: false,
        reasoning_effort: "high",
      })
    }),
  )

  it.effect("rejects an explicit unavailable variant during model resolution", () =>
    Effect.gen(function* () {
      const catalog = model(Provider.aisdk("@ai-sdk/openai"), {
        settings: { baseURL: "https://openai.example/v1" },
      })
      const failure = yield* ModelResolver.resolveModel(catalog, VariantID.make("unknown")).pipe(Effect.flip)

      expect(failure).toMatchObject({
        _tag: "SessionRunnerModel.VariantUnavailableError",
        providerID: "test-provider",
        modelID: "test-model",
        variant: "unknown",
      })
      expect(failure.message).toBe("Variant unavailable for test-provider/test-model: unknown")
    }),
  )

  it.effect("overlays selected Anthropic variant settings", () =>
    Effect.gen(function* () {
      const catalog = model(Provider.aisdk("@ai-sdk/anthropic"), {
        settings: { baseURL: "https://anthropic.example/v1" },
        variants: [
          {
            id: VariantID.make("high"),
            settings: { thinking: { type: "enabled", budgetTokens: 12000 } },
            headers: {},
            body: {},
          },
        ],
      })
      const resolved = yield* ModelResolver.resolveModel(catalog, VariantID.make("high"))

      expect(resolved.options?.http?.body).toEqual({
        custom_extension: { enabled: true },
      })
      expect(resolved.options?.native).toEqual({
        thinking: { type: "enabled", budgetTokens: 12000 },
      })
    }),
  )

  it.effect("maps catalog Anthropic AI SDK models into native routes", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/anthropic"), {
          settings: { baseURL: "https://anthropic.example/v1" },
        }),
      )

      expect(resolved.api).toMatchObject({
        name: "messages",
        metadataKey: "anthropic",
        baseURL: "https://anthropic.example/v1",
      })
    }),
  )

  it.effect("prefers stored credentials over configured auth", () =>
    Effect.gen(function* () {
      const credential = Credential.Key.make({ type: "key", key: "stored-secret" })
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { apiKey: "configured-secret", baseURL: "https://openai.example/v1" },
          headers: {},
          body: {},
        }),
        credential,
      )
      const headers = (yield* sent(resolved)).headers

      expect(headers.authorization).toBe("Bearer stored-secret")
    }),
  )

  it.effect("lets Azure CLI requests past package auth for the Azure plugin to authorize", () =>
    withConfigEnv({}, () =>
      Effect.gen(function* () {
        const credential = Credential.External.make({
          type: "external",
          methodID: Integration.MethodID.make("azure-cli"),
          metadata: { resourceName: "cli-resource" },
        })
        // The Azure plugin projects the credential's resource into provider settings.
        const azure = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/azure"), {
            providerID: Provider.ID.azure,
            settings: { resourceName: "cli-resource" },
            headers: {},
            body: {},
          }),
          credential,
        )
        const foundry = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/anthropic"), {
            providerID: Provider.ID.azure,
            settings: { baseURL: "https://cli-resource.services.ai.azure.com/anthropic/v1" },
            headers: {},
            body: {},
          }),
          credential,
        )
        expect(azure.api.baseURL).toBe("https://cli-resource.openai.azure.com/openai/v1")
        expect((yield* sent(azure)).headers["api-key"]).toBe("azure-cli")
        expect((yield* sent(foundry)).headers.authorization).toBe("Bearer azure-cli")
      }),
    ),
  )

  it.effect("keeps Azure's resource settings out of its models on other packages", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/anthropic-compatible", {
          providerID: Provider.ID.azure,
          settings: {
            baseURL: "https://configured-resource.services.ai.azure.com/anthropic/v1",
            resourceName: "configured-resource",
            apiVersion: "2025-01-01-preview",
          },
          body: {},
        }),
        Credential.Key.make({ type: "key", key: "secret" }),
      )
      const prepared = yield* compileRequest(ai.request({ model: resolved, prompt: "Hello" }))

      expect(prepared.body).not.toHaveProperty("resourceName")
      expect(prepared.body).not.toHaveProperty("apiVersion")
    }),
  )

  it.effect("keeps Vertex's connection settings out of a canonical google-vertex provider's other packages", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/anthropic", {
          providerID: Provider.ID.make("model-garden"),
          canonical: Provider.ID.googleVertex,
          settings: { baseURL: "https://proxy.example.com/v1", project: "my-project", location: "global" },
          body: {},
        }),
        Credential.Key.make({ type: "key", key: "secret" }),
      )
      const prepared = yield* compileRequest(ai.request({ model: resolved, prompt: "Hello" }))

      expect(prepared.body).not.toHaveProperty("location")
      expect(prepared.body).not.toHaveProperty("project")
    }),
  )

  it.effect("maps a v1 config's AI SDK option names onto the native API's typed options", () =>
    Effect.gen(function* () {
      const body = (packageName: string, modelID: string, settings: Info["settings"]) =>
        ModelResolver.fromCatalogModel(
          model(packageName, { modelID, settings: { baseURL: "https://example.test/v1", ...settings }, body: {} }),
          Credential.Key.make({ type: "key", key: "secret" }),
        ).pipe(
          Effect.flatMap((resolved) => compileRequest(ai.request({ model: resolved, prompt: "Hello" }))),
          Effect.map((prepared) => prepared.body),
        )
      const responses = yield* body(Provider.aisdk("@ai-sdk/openai"), "gpt-5", {
        reasoningEffort: "high",
        promptCacheKey: "configured",
        logitBias: { "50256": -100 },
        sendReasoning: true,
      })
      const mistral = yield* body(Provider.aisdk("@ai-sdk/mistral"), "mistral-large", { promptCacheKey: "configured" })
      const groq = yield* body(Provider.aisdk("@ai-sdk/groq"), "openai/gpt-oss-120b", { reasoningFormat: "hidden" })
      // `user` is a Chat Completions field, so it's sent as written though the API doesn't type it.
      const chat = yield* body("@opencode/ai/providers/openai/chat", "gpt-4o", { user: "configured-user" })

      expect(responses).toMatchObject({ reasoning: { effort: "high" } })
      expect(Object.keys(responses as object)).not.toContainEqual(
        expect.stringMatching(/promptCacheKey|logitBias|sendReasoning/),
      )
      expect(mistral).toMatchObject({ prompt_cache_key: "configured" })
      expect(groq).toMatchObject({ include_reasoning: false })
      expect(groq).not.toHaveProperty("reasoningFormat")
      expect(chat).toMatchObject({ user: "configured-user" })
    }),
  )

  it.effect("does not project API key metadata into settings or the request body", () =>
    Effect.gen(function* () {
      // V1 auth.json stored connect-form answers as API key metadata, and the legacy import preserves them there.
      const failure = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/azure"), {
          providerID: Provider.ID.azure,
          modelID: "responses-deployment",
          settings: { apiVersion: "2025-01-01-preview" },
          headers: {},
          body: {},
        }),
        Credential.Key.make({ type: "key", key: "secret", metadata: { resourceName: "migrated-resource" } }),
      ).pipe(Effect.flip)
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/azure"), {
          providerID: Provider.ID.azure,
          modelID: "responses-deployment",
          settings: { apiVersion: "2025-01-01-preview", resourceName: "configured-resource" },
          headers: {},
          body: {},
        }),
        Credential.Key.make({ type: "key", key: "secret", metadata: { resourceName: "migrated-resource" } }),
      )

      expect(failure).toBeInstanceOf(ModelResolver.ModelConfigurationError)
      expect(resolved.api.baseURL).toBe("https://configured-resource.openai.azure.com/openai/v1")
      expect(resolved.options?.http?.body).toBeUndefined()
    }),
  )

  it.effect("does not project OAuth account metadata into the request body", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { baseURL: "https://openai.example/v1" },
          headers: {},
          body: {},
        }),
        Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("device"),
          access: "secret",
          refresh: "refresh",
          expires: Date.now() + 60_000,
          metadata: { server: "https://console.example", orgID: "org_123" },
        }),
      )

      expect(resolved.options?.http?.body).toBeUndefined()
    }),
  )

  it.effect("applies plugin-projected OpenAI endpoint and headers", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/openai", {
          settings: { baseURL: "https://chatgpt.com/backend-api/codex" },
          headers: { "chatgpt-account-id": "acct_123" },
          body: {},
        }),
        Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-browser"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60_000,
          metadata: { accountID: "acct_123" },
        }),
      )
      const request = ai.request({
        model: resolved,
        system: [
          { type: "text", text: "Base instructions." },
          { type: "text", text: "Project instructions." },
        ],
        messages: [Message.user("Hello"), Message.system("Updated instructions.")],
      })
      const prepared = yield* compileRequest(request)
      const headers = (yield* sent(resolved)).headers

      expect(resolved.api).toMatchObject({
        name: "responses",
        baseURL: "https://chatgpt.com/backend-api/codex",
      })
      expect(resolved.options?.http?.headers).toMatchObject({ "chatgpt-account-id": "acct_123" })
      expect(headers.authorization).toBe("Bearer chatgpt-token")
      expect(prepared.body).not.toHaveProperty("instructions")
      expect(prepared.body).toMatchObject({
        input: [
          { role: "developer", content: "Base instructions.\nProject instructions." },
          { role: "user", content: [{ type: "input_text", text: "Hello" }] },
          { role: "developer", content: "Updated instructions." },
        ],
      })
    }),
  )

  it.effect("does not route native OpenAI-compatible packages to the codex backend", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/openai-compatible", {
          settings: { baseURL: "https://compatible.example/v1" },
        }),
        Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-browser"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60_000,
          metadata: { accountID: "acct_123" },
        }),
      )

      expect(resolved.api.name).toBe("chat-completions")
      expect(resolved.api.baseURL).toBe("https://compatible.example/v1")
    }),
  )

  it.effect("maps legacy OpenAI organization and project settings to headers", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { organization: "org_123", project: "proj_123" },
        }),
      )

      expect(resolved.options?.http?.headers).toMatchObject({
        "OpenAI-Organization": "org_123",
        "OpenAI-Project": "proj_123",
      })
    }),
  )

  it.effect("keeps non-ChatGPT OAuth credentials on the configured endpoint", () =>
    Effect.gen(function* () {
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { baseURL: "https://openai.example/v1" },
          headers: {},
          body: {},
        }),
        Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("device"),
          access: "oauth-token",
          refresh: "refresh",
          expires: Date.now() + 60_000,
          metadata: { accountID: "acct_123" },
        }),
      )
      const headers = (yield* sent(resolved)).headers

      expect(resolved.api.baseURL).toBe("https://openai.example/v1")
      expect(headers.authorization).toBe("Bearer oauth-token")
      expect(headers["chatgpt-account-id"]).toBeUndefined()
    }),
  )

  it.effect("loads dynamic native provider packages through the injected package loader", () =>
    Effect.gen(function* () {
      const native = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { baseURL: "https://openai.example/v1" },
        }),
      )
      const resolved = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/custom", {
          settings: { region: "test" },
          headers: { "x-package": "header" },
          body: { custom: true },
        }),
        undefined,
        {
          loadPackage: (specifier) => {
            expect(specifier).toBe("@opencode/ai/providers/custom")
            return Effect.succeed({
              model: (modelID, settings) => {
                expect(modelID).toBe("api-test-model")
                expect(settings).toEqual({
                  region: "test",
                  headers: { "x-package": "header" },
                  body: { custom: true },
                })
                return languageModel({ id: modelID, provider: "package-provider", api: native.api })
              },
            })
          },
        },
      )

      expect(resolved).toMatchObject({ id: "api-test-model", provider: "test-provider" })
    }),
  )

  it.effect("maps OAuth credentials to native provider auth settings without their metadata", () =>
    Effect.gen(function* () {
      const native = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { baseURL: "https://openai.example/v1" },
        }),
      )
      const credential = Credential.OAuth.make({
        type: "oauth",
        methodID: Integration.MethodID.make("device"),
        access: "oauth-token",
        refresh: "refresh",
        expires: Date.now() + 60_000,
        metadata: { server: "https://console.example", orgID: "org_123", orgName: "Acme" },
      })
      const packages = [
        ["@opencode/ai/providers/google-vertex", "accessToken"],
        ["@opencode/ai/providers/google-vertex/gemini", "accessToken"],
        ["@opencode/ai/providers/google-vertex/interactions", "accessToken"],
        ["@opencode/ai/providers/google-vertex/chat", "accessToken"],
        ["@opencode/ai/providers/google-vertex/responses", "accessToken"],
        ["@opencode/ai/providers/google-vertex/messages", "accessToken"],
        ["@opencode/ai/providers/anthropic", "authToken"],
        ["@opencode/ai/providers/anthropic-compatible", "authToken"],
      ] as const

      yield* Effect.forEach(packages, ([specifier, key]) =>
        ModelResolver.fromCatalogModel(model(specifier, { settings: { apiKey: "configured-key" } }), credential, {
          loadPackage: () =>
            Effect.succeed({
              model: (modelID, settings) => {
                expect(settings).toMatchObject({ [key]: "oauth-token" })
                expect(settings).not.toHaveProperty("apiKey")
                expect(settings).not.toHaveProperty("server")
                expect(settings).not.toHaveProperty("orgID")
                expect(settings).not.toHaveProperty("orgName")
                return languageModel({ id: modelID, provider: "package-provider", api: native.api })
              },
            }),
        }),
      )
    }),
  )

  it.effect("routes supported AISDK catalog packages through native provider packages", () =>
    Effect.gen(function* () {
      const native = yield* ModelResolver.fromCatalogModel(model(Provider.aisdk("@ai-sdk/openai")))
      const packages = [
        [
          "@ai-sdk/openai",
          "@opencode/ai/providers/openai",
          {
            reasoningEffort: "xhigh",
            reasoningSummary: "auto",
            include: ["reasoning.encrypted_content"],
          },
          {
            reasoningEffort: "xhigh",
            reasoningSummary: "auto",
            include: ["reasoning.encrypted_content"],
          },
        ],
        [
          "@ai-sdk/anthropic",
          "@opencode/ai/providers/anthropic",
          { thinking: { type: "adaptive", display: "summarized" }, effort: "high" },
          { thinking: { type: "adaptive", display: "summarized" }, effort: "high" },
        ],
        [
          "@ai-sdk/cerebras",
          "@opencode/ai/providers/cerebras",
          { reasoningEffort: "high" },
          { reasoningEffort: "high" },
        ],
        [
          "@ai-sdk/deepinfra",
          "@opencode/ai/providers/deepinfra",
          { reasoningEffort: "none" },
          { reasoningEffort: "none" },
        ],
        [
          "@ai-sdk/openai-compatible",
          "@opencode/ai/providers/openai-compatible",
          { reasoningEffort: "high" },
          { reasoningEffort: "high" },
        ],
        [
          "@ai-sdk/google",
          "@opencode/ai/providers/google",
          { thinkingConfig: { thinkingLevel: "high" } },
          { thinkingConfig: { thinkingLevel: "high" } },
        ],
        [
          "@ai-sdk/google-vertex",
          "@opencode/ai/providers/google-vertex",
          { thinkingConfig: { thinkingLevel: "high" } },
          { thinkingConfig: { thinkingLevel: "high" } },
        ],
        [
          "@openrouter/ai-sdk-provider",
          "@opencode/ai/providers/openrouter",
          { reasoning: { effort: "high" } },
          { reasoning: { effort: "high" } },
        ],
        [
          "@ai-sdk/groq",
          "@opencode/ai/providers/groq",
          { reasoningEffort: "high", parallelToolCalls: false },
          { reasoningEffort: "high", parallelToolCalls: false },
        ],
        [
          "@ai-sdk/mistral",
          "@opencode/ai/providers/mistral",
          {
            safePrompt: true,
            documentImageLimit: 4,
            promptCacheKey: "session-123",
            promptMode: "reasoning",
            reasoningEffort: "high",
          },
          {
            safePrompt: true,
            documentImageLimit: 4,
            promptCacheKey: "session-123",
            promptMode: "reasoning",
            reasoningEffort: "high",
          },
        ],
        [
          "@ai-sdk/togetherai",
          "@opencode/ai/providers/togetherai",
          { reasoningEffort: "high" },
          { reasoningEffort: "high" },
        ],
        ["@ai-sdk/xai", "@opencode/ai/providers/xai", { reasoningEffort: "high" }, { reasoningEffort: "high" }],
      ] as const

      yield* Effect.forEach(packages, ([catalogPackage, nativePackage, sourceOptions, providerOptions]) =>
        ModelResolver.fromCatalogModel(
          model(Provider.aisdk(catalogPackage), {
            modelID: "api-model",
            settings: { baseURL: "https://provider.example/v1", ...sourceOptions },
            headers: { "x-provider": "header" },
            body: { custom: true },
          }),
          Credential.Key.make({ type: "key", key: "secret" }),
          {
            loadPackage: (specifier) => {
              expect(specifier).toBe(nativePackage)
              return Effect.succeed({
                model: (modelID, settings) => {
                  expect(modelID).toBe("api-model")
                  expect(settings).toMatchObject({
                    apiKey: "secret",
                    baseURL: "https://provider.example/v1",
                    headers: { "x-provider": "header" },
                    body: { custom: true },
                    ...providerOptions,
                  })
                  return languageModel({ id: modelID, provider: "native-provider", api: native.api })
                },
              })
            },
            loadAISDK: () => Effect.die("AI SDK loader should not be called"),
          },
        ),
      )
    }),
  )

  it.effect("never loads the AI SDK for packages with native implementations", () =>
    Effect.gen(function* () {
      const packages = [
        ["@ai-sdk/alibaba", "@opencode/ai/providers/alibaba/chat", "api-model"],
        ["@ai-sdk/anthropic", "@opencode/ai/providers/anthropic", "api-model"],
        ["@ai-sdk/amazon-bedrock", "@opencode/ai/providers/amazon-bedrock", "api-model"],
        ["@ai-sdk/amazon-bedrock/mantle", "@opencode/ai/providers/amazon-bedrock/mantle/chat", "openai.gpt-oss-120b"],
        ["@ai-sdk/azure", "@opencode/ai/providers/azure/responses", "api-model"],
        ["@ai-sdk/cerebras", "@opencode/ai/providers/cerebras", "api-model"],
        ["@ai-sdk/deepinfra", "@opencode/ai/providers/deepinfra", "api-model"],
        ["@ai-sdk/google", "@opencode/ai/providers/google", "api-model"],
        ["@ai-sdk/google-vertex", "@opencode/ai/providers/google-vertex", "api-model"],
        ["@ai-sdk/google-vertex/anthropic", "@opencode/ai/providers/google-vertex/messages", "claude-sonnet-4-6"],
        ["@ai-sdk/groq", "@opencode/ai/providers/groq", "api-model"],
        ["@ai-sdk/mistral", "@opencode/ai/providers/mistral", "api-model"],
        ["@ai-sdk/openai", "@opencode/ai/providers/openai", "api-model"],
        ["@ai-sdk/openai-compatible", "@opencode/ai/providers/openai-compatible", "api-model"],
        ["@openrouter/ai-sdk-provider", "@opencode/ai/providers/openrouter", "api-model"],
        ["@ai-sdk/togetherai", "@opencode/ai/providers/togetherai", "api-model"],
        ["@ai-sdk/gateway", "@opencode/ai/providers/vercel-ai-gateway", "openai/gpt-5.4"],
        ["@ai-sdk/xai", "@opencode/ai/providers/xai", "api-model"],
        ["ai-gateway-provider", "@opencode/ai/providers/cloudflare-ai-gateway", "xai/grok-4.6"],
      ] as const

      yield* Effect.forEach(packages, ([catalogPackage, nativePackage, modelID]) =>
        ModelResolver.fromCatalogModel(
          model(Provider.aisdk(catalogPackage), {
            modelID,
            settings: { baseURL: "https://provider.example/v1", region: "us-east-1" },
          }),
          undefined,
          {
            loadPackage: (specifier) => {
              expect(specifier).toBe(nativePackage)
              return Effect.succeed({
                model: (id) =>
                  languageModel({
                    id,
                    provider: "native-provider",
                    api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }),
                  }),
              })
            },
            loadAISDK: () => Effect.die(`AI SDK loader called for ${catalogPackage}`),
          },
        ),
      )
    }),
  )

  it.effect("routes Vertex Anthropic catalog models through native Messages", () =>
    Effect.gen(function* () {
      const native = yield* ModelResolver.fromCatalogModel(model(Provider.aisdk("@ai-sdk/openai")))
      const credential = Credential.OAuth.make({
        type: "oauth",
        methodID: Integration.MethodID.make("device"),
        access: "vertex-token",
        refresh: "refresh",
        expires: Date.now() + 60_000,
      })

      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/google-vertex/anthropic"), {
          modelID: "claude-sonnet-4-6",
          settings: {
            location: "eu",
            project: "vertex-project",
            thinking: { type: "adaptive", display: "summarized" },
            effort: "high",
          },
        }),
        credential,
        {
          loadPackage: (specifier) => {
            expect(specifier).toBe("@opencode/ai/providers/google-vertex/messages")
            return Effect.succeed({
              model: (modelID, settings) => {
                expect(modelID).toBe("claude-sonnet-4-6")
                expect(settings).toMatchObject({
                  accessToken: "vertex-token",
                  location: "eu",
                  project: "vertex-project",
                  thinking: { type: "adaptive", display: "summarized" },
                  effort: "high",
                })
                return languageModel({ id: modelID, provider: "native-provider", api: native.api })
              },
            })
          },
          loadAISDK: () => Effect.die("AI SDK loader should not be called"),
        },
      )

      expect(resolved).toMatchObject({ id: "claude-sonnet-4-6", provider: "test-provider" })
    }),
  )

  it.effect("merges mapped OpenRouter headers and body with catalog overlays", () =>
    ModelResolver.fromCatalogModel(
      model(Provider.aisdk("@openrouter/ai-sdk-provider"), {
        settings: {
          appName: "OpenCode",
          appUrl: "https://opencode.ai",
          extraBody: { transforms: ["middle-out"], provider: { sort: "price" } },
        },
        headers: { "X-OpenRouter-Title": "Custom" },
        body: { provider: { only: ["anthropic"] } },
      }),
      undefined,
      {
        loadPackage: () =>
          Effect.succeed({
            model: (modelID, settings) => {
              expect(settings.headers).toEqual({
                "HTTP-Referer": "https://opencode.ai",
                "X-OpenRouter-Title": "Custom",
              })
              expect(settings.body).toEqual({
                transforms: ["middle-out"],
                provider: { sort: "price", only: ["anthropic"] },
              })
              return languageModel({
                id: modelID,
                provider: "openrouter",
                api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }),
              })
            },
          }),
      },
    ),
  )

  it.effect("merges mapped Mistral headers and body with catalog overlays", () =>
    ModelResolver.fromCatalogModel(
      model(Provider.aisdk("@ai-sdk/mistral"), {
        settings: {
          headers: { "x-factory": "factory", "x-shared": "factory" },
          extraBody: { factory: true, custom: { source: true } },
        },
        headers: { "x-shared": "catalog" },
        body: { custom: { catalog: true } },
      }),
      undefined,
      {
        loadPackage: () =>
          Effect.succeed({
            model: (modelID, settings) => {
              expect(settings.headers).toEqual({
                "x-factory": "factory",
                "x-shared": "catalog",
              })
              expect(settings.body).toEqual({
                factory: true,
                custom: { source: true, catalog: true },
              })
              return languageModel({
                id: modelID,
                provider: "mistral",
                api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }),
              })
            },
          }),
      },
    ),
  )

  it.effect("loads supported AISDK catalog packages as native routes", () =>
    Effect.gen(function* () {
      const google = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/google"), { settings: { thinkingConfig: { thinkingBudget: 1_024 } } }),
      )
      const openrouter = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@openrouter/ai-sdk-provider"), {
          settings: { reasoning: { effort: "high" } },
        }),
      )
      const cerebras = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/cerebras"), { settings: { reasoningEffort: "high" } }),
      )
      const deepinfra = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/deepinfra"), {
          settings: { baseURL: "https://deepinfra.example/provider-root", reasoningEffort: "none" },
        }),
      )
      const togetherai = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/togetherai"), { settings: { reasoningEffort: "high" } }),
      )
      const groq = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/groq"), {
          settings: { reasoningEffort: "high", parallelToolCalls: false },
        }),
      )
      const mistral = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/mistral"), {
          settings: { safePrompt: true, promptCacheKey: "session-123", reasoningEffort: "high" },
        }),
      )
      const xai = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/xai"), { settings: { reasoningEffort: "high" } }),
      )
      const bedrock = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/amazon-bedrock"), {
          settings: { region: "us-east-1", topP: 0.8, serviceTier: "priority" },
          body: {},
        }),
      )
      const mantle = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/amazon-bedrock/mantle"), {
          modelID: "openai.gpt-oss-120b",
          settings: { region: "us-east-1", topP: 0.6 },
        }),
      )
      const workers = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/cloudflare-workers-ai", {
          modelID: "@cf/meta/llama-3.1-8b-instruct",
          settings: { accountId: "account" },
        }),
        Credential.Key.make({ type: "key", key: "workers-secret" }),
      )

      expect(google.api.name).toBe("generate-content")
      expect(google.options?.native).toEqual({ thinkingConfig: { thinkingBudget: 1_024 } })
      expect(openrouter.api.name).toBe("chat-completions")
      expect(openrouter.options?.native).toEqual({ reasoning: { effort: "high" } })
      expect(cerebras.api.name).toBe("chat-completions")
      expect(cerebras.options?.native).toEqual({ reasoningEffort: "high" })
      expect(String(cerebras.provider)).toBe("test-provider")
      expect(deepinfra.api.name).toBe("chat-completions")
      expect(deepinfra.api.baseURL).toBe("https://deepinfra.example/provider-root/openai")
      expect(deepinfra.options?.native).toEqual({ reasoningEffort: "none" })
      expect(String(deepinfra.provider)).toBe("test-provider")
      expect(togetherai.api.name).toBe("chat-completions")
      expect(togetherai.options?.native).toEqual({ reasoningEffort: "high" })
      expect(String(togetherai.provider)).toBe("test-provider")
      expect(groq.api.name).toBe("chat-completions")
      expect((yield* compileRequest(ai.request({ model: groq, prompt: "Hello", apiKey: "fixture" }))).protocol).toBe(
        "groq-chat",
      )
      expect(groq.options?.native).toEqual({ reasoningEffort: "high", parallelToolCalls: false })
      expect(String(groq.provider)).toBe("test-provider")
      expect(mistral.api.name).toBe("mistral-chat")
      expect(mistral.options?.native).toEqual({
        safePrompt: true,
        promptCacheKey: "session-123",
        reasoningEffort: "high",
      })
      expect(String(mistral.provider)).toBe("test-provider")
      expect(xai.api.name).toBe("responses")
      expect(xai.options?.native).toEqual({
        reasoningEffort: "high",
        store: false,
        include: ["reasoning.encrypted_content"],
      })
      expect(bedrock.api.name).toBe("converse")
      expect(bedrock.options?.topP).toBe(0.8)
      expect(bedrock.options?.http?.body).toEqual({ serviceTier: { type: "priority" } })
      expect(mantle.api.name).toBe("chat-completions")
      expect(mantle.options?.topP).toBe(0.6)
      expect(workers.api.baseURL).toBe("https://api.cloudflare.com/client/v4/accounts/account/ai/v1")
    }),
  )

  it.effect("loads arbitrary AISDK packages through the injected AISDK loader", () =>
    Effect.gen(function* () {
      const native = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { baseURL: "https://openai.example/v1" },
        }),
      )
      const resolved = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/perplexity"), {
          modelID: "perplexity-api-model",
          settings: { project: "test" },
          headers: { "x-aisdk": "header" },
          body: { custom: true },
        }),
        Credential.Key.make({
          type: "key",
          key: "fallback-secret",
          metadata: { accountId: "account" },
        }),
        {
          loadAISDK: (runtime) =>
            Effect.sync(() => {
              expect(runtime).toMatchObject({
                id: "test-model",
                modelID: "perplexity-api-model",
                providerID: "test-provider",
                package: Provider.aisdk("@ai-sdk/perplexity"),
                settings: { project: "test", apiKey: "fallback-secret" },
                headers: { "x-aisdk": "header" },
                body: { custom: true },
              })
              expect(runtime.settings).not.toHaveProperty("accountId")
              return languageModel({
                id: runtime.modelID ?? runtime.id,
                provider: runtime.providerID,
                api: native.api,
              })
            }),
        },
      )

      expect(resolved).toMatchObject({ id: "perplexity-api-model", provider: "test-provider" })
    }),
  )

  it.effect("rejects unresolved variables before loading opaque AISDK packages", () =>
    withEnv({ REQUIRED_HOST: undefined }, () =>
      Effect.gen(function* () {
        const failure = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/perplexity"), {
            settings: { baseURL: "https://${REQUIRED_HOST}/v1" },
          }),
          undefined,
          { loadAISDK: () => Effect.die("AI SDK loader should not be called") },
        ).pipe(Effect.flip)

        expect(failure).toMatchObject({
          _tag: "SessionRunnerModel.UnresolvedProviderVariablesError",
          variables: ["REQUIRED_HOST"],
        })
      }),
    ),
  )

  it.effect("rejects placeholders introduced by environment expansion before loading providers", () =>
    withEnv({ PROVIDER_HOST: "${MISSING_HOST}", MISSING_HOST: undefined }, () =>
      Effect.gen(function* () {
        const failure = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/perplexity"), {
            settings: { baseURL: "https://${PROVIDER_HOST}/v1" },
          }),
          undefined,
          { loadAISDK: () => Effect.die("AI SDK loader should not be called") },
        ).pipe(Effect.flip)

        expect(failure).toMatchObject({
          _tag: "SessionRunnerModel.UnresolvedProviderVariablesError",
          variables: ["MISSING_HOST"],
        })
      }),
    ),
  )

  it.effect("rejects unresolved variables before loading native provider packages", () =>
    withEnv({ REQUIRED_HOST: undefined }, () =>
      Effect.gen(function* () {
        const failure = yield* ModelResolver.fromCatalogModel(
          model(Provider.aisdk("@ai-sdk/google"), {
            settings: { baseURL: "https://${REQUIRED_HOST}/v1" },
          }),
          undefined,
          { loadPackage: () => Effect.die("Native package loader should not be called") },
        ).pipe(Effect.flip)

        expect(failure).toMatchObject({
          _tag: "SessionRunnerModel.UnresolvedProviderVariablesError",
          variables: ["REQUIRED_HOST"],
        })
      }),
    ),
  )

  it.effect("rejects AISDK packages without an available loader", () =>
    Effect.gen(function* () {
      const failure = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/perplexity"), {
          settings: { baseURL: "https://perplexity.example/v1" },
        }),
      ).pipe(Effect.flip)

      expect(failure).toMatchObject({
        _tag: "SessionRunnerModel.UnsupportedPackageError",
        providerID: "test-provider",
        modelID: "test-model",
        package: "aisdk:@ai-sdk/perplexity",
      })
      expect(failure.message).toBe("Unsupported package for test-provider/test-model: aisdk:@ai-sdk/perplexity")
    }),
  )

  it.effect("reports provider configuration errors from supported packages", () =>
    Effect.gen(function* () {
      const failure = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/azure"), {
          providerID: Provider.ID.azure,
          modelID: "gpt-5.4-nano",
        }),
        Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("oauth"),
          access: "oauth-token",
          refresh: "refresh",
          expires: Date.now() + 60_000,
        }),
      ).pipe(Effect.flip)

      expect(failure).toMatchObject({
        _tag: "SessionRunnerModel.ModelConfigurationError",
        providerID: "azure",
        modelID: "test-model",
        package: "@opencode/ai/providers/azure/responses",
        detail: "Azure requires resourceName or baseURL",
      })
      expect(failure.message).toBe("Cannot initialize azure/test-model: Azure requires resourceName or baseURL")
    }),
  )

  it.effect("distinguishes unexpected constructor failures from configuration errors", () =>
    Effect.gen(function* () {
      const failure = yield* ModelResolver.fromCatalogModel(model("@opencode/ai/providers/custom"), undefined, {
        loadPackage: () =>
          Effect.succeed({
            model: () => {
              throw new Error("custom provider crashed")
            },
          }),
      }).pipe(Effect.flip)

      expect(failure).toMatchObject({
        _tag: "SessionRunnerModel.ModelInitializationError",
        phase: "construct",
        detail: "custom provider crashed",
      })
    }),
  )

  it.effect("reports package load and AISDK initialization failures with their causes", () =>
    Effect.gen(function* () {
      const load = yield* ModelResolver.fromCatalogModel(model("@opencode/ai/providers/custom"), undefined, {
        loadPackage: (specifier) =>
          Effect.fail(
            new Provider.LoadError({ package: specifier, cause: new Error(`Provider package ${specifier} is broken`) }),
          ),
      }).pipe(Effect.flip)
      expect(load).toMatchObject({
        _tag: "SessionRunnerModel.ModelInitializationError",
        phase: "load",
        detail: "Provider package @opencode/ai/providers/custom is broken",
      })

      const init = yield* ModelResolver.fromCatalogModel(model(Provider.aisdk("@ai-sdk/perplexity")), undefined, {
        loadAISDK: (runtime) =>
          Effect.fail(
            new AISDK.InitError({ providerID: runtime.providerID, cause: new Error("Perplexity plugin failed") }),
          ),
      }).pipe(Effect.flip)
      expect(init).toMatchObject({
        _tag: "SessionRunnerModel.ModelInitializationError",
        phase: "init",
        detail: "Perplexity plugin failed",
      })
      expect(init.message).toBe("Cannot initialize test-provider/test-model: Perplexity plugin failed")
    }),
  )

  it.effect("drops an empty API key before loading an AISDK package", () =>
    Effect.gen(function* () {
      const native = yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/openai"), {
          settings: { baseURL: "https://openai.example/v1" },
        }),
      )
      yield* ModelResolver.fromCatalogModel(
        model(Provider.aisdk("@ai-sdk/perplexity"), {
          settings: { apiKey: "", baseURL: "https://perplexity.example/v1" },
        }),
        undefined,
        {
          loadAISDK: (runtime) =>
            Effect.sync(() => {
              expect(runtime.settings).not.toHaveProperty("apiKey")
              return native
            }),
        },
      )
    }),
  )

  it.effect("applies provider timeouts to resolved image, video, and decision models", () =>
    Effect.gen(function* () {
      const settings = { apiKey: "secret", timeout: 12_000, headerTimeout: 3_000, chunkTimeout: 4_000 }
      const providerID = Provider.ID.make("timed")
      const canonical = Provider.ID.make("console-timed")
      const entries = [
        model("@opencode/ai/providers/openai/images", { providerID, canonical, modelID: "gpt-image-2", settings }),
        model("@opencode/ai/providers/xai/videos", {
          providerID,
          canonical,
          modelID: "grok-imagine-video-1.5",
          settings,
        }),
        model("@opencode/ai/providers/google/decisions", {
          providerID,
          canonical,
          modelID: "gemini-2.5-flash",
          settings,
        }),
      ].map((entry, index) =>
        Info.make({
          ...entry,
          id: ID.make(["img", "vid", "dec"][index]!),
          type: (["image", "video", "decision"] as const)[index],
        }),
      )
      const provider = Provider.Info.make({
        ...Provider.Info.empty(providerID),
        activation: "enabled",
        settings,
      })
      const resolverLayer = ModelResolver.layer.pipe(
        Layer.provide(noIdentities),
        Layer.provide(Layer.mock(Provider.Service, { get: () => Effect.succeed(provider) })),
        Layer.provide(
          Layer.mock(Model.Service, {
            available: (types) =>
              Effect.succeed(entries.filter((entry) => !types || types.includes(entry.type ?? "chat"))),
          }),
        ),
        Layer.provide(
          Layer.mock(Integration.Service, {
            revision: () => 0,
            connection: {
              active: () => Effect.undefined,
              resolve: () => Effect.die("unused"),
              key: () => Effect.die("unused"),
              external: () => Effect.die("unused"),
              activate: () => Effect.die("unused"),
              remove: () => Effect.die("unused"),
              status: () => Effect.die("unused"),
            },
            oauth: {
              connect: () => Effect.die("unused"),
              status: () => Effect.die("unused"),
              complete: () => Effect.die("unused"),
              cancel: () => Effect.die("unused"),
            },
            command: {
              connect: () => Effect.die("unused"),
              status: () => Effect.die("unused"),
              cancel: () => Effect.die("unused"),
            },
          }),
        ),
        Layer.provide(
          Layer.mock(AISDK.Service, {
            hook: {
              sdk: () => Effect.die("unused"),
              language: () => Effect.die("unused"),
            },
            model: () => Effect.die("unused"),
          }),
        ),
        Layer.provide(Layer.mock(Npm.Service, {})),
      )

      const resolver = yield* ModelResolver.Service.pipe(Effect.provide(resolverLayer))
      const [image, video, decision] = yield* Effect.all([
        resolver.resolveImage({ providerID, id: ID.make("img") }),
        resolver.resolveVideo({ providerID, id: ID.make("vid") }),
        resolver.resolveDecision({ providerID, id: ID.make("dec") }),
      ])

      const expected = { total: 12_000, headers: 3_000, chunk: 4_000 }
      expect(image?.options?.http?.timeout).toEqual(expected)
      expect(video?.options?.http?.timeout).toEqual(expected)
      expect(decision?.options?.http?.timeout).toEqual(expected)
      expect([image?.options?.native, video?.options?.native, decision?.options?.native]).toEqual([
        undefined,
        undefined,
        undefined,
      ])
    }),
  )

  it.effect("waits 10 minutes for headers from Gemini and DeepSeek models unless settings say otherwise", () =>
    Effect.gen(function* () {
      const timeout = (providerID: string, family: string | undefined, settings: Info["settings"] = {}) =>
        ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.make(providerID),
            family,
            settings: { baseURL: "https://compatible.example/v1", apiKey: "secret", ...settings },
          }),
        ).pipe(Effect.map((resolved) => resolved.options?.http?.timeout))

      expect(yield* timeout("google-vertex", "gemini")).toMatchObject({ headers: 600_000 })
      expect(yield* timeout("opencode", "gemini-pro")).toMatchObject({ headers: 600_000 })
      expect(yield* timeout("deepseek", "deepseek-flash")).toMatchObject({ headers: 600_000 })
      expect(yield* timeout("opencode-go", "deepseek-pro")).toMatchObject({ headers: 600_000 })
      expect(yield* timeout("opencode", "claude-sonnet")).toMatchObject({ headers: 300_000 })
      expect(yield* timeout("opencode", undefined)).toMatchObject({ headers: 300_000 })
      expect(yield* timeout("google-vertex", "gemini", { headerTimeout: 120_000 })).toMatchObject({ headers: 120_000 })
      expect(yield* timeout("deepseek", "deepseek-flash", { headerTimeout: false })).toMatchObject({ headers: false })
    }),
  )

  it.effect("defaults opencode and opencode-go models on https opencode.ai hosts to gzip", () =>
    withEnv({ OPENCODE_DISABLE_GZIP: undefined }, () =>
      Effect.gen(function* () {
        const go = Provider.ID.make("opencode-go")
        const hosted = yield* ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.opencode,
            modelID: "chat",
            settings: { baseURL: "https://opencode.ai/inference/openai/v1", apiKey: "secret" },
          }),
        )
        const goHosted = yield* ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: go,
            modelID: "go-chat",
            settings: { baseURL: "https://dev.opencode.ai/inference/go/openai/v1", apiKey: "secret" },
          }),
        )
        expect(hosted.options?.http?.encoding).toBe("gzip")
        expect(goHosted.options?.http?.encoding).toBe("gzip")
      }),
    ),
  )

  it.effect("skips default gzip for non-opencode hosts, variant proxies, and other providers", () =>
    withEnv({ OPENCODE_DISABLE_GZIP: undefined }, () =>
      Effect.gen(function* () {
        const localModel = yield* ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.opencode,
            settings: { baseURL: "http://127.0.0.1:8080/v1", apiKey: "secret" },
          }),
        )
        const insecureHost = yield* ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.opencode,
            settings: { baseURL: "http://opencode.ai/inference/openai/v1", apiKey: "secret" },
          }),
        )
        const variantProxy = yield* ModelResolver.resolveModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.opencode,
            settings: { baseURL: "https://opencode.ai/inference/openai/v1", apiKey: "secret" },
            variants: [
              {
                id: VariantID.make("local"),
                settings: { baseURL: "http://127.0.0.1:9090/v1" },
                headers: {},
                body: {},
              },
            ],
          }),
          VariantID.make("local"),
        )
        const canonicalHosted = yield* ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.make("my-zen"),
            canonical: Provider.ID.opencode,
            settings: { baseURL: "https://opencode.ai/inference/openai/v1", apiKey: "secret" },
          }),
        )
        const canonicalProxy = yield* ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.make("my-zen"),
            canonical: Provider.ID.opencode,
            settings: { baseURL: "https://proxy.internal/v1", apiKey: "secret" },
          }),
        )
        const otherProvider = yield* ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai", {
            providerID: Provider.ID.openai,
            settings: { baseURL: "https://api.openai.com/v1", apiKey: "secret" },
          }),
        )

        expect(localModel.options?.http?.encoding).toBeUndefined()
        expect(insecureHost.options?.http?.encoding).toBeUndefined()
        expect(variantProxy.options?.http?.encoding).toBeUndefined()
        expect(canonicalHosted.options?.http?.encoding).toBe("gzip")
        expect(canonicalProxy.options?.http?.encoding).toBeUndefined()
        expect(otherProvider.options?.http?.encoding).toBeUndefined()
      }),
    ),
  )

  it.effect("respects explicit encoding overrides and OPENCODE_DISABLE_GZIP", () =>
    withEnv({ OPENCODE_DISABLE_GZIP: undefined }, () =>
      Effect.gen(function* () {
        const disabled = yield* ModelResolver.fromCatalogModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.opencode,
            settings: { baseURL: "https://opencode.ai/inference/openai/v1", encoding: "none", apiKey: "secret" },
          }),
        )
        const variantDisabled = yield* ModelResolver.resolveModel(
          model("@opencode/ai/providers/openai-compatible", {
            providerID: Provider.ID.opencode,
            settings: { baseURL: "https://opencode.ai/inference/openai/v1", apiKey: "secret" },
            variants: [
              {
                id: VariantID.make("plain"),
                settings: { encoding: "none" },
                headers: {},
                body: {},
              },
            ],
          }),
          VariantID.make("plain"),
        )
        expect(disabled.options?.http?.encoding).toBe("none")
        expect(variantDisabled.options?.http?.encoding).toBe("none")
      }),
    ).pipe(
      Effect.andThen(
        withEnv({ OPENCODE_DISABLE_GZIP: "1" }, () =>
          Effect.gen(function* () {
            const envDisabled = yield* ModelResolver.fromCatalogModel(
              model("@opencode/ai/providers/openai-compatible", {
                providerID: Provider.ID.opencode,
                settings: { baseURL: "https://opencode.ai/inference/openai/v1", apiKey: "secret" },
              }),
            )
            const explicitGzip = yield* ModelResolver.fromCatalogModel(
              model("@opencode/ai/providers/openai-compatible", {
                providerID: Provider.ID.opencode,
                settings: { baseURL: "https://opencode.ai/inference/openai/v1", encoding: "gzip", apiKey: "secret" },
              }),
            )
            expect(envDisabled.options?.http?.encoding).toBeUndefined()
            expect(explicitGzip.options?.http?.encoding).toBe("gzip")
          }),
        ),
      ),
    ),
  )

  it.effect("resolves legacy openai-compatible-responses to the same Responses request as the nested path", () =>
    Effect.gen(function* () {
      const options = {
        providerID: Provider.ID.make("example"),
        settings: {
          apiKey: "secret",
          baseURL: "https://responses.example.test/v1",
          reasoningEffort: "low",
        },
        headers: { "x-application": "opencode" },
        body: { service_tier: "priority" },
      }
      const legacy = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/openai-compatible-responses", options),
      )
      const nested = yield* ModelResolver.fromCatalogModel(
        model("@opencode/ai/providers/openai-compatible/responses", options),
      )

      expect(legacy.api.name).toBe("responses")
      expect(legacy.api.baseURL).toBe("https://responses.example.test/v1")

      const [legacyRequest, nestedRequest] = yield* Effect.all([sent(legacy), sent(nested)])
      const [legacyWeb, nestedWeb] = yield* Effect.all([
        HttpClientRequest.toWeb(legacyRequest).pipe(Effect.orDie),
        HttpClientRequest.toWeb(nestedRequest).pipe(Effect.orDie),
      ])
      const [legacyBody, nestedBody] = yield* Effect.promise(() => Promise.all([legacyWeb.text(), nestedWeb.text()]))

      expect(legacyWeb.method).toBe("POST")
      expect(legacyWeb.url).toBe("https://responses.example.test/v1/responses")
      expect(legacyWeb.url).toBe(nestedWeb.url)
      expect(legacyWeb.method).toBe(nestedWeb.method)
      const headers = (request: Request) =>
        Object.fromEntries(
          [...request.headers.entries()].filter(
            ([key]) => key !== "b3" && key !== "traceparent" && key !== "tracestate",
          ),
        )
      expect(headers(legacyWeb)).toEqual(headers(nestedWeb))
      expect(legacyBody).toBe(nestedBody)
    }),
  )

  it.effect("reports whether a catalog model declares a provider package", () =>
    Effect.sync(() => {
      expect(ModelResolver.hasPackage(model(Provider.aisdk("@ai-sdk/openai")))).toBe(true)
      expect(ModelResolver.hasPackage(model("@opencode/ai/providers/custom"))).toBe(true)
      expect(ModelResolver.hasPackage(model(undefined))).toBe(false)
    }),
  )

  describe("orphaned OAuth credentials", () => {
    const unused = () => Effect.die("unused")
    const credentialID = Credential.ID.make("cred_legacy_google_oauth")
    const oauthConnection = {
      type: "credential" as const,
      id: credentialID,
      label: "OAuth",
      method: "oauth" as const,
    }
    const oauthValue = Credential.OAuth.make({
      type: "oauth",
      methodID: Integration.MethodID.make("oauth"),
      access: "ya29.legacy-oauth-token",
      refresh: "1//legacy-refresh",
      expires: Date.now() + 60_000,
    })

    const setup = (input: {
      readonly integration: Integration.Info
      readonly providerID?: Provider.ID
      readonly pkg?: string
      readonly hook?: (hooks: PluginHooks.Interface) => Effect.Effect<void, never, Scope.Scope>
    }) => {
      const providerID = input.providerID ?? Provider.ID.make(input.integration.id)
      const pkg = input.pkg ?? "@opencode/ai/providers/google"
      const chat = model(pkg, { providerID, modelID: "gemini-2.5-pro" })
      const image = Info.make({
        ...model("@opencode/ai/providers/google/images", { providerID, modelID: "imagen-4" }),
        id: ID.make("imagen"),
        type: "image",
      })
      const provider = Provider.Info.make({
        ...Provider.Info.empty(providerID),
        integrationID: input.integration.id,
        package: pkg,
      })
      const resolverLayer = ModelResolver.layer.pipe(
        Layer.provide(noIdentities),
        Layer.provide(Layer.mock(Provider.Service, { get: () => Effect.succeed(provider) })),
        Layer.provide(
          Layer.mock(Model.Service, {
            get: () => Effect.succeed(chat),
            available: (types) => Effect.succeed(types?.includes("image") ? [image] : [chat]),
          }),
        ),
        Layer.provide(
          Layer.mock(Integration.Service, {
            revision: () => 0,
            get: () => Effect.succeed(input.integration),
            connection: {
              active: () => Effect.succeed(oauthConnection),
              resolve: () => Effect.succeed(oauthValue),
              key: unused,
              external: unused,
              activate: unused,
              remove: unused,
              status: unused,
            },
            oauth: { connect: unused, status: unused, complete: unused, cancel: unused },
            command: { connect: unused, status: unused, cancel: unused },
          }),
        ),
        Layer.provide(Layer.mock(AISDK.Service, { hook: { sdk: unused, language: unused }, model: unused })),
        Layer.provide(Layer.mock(Npm.Service, { add: unused, which: unused })),
        Layer.provideMerge(LayerNode.compile(PluginHooks.node)),
      )
      return Effect.gen(function* () {
        if (input.hook) {
          const hooks = yield* PluginHooks.Service
          yield* input.hook(hooks)
        }
        const resolver = yield* ModelResolver.Service
        return { resolver, chat, image }
      }).pipe(Effect.provide(resolverLayer))
    }

    const googleKeyOnly = Integration.Info.make({
      id: Integration.ID.make("google"),
      name: "Gemini API key",
      methods: [
        { type: "key", label: "Gemini API key" },
        { type: "env", names: ["GEMINI_API_KEY"] },
      ],
      connections: [oauthConnection],
    })

    it.effect("rejects orphaned legacy OAuth credential under google with actionable removal guidance", () =>
      Effect.gen(function* () {
        const { resolver, chat, image } = yield* setup({ integration: googleKeyOnly })
        const chatFailure = yield* resolver.resolveModel(chat).pipe(Effect.flip)
        expect(chatFailure).toBeInstanceOf(Integration.AuthorizationError)
        expect(chatFailure.message).toContain("Gemini API key does not support OAuth credentials")
        expect(chatFailure.message).toContain(`opencode auth logout google ${credentialID}`)
        expect(chatFailure.message).toContain("google-ai-plan")

        const imageFailure = yield* resolver
          .resolveImage({ providerID: image.providerID, id: image.id })
          .pipe(Effect.flip)
        expect(imageFailure).toBeInstanceOf(Integration.AuthorizationError)
        expect(imageFailure.message).toContain(`opencode auth logout google ${credentialID}`)
      }),
    )

    it.effect("rejects orphaned OAuth credentials on other key-only integrations", () =>
      Effect.gen(function* () {
        const customKeyOnly = Integration.Info.make({
          id: Integration.ID.make("custom-api"),
          name: "Custom API",
          methods: [{ type: "key", label: "API key" }],
          connections: [oauthConnection],
        })
        const { resolver, chat } = yield* setup({
          integration: customKeyOnly,
          pkg: "@opencode/ai/providers/openai-compatible",
        })
        const failure = yield* resolver.resolveModel(chat).pipe(Effect.flip)
        expect(failure).toBeInstanceOf(Integration.AuthorizationError)
        expect(failure.message).toContain("Custom API does not support OAuth credentials")
        expect(failure.message).toContain(`opencode auth logout custom-api ${credentialID}`)
        expect(failure.message).not.toContain("google-ai-plan")
      }),
    )

    it.effect("allows OAuth credentials when a plugin registers an http.request hook for the provider", () =>
      Effect.gen(function* () {
        const { resolver, chat } = yield* setup({
          integration: googleKeyOnly,
          hook: (hooks) =>
            hooks.register("session", "http.request", () => Effect.void, {
              providerID: Provider.ID.make("google"),
            }),
        })
        const resolved = yield* resolver.resolveModel(chat)
        const headers = (yield* sent(resolved.model)).headers
        expect(headers["x-goog-api-key"]).toBe("ya29.legacy-oauth-token")
      }),
    )

    it.effect("allows OAuth credentials when a plugin registers an oauth method on the integration", () =>
      Effect.gen(function* () {
        const googleWithOAuth = Integration.Info.make({
          ...googleKeyOnly,
          methods: [
            ...googleKeyOnly.methods,
            { id: Integration.MethodID.make("oauth"), type: "oauth", label: "Third-party Google OAuth" },
          ],
        })
        const { resolver, chat } = yield* setup({ integration: googleWithOAuth })
        const resolved = yield* resolver.resolveModel(chat)
        const headers = (yield* sent(resolved.model)).headers
        expect(headers["x-goog-api-key"]).toBe("ya29.legacy-oauth-token")
      }),
    )
  })
})
