export * as ConfigProviderPlugin from "./provider.js"

import type { ModelEditor } from "@opencode/plugin/effect/model"
import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { define } from "@opencode/plugin/effect/plugin"
import { Document, type Entry } from "@opencode/schema/config"
import { ConfigProvider } from "@opencode/schema/config/provider"
import { Money } from "@opencode/schema/money"
import { isRecord } from "@opencode/util/record"
import { Effect, type Types } from "effect"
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

    type SourceModel = {
      readonly inherit: boolean
      readonly base?: Model.Info
      readonly preExisting?: boolean
      readonly sourcePackage?: string
    }
    const sources = {
      defaultModel: undefined as Document["info"]["model"],
      models: new Map<
        ConfigProvider.Info,
        {
          readonly providerID: string
          readonly models: ReadonlyMap<string, SourceModel>
        }
      >(),
    }
    yield* ctx.provider.transform((providers) => {
      const next: typeof sources.models = new Map()
      // Capture each existing provider's pre-config package so later canonical lookups and unlisted-model
      // respelling see the package the untouched catalog variants were actually spelled for.
      const initialPackage = new Map<string, string | undefined>()
      const copiedPackage = new Map<string, string | undefined>()
      const configuredModels = new Set<string>()
      for (const [id, item] of configuredProviders(loaded.entries)) {
        const providerID = id
        const existingProvider = providers.get(providerID)
        if (existingProvider && !initialPackage.has(providerID))
          initialPackage.set(providerID, existingProvider.provider.package)
        const sourceID = item.canonical ?? existingProvider?.provider.canonical ?? providerID
        const { current, source, changed } = overlayProvider(providers, providerID, item)
        const named = item.identity
        if (named)
          providers.update(providerID, (provider) => {
            provider.experimental = { ...provider.experimental, identity: named }
          })
        const definitions = new Map<string, SourceModel>()
        const sourceProviderPackage = initialPackage.has(sourceID)
          ? initialPackage.get(sourceID)
          : source?.provider.package
        for (const [id, config] of Object.entries(item.models ?? {})) {
          const baseID = config.modelID !== undefined && source?.models.has(config.modelID) ? config.modelID : id
          const base = source?.models.get(baseID)
          const inherit = changed || !current?.models.has(id)
          const key = modelKey(providerID, id)
          // A pre-existing model kept on the destination provider (not replaced from `source`, or absent from it)
          // still carries variants spelled for the destination provider's pre-config package.
          const preExisting = (!inherit || !base) && !configuredModels.has(key) ? current?.models.get(id) : undefined
          const baseKey = modelKey(sourceID, baseID)
          const sourcePackage = preExisting
            ? (preExisting.package ?? initialPackage.get(providerID))
            : base
              ? copiedPackage.has(baseKey)
                ? copiedPackage.get(baseKey)
                : (base.package ?? sourceProviderPackage)
              : undefined
          // Bind the source at this point in the provider fold. Later source edits/removal
          // and its credential availability must not change an already-defined alias.
          definitions.set(id, {
            inherit,
            base: base && structuredClone(base),
            ...(preExisting ? { preExisting: true } : {}),
            sourcePackage,
          })
          configuredModels.add(key)
          if (!inherit) continue
          if (base) copiedPackage.set(key, sourcePackage)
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
      // Catalog models without their own package follow the provider's, so respell unlisted ones once after all
      // config entries have been overlaid and `aisdk:*` packages normalized. Configured models are handled below.
      for (const [providerID, previousPackage] of initialPackage) {
        const provider = providers.get(providerID)
        const nextPackage = provider?.provider.package
        if (!provider || nextPackage === previousPackage) continue
        for (const [id, model] of provider.models) {
          if (configuredModels.has(modelKey(providerID, id))) continue
          if (model.package !== undefined || model.variants.length === 0) continue
          const respelled = respell(model, model.variants, nextPackage)
          if (respelled === undefined) continue
          providers.models.update(providerID, id, (draft) => {
            draft.variants = respelled
          })
        }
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
      const origins = new Map<string, VariantOrigin>()
      for (const [item, definition] of sources.models) {
        const providerID = definition.providerID
        const providerPackage = models.provider.get(providerID)?.provider.package
        for (const [id, config] of Object.entries(item.models ?? {})) {
          const source = definition.models.get(id)
          const existing = models.get(providerID, id)
          const hadVariants = (existing?.variants.length ?? 0) > 0
          const key = modelKey(providerID, id)
          const inherit = !existing || (source?.inherit === true && configured.has(key))
          const reset = !existing || (inherit && source?.base !== undefined)
          configured.add(key)
          let origin = origins.get(key)
          if (!origin || reset) {
            const hasCatalog = source?.base !== undefined || (existing !== undefined && source?.preExisting === true)
            origin = {
              package: hasCatalog ? source?.sourcePackage : (existing?.package ?? providerPackage),
              hasBase: hasCatalog,
              variants: structuredClone(inherit && source?.base ? source.base.variants : (existing?.variants ?? [])),
              overlays: [],
            }
            origins.set(key, origin)
          }
          overlay(
            models,
            providerPackage,
            item,
            providerID,
            id,
            config,
            inherit && source?.base ? { base: source.base } : undefined,
            { origin, hadVariants },
          )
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
      overlay(providers.models, providers.get(providerID)?.provider.package, item, providerID, id, config, {
        base: source?.models.get(config.modelID ?? id) ?? source?.models.get(id),
      })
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
) {
  const current = providers.get(providerID)
  const source = providers.get(item.canonical ?? current?.provider.canonical ?? providerID)
  const changed = item.canonical !== undefined && item.canonical !== current?.provider.canonical
  providers.update(providerID, (provider) => {
    if (changed && source && source.provider !== provider)
      Object.assign(provider, structuredClone(source.provider), {
        id: provider.id,
        integrationID: provider.integrationID,
      })
    if (integrationID) provider.integrationID = integrationID
    provider.activation = "enabled"
    if (item.canonical !== undefined) provider.canonical = item.canonical
    if (item.name) provider.name = item.name
    if (item.package !== undefined) provider.package = item.package
    if (item.compatibility !== undefined) provider.compatibility = { ...provider.compatibility, ...item.compatibility }
    if (item.settings !== undefined) provider.settings = Provider.mergeOverlay(provider.settings, item.settings)
    if (item.headers !== undefined) provider.headers = Provider.mergeHeaders(provider.headers, item.headers)
    if (item.body !== undefined) provider.body = Provider.mergeOverlay(provider.body, item.body)
  })
  return { current, source, changed }
}

type MutableModel = Types.DeepMutable<Model.Info>
type ConfigVariants = NonNullable<NonNullable<ConfigProvider.Info["models"]>[string]["variants"]>
type VariantOrigin = {
  package: string | undefined
  /** Whether variants came from a catalog/pre-existing model or were generated by an earlier config layer. */
  hasBase: boolean
  variants: Model.Info["variants"]
  overlays: ConfigVariants[]
}

type RecordPatch = {
  readonly keys?: readonly string[]
  readonly nested?: Readonly<Record<string, RecordPatch>>
  readonly includeEncryptedReasoning?: boolean
}

const THINKING_CONFIG_REASONING: RecordPatch = {
  keys: ["includeThoughts", "thinkingLevel", "thinkingBudget"],
}

const THINKING_REASONING: RecordPatch = {
  keys: ["type", "display", "budgetTokens", "budget_tokens", "tokenBudget", "token_budget", "clear_thinking", "effort"],
}

const REASONING_OBJECT: RecordPatch = {
  keys: ["enabled", "effort", "max_tokens"],
}

const REASONING_CONFIG_REASONING: RecordPatch = {
  keys: ["type", "maxReasoningEffort", "budgetTokens"],
}

const BEDROCK_REASONING: RecordPatch = {
  keys: ["reasoning_effort"],
  nested: {
    thinking: THINKING_REASONING,
    reasoning: REASONING_OBJECT,
    reasoningConfig: REASONING_CONFIG_REASONING,
    output_config: { keys: ["effort"] },
  },
}

const SETTINGS_REASONING: RecordPatch = {
  keys: [
    "effort",
    "reasoningEffort",
    "reasoningSummary",
    "enableThinking",
    "thinkingBudget",
    "thinkingLevel",
    "thinkingSummaries",
  ],
  nested: {
    thinking: THINKING_REASONING,
    reasoning: REASONING_OBJECT,
    thinkingConfig: THINKING_CONFIG_REASONING,
    generation_config: { keys: ["thinking_level"] },
    modelParams: {
      keys: ["reasoning_effort"],
      nested: {
        thinking: THINKING_REASONING,
        thinkingConfig: THINKING_CONFIG_REASONING,
        additionalModelRequestFields: BEDROCK_REASONING,
      },
    },
  },
  includeEncryptedReasoning: true,
}

const BODY_REASONING: RecordPatch = {
  keys: ["reasoning_budget"],
  nested: {
    thinking: THINKING_REASONING,
    reasoning: REASONING_OBJECT,
    chat_template_kwargs: {
      keys: ["thinking", "enable_thinking", "clear_thinking", "thinking_mode", "reasoning_effort"],
    },
    chat_template_args: { keys: ["enable_thinking"] },
    additionalModelRequestFields: BEDROCK_REASONING,
  },
}

function stripReasoning(value: unknown, patch: RecordPatch): Record<string, unknown> | undefined {
  const input = rec(value)
  if (!input) return undefined
  const drop = new Set(patch.keys)
  const result: Record<string, unknown> = {}
  for (const [key, entry] of Object.entries(input)) {
    if (drop.has(key)) continue
    if (patch.includeEncryptedReasoning && key === "include" && Array.isArray(entry)) {
      const kept = entry.filter((item) => item !== "reasoning.encrypted_content")
      if (kept.length > 0) result[key] = structuredClone(kept)
      continue
    }
    const child = patch.nested && Object.hasOwn(patch.nested, key) ? patch.nested[key] : undefined
    if (child && isRecord(entry)) {
      const kept = stripReasoning(entry, child)
      if (kept !== undefined) result[key] = kept
      continue
    }
    result[key] = structuredClone(entry)
  }
  return Object.keys(result).length === 0 ? undefined : result
}

const modelKey = (providerID: string, id: string) => JSON.stringify([providerID, id])
const rec = (value: unknown) => (isRecord(value) ? value : undefined)
const str = (value: unknown) => (typeof value === "string" ? value : undefined)

function reasoningRoots(variant: Model.Info["variants"][number]) {
  const settings = rec(variant.settings)
  const body = rec(variant.body)
  const sap = rec(settings?.modelParams)
  const bedrock = rec(body?.additionalModelRequestFields) ?? rec(sap?.additionalModelRequestFields)
  return { settings, body, sap, bedrock }
}

function effortValue(variant: Model.Info["variants"][number]): string | undefined {
  const { settings, body, sap, bedrock } = reasoningRoots(variant)
  return (
    str(settings?.thinkingLevel) ??
    str(rec(settings?.generation_config)?.thinking_level) ??
    str(rec(settings?.thinkingConfig)?.thinkingLevel) ??
    str(settings?.reasoningEffort) ??
    str(settings?.effort) ??
    str(rec(settings?.reasoning)?.effort) ??
    str(rec(settings?.thinking)?.effort) ??
    str(rec(sap?.thinkingConfig)?.thinkingLevel) ??
    str(sap?.reasoning_effort) ??
    str(rec(body?.chat_template_kwargs)?.reasoning_effort) ??
    str(rec(bedrock?.output_config)?.effort) ??
    str(bedrock?.reasoning_effort) ??
    str(rec(bedrock?.reasoning)?.effort) ??
    str(rec(bedrock?.reasoningConfig)?.maxReasoningEffort)
  )
}

function isToggleOff(variant: Model.Info["variants"][number]): boolean {
  const { settings, body, sap, bedrock } = reasoningRoots(variant)
  const kwargs = rec(body?.chat_template_kwargs)
  const args = rec(body?.chat_template_args)
  return (
    settings?.thinkingLevel === "minimal" ||
    rec(settings?.generation_config)?.thinking_level === "minimal" ||
    rec(settings?.thinkingConfig)?.thinkingBudget === 0 ||
    rec(settings?.thinking)?.type === "disabled" ||
    rec(body?.thinking)?.type === "disabled" ||
    rec(settings?.reasoning)?.enabled === false ||
    rec(body?.reasoning)?.enabled === false ||
    settings?.enableThinking === false ||
    kwargs?.thinking === false ||
    kwargs?.enable_thinking === false ||
    kwargs?.thinking_mode === "disabled" ||
    args?.enable_thinking === false ||
    rec(sap?.thinkingConfig)?.thinkingBudget === 0 ||
    rec(sap?.thinking)?.type === "disabled" ||
    rec(bedrock?.thinking)?.type === "disabled" ||
    rec(bedrock?.reasoningConfig)?.type === "disabled"
  )
}

function isToggleOn(variant: Model.Info["variants"][number]): boolean {
  const { settings, body, sap, bedrock } = reasoningRoots(variant)
  const kwargs = rec(body?.chat_template_kwargs)
  const args = rec(body?.chat_template_args)
  const enabled = (value: unknown) => value === "enabled" || value === "adaptive"
  return (
    settings?.thinkingLevel === "high" ||
    rec(settings?.generation_config)?.thinking_level === "high" ||
    rec(settings?.thinkingConfig)?.thinkingBudget === -1 ||
    enabled(rec(settings?.thinking)?.type) ||
    rec(body?.thinking)?.type === "enabled" ||
    rec(settings?.reasoning)?.enabled === true ||
    rec(body?.reasoning)?.enabled === true ||
    settings?.enableThinking === true ||
    kwargs?.thinking === true ||
    kwargs?.enable_thinking === true ||
    kwargs?.thinking_mode === "enabled" ||
    args?.enable_thinking === true ||
    rec(sap?.thinkingConfig)?.thinkingBudget === -1 ||
    rec(sap?.thinking)?.type === "enabled" ||
    enabled(rec(bedrock?.thinking)?.type) ||
    rec(bedrock?.reasoningConfig)?.type === "enabled"
  )
}

/**
 * Respells variants whose payload matches effort or toggle reasoning semantics for `targetPackage`, leaving
 * budget-based and custom variants untouched. Returns `undefined` when no variant needs respelling.
 */
function respell(
  model: Model.Info,
  variants: Model.Info["variants"],
  targetPackage: string | undefined,
): MutableModel["variants"] | undefined {
  const efforts: string[] = []
  const convertible = new Set<Model.Info["variants"][number]>()
  let toggleOff: Model.Info["variants"][number] | undefined
  let toggleOn: Model.Info["variants"][number] | undefined
  for (const variant of variants) {
    if (effortValue(variant) === variant.id) {
      efforts.push(variant.id)
      convertible.add(variant)
    } else if (variant.id === "none" && isToggleOff(variant)) {
      toggleOff = variant
    } else if (variant.id === "thinking" && isToggleOn(variant)) {
      toggleOn = variant
    }
  }
  // Only convert `none` when paired with `thinking` or effort variants; toggle+budget models keep their budget-off
  // variant intact instead of coercing it to an unrelated effort level.
  const hasToggle = toggleOff !== undefined && (toggleOn !== undefined || efforts.length > 0)
  if (hasToggle && toggleOff !== undefined) {
    convertible.add(toggleOff)
    if (toggleOn !== undefined && efforts.length === 0) convertible.add(toggleOn)
  }
  if (convertible.size === 0) return undefined
  const supports: Variant.Support[] = [
    ...(hasToggle ? [{ type: "toggle" as const }] : []),
    ...(efforts.length > 0 ? [{ type: "effort" as const, values: efforts }] : []),
  ]
  const byID = new Map(Variant.resolve({ ...model, package: targetPackage }, supports).map((item) => [item.id, item]))
  const output: MutableModel["variants"] = []
  for (const variant of variants) {
    if (!convertible.has(variant)) {
      output.push(structuredClone(variant) as MutableModel["variants"][number])
      continue
    }
    const replacement = byID.get(variant.id)
    if (!replacement) continue
    byID.delete(variant.id)
    const cloned = structuredClone(replacement) as MutableModel["variants"][number]
    const strippedSettings = stripReasoning(variant.settings, SETTINGS_REASONING)
    const mergedSettings = Provider.mergeOverlay(strippedSettings, cloned.settings)
    const settings =
      mergedSettings && Array.isArray(strippedSettings?.include) && Array.isArray(cloned.settings?.include)
        ? Provider.mergeOverlay(mergedSettings, {
            include: Array.from(new Set([...strippedSettings.include, ...cloned.settings.include])),
          })
        : mergedSettings
    const headers = Provider.mergeHeaders(variant.headers, cloned.headers)
    const body = Provider.mergeOverlay(stripReasoning(variant.body, BODY_REASONING), cloned.body)
    output.push({
      id: cloned.id,
      ...(settings === undefined ? {} : { settings }),
      ...(headers === undefined ? {} : { headers }),
      ...(body === undefined ? {} : { body }),
    })
  }
  for (const remaining of byID.values()) {
    if (!output.some((variant) => variant.id === remaining.id))
      output.push(structuredClone(remaining) as MutableModel["variants"][number])
  }
  return output
}

function applyVariants(model: MutableModel, variants: ConfigVariants) {
  model.variants ??= []
  for (const variant of variants) {
    let existing = model.variants.find((item) => item.id === variant.id)
    if (!existing) {
      existing = { id: variant.id }
      model.variants.push(existing)
    }
    if (variant.settings !== undefined) existing.settings = Provider.mergeOverlay(existing.settings, variant.settings)
    if (variant.headers !== undefined) existing.headers = Provider.mergeHeaders(existing.headers, variant.headers)
    if (variant.body !== undefined) existing.body = Provider.mergeOverlay(existing.body, variant.body)
  }
}

/** Applies one configured model, first resetting it to `inherit.base` when it starts again from the catalog. */
function overlay(
  models: Pick<ModelEditor, "update">,
  providerPackage: string | undefined,
  item: ConfigProvider.Info,
  providerID: string,
  id: string,
  config: NonNullable<ConfigProvider.Info["models"]>[string],
  inherit: { readonly base: Model.Info | undefined } | undefined,
  tracking?: { readonly origin: VariantOrigin; readonly hadVariants: boolean },
) {
  models.update(providerID, id, (model) => {
    if (inherit) {
      if (inherit.base) Object.assign(model, structuredClone(inherit.base))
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
  })
  // Variants are spelled for the final package, which the update above normalizes from `aisdk:*`.
  models.update(providerID, id, (model) => {
    const effective = model.package ?? providerPackage
    // Configured reasoning replaces the base variants; configured variants still overlay them below.
    if (config.capabilities?.reasoning !== undefined) {
      model.variants = [
        ...Variant.resolve({ ...model, package: effective }, Variant.supports(config.capabilities.reasoning)),
      ]
      if (tracking) {
        tracking.origin.package = effective
        tracking.origin.hasBase = model.variants.length > 0 || !config.capabilities.reasoning.supported
        tracking.origin.variants = structuredClone(model.variants)
        tracking.origin.overlays = []
      }
    } else if (tracking && tracking.origin.hasBase && effective !== tracking.origin.package) {
      // Inherited or previously generated variants are spelled for the prior effective package, so respell them
      // before overlaying user edits. Models without variants have no reasoning support to respell.
      if (tracking.origin.variants.length > 0) {
        const respelled = respell(model, tracking.origin.variants, effective)
        if (respelled !== undefined) {
          model.variants = respelled
          for (const previous of tracking.origin.overlays) applyVariants(model, previous)
        }
      }
      tracking.origin.package = effective
    }
    if (config.variants !== undefined) {
      applyVariants(model, config.variants)
      tracking?.origin.overlays.push(config.variants)
    } else if (
      tracking &&
      config.capabilities?.reasoning === undefined &&
      // Custom models start without variants, so non-empty variants here came from an earlier transform.
      !tracking.origin.hasBase &&
      !tracking.hadVariants
    ) {
      model.variants = [...Variant.resolve({ ...model, package: effective })]
      if (model.variants.length > 0) {
        tracking.origin.package = effective
        tracking.origin.hasBase = true
        tracking.origin.variants = structuredClone(model.variants)
        tracking.origin.overlays = []
      }
    }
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
