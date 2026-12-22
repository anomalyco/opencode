import { Clock, Effect, Equal, FiberHandle, Option, Schema, Semaphore, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { ChildProcess } from "effect/process"
import { define } from "@opencode/plugin/effect/plugin"
import { Form } from "@opencode/schema/form"
import { AppProcess } from "@opencode/util/process"
import { App } from "../../app.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { which } from "../../util/which.js"
import type { PluginInternal } from "../internal.js"
import { configuredSettings, foldProvider } from "./configured.js"
import { activeCredential } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

const cognitiveScope = "https://cognitiveservices.azure.com/.default"
const foundryScope = "https://ai.azure.com/.default"
const managementScope = "https://management.azure.com/.default"
const methodID = Integration.MethodID.make("azure-cli")
// A resource name becomes a hostname label and a query literal, so anything else never leaves the process. Azure
// allows only letters, digits, and hyphens in it.
// https://learn.microsoft.com/azure/ai-services/cognitive-services-custom-subdomains
const resourcePattern = /^[a-zA-Z0-9][a-zA-Z0-9-]*$/
const decodeJSON = Schema.decodeUnknownEffect(Schema.fromJsonString(Schema.Unknown))
const decodeToken = Schema.decodeUnknownEffect(
  Schema.Struct({
    accessToken: Schema.NonEmptyString,
    expires_on: Schema.optional(Schema.Number),
    expiresOn: Schema.optional(Schema.NonEmptyString),
  }),
)
const ResourceDeployments = Schema.Struct({ data: Schema.Array(Schema.Unknown) })
const decodeResourceDeployment = Schema.decodeUnknownOption(
  Schema.Struct({ id: Schema.NonEmptyString, model: Schema.NonEmptyString, status: Schema.String }),
)
const ManagementDeployments = Schema.Struct({
  value: Schema.Array(Schema.Unknown),
  nextLink: Schema.optional(Schema.NonEmptyString),
})
const decodeManagementDeployment = Schema.decodeUnknownOption(
  Schema.Struct({
    name: Schema.NonEmptyString,
    properties: Schema.Struct({
      model: Schema.Struct({ name: Schema.NonEmptyString }),
      provisioningState: Schema.String,
    }),
  }),
)
const ResourceQuery = Schema.Struct({ query: Schema.String })
const Resources = Schema.Struct({ data: Schema.Array(Schema.Struct({ id: Schema.NonEmptyString })) })

type Deployment = { readonly name: string; readonly model: string }

export function make(
  endpoints = {
    resource: (name: string) => `https://${name}.openai.azure.com/openai`,
    management: "https://management.azure.com",
  },
) {
  return define({
    id: "opencode.provider.azure",
    effect: Effect.fn(function* (ctx) {
      const configured = yield* configuredSettings(Provider.ID.azure)
      const config = yield* Effect.serviceOption(Config.Service)
      const processes = yield* AppProcess.Service
      const credentials = yield* Credential.Service
      const providers = yield* Provider.Service
      const cache = yield* SharedCache.Service
      const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
      const tokens = new Map<string, { access: string; expires: number }>()
      // A resource keeps its Azure Resource Manager ID until it is deleted, so discovery looks it up once.
      const resourceIDs = new Map<string, string>()
      const loading = Semaphore.makeUnsafe(1)
      const discovery = yield* FiberHandle.make<void, never>()
      const loaded: {
        resource?: string
        url?: string
        deployments?: readonly Deployment[]
        connection?: Effect.Success<ReturnType<typeof ctx.integration.connection.active>>
      } = {}

      const command = (args: string[]) =>
        processes
          .run(ChildProcess.make("az", args, { extendEnv: true, stdin: "ignore" }), { timeout: "10 seconds" })
          .pipe(
            Effect.flatMap(AppProcess.requireSuccess),
            Effect.flatMap((result) => decodeJSON(result.stdout.toString("utf8"))),
          )

      const token = Effect.fn("AzurePlugin.token")(function* (scope: string) {
        const now = yield* Clock.currentTimeMillis
        const cached = tokens.get(scope)
        if (cached && cached.expires - now > 5 * 60_000) return cached
        const result = yield* command(["account", "get-access-token", "--scope", scope, "--output", "json"]).pipe(
          Effect.flatMap(decodeToken),
        )
        const expires = result.expires_on !== undefined ? result.expires_on * 1000 : Date.parse(result.expiresOn ?? "")
        if (!Number.isFinite(expires))
          return yield* Effect.fail(new Error("Azure CLI returned an invalid token expiration"))
        const refreshed = { access: result.accessToken, expires }
        tokens.set(scope, refreshed)
        return refreshed
      })

      const management = (request: HttpClientRequest.HttpClientRequest) =>
        token(managementScope).pipe(
          Effect.flatMap((current) =>
            http.execute(
              request.pipe(
                HttpClientRequest.bearerToken(current.access),
                HttpClientRequest.acceptJson,
                HttpClientRequest.setHeader("User-Agent", App.useragent(ctx.app)),
              ),
            ),
          ),
        )

      const available = Boolean(which("az"))
      const configuredResource = Boolean(resolveResourceName(configured) || typeof configured?.baseURL === "string")

      yield* ctx.integration.transform((editor) => {
        // The retired azure-cognitive-services provider's env var still connects Azure.
        editor.method.update({
          integrationID: Provider.ID.azure,
          method: { type: "env", names: ["AZURE_API_KEY", "AZURE_COGNITIVE_SERVICES_API_KEY"] },
        })
        editor.method.update({
          integrationID: Provider.ID.azure,
          method: {
            type: "key",
            label: "API key",
            form: configuredResource
              ? undefined
              : Form.Fields.make([
                  {
                    type: "string",
                    key: "resourceName",
                    title: "Enter Azure Resource Name",
                    placeholder: "e.g. my-models",
                    required: true,
                  },
                ]),
          },
        })
        if (!available) return
        editor.method.update({
          integrationID: Provider.ID.azure,
          method: {
            id: methodID,
            type: "external",
            label: "Microsoft Entra ID (Azure CLI)",
            form: configuredResource
              ? undefined
              : Form.Fields.make([
                  {
                    type: "string",
                    key: "resourceName",
                    title: "Azure resource",
                    placeholder: "e.g. my-models",
                    required: true,
                    pattern: resourcePattern.source,
                    description: "Enter the name of your Azure OpenAI or AI Services resource.",
                  },
                ]),
          },
        })
      })

      // Config's own plugin names the identity on the provider only after this one starts, so until then it comes from
      // config directly.
      const identity = Effect.fn("AzurePlugin.identity")(function* () {
        const entries = Option.isSome(config) ? yield* config.value.entries() : []
        return (
          (yield* providers.get(Provider.ID.azure))?.experimental?.identity ??
          foldProvider(entries, Provider.ID.azure).identity
        )
      })

      const load = Effect.fn("AzurePlugin.load")(function* () {
        // An identity's token is what Azure sends, and its sign-in lives under the identity's integration, so a saved key
        // or Azure CLI connection binds neither the catalog, its resource, nor deployment discovery.
        if ((yield* identity()) !== undefined) return { connection: undefined, resource: undefined }
        const connection = yield* ctx.integration.connection.active(Provider.ID.azure)
        // Startup awaits this, so it reads the stored credential: resolving the connection would refresh an
        // expired token through the Azure CLI.
        const stored =
          connection?.type === "credential" ? yield* credentials.get(Credential.ID.make(connection.id)) : undefined
        return { connection, resource: credentialResource(stored?.value) }
      })

      // Resource Graph searches every subscription the Azure CLI account can read, not only the selected one.
      // https://learn.microsoft.com/rest/api/azureresourcegraph/resourcegraph/resources/resources
      const findResource = Effect.fn("AzurePlugin.findResource")(function* (resource: string) {
        const response = yield* HttpClientRequest.post(
          `${endpoints.management}/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01`,
        ).pipe(
          HttpClientRequest.schemaBodyJson(ResourceQuery)({ query: resourceQuery(resource) }),
          Effect.flatMap(management),
          Effect.flatMap(HttpClientResponse.schemaBodyJson(Resources)),
          Effect.timeout("10 seconds"),
        )
        const id = response.data[0]?.id
        if (!id) return yield* Effect.fail(new Error(`Azure resource "${resource}" was not found`))
        return id
      })

      const managementDeployments = Effect.fn("AzurePlugin.managementDeployments")(function* (resource: string) {
        const key = resource.toLowerCase()
        const id = resourceIDs.get(key) ?? (yield* findResource(resource))
        resourceIDs.set(key, id)
        const origin = new URL(endpoints.management).origin
        return yield* Stream.paginate(`${endpoints.management}${id}/deployments?api-version=2024-10-01`, (url) =>
          management(HttpClientRequest.get(url)).pipe(
            Effect.flatMap(HttpClientResponse.schemaBodyJson(ManagementDeployments)),
            Effect.timeout("10 seconds"),
            Effect.flatMap((response) =>
              // Every page carries the management token, so a page link must stay on the management endpoint.
              // https://learn.microsoft.com/rest/api/aiservices/accountmanagement/deployments/list
              response.nextLink !== undefined && URL.parse(response.nextLink)?.origin !== origin
                ? Effect.fail(new Error("Azure returned a deployment page outside the management endpoint"))
                : Effect.succeed([
                    response.value.flatMap((raw): Deployment[] => {
                      const item = Option.getOrUndefined(decodeManagementDeployment(raw))
                      return item?.properties.provisioningState === "Succeeded"
                        ? [{ name: item.name, model: item.properties.model.name }]
                        : []
                    }),
                    Option.fromNullishOr(response.nextLink),
                  ] as const),
            ),
          ),
        ).pipe(
          Stream.runCollect,
          // A moved or recreated resource has a new ID, so the next discovery looks it up again.
          Effect.tapError(() => Effect.sync(() => resourceIDs.delete(key))),
        )
      })

      const resourceDeployments = Effect.fn("AzurePlugin.resourceDeployments")(function* (
        url: string,
        credential: Credential.Key | Credential.External,
      ) {
        return yield* http
          .execute(
            HttpClientRequest.get(url).pipe(
              HttpClientRequest.acceptJson,
              HttpClientRequest.setHeader("User-Agent", App.useragent(ctx.app)),
              credential.type === "key"
                ? HttpClientRequest.setHeader("api-key", credential.key)
                : HttpClientRequest.bearerToken((yield* token(cognitiveScope)).access),
            ),
          )
          .pipe(
            Effect.flatMap(HttpClientResponse.schemaBodyJson(ResourceDeployments)),
            Effect.timeout("10 seconds"),
            Effect.map((response) =>
              response.data.flatMap((raw): Deployment[] => {
                const item = Option.getOrUndefined(decodeResourceDeployment(raw))
                return item?.status === "succeeded" ? [{ name: item.id, model: item.model }] : []
              }),
            ),
          )
      })

      // Azure documents the management API as the deployment inventory, but only an Azure CLI session can reach it:
      // Azure Resource Manager accepts Entra ID tokens, never resource keys.
      // https://learn.microsoft.com/rest/api/aiservices/accountmanagement/deployments/list
      // The resource's own inventory serves API keys and identities without Azure Resource Manager read access. Only
      // data-plane version 2022-12-01 has it; later versions dropped `/deployments` and keep `/models`, which lists
      // models the resource can deploy rather than its deployments.
      // https://github.com/Azure/azure-rest-api-specs/blob/main/specification/cognitiveservices/data-plane/OpenAIAuthoring/stable/2022-12-01/azureopenai.json
      const deployments = (url: string, resource: string, credential: Credential.Key | Credential.External) =>
        credential.type === "external"
          ? managementDeployments(resource).pipe(
              Effect.catch((error) => resourceDeployments(url, credential).pipe(Effect.mapError(() => error))),
            )
          : resourceDeployments(url, credential)

      const discover = Effect.fn("AzurePlugin.discover")(function* (options: ProviderRefresh.Options) {
        const connection = loaded.connection
        const settings = (yield* providers.get(Provider.ID.azure))?.settings
        const name = loaded.resource ?? resolveResourceName(settings)
        // A custom endpoint may expose other deployments than the resource does, so it keeps the catalog.
        const url =
          connection && name !== undefined && resourcePattern.test(name) && typeof settings?.baseURL !== "string"
            ? `${endpoints.resource(name)}/deployments?api-version=2022-12-01`
            : undefined
        if (loaded.connection !== connection) return
        // Keep the last inventory through transient failures only for the same connection and resource.
        if (loaded.url !== url) {
          loaded.url = url
          if (loaded.deployments) {
            loaded.deployments = undefined
            yield* ctx.model.reload()
          }
        }
        if (!connection || !name || !url) return
        const credential = yield* ctx.integration.connection
          .resolve(connection)
          .pipe(Effect.orElseSucceed(() => undefined))
        if (!usable(credential)) return
        const found = yield* cache
          .get({
            key: deploymentsKey(connection, credential, url),
            ...options,
            load: ctx.integration.connection.resolve(connection).pipe(
              Effect.flatMap((current) =>
                usable(current)
                  ? deployments(url, name, current)
                  : Effect.fail(new Error("Azure connection has no usable credential")),
              ),
              // Azure promises no order; normalize it so a reordered response does not rebuild the model list.
              Effect.map((list) => list.toSorted((a, b) => a.name.localeCompare(b.name))),
            ),
          })
          .pipe(Effect.orElseSucceed(() => undefined))
        return found && { connection, found }
      })

      const apply = (next: { connection: typeof loaded.connection; found: readonly Deployment[] } | undefined) =>
        next ? loading.withPermit(publish(next.connection, next.found)).pipe(Effect.uninterruptible) : Effect.void

      const publish = Effect.fn("AzurePlugin.publish")(function* (
        connection: typeof loaded.connection,
        found: readonly Deployment[],
      ) {
        if (
          loaded.connection !== connection ||
          IntegrationConnection.key(connection) !==
            IntegrationConnection.key(yield* ctx.integration.connection.active(Provider.ID.azure))
        )
          return
        if (Equal.equals(found, loaded.deployments)) return
        const catalog = new Map(
          Array.from((yield* providers.snapshot()).records.get(Provider.ID.azure)?.models.keys() ?? [], (id) => [
            id.toLowerCase(),
            id,
          ]),
        )
        const unmatched = found.filter((deployment) => !catalogModel(catalog, deployment))
        if (unmatched.length > 0)
          yield* Effect.logWarning("Azure deployments of models outside the catalog need explicit configuration", {
            deployments: unmatched.map((deployment) => deployment.name),
          })
        loaded.deployments = found
        yield* ctx.model.reload()
      })

      const refresh = discover({}).pipe(Effect.flatMap(apply))

      // The connection's resource wins over configured settings for Azure itself.
      const resourceFor = (provider: Provider.Info) =>
        provider.id === Provider.ID.azure
          ? (loaded.resource ?? resolveResourceName(provider.settings))
          : resolveResourceName(provider.settings, loaded.resource)

      Object.assign(loaded, yield* load())

      yield* ctx.provider.transform((evt) => {
        for (const item of evt.list()) {
          if (!azureProvider(item.provider)) continue
          const resourceName = resourceFor(item.provider)
          const websocket = responsesWebSocketCapable(item.provider)
          if (!resourceName && !websocket) continue
          evt.update(item.provider.id, (provider) => {
            provider.settings = {
              ...provider.settings,
              ...(resourceName === undefined ? {} : { resourceName }),
              ...(websocket ? { transport: provider.settings?.transport ?? "websocket" } : {}),
              ...(resourceName !== undefined && typeof provider.settings?.baseURL === "string"
                ? { baseURL: expandResourceName(provider.settings.baseURL, resourceName) }
                : {}),
            }
          })
        }
        const item = evt.get(Provider.ID.azure)
        if (!item) return
        // Bind resource settings and discovery to their account, so a switch hides them until the rebind.
        // Keep the full templates here for explicit configuration; the model transform narrows the visible list.
        evt.add({
          info: item.provider,
          models: Array.from(item.models.values()),
          sourceConnection: loaded.connection,
        })
      })
      yield* ctx.model.transform((models) => {
        for (const item of models.provider.list()) {
          if (!azureProvider(item.provider)) continue
          const resourceName = resourceFor(item.provider)
          if (!resourceName) continue
          for (const model of item.models.values()) {
            if (typeof model.settings?.baseURL !== "string") continue
            const baseURL = expandResourceName(
              model.settings.baseURL,
              resolveResourceName(model.settings, resourceName) ?? resourceName,
            )
            if (baseURL === model.settings.baseURL) continue
            if (!models.get(item.provider.id, model.id)) continue
            models.update(item.provider.id, model.id, (draft) => {
              if (typeof draft.settings?.baseURL === "string") draft.settings.baseURL = baseURL
            })
          }
        }
        if (!loaded.deployments) return
        // Narrowing here rather than in the provider catalog keeps every catalog model available as the base
        // of a model the user configures explicitly; those are applied after this transform.
        const catalog = models.list(Provider.ID.azure)
        const deployed = deployedModels(loaded.deployments, catalog)
        for (const model of catalog) {
          if (!deployed.has(model.id)) models.remove(Provider.ID.azure, model.id)
        }
        for (const [id, model] of deployed) {
          models.update(Provider.ID.azure, id, (draft) => Object.assign(draft, model))
        }
      })

      const polling = yield* FiberHandle.make<void, never>()
      const syncPolling = Effect.suspend(() =>
        loaded.connection
          ? FiberHandle.run(
              polling,
              Effect.sleep(SharedCache.interval).pipe(
                Effect.andThen(FiberHandle.run(discovery, refresh, { onlyIfMissing: true })),
                Effect.forever,
              ),
              { onlyIfMissing: true },
            )
          : FiberHandle.clear(polling),
      )

      // Local and quick, so a switch rebinds the provider and updates polling under the same lock before discovery runs.
      const rebind = () =>
        loading.withPermit(
          Effect.gen(function* () {
            const current = yield* load()
            const unchanged =
              IntegrationConnection.key(current.connection) === IntegrationConnection.key(loaded.connection) &&
              current.resource === loaded.resource
            if (!unchanged) {
              Object.assign(loaded, current, { url: undefined, deployments: undefined })
              yield* ctx.provider.reload()
            }
            yield* syncPolling
            return !unchanged
          }),
        )
      const rediscover = FiberHandle.run(discovery, ProviderRefresh.switched(discover, apply))

      // A switch interrupts discovery for the previous connection instead of waiting for its Azure calls.
      yield* ProviderRefresh.onSwitch("azure", rebind().pipe(Effect.andThen(rediscover)))
      // Naming an identity, or no longer naming one, rebinds without an Azure credential switch.
      yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated"] }).pipe(
        Stream.runForEach(() => rebind().pipe(Effect.flatMap((changed) => (changed ? rediscover : Effect.void)))),
        Effect.forkScoped({ startImmediately: true }),
      )
      // Deployments load in the background so startup never waits on Azure; the catalog serves until they arrive.
      yield* loading.withPermit(syncPolling)
      yield* rebind().pipe(Effect.andThen(FiberHandle.run(discovery, refresh)), Effect.forkScoped)

      // Entra bearer tokens are minted per request from the target URL's scope, so they are injected
      // at the transport hooks rather than stored as a credential.
      const bearer = Effect.fn("AzurePlugin.bearer")(function* (url: string) {
        // A provider that names an identity sends that identity's token instead, even with an Azure CLI connection.
        if ((yield* providers.get(Provider.ID.azure))?.experimental?.identity !== undefined) return
        const { credential } = yield* activeCredential(ctx, Provider.ID.azure)
        if (credential?.type !== "external" || credential.methodID !== methodID) return
        const target = new URL(url)
        const scope =
          target.hostname.endsWith(".services.ai.azure.com") && !target.pathname.startsWith("/models")
            ? foundryScope
            : cognitiveScope
        const current = yield* token(scope).pipe(Effect.orDie)
        return `Bearer ${current.access}`
      })
      yield* ctx.session.hook(
        "http.request",
        (evt) =>
          Effect.gen(function* () {
            const authorization = yield* bearer(evt.request.url)
            if (!authorization) return
            evt.request.headers.delete("api-key")
            evt.request.headers.delete("x-api-key")
            evt.request.headers.set("authorization", authorization)
            evt.request.headers.set("user-agent", App.useragent(ctx.app))
          }),
        { providerID: Provider.ID.azure },
      )
      yield* ctx.session.hook(
        "experimental.ws.handshake",
        (evt) =>
          Effect.gen(function* () {
            const authorization = yield* bearer(evt.url)
            if (!authorization) return
            delete evt.headers["api-key"]
            delete evt.headers["x-api-key"]
            evt.headers.authorization = authorization
            evt.headers["user-agent"] = App.useragent(ctx.app)
          }),
        { providerID: Provider.ID.azure },
      )
    }),
  } satisfies PluginInternal.InternalPlugin)
}

export const AzurePlugin = make()

function deploymentsKey(
  connection: Parameters<typeof IntegrationConnection.key>[0],
  credential: Credential.Key | Credential.External,
  url: string,
) {
  const access = credential.type === "key" ? `:${SharedCache.fingerprint(credential.key)}` : ""
  return `azure:${IntegrationConnection.key(connection)}${access}:${url}`
}

function resolveResourceName(settings: Readonly<Record<string, unknown>> | undefined, fallback?: string) {
  const configured = settings?.resourceName
  if (typeof configured === "string" && configured.trim() !== "") return configured
  return fallback ?? process.env.AZURE_RESOURCE_NAME ?? process.env.AZURE_COGNITIVE_SERVICES_RESOURCE_NAME
}

function expandResourceName(baseURL: string, resourceName: string) {
  return baseURL
    .replaceAll("${AZURE_RESOURCE_NAME}", resourceName)
    .replaceAll("${AZURE_COGNITIVE_SERVICES_RESOURCE_NAME}", resourceName)
}

function azureProvider(provider: { readonly id: string; readonly package: string }) {
  return provider.id === Provider.ID.azure || provider.package.startsWith("@opencode/ai/providers/azure/")
}

// API keys and Azure CLI sessions can list deployments; other sign-ins cannot.
function usable(credential: Credential.Value | undefined): credential is Credential.Key | Credential.External {
  return credential?.type === "key" || (credential?.type === "external" && credential.methodID === methodID)
}

// Both the API key and Azure CLI methods store their resource form answer as credential metadata.
function credentialResource(credential: Credential.Value | undefined) {
  const resource =
    credential?.type === "key" || (credential?.type === "external" && credential.methodID === methodID)
      ? credential.metadata?.resourceName
      : undefined
  return typeof resource === "string" && resource.trim() !== "" ? resource : undefined
}

function resourceQuery(resource: string) {
  return [
    "resources",
    "| where type =~ 'microsoft.cognitiveservices/accounts' and kind in~ ('AIServices', 'OpenAI')",
    // The custom subdomain is the resource name of every endpoint, and Entra ID authentication requires one.
    // Subdomains are globally unique, so a name matches at most one resource.
    // https://learn.microsoft.com/azure/ai-services/cognitive-services-custom-subdomains
    "| extend resourceName = tostring(properties.customSubDomainName)",
    `| where resourceName =~ '${resource}'`,
    "| project id",
    "| take 1",
  ].join(" ")
}

// A deployment's ID is its name, while limits, costs, and routes come from the catalog model it deploys. Azure compares
// names without case and may return another case, so IDs are lowercase like the catalog's.
// https://learn.microsoft.com/azure/azure-resource-manager/management/resource-name-rules
function deployedModels(deployments: readonly Deployment[], catalog: readonly Model.MutableInfo[]) {
  const models = new Map(catalog.map((model) => [model.id.toLowerCase(), model]))
  return new Map(
    deployments.flatMap((deployment) => {
      const model = catalogModel(models, deployment)
      if (!model) return []
      const id = Model.ID.make(deployment.name.toLowerCase())
      const info: Model.MutableInfo = {
        ...structuredClone(model),
        id,
        modelID: Model.ID.make(deployment.name),
        name: id === model.id.toLowerCase() ? model.name : `${model.name} (${deployment.name})`,
      }
      return [[id, info] as const]
    }),
  )
}

// Azure spells some models unlike the catalog: a model name plus a separate version, such as `gpt-4` for GPT-4 Turbo,
// `gpt-35-turbo`, or mixed case such as `DeepSeek-V4-Flash`. A deployment named after a catalog model then stands for
// that model, as it did before discovery; any other is left to explicit configuration.
// https://learn.microsoft.com/azure/foundry/openai/concepts/retired-models
function catalogModel<T>(models: ReadonlyMap<string, T>, deployment: Deployment) {
  return models.get(deployment.model.toLowerCase()) ?? models.get(deployment.name.toLowerCase())
}

function responsesWebSocketCapable(provider: Provider.Info) {
  if (provider.package !== "@opencode/ai/providers/azure/responses") return false
  const settings = provider.settings
  if (settings?.useDeploymentBasedUrls === true) return false
  if (settings?.apiVersion !== undefined && settings.apiVersion !== "v1") return false
  if (typeof settings?.baseURL !== "string") return true
  return /^https:\/\/[^/]+\.openai\.azure\.com(?:\/|$)/i.test(settings.baseURL)
}
