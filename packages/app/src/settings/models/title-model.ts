import type { ConfigEntry } from "@opencode/client/promise"
import { Predicate } from "effect"
import { createMemo } from "solid-js"
import type { useModels } from "@/providers/models/models"
import type { ModelSelection } from "@/providers/models/selection"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import {
  createOptimisticSetting,
  globalConfigDocuments,
  notifyServerSettingError,
} from "@/settings/general/controllers"

type ConfigDocument = Extract<ConfigEntry, { type: "document" }>

type ConfigModelValue = NonNullable<NonNullable<ConfigDocument["info"]["agents"]>[string]["model"]>

type TitleModelRef = {
  readonly providerID: string
  readonly modelID: string
  readonly variant?: string
}

function formatConfigModelSelection(value: ConfigModelValue | undefined) {
  if (!value) return ""

  if (Predicate.isString(value)) return value.trim()

  return `${value.providerID}/${value.model}${value.variant ? `#${value.variant}` : ""}`
}

function extractGlobalTitleModel(entries: readonly ConfigEntry[]) {
  const latest = globalConfigDocuments(entries)
    .flatMap((entry) => (entry.info.agents?.title?.model !== undefined ? [entry.info.agents.title.model] : []))
    .at(-1)

  return formatConfigModelSelection(latest)
}

export function parseTitleModelRef(raw: string): TitleModelRef | undefined {
  const trimmed = raw.trim()

  if (!trimmed) return undefined
  const slash = trimmed.indexOf("/")

  if (slash <= 0) return undefined
  const providerID = trimmed.slice(0, slash)
  const rest = trimmed.slice(slash + 1)
  const hash = rest.indexOf("#")

  if (hash === -1) return rest ? { providerID, modelID: rest } : undefined
  const modelID = rest.slice(0, hash)
  const variant = rest.slice(hash + 1)

  if (!modelID) return undefined

  return variant ? { providerID, modelID, variant } : { providerID, modelID }
}

function formatTitleModelRef(ref: TitleModelRef) {
  return `${ref.providerID}/${ref.modelID}${ref.variant ? `#${ref.variant}` : ""}`
}

export function createTitleModelController() {
  const language = useLanguage()
  const serverSdk = useServerSDK()

  const setting = createOptimisticSetting({
    source: () => serverSdk,
    initial: "",
    initialMeta: undefined,
    load: async (sdk) => {
      const entries = await sdk.api.config.get()

      return {
        meta: undefined,
        value: extractGlobalTitleModel(entries),
      }
    },
    write: async (value, sdk) => {
      await sdk.api.experimental.config.update({
        agents: {
          title: {
            model: value || null,
          },
        },
      })
    },
    onError: (failure) => notifyServerSettingError(language, failure),
  })

  return {
    current: setting.value,
    select: setting.select,
  }
}

/**
 * Adapts the server-backed title model setting to the shared `ModelSelection` contract used by `DialogSelectModel`.
 * `DialogSelectModel` calls `set` and `variant.set` back-to-back inside one `batch`; coalescing into a microtask
 * emits a single `PATCH /api/experimental/config` carrying both model and effort level.
 */
export function createTitleModelSelection(
  models: Pick<ReturnType<typeof useModels>, "ready" | "listed" | "find" | "favorite" | "setVisibility">,
  controller: Pick<ReturnType<typeof createTitleModelController>, "current" | "select">,
): ModelSelection {
  const parsed = () => parseTitleModelRef(controller.current())

  const current = createMemo(() => {
    const ref = parsed()

    return ref ? models.find({ providerID: ref.providerID, modelID: ref.modelID }) : undefined
  })

  let pending: { providerID: string; modelID: string; variant?: string } | undefined
  let scheduled = false

  const flush = () => {
    scheduled = false
    const next = pending
    pending = undefined

    if (next) controller.select(formatTitleModelRef(next))
  }

  const enqueue = (next: { providerID: string; modelID: string; variant?: string }) => {
    pending = next

    if (scheduled) return
    scheduled = true
    queueMicrotask(flush)
  }

  return {
    ready: models.ready,
    key: () => {
      const ref = parsed()

      return ref ? { providerID: ref.providerID, modelID: ref.modelID } : undefined
    },
    current,
    recent: () => [],
    favorite: {
      list: () => models.favorite.list().flatMap((key) => models.find(key) ?? []),
      toggle: models.favorite.toggle,
    },
    list: models.listed,
    cycle() {},
    set: (key) => {
      if (!key) return
      enqueue({ providerID: key.providerID, modelID: key.modelID })
    },
    // Allow picking any connected model for title generation, even ones hidden from the primary coding picker.
    visible: () => true,
    setVisibility: models.setVisibility,
    variant: {
      configured: () => undefined,
      current: (key) => {
        const ref = parsed()

        if (!ref) return undefined

        if (key && (key.providerID !== ref.providerID || key.modelID !== ref.modelID)) return undefined

        return ref.variant
      },
      list: () => Object.keys(current()?.variants ?? {}),
      set: (variant) => {
        const base = pending ?? parsed()

        if (!base) return
        enqueue({ providerID: base.providerID, modelID: base.modelID, variant })
      },
      cycle() {},
    },
  }
}
