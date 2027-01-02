export * as ClaudeProvider from "./provider.js"

import type { AccountInfo } from "@anthropic-ai/claude-agent-sdk"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Schema, Stream } from "effect"
import { IntegrationConnection } from "../../../integration/connection.js"
import { Model } from "../../../model.js"
import { Provider } from "../../../provider.js"
import { storedCredential } from "../credential-settings.js"
import type { ClaudeIO } from "./claude/io.js"
import { ClaudeProbe } from "./claude/probe.js"
import { ClaudeQueryOptions } from "./claude/query-options.js"
import type { ClaudeStatus } from "./claude/status.js"

export const ID = Provider.ID.claudeAgent
export const PACKAGE = "@opencode/claude-agent"
// The login form's answer, kept as credential metadata
export const CONFIG_DIR_KEY = "configDir"

// The model list we keep between starts, so opencode can list models without running `claude`
const CatalogModel = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  efforts: Schema.Array(Schema.String),
  contextWindow: Schema.optionalKey(Schema.Number),
  resolvedModel: Schema.optionalKey(Schema.String),
  hidden: Schema.optionalKey(Schema.Boolean),
})
type CatalogModel = typeof CatalogModel.Type
const Catalog = Schema.Struct({
  stamp: Schema.optionalKey(Schema.String),
  priceSource: Schema.optionalKey(Provider.ID),
  models: Schema.Array(CatalogModel),
})
type Catalog = typeof Catalog.Type
const CATALOG_KEY = "models"
const UPGRADE_CHECK_INTERVAL = "30 seconds"

// Mantle is Bedrock serving Anthropic's API, and opencode drops most of its `anthropic.…` IDs from Bedrock's list,
// so it uses Anthropic's prices.
const PRICE_SOURCES: Partial<Record<NonNullable<AccountInfo["apiProvider"]>, Provider.ID>> = {
  firstParty: Provider.ID.anthropic,
  anthropicAws: Provider.ID.anthropic,
  anthropicGoogleCloud: Provider.ID.anthropic,
  mantle: Provider.ID.anthropic,
  bedrock: Provider.ID.amazonBedrock,
  vertex: Provider.ID.googleVertex,
  foundry: Provider.ID.azure,
}

export const register = Effect.fn("ClaudeProvider.register")(function* (
  ctx: Context,
  status: ClaudeStatus.Interface,
  io: ClaudeIO.Interface,
) {
  const saved = Schema.decodeUnknownOption(Catalog)(yield* ctx.storage.get(CATALOG_KEY))
  const current = {
    catalog: Option.getOrElse(saved, (): Catalog => ({ models: [] })),
    // Bind the catalog to the connection that was active at startup or last passed a check, so a
    // reconnect ("Check again") does not expose stale models before its own probe finishes.
    connection: yield* ctx.integration.connection.active(ID),
  }

  yield* ctx.provider.transform((editor) => {
    const source = current.catalog.priceSource
    // Subscriptions still use Anthropic’s family metadata, but never its API prices.
    const catalog = editor.get(source ?? Provider.ID.anthropic)?.models
    editor.add({
      info: {
        id: ID,
        name: "Claude Agent",
        activation: "auto",
        package: Provider.aisdk(PACKAGE),
      },
      models: current.connection ? current.catalog.models.map((model) => toModel(model, catalog, !!source)) : [],
      sourceConnection: current.connection,
    })
  })

  // The binary the upgrade check below last saw probed
  const probed = { stamp: current.catalog.stamp }
  const checked = new Set<string>()
  yield* status.updates.pipe(
    Stream.runForEach((state) =>
      Effect.gen(function* () {
        // A logged-out or too-old Claude Code still returns models on startup; skip them so they
        // neither race with `needs_auth` during connect nor suppress the re-check on next startup.
        if (
          state.type === "ready" &&
          (ClaudeProbe.versionError(state.probe.version) || !ClaudeProbe.isLoggedIn(state.probe.account))
        )
          return
        // Another project folder may have saved IDs since this one loaded
        const stored = Schema.decodeUnknownOption(Catalog)(yield* ctx.storage.get(CATALOG_KEY))
        const previous = Option.getOrElse(stored, () => current.catalog)
        // A live switch only measures one window. Its process's startup list may already be stale.
        const next = { stamp: previous.stamp, priceSource: previous.priceSource, models: previous.models }
        if (state.type === "ready") {
          const baseURL = (yield* connection(ctx)).ANTHROPIC_BASE_URL ?? io.env().ANTHROPIC_BASE_URL
          // Only a full probe measures every model's context window for the current binary.
          if (!state.fromChat) {
            next.stamp = state.stamp
            probed.stamp = state.stamp
          }
          next.priceSource = priceSource(state.probe.account, baseURL)
          next.models = fromClaude(state.probe.models, previous.models)
        }
        const context = state.context
        if (context) {
          // The chat and the picker can use different IDs for the same model.
          const resolved = next.models.find((model) => model.id === context.id)?.resolvedModel
          next.models = next.models.map((model) =>
            model.id === context.id || (resolved !== undefined && model.resolvedModel === resolved)
              ? { ...model, contextWindow: context.window }
              : model,
          )
        }
        const unknown = next.models.filter(
          (model) => !model.hidden && model.contextWindow === undefined && !checked.has(model.id),
        )
        if (state.type === "ready" && state.fromChat && unknown.length > 0) {
          for (const model of unknown) checked.add(model.id)
          yield* status.refresh().pipe(Effect.forkScoped)
        }
        const active = state.type === "ready" ? yield* ctx.integration.connection.active(ID) : current.connection
        const sameModels =
          next.priceSource === current.catalog.priceSource &&
          JSON.stringify(next.models) === JSON.stringify(current.catalog.models)
        const catalogChanged = !sameModels || next.stamp !== current.catalog.stamp
        const connectionChanged = IntegrationConnection.key(active) !== IntegrationConnection.key(current.connection)
        if (!catalogChanged && !connectionChanged) return
        current.catalog = next
        current.connection = active
        if (catalogChanged) yield* ctx.storage.set(CATALOG_KEY, current.catalog)
        if (!sameModels || connectionChanged) yield* ctx.provider.reload()
      }),
    ),
    Effect.forkScoped,
  )

  // Without a saved list there is no model to pick, and an upgraded binary can move aliases or add models.
  if (current.connection) {
    const executable = current.catalog.models.length > 0 ? io.which() : undefined
    const stamp = executable ? yield* Effect.promise(() => io.stamp(executable)) : undefined
    if (current.catalog.models.length === 0 || (stamp !== undefined && stamp !== current.catalog.stamp)) {
      yield* status.refresh().pipe(Effect.forkScoped)
    }
  }

  // Claude Code can also be upgraded while opencode runs. Probe each new binary once, so one that fails its check or is
  // logged out is not started again on every interval. Rolling back to the saved list's binary counts as a change too,
  // so its probe clears the problem the failed one left.
  yield* Effect.sleep(UPGRADE_CHECK_INTERVAL).pipe(
    Effect.andThen(
      Effect.gen(function* () {
        const executable = current.connection ? io.which() : undefined
        const stamp = executable ? yield* Effect.promise(() => io.stamp(executable)) : undefined
        if (stamp === undefined || stamp === probed.stamp) return
        probed.stamp = stamp
        yield* status.refresh()
      }),
    ),
    Effect.forever,
    Effect.forkScoped,
  )
})

export const connection = Effect.fn("ClaudeProvider.connection")(function* (ctx: Context) {
  const provider = yield* ctx.provider.get({ providerID: ID }).pipe(Effect.option)
  if (Option.isNone(provider)) return {}
  const info = provider.value.data
  const env = ClaudeQueryOptions.connectionEnv({ settings: info.settings, headers: info.headers, body: info.body })
  if (env.CLAUDE_CONFIG_DIR) return env
  const dir = yield* accountConfigDir(ctx)
  return dir ? { ...env, CLAUDE_CONFIG_DIR: dir } : env
})

// The folder the active account named when it was connected. opencode holds no token for Claude, so this folder is
// what makes switching accounts change the login. Read on every use, not cached, so a request that follows a switch
// already runs on the new account. A configured `settings.configDir` wins over it.
export const accountConfigDir = Effect.fn("ClaudeProvider.accountConfigDir")(function* (ctx: Context) {
  const { credential } = yield* storedCredential(ctx, ID)
  if (credential?.type !== "external") return
  const answer = credential.metadata?.[CONFIG_DIR_KEY]
  // The form field is optional, and an empty answer would resolve to the folder opencode runs in.
  if (typeof answer !== "string" || answer.trim() === "") return
  return ClaudeQueryOptions.configDirs(answer.trim())[0]
})

export const configDirs = Effect.fn("ClaudeProvider.configDirs")(function* (ctx: Context) {
  const provider = yield* ctx.provider.get({ providerID: ID }).pipe(Effect.option)
  if (Option.isNone(provider)) return []
  return ClaudeQueryOptions.configDirs(provider.value.data.settings?.configDir)
})

// Claude Code lists Fable under whatever name the chat was started with, and each account caches its own list, while a
// chat or the config may hold any ID that was ever listed. So no ID is dropped, and a model already offered under one
// ID keeps it when Claude Code lists it under another.
// Chat initialization lists models without windows, so keep the saved measurements.
function fromClaude(models: readonly ClaudeProbe.Model[], saved: readonly CatalogModel[]): CatalogModel[] {
  // "default" follows Claude Code's own default, which can change under a running opencode session
  const listed = models.filter((model) => model.value !== "default")
  const result = new Map<string, CatalogModel>()
  for (const model of listed) {
    const own = saved.find((item) => item.id === model.value)
    const offered =
      own && !own.hidden
        ? undefined
        : saved.find(
            (item) =>
              !item.hidden &&
              item.resolvedModel !== undefined &&
              item.resolvedModel === model.resolvedModel &&
              // An alias that is still listed has moved to another version, and this row is the old one
              !listed.some((other) => other.value === item.id),
          )
    const prior = offered ?? own
    const moved =
      prior?.resolvedModel !== undefined &&
      model.resolvedModel !== undefined &&
      prior.resolvedModel !== model.resolvedModel
    const entry = {
      id: model.value,
      name: model.displayName,
      efforts: model.supportedEffortLevels ?? [],
      contextWindow: model.contextWindow ?? (moved ? undefined : prior?.contextWindow),
      resolvedModel: model.resolvedModel,
    }
    if (offered) result.set(offered.id, { ...entry, id: offered.id })
    result.set(entry.id, offered ? { ...entry, hidden: true } : entry)
  }
  for (const model of saved) {
    if (!result.has(model.id)) result.set(model.id, { ...model, hidden: true })
  }
  return [...result.values()]
}

// A subscription covers usage, and a custom base URL or an enterprise gateway can bill anything, so they show no cost.
function priceSource(account: AccountInfo, baseURL: string | undefined) {
  if (baseURL) return
  if (account.apiProvider === undefined) return
  if (account.apiProvider === "firstParty" && account.apiKeySource === undefined) return
  return PRICE_SOURCES[account.apiProvider]
}

// Claude Code's model list names a model by its `/model` picker label: "Opus 5.5", "Fable", "Sonnet 4.6 (1M context)".
// Every other provider says "Claude Opus 5.5", so a label that starts with a family gets the brand. A label that
// doesn't is a raw ID (`us.anthropic.claude-opus-4-6-v1` on Bedrock, Vertex or Foundry), a name the user set in
// `ANTHROPIC_DEFAULT_*_MODEL_NAME`, or one Anthropic's server sent, and stays as Claude Code gave it.
const FAMILY_LABEL = /^(Opus|Sonnet|Haiku|Fable|Mythos)\b/
const FAMILY_ALIAS = new RegExp(FAMILY_LABEL.source, "i")

function modelName(label: string) {
  return FAMILY_LABEL.test(label) ? `Claude ${label}` : label
}

function toModel(
  model: CatalogModel,
  catalog: ReadonlyMap<string, Model.Info> | undefined,
  billable: boolean,
): Model.Info {
  const defaults = Model.Info.default(ID, Model.ID.make(model.id))
  // The 1M context version's price tiers are on the base model
  const id = (model.resolvedModel ?? model.id).replace(/\[1m\]$/, "")
  // Mantle names models `anthropic.claude-…`, and Vertex lists current models as `claude-…@default`
  const listed = catalog?.get(id) ?? catalog?.get(id.replace(/^anthropic\./, "")) ?? catalog?.get(`${id}@default`)
  const preferred = listed?.experimental?.defaultVariant
  // A saved alias or provider-qualified ID may not have an exact catalog entry.
  const family = FAMILY_ALIAS.exec(id.replace(/^.*\bclaude-(?:\d+-)*/, ""))?.[1] ?? FAMILY_ALIAS.exec(model.id)?.[1]
  return {
    ...defaults,
    name: modelName(model.name),
    // The SDK reports context windows before a prompt, but not output limits. 0 means unknown in OpenCode.
    limit: { context: model.contextWindow ?? 1_000_000, output: 0 },
    family: listed?.family ?? (family ? Model.Family.make(`claude-${family.toLowerCase()}`) : undefined),
    capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
    ...(preferred && model.efforts.includes(preferred) && { experimental: { defaultVariant: preferred } }),
    variants: model.efforts.map((effort) => ({ id: Model.VariantID.make(effort), settings: { effort } })),
    cost: billable ? (listed?.cost ?? []) : [],
    // opencode keeps a deprecated model out of its pickers and still runs chats on it
    status: model.hidden ? "deprecated" : defaults.status,
  }
}
