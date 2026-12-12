import type { ConfigEntry } from "@opencode/client/promise"
import { Predicate } from "effect"
import { batch, createMemo } from "solid-js"
import { createStore, reconcile } from "solid-js/store"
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

export type AgentModelRef = {
  readonly providerID: string
  readonly modelID: string
  readonly variant?: string
}

export type BuiltinSubagentID = "general" | "explore"

export type SubagentEntry =
  | { readonly id: BuiltinSubagentID; readonly builtin: true; readonly description?: string }
  | { readonly id: string; readonly builtin: false; readonly description?: string }

export type GlobalAgentModelsSnapshot = {
  readonly models: Readonly<Record<string, string>>
  readonly subagents: readonly SubagentEntry[]
}

export type AgentModelController = {
  readonly current: () => string
  readonly select: (value: string) => void
}

const BUILTIN_SUBAGENT_IDS: readonly BuiltinSubagentID[] = ["general", "explore"]

const BUILTIN_SUBAGENT_SET = new Set<string>(BUILTIN_SUBAGENT_IDS)

const DEFAULT_SUBAGENTS = {
  general: { id: "general", builtin: true },
  explore: { id: "explore", builtin: true },
} satisfies Record<BuiltinSubagentID, SubagentEntry>

function formatConfigModelSelection(value: ConfigModelValue | undefined) {
  if (!value) return ""

  if (Predicate.isString(value)) return value.trim()

  return `${value.providerID}/${value.model}${value.variant ? `#${value.variant}` : ""}`
}

export function extractGlobalAgentModels(entries: readonly ConfigEntry[]): GlobalAgentModelsSnapshot {
  const agents = new Map<
    string,
    {
      model?: string
      mode?: string
      description?: string
      hidden?: boolean
      disabled?: boolean
    }
  >()

  globalConfigDocuments(entries).forEach((entry) => {
    Object.entries(entry.info.agents ?? {}).forEach(([id, item]) => {
      const current = agents.get(id) ?? {}

      if (item.disabled) {
        agents.set(id, { ...current, disabled: true })

        return
      }

      const next = { ...current, disabled: false }

      if (item.model !== undefined) next.model = formatConfigModelSelection(item.model)

      if (item.mode !== undefined) next.mode = item.mode

      if (item.description !== undefined) next.description = item.description

      if (item.hidden !== undefined) next.hidden = item.hidden
      agents.set(id, next)
    })
  })

  const models = Object.fromEntries(
    [...agents.entries()].flatMap(([id, agent]) => (agent.model ? [[id, agent.model]] : [])),
  )

  const builtins: SubagentEntry[] = BUILTIN_SUBAGENT_IDS.flatMap((id): SubagentEntry[] => {
    const config = agents.get(id)

    if (config?.disabled) return []

    return config?.description ? [{ id, builtin: true, description: config.description }] : [{ id, builtin: true }]
  })

  const custom: SubagentEntry[] = [...agents.entries()]
    .filter(
      ([id, agent]) =>
        !BUILTIN_SUBAGENT_SET.has(id) &&
        !agent.disabled &&
        !agent.hidden &&
        (agent.mode === "subagent" || agent.mode === "all"),
    )
    .toSorted(([a], [b]) => a.localeCompare(b))
    .map(([id, agent]): SubagentEntry =>
      agent.description ? { id, builtin: false, description: agent.description } : { id, builtin: false },
    )

  return {
    models,
    subagents: [...builtins, ...custom],
  }
}

export function parseAgentModelRef(raw: string): AgentModelRef | undefined {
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

function formatAgentModelRef(ref: AgentModelRef) {
  return `${ref.providerID}/${ref.modelID}${ref.variant ? `#${ref.variant}` : ""}`
}

function modelFor(models: Readonly<Record<string, string>>, id: string) {
  return Object.hasOwn(models, id) ? models[id] : ""
}

export function createAgentModelsController() {
  const language = useLanguage()
  const serverSdk = useServerSDK()

  const [store, setStore] = createStore<{
    ids: readonly string[]
    entries: Record<string, SubagentEntry>
  }>({
    ids: [...BUILTIN_SUBAGENT_IDS],
    entries: { ...DEFAULT_SUBAGENTS },
  })

  // Share one initial `GET /api/config` across `title` and every subagent row (including custom subagents that mount
  // once it resolves). Post-write rereads bypass `initialLoad` and query the server fresh.
  const initialLoad = serverSdk.api.config.get().then((entries) => {
    const snapshot = extractGlobalAgentModels(entries)

    batch(() => {
      setStore("ids", reconcile(snapshot.subagents.map((item) => item.id)))
      setStore(
        "entries",
        reconcile(Object.fromEntries(snapshot.subagents.map((item) => [item.id, item]))),
      )
    })

    return snapshot
  })

  const createAgent = (agentID: string): AgentModelController => {
    let initial = true

    const setting = createOptimisticSetting({
      source: () => serverSdk,
      initial: "",
      initialMeta: undefined,
      load: async (sdk) => {
        const snapshot = initial ? await initialLoad : extractGlobalAgentModels(await sdk.api.config.get())
        initial = false

        return {
          meta: undefined,
          value: modelFor(snapshot.models, agentID),
        }
      },
      write: async (value, sdk) => {
        await sdk.api.experimental.config.update({
          agents: {
            [agentID]: {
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

  return {
    subagentIds: () => store.ids,
    subagent: (id: string) => (Object.hasOwn(store.entries, id) ? store.entries[id] : undefined),
    createAgent,
  }
}

/**
 * Adapts a server-backed agent model setting to the shared `ModelSelection` contract used by `DialogSelectModel`.
 * `DialogSelectModel` calls `set` and `variant.set` back-to-back inside one `batch`; coalescing into a microtask
 * emits a single `PATCH /api/experimental/config` carrying both model and effort level.
 */
export function createAgentModelSelection(
  models: Pick<ReturnType<typeof useModels>, "ready" | "listed" | "find" | "favorite" | "setVisibility">,
  controller: AgentModelController,
): ModelSelection {
  const parsed = () => parseAgentModelRef(controller.current())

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

    if (next) controller.select(formatAgentModelRef(next))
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
    // Each model once: its other speeds are not models of their own here.
    list: models.listed,
    cycle() {},
    set: (key) => {
      if (!key) return
      enqueue({ providerID: key.providerID, modelID: key.modelID })
    },
    // Allow picking any connected model for title generation or subagents, even ones hidden from the primary picker.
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
