import type { LocalModelPullEvent, LocalModelRuntime } from "@opencode/client"
import { useRenderer } from "@opentui/solid"
import { createEffect, createMemo, createResource, createSignal, on, onCleanup, Show } from "solid-js"
import { useLocalModels } from "../config/flag"
import { useClient } from "../context/client"
import { useData } from "../context/data"
import { useLocal } from "../context/local"
import { useLocation } from "../context/location"
import { useTheme } from "../context/theme"
import { DialogHeader, DialogLayout, useDialog } from "../ui/dialog"
import { DialogSelect, type DialogSelectOption } from "../ui/dialog-select"
import { useToast } from "../ui/toast"
import { errorMessage } from "../util/error"

const searchDelay = 400
const barWidth = 30
const registries = [
  { prefix: "docker.io/", name: "Docker Hub" },
  { prefix: "hf.co/", name: "Hugging Face" },
]

/** The local runtimes that can pull models; `undefined` while loading. */
export function useLocalRuntimes() {
  const client = useClient()
  const location = useLocation()
  const enabled = useLocalModels()
  const [runtimes] = createResource(enabled, () =>
    client.api.experimental.localModel.runtimes({ location: location.ref }).then(
      (response) => response.data,
      () => [],
    ),
  )
  return runtimes
}

function formatSize(bytes: number) {
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`
  if (bytes >= 1e6) return `${Math.round(bytes / 1e6)} MB`
  return `${Math.round(bytes / 1e3)} KB`
}

// The thresholds are llmman's own: over 60% of model memory is tight, over 90% is nearly all of it.
function useSizeAndFit() {
  const theme = useTheme().surface("dialog")
  return (item: { size?: number; fit?: number }): Pick<DialogSelectOption, "footer" | "footerColor"> => {
    if (item.size === undefined) return { footer: "size unknown" }
    if (item.fit === undefined) return { footer: formatSize(item.size) }
    return {
      footer: `${formatSize(item.size)} · ${item.fit}%${item.fit > 100 ? " will not fit" : ""}`,
      footerColor:
        item.fit > 90
          ? theme.text.feedback.error.base
          : item.fit > 60
            ? theme.text.feedback.warning.base
            : theme.text.feedback.success.base,
    }
  }
}

type Choice = { type: "repo" | "pull"; providerID: string; name: string }

/** Searches model registries through a local runtime, or pulls a model by its exact name. */
export function DialogLocalModel() {
  const client = useClient()
  const location = useLocation()
  const dialog = useDialog()
  const renderer = useRenderer()
  const theme = useTheme().surface("dialog")
  const sizeAndFit = useSizeAndFit()
  const runtimes = useLocalRuntimes()
  const [query, setQuery] = createSignal("")
  const [searched, setSearched] = createSignal("")
  dialog.setSize("large")

  createEffect(
    on(query, (value) => {
      const timer = renderer.clock.setTimeout(() => setSearched(value.trim()), searchDelay)
      onCleanup(() => renderer.clock.clearTimeout(timer))
    }),
  )

  const available = createMemo(() => (runtimes() ?? []).filter((runtime) => runtime.available))
  const searcher = createMemo(() => available().find((runtime) => runtime.search))
  const [results] = createResource(
    () => {
      const runtime = searcher()
      return runtime ? { providerID: runtime.providerID, query: searched() } : undefined
    },
    (input) =>
      client.api.experimental.localModel.search({ location: location.ref, ...input }).then(
        (response) => ({ models: response.data, error: undefined }),
        (error) => ({ models: [], error: errorMessage(error) }),
      ),
  )
  const searching = () => searcher() !== undefined && (query().trim() !== searched() || results.loading)

  const options = createMemo(() => {
    const provider = searcher()?.providerID
    const found: DialogSelectOption<Choice>[] =
      provider === undefined || searching()
        ? []
        : (results()?.models ?? []).map((model) => {
            const registry = registries.find((item) => model.name.startsWith(item.prefix))
            return {
              value: { type: "repo" as const, providerID: provider, name: model.name },
              title: registry ? model.name.slice(registry.prefix.length) : model.name,
              category: registry?.name ?? "Models",
              ...sizeAndFit(model),
              onSelect: () =>
                dialog.replace(() => <DialogLocalModelVariants providerID={provider} name={model.name} />),
            }
          })
    const name = query().trim()
    // Not offered mid-search, so that enter on a half-typed search does not pull it.
    if (!name || /\s/.test(name) || searching()) return found
    const exact = available().map((runtime) => ({
      value: { type: "pull" as const, providerID: runtime.providerID, name },
      title: `Pull ${name}`,
      category: "By exact name",
      footer: runtime.name,
      onSelect: () => dialog.replace(() => <DialogLocalModelPull runtime={runtime} model={name} />),
    }))
    // A tag or a registry makes it a reference to pull rather than words to search for.
    const reference = name.includes(":") || registries.some((registry) => name.startsWith(registry.prefix))
    return reference ? [...exact, ...found] : [...found, ...exact]
  })

  const status = () => {
    if (searching()) return "Searching registries…"
    if (results()?.error) return results()?.error
    const runtime = searcher()
    if (runtime) return `Download size · % of ${runtime.name}'s model memory`
    return "Type a model's exact name to pull it"
  }

  return (
    <DialogSelect
      title="Get local models"
      placeholder={searcher() ? "Search Docker Hub and Hugging Face" : "Model name"}
      options={options()}
      onFilter={setQuery}
      flat={false}
      skipFilter={true}
      footer={
        <Show when={available().length > 0}>
          <text fg={results()?.error ? theme.text.feedback.error.base : theme.text.muted}>{status()}</text>
        </Show>
      }
      emptyView={
        <box paddingLeft={4} paddingRight={4}>
          <text fg={theme.text.muted} wrapMode="word">
            {runtimes() === undefined
              ? "Looking for local runtimes…"
              : available().length === 0
                ? "No local runtime answered. Start llmman with `llmman serve`, or set providers.llmman.settings.baseURL."
                : searching()
                  ? "Searching registries…"
                  : "No models found"}
          </text>
        </box>
      }
    />
  )
}

function DialogLocalModelVariants(props: { providerID: string; name: string }) {
  const client = useClient()
  const location = useLocation()
  const dialog = useDialog()
  const theme = useTheme().surface("dialog")
  const sizeAndFit = useSizeAndFit()
  const runtimes = useLocalRuntimes()
  dialog.setSize("large")

  const [variants] = createResource(() =>
    client.api.experimental.localModel
      .variants({ location: location.ref, providerID: props.providerID, name: props.name })
      .then(
        (response) => ({ items: response.data.filter((variant) => !variant.unsupported), error: undefined }),
        (error) => ({ items: [], error: errorMessage(error) }),
      ),
  )
  const options = createMemo(() => {
    const runtime = runtimes()?.find((runtime) => runtime.providerID === props.providerID)
    if (!runtime) return []
    return (variants()?.items ?? []).map((variant) => ({
      value: variant.name,
      title: variant.tag,
      description: variant.default ? "default" : undefined,
      ...sizeAndFit(variant),
      onSelect: () => dialog.replace(() => <DialogLocalModelPull runtime={runtime} model={variant.name} />),
    }))
  })

  return (
    <DialogSelect
      title={props.name}
      placeholder="Filter variants"
      options={options()}
      focusTarget={variants()?.items.find((variant) => variant.default)?.name}
      emptyView={
        <box paddingLeft={4} paddingRight={4}>
          <text fg={variants()?.error ? theme.text.feedback.error.base : theme.text.muted} wrapMode="word">
            {variants.loading ? "Loading variants…" : (variants()?.error ?? "No variants this runtime can pull")}
          </text>
        </box>
      }
    />
  )
}

export function DialogLocalModelPull(props: { runtime: LocalModelRuntime; model: string }) {
  const client = useClient()
  const data = useData()
  const local = useLocal()
  const location = useLocation()
  const dialog = useDialog()
  const toast = useToast()
  const theme = useTheme().surface("dialog")
  const [progress, setProgress] = createSignal<Extract<LocalModelPullEvent, { type: "progress" }>>()
  const [failure, setFailure] = createSignal<string>()
  const controller = new AbortController()
  const ref = location.ref
  let settled = false
  dialog.setSize("large")

  async function pull() {
    const events = client.api.experimental.localModel.pull(
      { location: ref, providerID: props.runtime.providerID, model: props.model },
      { signal: controller.signal },
    )
    for await (const event of events) {
      if (event.type === "progress") {
        setProgress(event)
        continue
      }
      settled = true
      if (event.type === "error") return setFailure(event.message)
      return finish(event.modelID)
    }
    throw new Error("The pull ended early")
  }

  async function finish(modelID: string | undefined) {
    // The list may still be cached from before the pull: the event that refreshes it can arrive after `success`.
    data.location.provider.invalidate(ref)
    data.location.model.invalidate(ref)
    await Promise.all([data.location.provider.sync(ref), data.location.model.sync(ref)])
    if (controller.signal.aborted) return
    const model = modelID === undefined ? undefined : { providerID: props.runtime.providerID, modelID }
    const selected = model && local.model.available(model)
    if (selected) local.model.set(model, { recent: true })
    toast.show({
      variant: "success",
      message: selected ? `Pulled and selected ${props.model}` : `Pulled ${props.model}. Pick it in /models.`,
    })
    dialog.clear()
  }

  pull().catch((error) => {
    if (controller.signal.aborted) return
    settled = true
    setFailure(errorMessage(error))
  })

  onCleanup(() => {
    controller.abort()
    if (settled) return
    toast.show({
      variant: "info",
      message:
        props.runtime.cancel === "continues"
          ? `${props.runtime.name} keeps downloading ${props.model}. It appears in /models when done.`
          : `Pull cancelled. Pulling ${props.model} again resumes it.`,
    })
  })

  const percent = () => {
    const current = progress()
    if (!current?.total) return undefined
    return Math.min(1, (current.completed ?? 0) / current.total)
  }

  return (
    <DialogLayout header={<DialogHeader title={`Pull with ${props.runtime.name}`} />}>
      <box gap={1}>
        <text fg={theme.text.base} wrapMode="char">
          {props.model}
        </text>
        <Show
          when={failure()}
          fallback={
            <box>
              <text fg={theme.text.muted} wrapMode="word">
                {progress()?.status ?? "Starting…"}
              </text>
              <Show when={percent() !== undefined}>
                <text fg={theme.text.base}>
                  {"█".repeat(Math.round(percent()! * barWidth))}
                  {"░".repeat(barWidth - Math.round(percent()! * barWidth))}
                  {` ${Math.floor(percent()! * 100)}% · ${formatSize(progress()?.completed ?? 0)} of ${formatSize(progress()!.total!)}`}
                </text>
              </Show>
            </box>
          }
        >
          {(message) => (
            <text fg={theme.text.feedback.error.base} wrapMode="word">
              {message()}
            </text>
          )}
        </Show>
        <Show when={!failure()}>
          <text fg={theme.text.muted} wrapMode="word">
            {props.runtime.cancel === "continues"
              ? `esc stops watching. ${props.runtime.name} keeps downloading in the background.`
              : "esc cancels the download."}
          </text>
        </Show>
      </box>
    </DialogLayout>
  )
}
