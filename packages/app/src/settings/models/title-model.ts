import type { ConfigEntry } from "@opencode/client/promise"
import { Predicate } from "effect"
import { popularProviders } from "@/providers/catalog/providers"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import {
  createOptimisticSetting,
  globalConfigDocuments,
  notifyServerSettingError,
} from "@/settings/general/controllers"

type ConfigDocument = Extract<ConfigEntry, { type: "document" }>

type ConfigModelValue = NonNullable<NonNullable<ConfigDocument["info"]["agents"]>[string]["model"]>

type TitleModelSourceItem = {
  readonly id: string
  readonly name: string
  readonly provider: {
    readonly id: string
    readonly name: string
  }
}

type TitleModelOption = {
  readonly value: string
  readonly label: string
  readonly group: string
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

export function createTitleModelOptions(input: {
  readonly models: readonly TitleModelSourceItem[]
  readonly current: string
  readonly automaticLabel: string
}) {
  const sorted = [...input.models].sort((a, b) => {
    const aIndex = popularProviders.indexOf(a.provider.id)
    const bIndex = popularProviders.indexOf(b.provider.id)
    const aPopular = aIndex >= 0
    const bPopular = bIndex >= 0

    if (aPopular && !bPopular) return -1

    if (!aPopular && bPopular) return 1

    if (aPopular && bPopular && aIndex !== bIndex) return aIndex - bIndex

    const byProvider = a.provider.name.localeCompare(b.provider.name)

    if (byProvider !== 0) return byProvider

    return a.name.localeCompare(b.name)
  })

  const modelOptions = sorted.map(
    (item): TitleModelOption => ({
      value: `${item.provider.id}/${item.id}`,
      label: item.name,
      group: item.provider.name,
    }),
  )

  const hasCurrent = !input.current || modelOptions.some((option) => option.value === input.current)

  return [
    { value: "", label: input.automaticLabel, group: "" },
    ...(hasCurrent ? [] : [{ value: input.current, label: input.current, group: "" }]),
    ...modelOptions,
  ]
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
