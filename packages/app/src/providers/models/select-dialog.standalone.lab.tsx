import type { UsageLimitsInfo } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { onMount } from "solid-js"
import { createStore } from "solid-js/store"
import { DialogLabRuntime } from "@/lab/dialog-runtime"
import type { ModelSelection } from "./selection"
import { DialogSelectModel } from "./select-dialog"
import { allAccounts, fixtures, viaConsole } from "@/usage/accounts.fixtures"

type LabModel = NonNullable<ReturnType<ModelSelection["current"]>>

function makeModel(input: {
  id: string
  name: string
  providerID: string
  providerName: string
  integrationID?: string
  family: string
  inputCost: number
  outputCost: number
  latest?: boolean
  variants?: LabModel["variants"]
}): LabModel {
  return {
    id: input.id,
    providerID: input.providerID,
    api: {
      id: input.id,
      url: `https://api.${input.providerID}.example/v1`,
      npm: `@opencode/ai/providers/${input.providerID}`,
    },
    name: input.name,
    family: input.family,
    capabilities: {
      temperature: true,
      reasoning: true,
      attachment: true,
      toolcall: true,
      input: { text: true, audio: false, image: true, video: false, pdf: false },
      output: { text: true, audio: false, image: false, video: false, pdf: false },
      interleaved: true,
    },
    cost: { input: input.inputCost, output: input.outputCost, cache: { read: 0, write: 0 } },
    limit: { context: 200_000, output: 64_000 },
    status: "active",
    options: {},
    headers: {},
    release_date: "2026-09-01",
    variants: input.variants ?? {},
    provider: {
      id: input.providerID,
      name: input.providerName,
      integrationID: input.integrationID,
      source: "custom",
      env: [],
      options: {},
      models: {},
    },
    latest: input.latest ?? false,
  }
}

const models: LabModel[] = [
  makeModel({
    id: "kimi-k3",
    name: "Kimi K3",
    providerID: "opencode-go",
    providerName: "OpenCode Go",
    family: "kimi",
    inputCost: 1,
    outputCost: 3,
    variants: { fast: {}, thinking: {} },
  }),
  makeModel({
    id: "big-pickle",
    name: "Big Pickle",
    providerID: "opencode",
    providerName: "OpenCode Zen",
    family: "pickle",
    inputCost: 0,
    outputCost: 0,
  }),
  makeModel({
    id: "claude-opus-5-5",
    name: "Claude Opus 5.5",
    providerID: "opencode",
    providerName: "OpenCode Zen",
    family: "claude-opus",
    inputCost: 5,
    outputCost: 25,
    variants: { high: {}, max: {} },
  }),
  makeModel({
    id: "claude-sonnet-5",
    name: "Claude Sonnet 5",
    providerID: "anthropic",
    providerName: "Anthropic",
    family: "claude-sonnet",
    inputCost: 3,
    outputCost: 15,
    variants: { thinking: {} },
  }),
]

// Enough rows under one provider that the list scrolls, below the favorite's own group.
const manyModels: LabModel[] = [
  ...models,
  ...Array.from({ length: 24 }, (_, index) =>
    makeModel({
      id: `zz-model-${index + 1}`,
      name: `Zeta Model ${index + 1}`,
      providerID: "zeta",
      providerName: "Zeta",
      family: "zeta",
      inputCost: 1,
      outputCost: 2,
    }),
  ),
]

// A Console workspace's catalog, its free model, a paid model of OpenCode's own and its Go models, beside Anthropic.
const workspaceModels: LabModel[] = [
  ...[
    { id: "big-pickle", name: "Big Pickle", family: "pickle", inputCost: 0, outputCost: 0 },
    { id: "claude-opus-5-5", name: "Claude Opus 5.5", family: "claude-opus", inputCost: 5, outputCost: 25 },
  ].map((model) =>
    makeModel({ ...model, providerID: "opencode", providerName: "Personal / OpenCode", integrationID: "opencode" }),
  ),
  ...[
    { id: "kimi-k3", name: "Kimi K3", family: "kimi" },
    { id: "glm-5", name: "GLM-5", family: "glm" },
  ].map((model) =>
    makeModel({
      ...model,
      providerID: "opencode-go",
      providerName: "Personal / OpenCode Go",
      integrationID: "opencode",
      inputCost: 1,
      outputCost: 3,
    }),
  ),
  ...models.filter((model) => model.provider.id === "anthropic"),
]

// The sign-in accounts, the active one first, and an API key the picker's menu leaves out.
const consoleAccounts = (...labels: string[]) => [
  {
    id: "opencode",
    name: "OpenCode Console",
    methods: [
      { type: "oauth" as const, id: "console", label: "OpenCode Console account" },
      { type: "key" as const, label: "API key (service account)" },
    ],
    connections: [
      ...labels.map((label) => ({
        type: "credential" as const,
        id: `cred_${label.toLowerCase()}`,
        method: "oauth" as const,
        label,
      })),
      { type: "credential" as const, id: "cred_service_key", method: "key" as const, label: "Service key" },
    ],
  },
]

// The workspace's Go allowance, its windows resetting in 2 hours, 4 days and 18 days.
const goUsage = (percents: [number, number, number], limited = false): UsageLimitsInfo => {
  const now = Date.now()

  const window = (percent: number, hours: number) => ({
    percent,
    limited: limited && percent >= 100,
    resetsAt: now + hours * 3_600_000,
  })

  return {
    workspace: { id: "wrk_lab", name: "Personal", usageURL: "https://opencode.ai/workspace/wrk_lab/usage" },
    go: { rolling: window(percents[0], 2), weekly: window(percents[1], 96), monthly: window(percents[2], 432) },
    budgets: [],
  }
}

// One model each from providers that report usage: windows, budgets and request counts.
const providerUsageModels: LabModel[] = [
  ...[
    { id: "claude-opus-5", name: "claude-opus-5", family: "claude-opus" },
    { id: "gpt-5.5", name: "gpt-5.5", family: "gpt" },
  ].map((model) =>
    makeModel({ ...model, providerID: "litellm", providerName: "LiteLLM", inputCost: 5, outputCost: 25 }),
  ),
  makeModel({
    id: "gpt-5.5-codex",
    name: "GPT-5.5 Codex",
    providerID: "openai",
    providerName: "OpenAI",
    family: "gpt",
    inputCost: 0,
    outputCost: 0,
  }),
  makeModel({
    id: "claude-sonnet-5",
    name: "Claude Sonnet 5",
    providerID: "github-copilot",
    providerName: "GitHub Copilot",
    family: "claude-sonnet",
    inputCost: 0,
    outputCost: 0,
  }),
  makeModel({
    id: "deepseek-v4",
    name: "DeepSeek V4",
    providerID: "openrouter",
    providerName: "OpenRouter",
    family: "deepseek",
    inputCost: 0.5,
    outputCost: 1.5,
  }),
  makeModel({
    id: "kimi-k3",
    name: "Kimi K3",
    providerID: "opencode-go",
    providerName: "OpenCode Go",
    family: "kimi",
    inputCost: 1,
    outputCost: 3,
  }),
]

// A Console workspace with its own LiteLLM gateway connection beside Zen and Go.
const viaConsoleModels: LabModel[] = [
  ...[
    { id: "claude-opus-5", name: "Claude Opus 5", family: "claude-opus" },
    { id: "gpt-5.5", name: "GPT-5.5", family: "gpt" },
  ].map((model) =>
    makeModel({
      ...model,
      providerID: "acme-litellm",
      providerName: "Acme / LiteLLM",
      integrationID: "opencode",
      inputCost: 5,
      outputCost: 25,
    }),
  ),
  makeModel({
    id: "claude-opus-5-5",
    name: "Claude Opus 5.5",
    providerID: "opencode",
    providerName: "Acme / OpenCode",
    integrationID: "opencode",
    family: "claude-opus",
    inputCost: 5,
    outputCost: 25,
  }),
  makeModel({
    id: "kimi-k3",
    name: "Kimi K3",
    providerID: "opencode-go",
    providerName: "Acme / OpenCode Go",
    integrationID: "opencode",
    family: "kimi",
    inputCost: 1,
    outputCost: 3,
  }),
]

const keyOf = (model: LabModel) => `${model.provider.id}:${model.id}`

function SelectorLab(props: {
  favorite?: boolean
  provider?: string
  empty?: boolean
  many?: boolean
  workspace?: boolean
  usage?: boolean
  console?: boolean
}) {
  const all = props.console
    ? viaConsoleModels
    : props.usage
      ? providerUsageModels
      : props.workspace
        ? workspaceModels
        : props.many
          ? manyModels
          : models

  const dialog = useDialog()

  const [store, setStore] = createStore<{ current: string; favorite: string[]; variant?: string }>({
    current: props.empty
      ? ""
      : props.console
        ? "acme-litellm:claude-opus-5"
        : props.usage
          ? "litellm:claude-opus-5"
          : "opencode:claude-opus-5-5",
    favorite: props.many
      ? ["anthropic:claude-sonnet-5", "zeta:zz-model-24"]
      : props.favorite
        ? ["anthropic:claude-sonnet-5"]
        : [],
  })

  const find = (key: string) => all.find((model) => keyOf(model) === key)

  const selection = {
    ready: Object.assign(() => true, { promise: undefined }),
    key: () => {
      const item = find(store.current)

      return item ? { providerID: item.provider.id, modelID: item.id } : undefined
    },
    current: () => find(store.current),
    recent: () => (props.favorite ? [find(store.current)].filter((model) => !!model) : []),
    favorite: {
      list: () => store.favorite.flatMap((key) => find(key) ?? []),
      toggle: (key: { providerID: string; modelID: string }) => {
        const id = `${key.providerID}:${key.modelID}`

        setStore("favorite", (ids) => (ids.includes(id) ? ids.filter((entry) => entry !== id) : [id, ...ids]))
      },
    },
    list: () => (props.empty ? [] : all),
    cycle() {},
    set: (key: { providerID: string; modelID: string } | undefined) => {
      if (key) setStore("current", `${key.providerID}:${key.modelID}`)
    },
    visible: () => true,
    setVisibility() {},
    variant: {
      configured: () => undefined,
      current: () => store.variant,
      list: () => Object.keys(find(store.current)?.variants ?? {}),
      set: (variant: string | undefined) => setStore("variant", variant),
      cycle() {},
    },
  } satisfies ModelSelection

  const open = () => void dialog.show(() => <DialogSelectModel model={selection} provider={props.provider} />)

  onMount(open)

  return (
    <div class="flex min-h-[280px] items-end justify-center">
      <Button variant="ghost-muted" onClick={open}>
        {find(store.current)?.name ?? "Select model"}
      </Button>
    </div>
  )
}

export default {
  title: "App/Dialogs/Model Selector",
  id: "app-dialog-model-selector",
}

export const Dialog = {
  render: () => (
    <DialogLabRuntime>
      <SelectorLab />
    </DialogLabRuntime>
  ),
}

export const Favorites = {
  render: () => (
    <DialogLabRuntime>
      <SelectorLab favorite />
    </DialogLabRuntime>
  ),
}

export const LongList = {
  render: () => (
    <DialogLabRuntime>
      <SelectorLab many />
    </DialogLabRuntime>
  ),
}

export const ProviderOnly = {
  render: () => (
    <DialogLabRuntime>
      <SelectorLab provider="opencode" />
    </DialogLabRuntime>
  ),
}

export const NoModels = {
  render: () => (
    <DialogLabRuntime>
      <SelectorLab empty />
    </DialogLabRuntime>
  ),
}

/** Signed in to a Console workspace with Go, with another OpenCode account to switch to. */
export const Workspace = {
  render: () => (
    <DialogLabRuntime integrations={consoleAccounts("Personal", "Acme")}>
      <SelectorLab workspace />
    </DialogLabRuntime>
  ),
}

/** One sign-in account still opens the menu, to add or manage accounts. */
export const WorkspaceOneAccount = {
  render: () => (
    <DialogLabRuntime integrations={consoleAccounts("Personal")}>
      <SelectorLab workspace />
    </DialogLabRuntime>
  ),
}

/** The workspace's Go usage beside its accounts: the highest window, here the weekly one, names the meter. */
export const WorkspaceGoUsage = {
  render: () => (
    <DialogLabRuntime integrations={consoleAccounts("Personal", "Acme")} usageLimits={goUsage([35, 62, 41])}>
      <SelectorLab workspace />
    </DialogLabRuntime>
  ),
}

/** Go's 5-hour limit is reached: the meter says when Go serves requests again. */
export const WorkspaceGoLimited = {
  render: () => (
    <DialogLabRuntime integrations={consoleAccounts("Personal")} usageLimits={goUsage([100, 78, 52], true)}>
      <SelectorLab workspace />
    </DialogLabRuntime>
  ),
}

/** POC: every provider that reports usage gets the Go meter on its header, windows or budgets alike. */
export const ProviderUsage = {
  render: () => (
    <DialogLabRuntime usageAccounts={allAccounts()}>
      <SelectorLab usage />
    </DialogLabRuntime>
  ),
}

/** POC: LiteLLM behind the Console workspace, its meter reading Console's budgets and the gateway key's together. */
export const ProviderUsageViaConsole = {
  render: () => (
    <DialogLabRuntime usageAccounts={[viaConsole(), fixtures.go()]}>
      <SelectorLab console />
    </DialogLabRuntime>
  ),
}
