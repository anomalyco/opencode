export * as ConfigProviderPlugin from "./provider.js"

import type { ModelEditor } from "@opencode/plugin/effect/model"
import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { define } from "@opencode/plugin/effect/plugin"
import { Document, type Entry } from "@opencode/schema/config"
import { ConfigProvider } from "@opencode/schema/config/provider"
import { Money } from "@opencode/schema/money"
import { Effect } from "effect"
import { Config } from "../../config.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { Variant } from "../../variant.js"
import { ConfigIntegration } from "../integration.js"
import { ConfigEntryObserver } from "./entry-observer.js"

export const Plugin = define({
  id: "opencode.config.provider",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const loaded = yield* ConfigEntryObserver.observe(
      config,
      ctx.event,
      ctx.integration.reload().pipe(Effect.andThen(ctx.provider.reload())),
    )
    // A provider that names an identity sends that identity's token. Its sign-in is the identity's (see
    // ConfigIdentityPlugin), so it gets no key method of its own, and no entry when it has no integration of its own.
    yield* ctx.integration.transform((integrations) => {
      for (const [id, provider] of configuredProviders(loaded.entries)) {
        const integrationID = id
        if (provider.identity && !integrations.get(integrationID)) continue
        if (!integrations.get(integrationID)) {
          integrations.method.update({
            integrationID,
            method: { type: "key", label: "Manually enter API Key" },
          })
        }
        integrations.update(integrationID, (integration) => {
          integration.name = provider.name || integration.name
        })
        if (provider.env !== undefined) {
          integrations.method.update({
            integrationID,
            method: { type: "env", names: [...provider.env] },
          })
        }
      }
    })

    const sources = {
      defaultModel: undefined as Document["info"]["model"],
      models: new Map<
        ConfigProvider.Info,
        {
          readonly providerID: string
          readonly models: ReadonlyMap<string, { readonly inherit: boolean; readonly base?: Model.Info }>
        }
      >(),
    }
    yield* ctx.provider.transform((providers) => {
      const next: typeof sources.models = new Map()
      const canonicals = new Map<string, string>()
      for (const [id, item] of configuredProviders(loaded.entries)) {
        const providerID = id
        const { current, source, changed } = overlayProvider(providers, providerID, item, undefined, canonicals)
        const named = item.identity
        if (named)
          providers.update(providerID, (provider) => {
            provider.experimental = { ...provider.experimental, identity: named }
          })
        const definitions = new Map<string, { readonly inherit: boolean; readonly base?: Model.Info }>()
        for (const [id, config] of Object.entries(item.models ?? {})) {
          const base = source?.models.get(config.modelID ?? id) ?? source?.models.get(id)
          const inherit = changed || !current?.models.has(id)
          // Bind the source at this point in the provider fold. Later source edits/removal
          // and its credential availability must not change an already-defined alias.
          definitions.set(id, { inherit, base: base && structuredClone(base) })
          if (!inherit) continue
          providers.models.update(providerID, id, (model) => {
            if (base) Object.assign(model, structuredClone(base))
            if (item.package !== undefined) model.package = undefined
          })
        }
        // A configured provider baseURL replaces every catalog per-model endpoint, not only those of configured
        // models. Configured per-model settings are applied later and still win.
        if (item.settings?.baseURL !== undefined)
          for (const [id, model] of providers.get(providerID)?.models ?? [])
            if (model.settings?.baseURL !== undefined)
              providers.models.update(providerID, id, (model) => {
                delete model.settings?.baseURL
              })
        next.set(item, { providerID, models: definitions })
      }
      for (const [item, definition] of next) {
        for (const [id, config] of Object.entries(item.models ?? {})) {
          if (config.limit === undefined) continue
          providers.models.update(definition.providerID, id, (model) => {
            model.limit = { ...model.limit, ...config.limit }
          })
        }
      }
      sources.defaultModel = Config.latest(loaded.entries, "model")
      sources.models = next
    })

    // Keep explicit model overrides in their late registration position, after external
    // model transforms. They can recreate or re-enable a model within an available provider.
    yield* ctx.model.transform((models) => {
      const configuredDefault = sources.defaultModel
      if (configuredDefault !== undefined) models.default.set(configuredDefault.providerID, configuredDefault.model)
      // The provider transform already seeded each alias from its base, so only start again from the base when an
      // earlier transform removed the model, or when a later document resets a model an earlier one configured.
      // Otherwise edits from external model transforms would be lost.
      const configured = new Set<string>()
      const pending = new Map<
        string,
        {
          readonly providerID: string
          readonly id: string
          steps: Array<{
            readonly config: NonNullable<ConfigProvider.Info["models"]>[string]
            readonly base: Model.Info | undefined
            readonly repackaged: boolean
          }>
          hadVariants: boolean
        }
      >()
      for (const [item, definition] of sources.models) {
        const providerID = definition.providerID
        for (const [id, config] of Object.entries(item.models ?? {})) {
          const source = definition.models.get(id)
          const existing = models.get(providerID, id)
          const hadVariants = (existing?.variants.length ?? 0) > 0
          const key = JSON.stringify([providerID, id])
          const resetting = source?.inherit === true && configured.has(key)
          const inherit = !existing || resetting
          configured.add(key)
          overlayFields(
            models,
            item,
            providerID,
            id,
            config,
            inherit ? { base: source?.base, reset: resetting } : undefined,
          )
          const repackaged =
            source?.base !== undefined &&
            source.base.variants.length > 0 &&
            models.get(providerID, id)?.package !== source.base.package
          const step = { config, base: source?.base, repackaged }
          const prior = pending.get(key)
          if (!prior || resetting) {
            pending.set(key, {
              providerID,
              id,
              steps: [step],
              hadVariants: resetting ? false : hadVariants,
            })
          } else {
            prior.steps.push(step)
          }
        }
      }
      for (const entry of pending.values()) {
        const providerInfo = models.provider.get(entry.providerID)?.provider
        const resolvePackage = (model: Model.Info) => {
          const type = model.type ?? "chat"
          return (
            model.package ??
            Model.resolveTypeDefault(
              Provider.ID.make(entry.providerID),
              providerInfo,
              type === "chat" ? [] : models.list(entry.providerID),
              type,
            ).package
          )
        }
        let hasVariants = entry.hadVariants
        for (const step of entry.steps) {
          overlayVariants(models, resolvePackage, entry.providerID, entry.id, step.config)
          // Inherited variants are spelled for the base model's package, so a package override needs fresh ones.
          // A base without variants has no reasoning support to respell.
          if (
            step.config.variants === undefined &&
            step.config.capabilities?.reasoning === undefined &&
            // Custom models start without variants, so non-empty variants here came from an earlier transform.
            ((!step.base && !hasVariants) || step.repackaged)
          )
            models.update(entry.providerID, entry.id, (model) => {
              model.variants = [
                ...Variant.resolve({
                  ...model,
                  package: resolvePackage(model),
                }),
              ]
            })
          hasVariants = (models.get(entry.providerID, entry.id)?.variants.length ?? 0) > 0
        }
      }
    })
  }),
})

// Integration documents are left out: their providers authenticate with the integration's connection, so they add no
// integration or method, and the integration's own plugin applies them earlier in the provider chain (`integrate`).
function configuredProviders(entries: readonly Entry[]) {
  return entries
    .filter((entry): entry is Document => entry.type === "document" && !(entry instanceof ConfigIntegration.Document))
    .flatMap((file) => Object.entries(file.info.providers ?? {}))
}

/**
 * Applies an integration document's providers. The integration's plugin calls this at its own position in the
 * provider chain, so provider plugins registered after it treat these providers as configured ones rather than
 * as their canonical provider, while user and project config still overlay them in this plugin's late transform.
 */
export function integrate(providers: ProviderEditor, document: ConfigIntegration.Document) {
  for (const [providerID, item] of Object.entries(document.info.providers ?? {})) {
    const { source } = overlayProvider(providers, providerID, item, document.integrationID)
    // An integration lists the models it routes: each starts again from the catalog and takes the provider's
    // package and URL. Its models are complete here, so later model transforms and config apply on top.
    for (const [id, config] of Object.entries(item.models ?? {})) {
      overlayFields(providers.models, item, providerID, id, config, {
        base: source?.models.get(config.modelID ?? id) ?? source?.models.get(id),
      })
    }
    const resolvePackage = (model: Model.Info) => {
      const current = providers.get(providerID)
      return (
        model.package ??
        Model.resolveTypeDefault(
          Provider.ID.make(providerID),
          current?.provider,
          (model.type ?? "chat") === "chat" ? [] : (current?.models.values() ?? []),
          model.type ?? "chat",
        ).package
      )
    }
    for (const [id, config] of Object.entries(item.models ?? {})) {
      overlayVariants(providers.models, resolvePackage, providerID, id, config)
    }
    const configured = providers.get(providerID)
    // Bound to the connection so its providers disappear as soon as the account changes or signs out.
    if (configured)
      providers.add({
        info: configured.provider,
        models: Array.from(configured.models.values()),
        sourceConnection: document.connection,
      })
  }
}

/** Applies one configured provider, first copying its source when `canonical` points it at another provider. */
function overlayProvider(
  providers: ProviderEditor,
  providerID: string,
  item: ConfigProvider.Info,
  integrationID?: ConfigIntegration.Document["integrationID"],
  canonicals?: Map<string, string>,
) {
  const current = providers.get(providerID)
  const source = providers.get(item.canonical ?? current?.provider.canonical ?? providerID)
  const nextCanonical = item.canonical !== undefined ? (source?.provider.canonical ?? item.canonical) : undefined
  const previousCanonical = canonicals?.get(providerID)
  const changed =
    nextCanonical !== undefined &&
    (previousCanonical === undefined ? nextCanonical !== current?.provider.canonical : item.canonical !== previousCanonical)
  providers.update(providerID, (provider) => {
    if (changed && source && source.provider !== provider)
      Object.assign(provider, structuredClone(source.provider), {
        id: provider.id,
        integrationID: provider.integrationID,
      })
    if (integrationID) provider.integrationID = integrationID
    provider.activation = "enabled"
    if (nextCanonical !== undefined) provider.canonical = nextCanonical
    if (item.name) provider.name = item.name
    if (item.package !== undefined) provider.package = item.package
    if (item.compatibility !== undefined) provider.compatibility = { ...provider.compatibility, ...item.compatibility }
    if (item.settings !== undefined) provider.settings = Provider.mergeOverlay(provider.settings, item.settings)
    // An encoding inherited from the source targets the source's upstream; a connection that replaces the URL
    // only uses an encoding it asks for.
    if (integrationID !== undefined && item.settings?.baseURL !== undefined && item.settings.encoding === undefined)
      delete provider.settings?.encoding
    if (item.headers !== undefined) provider.headers = Provider.mergeHeaders(provider.headers, item.headers)
    if (item.body !== undefined) provider.body = Provider.mergeOverlay(provider.body, item.body)
  })
  if (item.canonical !== undefined) canonicals?.set(providerID, item.canonical)
  return { current, source, changed }
}

/** Applies one configured model's fields (before variant spelling, so sibling packages/enabled flags are settled). */
function overlayFields(
  models: Pick<ModelEditor, "update">,
  item: ConfigProvider.Info,
  providerID: string,
  id: string,
  config: NonNullable<ConfigProvider.Info["models"]>[string],
  inherit: { readonly base: Model.Info | undefined; readonly reset?: boolean } | undefined,
) {
  models.update(providerID, id, (model) => {
    if (inherit) {
      if (inherit.base) Object.assign(model, structuredClone(inherit.base))
      else if (inherit.reset) Object.assign(model, Model.Info.default(Provider.ID.make(providerID), Model.ID.make(id)))
      if (item.package !== undefined) model.package = undefined
      if (item.settings?.baseURL !== undefined && model.settings) delete model.settings.baseURL
    }
    if (config.type !== undefined) model.type = config.type
    if (config.family !== undefined) model.family = config.family
    if (config.name) model.name = config.name
    if (config.modelID !== undefined) model.modelID = config.modelID
    if (config.releaseDate !== undefined) model.time = { released: Date.parse(config.releaseDate) }
    if (config.compatibility !== undefined) model.compatibility = { ...model.compatibility, ...config.compatibility }
    if (config.package !== undefined) model.package = config.package
    if (config.realtime !== undefined)
      model.realtime = {
        protocol: config.realtime.protocol,
        ...(config.realtime.transports === undefined ? {} : { transports: [...config.realtime.transports] }),
        ...(config.realtime.auth === undefined ? {} : { auth: config.realtime.auth }),
      }
    if (config.settings !== undefined) model.settings = Provider.mergeOverlay(model.settings, config.settings)
    if (config.headers !== undefined) model.headers = Provider.mergeHeaders(model.headers, config.headers)
    if (config.body !== undefined) model.body = Provider.mergeOverlay(model.body, config.body)
    if (config.capabilities !== undefined)
      model.capabilities = Model.mergeCapabilities(config.capabilities, model.capabilities)
    if (config.limit !== undefined) model.limit = { ...model.limit, ...config.limit }
    if (config.cost !== undefined) {
      model.cost = (Array.isArray(config.cost) ? config.cost : [config.cost]).map((cost) => ({
        tier: cost.tier && { ...cost.tier },
        input: cost.input,
        output: cost.output,
        cache: {
          read: cost.cache?.read ?? Money.USDPerMillionTokens.zero,
          write: cost.cache?.write ?? Money.USDPerMillionTokens.zero,
        },
      }))
    }
    if (config.disabled !== undefined) model.enabled = !config.disabled
  })
}

/** Spells configured reasoning and variant overlays after every model's fields and normalized package are settled. */
function overlayVariants(
  models: Pick<ModelEditor, "update">,
  resolvePackage: (model: Model.Info) => string | undefined,
  providerID: string,
  id: string,
  config: NonNullable<ConfigProvider.Info["models"]>[string],
) {
  if (config.capabilities?.reasoning === undefined && config.variants === undefined) return
  models.update(providerID, id, (model) => {
    // Configured reasoning replaces the base variants; configured variants still overlay them below.
    if (config.capabilities?.reasoning !== undefined)
      model.variants = [
        ...Variant.resolve(
          { ...model, package: resolvePackage(model) },
          Variant.supports(config.capabilities.reasoning),
        ),
      ]
    if (config.variants !== undefined) {
      model.variants ??= []
      for (const variant of config.variants) {
        let existing = model.variants.find((item) => item.id === variant.id)
        if (!existing) {
          existing = { id: variant.id }
          model.variants.push(existing)
        }
        if (variant.settings !== undefined)
          existing.settings = Provider.mergeOverlay(existing.settings, variant.settings)
        if (variant.headers !== undefined) existing.headers = Provider.mergeHeaders(existing.headers, variant.headers)
        if (variant.body !== undefined) existing.body = Provider.mergeOverlay(existing.body, variant.body)
      }
    }
  })
}
