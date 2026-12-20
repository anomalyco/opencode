import type { ConfigEntry, ModelInfo } from "@opencode/client"
import { createMemo, createSignal } from "solid-js"
import { useConfig } from "../config"
import { flagEnabled } from "../config/flag"
import { useClient } from "../context/client"
import { useData } from "../context/data"
import { useLocation } from "../context/location"
import { useTuiApp } from "../context/runtime"
import type { Storage } from "../context/storage"
import { useDialog } from "../ui/dialog"
import { DialogSelect, DialogSelectChoice } from "../ui/dialog-select"
import { useToast } from "../ui/toast"
import { isFreeModel, sortModelOptions } from "./model-options"

const AGENT = "orchestrator"
const INHERIT = "inherit"
const HINT = "Your main model coordinates and reviews, and subagents do most of the hands-on work."
const SAME = "Same as main model"
// Core's default worker, in the order it picks one.
const RECOMMENDED = ["opencode-go", "opencode"].map((providerID) => ({ providerID, id: "deepseek-v4.1-flash" }))

/** `"inherit"` or a `providerID/modelID` reference. */
type Worker = string

/** What the server config says about the Orchestrator: the flag setting, the worker setting and whether either exists. */
export function orchestratorSettings(entries: readonly ConfigEntry[] | undefined) {
  const documents = (entries ?? []).flatMap((entry) => (entry.type === "document" ? [entry.info] : []))
  // Later documents override earlier ones, as Core applies them.
  const enabled = documents.findLast((info) => info.experimental?.orchestrator !== undefined)?.experimental
    ?.orchestrator
  const agent = documents.findLast((info) => info.agents?.[AGENT]?.experimental?.subagent_model !== undefined)
    ?.agents?.[AGENT]?.experimental?.subagent_model
  return {
    enabled,
    worker: agent === undefined ? undefined : typeof agent === "string" ? agent : `${agent.providerID}/${agent.model}`,
    configured: enabled !== undefined || documents.some((info) => info.agents?.[AGENT] !== undefined),
  }
}

/** OpenCode's own free models, which never make a worker. Other providers' zero-cost models are local ones and stay. */
export function freeOpenCodeModel(model: ModelInfo) {
  if (model.providerID !== "opencode" && model.providerID !== "opencode-go") return false
  return model.id.endsWith("-free") || isFreeModel(model)
}

/**
 * Whether the one-time "Orchestrator is available" notice is due: the agent appeared by default, the user has not
 * configured it, and this TUI has not shown the notice before. Records it inside the locked update, so only one of
 * several TUIs starting together shows it.
 */
export async function claimOrchestratorIntro(storage: Storage) {
  const [state, update] = storage.store<{ shown?: boolean }>("orchestrator-intro", { initial: {} })
  if (state.shown) return false
  const result = { show: false }
  await update((draft) => {
    result.show = draft.shown !== true
    draft.shown = true
  })
  return result.show
}

export function useOrchestrator() {
  const data = useData()
  const location = useLocation()
  const config = useConfig()
  const app = useTuiApp()
  const client = useClient()
  const providers = createMemo(() => data.location.provider.list(location.ref) ?? [])
  const models = createMemo(() =>
    (data.location.model.list(location.ref) ?? []).filter(
      (model) => model.enabled && model.status !== "deprecated" && !freeOpenCodeModel(model),
    ),
  )
  const agent = createMemo(() => data.location.agent.list(location.ref)?.find((item) => item.id === AGENT))
  const settings = createMemo(() => orchestratorSettings(data.location.config.list(location.ref)))
  const providerName = (id: string) => providers().find((provider) => provider.id === id)?.name ?? id
  const find = (ref: Worker) => models().find((model) => `${model.providerID}/${model.id}` === ref)
  const recommended = createMemo(() => RECOMMENDED.flatMap((item) => find(`${item.providerID}/${item.id}`) ?? []))
  // The worker Core runs: the configured one, else the agent's resolved one, else the default it would pick.
  const worker = createMemo<Worker>(() => {
    const configured = settings().worker
    if (configured !== undefined) return configured
    const resolved = agent()?.experimental?.subagent_model
    if (resolved) return `${resolved.providerID}/${resolved.id}`
    if (agent()) return INHERIT
    const fallback = recommended()[0]
    return fallback ? `${fallback.providerID}/${fallback.id}` : INHERIT
  })
  const label = (model: ModelInfo) => `${model.name} · ${providerName(model.providerID)}`

  async function save(patch: { enabled?: boolean; worker?: Worker }) {
    await client.api.experimental.config.update({
      ...(patch.enabled === undefined ? {} : { experimental: { orchestrator: patch.enabled } }),
      ...(patch.worker === undefined
        ? {}
        : { agents: { [AGENT]: { experimental: { subagent_model: patch.worker } } } }),
    })
    data.location.config.invalidate(location.ref)
    data.location.agent.invalidate(location.ref)
    await Promise.all([data.location.config.sync(location.ref), data.location.agent.sync(location.ref)])
  }

  return {
    agent,
    settings,
    models,
    recommended,
    providerName,
    label,
    worker,
    enabled: () => agent() !== undefined,
    /** Whether `/orchestrator` is offered: the flag is on here, the server config sets it, or the agent exists. */
    available: () =>
      flagEnabled("orchestrator", config.data.experimental, app.channel) ||
      settings().enabled !== undefined ||
      agent() !== undefined,
    workerLabel: () => {
      const value = worker()
      if (value === INHERIT) return SAME
      const model = find(value)
      return model ? label(model) : value
    },
    save,
  }
}

export function DialogOrchestrator(props: { focus?: "enabled" | "worker" }) {
  const dialog = useDialog()
  const toast = useToast()
  const orchestrator = useOrchestrator()
  const [selected, setSelected] = createSignal<"enabled" | "worker">(props.focus ?? "enabled")
  const toggle = () => {
    if (!orchestrator.enabled()) return dialog.replace(() => <DialogOrchestratorWorker enabling />)
    void orchestrator.save({ enabled: false }).catch(toast.error)
  }

  const options = createMemo(() => [
    {
      title: "Enabled",
      value: "enabled" as const,
      footerOverhang: 2,
      footer: <DialogSelectChoice value={orchestrator.enabled() ? "On" : "Off"} active={selected() === "enabled"} />,
      detail: HINT,
    },
    {
      title: "Worker model",
      value: "worker" as const,
      footerOverhang: 2,
      footer: <DialogSelectChoice value={orchestrator.workerLabel()} active={selected() === "worker"} open />,
      detail: HINT,
    },
  ])

  return (
    <DialogSelect
      title="Orchestrator"
      renderFilter={false}
      options={options()}
      preserveSelection
      focusTarget={props.focus}
      onMove={(option) => setSelected(option.value)}
      onSelect={(option) => {
        if (option.value === "worker") return dialog.replace(() => <DialogOrchestratorWorker />)
        toggle()
      }}
      bindings={[
        { bind: "left", title: "Toggle", group: "Orchestrator", run: () => selected() === "enabled" && toggle() },
        { bind: "right", title: "Toggle", group: "Orchestrator", run: () => selected() === "enabled" && toggle() },
      ]}
    />
  )
}

/** Picks the worker model. With `enabling`, the pick also turns the Orchestrator on. */
export function DialogOrchestratorWorker(props: { enabling?: boolean }) {
  const dialog = useDialog()
  const toast = useToast()
  const orchestrator = useOrchestrator()

  async function pick(worker: Worker) {
    if (!props.enabling) {
      await orchestrator.save({ worker })
      dialog.replace(() => <DialogOrchestrator focus="worker" />)
      return
    }
    await orchestrator.save({ enabled: true, worker })
    dialog.clear()
    toast.show({ title: "Orchestrator is on", message: "shift+tab to switch", variant: "info", duration: 6000 })
  }

  const options = createMemo(() => {
    const recommended = orchestrator.recommended()
    const rest = sortModelOptions(
      orchestrator
        .models()
        .filter((model) => !recommended.includes(model))
        .map((model) => ({
          title: model.name,
          value: `${model.providerID}/${model.id}`,
          providerID: model.providerID,
          providerName: orchestrator.providerName(model.providerID),
          category: orchestrator.providerName(model.providerID),
        })),
    )
    return [
      { title: SAME, value: INHERIT },
      ...recommended.map((model) => ({
        title: orchestrator.label(model),
        value: `${model.providerID}/${model.id}`,
        category: "Recommended",
      })),
      ...rest,
    ]
  })

  return (
    <DialogSelect<Worker>
      title="Worker model"
      renderFilter={false}
      options={options()}
      current={orchestrator.worker()}
      onSelect={(option) => void pick(option.value).catch(toast.error)}
      onCancel={() => dialog.replace(() => <DialogOrchestrator focus={props.enabling ? "enabled" : "worker"} />)}
    />
  )
}
