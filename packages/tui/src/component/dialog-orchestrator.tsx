import type { ConfigEntry, ModelInfo } from "@opencode/client"
import { createMemo, createSignal, onCleanup } from "solid-js"
import { useConfig, useNewDesigns } from "../config"
import { flagEnabled } from "../config/flag"
import { useClient } from "../context/client"
import { useData } from "../context/data"
import { useLocation } from "../context/location"
import { useTuiApp } from "../context/runtime"
import { useStorageOptional, type Storage } from "../context/storage"
import { useDialog } from "../ui/dialog"
import { DialogSelect, DialogSelectChoice } from "../ui/dialog-select"
import { useToast } from "../ui/toast"
import { sortModelOptions } from "./model-options"

const AGENT = "orchestrator"
const GO = "opencode-go"
const INHERIT = "inherit"
const HINT = "Your main model coordinates and reviews, and subagents do most of the hands-on work."
const SAME = "Same as main model"
const OVERRIDDEN = "A project config or OPENCODE_FLAGS overrides this setting."
// Core's default worker, in the order it picks one.
const RECOMMENDED = [GO, "opencode"].map((providerID) => ({ providerID, id: "deepseek-v4.1-flash" }))
// Core reloads agents after it answers the config write, so a save waits this long for the change to show.
const SETTLE_TIMEOUT = 5_000
const SETTLE_INTERVAL = 200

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

/** OpenCode's own free models, which never make a worker, by Core's rule. Other providers' zero-cost models stay. */
export function freeOpenCodeModel(model: ModelInfo) {
  if (model.providerID !== "opencode" && model.providerID !== GO) return false
  return model.id.endsWith("-free") || !model.cost.some((cost) => cost.input > 0)
}

/**
 * Whether the one-time "Orchestrator is available" notice is due, recorded inside the locked update so only one of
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

/** The Orchestrator state the app needs: whether `/orchestrator` is offered and whether the built-in agent appeared. */
export function useOrchestratorState() {
  const data = useData()
  const location = useLocation()
  const config = useConfig()
  const app = useTuiApp()
  // Plain reads rather than memos: a save outlives its dialog when Escape closes it, and still checks these.
  const agent = () => data.location.agent.list(location.ref)?.find((item) => item.id === AGENT)
  const entries = () => data.location.config.list(location.ref)
  const settings = () => orchestratorSettings(entries())
  const flag = () => data.location.flag("orchestrator", location.ref)
  return {
    agent,
    settings,
    enabled: () => flag() && agent() !== undefined,
    /** Whether `/orchestrator` is offered: the flag is on here or on the server, or the server config sets it. */
    available: () =>
      flagEnabled("orchestrator", config.data.experimental, app.channel) || flag() || settings().enabled !== undefined,
    /**
     * Whether the agent is Core's built-in one that appeared on its own: the flag is on by default, the user has no
     * Orchestrator config of their own (a config or markdown agent carries its own `system` prompt), and OpenCode Go
     * models are available.
     */
    automatic: () => {
      const current = agent()
      if (!flag() || current === undefined || current.system !== undefined) return false
      const loaded = entries()
      if (loaded === undefined || orchestratorSettings(loaded).configured) return false
      return (data.location.model.list(location.ref) ?? []).some((model) => model.providerID === GO && model.enabled)
    },
  }
}

export function useOrchestrator(options: { timeout?: number } = {}) {
  const data = useData()
  const location = useLocation()
  const client = useClient()
  const storage = useStorageOptional()
  const state = useOrchestratorState()
  const providers = createMemo(() => data.location.provider.list(location.ref) ?? [])
  const models = createMemo(() =>
    (data.location.model.list(location.ref) ?? []).filter(
      (model) => model.enabled && model.status !== "deprecated" && !freeOpenCodeModel(model),
    ),
  )
  const providerName = (id: string) => providers().find((provider) => provider.id === id)?.name ?? id
  const find = (ref: Worker) => models().find((model) => `${model.providerID}/${model.id}` === ref)
  const recommended = createMemo(() => RECOMMENDED.flatMap((item) => find(`${item.providerID}/${item.id}`) ?? []))
  // The worker Core runs: the configured one, else the agent's resolved one, else the default it would pick.
  const worker = createMemo<Worker>(() => {
    const configured = state.settings().worker
    if (configured !== undefined) return configured
    const resolved = state.agent()?.experimental?.subagent_model
    if (resolved) return `${resolved.providerID}/${resolved.id}`
    if (state.agent()) return INHERIT
    const fallback = recommended()[0]
    return fallback ? `${fallback.providerID}/${fallback.id}` : INHERIT
  })
  const label = (model: ModelInfo) => `${model.name} · ${providerName(model.providerID)}`

  /**
   * Writes the global config, then waits until this location shows the change. Resolves false when it doesn't in
   * time, as when a project config or `OPENCODE_FLAGS` overrides the global setting.
   */
  async function save(patch: { enabled?: boolean; worker?: Worker }) {
    // Configuring it here is the user's own choice, so the "available" notice no longer applies.
    const intro = storage?.store<{ shown?: boolean }>("orchestrator-intro", { initial: {} })
    // A failed write only risks the notice showing once later, so it never blocks the save.
    if (intro && !intro[0].shown)
      await intro[1]((draft) => {
        draft.shown = true
      }).catch(() => {})
    await client.api.experimental.config.update({
      ...(patch.enabled === undefined ? {} : { experimental: { orchestrator: patch.enabled } }),
      ...(patch.worker === undefined
        ? {}
        : { agents: { [AGENT]: { experimental: { subagent_model: patch.worker } } } }),
    })
    const deadline = Date.now() + (options.timeout ?? SETTLE_TIMEOUT)
    while (true) {
      data.location.config.invalidate(location.ref)
      await data.location.config.sync(location.ref)
      data.location.flags.invalidate(location.ref)
      await data.location.flags.sync(location.ref)
      data.location.agent.invalidate(location.ref)
      await data.location.agent.sync(location.ref)
      const done =
        (patch.enabled === undefined || state.enabled() === patch.enabled) &&
        (patch.worker === undefined || state.settings().worker === patch.worker)
      if (done) return true
      if (Date.now() >= deadline) return false
      await new Promise((resolve) => setTimeout(resolve, SETTLE_INTERVAL))
    }
  }

  return {
    ...state,
    models,
    recommended,
    providerName,
    label,
    worker,
    workerLabel: () => {
      const value = worker()
      if (value === INHERIT) return SAME
      const model = find(value)
      return model ? label(model) : value
    },
    save,
  }
}

export function DialogOrchestrator(props: { focus?: "enabled" | "worker"; timeout?: number }) {
  const dialog = useDialog()
  const toast = useToast()
  const newDesigns = useNewDesigns()
  const orchestrator = useOrchestrator({ timeout: props.timeout })
  const [selected, setSelected] = createSignal<"enabled" | "worker">(props.focus ?? "enabled")
  const [saving, setSaving] = createSignal(false)
  const toggle = () => {
    if (saving()) return
    if (!orchestrator.enabled())
      return dialog.replace(() => <DialogOrchestratorWorker enabling timeout={props.timeout} />)
    setSaving(true)
    void orchestrator
      .save({ enabled: false })
      .then((done) => {
        if (!done) toast.show({ title: "Orchestrator is still on", message: OVERRIDDEN, variant: "warning" })
      })
      .catch(toast.error)
      .finally(() => setSaving(false))
  }

  const choice = (value: string, row: "enabled" | "worker", open?: boolean) =>
    newDesigns() ? <DialogSelectChoice value={value} active={selected() === row} open={open} /> : value
  const options = createMemo(() => [
    {
      title: "Enabled",
      value: "enabled" as const,
      footerOverhang: newDesigns() ? 2 : undefined,
      footer: choice(orchestrator.enabled() ? "On" : "Off", "enabled"),
      detail: HINT,
    },
    {
      title: "Worker model",
      value: "worker" as const,
      footerOverhang: newDesigns() ? 2 : undefined,
      footer: choice(orchestrator.workerLabel(), "worker", true),
      detail: HINT,
    },
  ])

  return (
    <DialogSelect
      title="Orchestrator"
      renderFilter={false}
      options={options()}
      preserveSelection
      locked={saving()}
      focusTarget={props.focus}
      onMove={(option) => setSelected(option.value)}
      onSelect={(option) => {
        if (option.value === "worker") return dialog.replace(() => <DialogOrchestratorWorker timeout={props.timeout} />)
        toggle()
      }}
      footerHints={newDesigns() ? [] : [{ title: "toggle", label: "←/→" }]}
      bindings={[
        { bind: "left", title: "Toggle", group: "Orchestrator", run: () => selected() === "enabled" && toggle() },
        { bind: "right", title: "Toggle", group: "Orchestrator", run: () => selected() === "enabled" && toggle() },
      ]}
    />
  )
}

/** Picks the worker model. With `enabling`, the pick also turns the Orchestrator on. */
export function DialogOrchestratorWorker(props: { enabling?: boolean; timeout?: number }) {
  const dialog = useDialog()
  const toast = useToast()
  const orchestrator = useOrchestrator({ timeout: props.timeout })
  const [saving, setSaving] = createSignal(false)
  let disposed = false
  onCleanup(() => {
    disposed = true
  })

  async function pick(worker: Worker) {
    if (saving()) return
    setSaving(true)
    const done = await orchestrator
      .save(props.enabling ? { enabled: true, worker } : { worker })
      .finally(() => setSaving(false))
    if (!done) {
      toast.show({
        title: props.enabling ? "Orchestrator is still off" : "Worker model unchanged",
        message: OVERRIDDEN,
        variant: "warning",
      })
      return
    }
    if (props.enabling)
      toast.show({ title: "Orchestrator is on", message: "shift+tab to switch", variant: "info", duration: 6000 })
    // Escape during the save already left this dialog; leave whatever is open now alone.
    if (disposed) return
    if (props.enabling) return dialog.clear()
    dialog.replace(() => <DialogOrchestrator focus="worker" timeout={props.timeout} />)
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
      searchInTitle
      titlePlaceholder="Search worker models"
      options={options()}
      current={orchestrator.worker()}
      locked={saving()}
      onSelect={(option) => void pick(option.value).catch(toast.error)}
      onCancel={() =>
        dialog.replace(() => (
          <DialogOrchestrator focus={props.enabling ? "enabled" : "worker"} timeout={props.timeout} />
        ))
      }
    />
  )
}
