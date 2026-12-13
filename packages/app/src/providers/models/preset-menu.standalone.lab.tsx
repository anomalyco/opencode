import { onMount } from "solid-js"
import { createStore } from "solid-js/store"
import { DialogLabRuntime } from "@/lab/dialog-runtime"
import { ModelPresetControl } from "./preset-menu"
import { useModelPresets } from "./preset-store"
import type { Preset, Speed } from "./presets"
import type { ModelSelection } from "./selection"

type LabModel = NonNullable<ReturnType<ModelSelection["current"]>>

type Provider = { id: string; name: string; integrationID?: string }

const variants = (...names: string[]) => Object.fromEntries(names.map((name) => [name, {}]))

// Promotions as models.dev lists them, for this lab's dates: a week of free GLM on Go, and ultrafast's introductory
// price on GPT-6.2 Sol.
const promotions = new Map([
  ["opencode-go:glm-5.3", { factor: 0, until: "2026-12-14" }],
  ["opencode:gemini-4-neon", { factor: 0.5, until: "2027-01-01" }],
])

function makeModel(input: {
  id: string
  name: string
  family: string
  provider: Provider
  cost?: [number, number]
  variants?: string[]
}): LabModel {
  return {
    id: input.id,
    providerID: input.provider.id,
    api: {
      id: input.id,
      url: `https://api.${input.provider.id}.example/v1`,
      npm: `@opencode/ai/providers/${input.provider.id}`,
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
    cost: { input: input.cost?.[0] ?? 0, output: input.cost?.[1] ?? 0, cache: { read: 0, write: 0 } },
    limit: { context: 200_000, output: 64_000 },
    status: "active",
    options: {},
    headers: {},
    release_date: "2026-09-01",
    variants: variants(...(input.variants ?? [])),
    provider: { ...input.provider, source: "custom", env: [], options: {}, models: {} },
    promotion: promotions.get(`${input.provider.id}:${input.id}`),
    latest: false,
  }
}

const claudeAgent: Provider = { id: "claude-agent", name: "Claude Agent" }

const openai: Provider = { id: "openai", name: "OpenAI" }

const anthropic: Provider = { id: "anthropic", name: "Anthropic" }

const go: Provider = { id: "opencode-go", name: "Personal / OpenCode Go", integrationID: "opencode" }

const consoleProvider: Provider = { id: "opencode", name: "Personal / OpenCode API", integrationID: "opencode" }

// Other providers a Console workspace serves through the same credits.
const zai: Provider = { id: "console-z-ai", name: "Personal / Z.AI", integrationID: "opencode" }

const fireworks: Provider = { id: "console-fireworks-ai", name: "Personal / Fireworks AI", integrationID: "opencode" }

const efforts = ["low", "medium", "high", "xhigh", "max"]

const goModels = [
  makeModel({ id: "kimi-k3", name: "Kimi K3", family: "kimi", provider: go, cost: [1, 3], variants: ["none", "high"] }),
  makeModel({
    id: "deepseek-v4.1-flash",
    name: "DeepSeek V4.1 Flash",
    family: "deepseek",
    provider: go,
    cost: [1, 3],
    variants: ["low", "high", "max"],
  }),
  makeModel({ id: "glm-5.3", name: "GLM-5.3", family: "glm", provider: go, cost: [1, 3], variants: ["none", "high"] }),
  makeModel({
    id: "qwen-4-max",
    name: "Qwen 4 Max",
    family: "qwen",
    provider: go,
    cost: [1, 3],
    variants: ["none", "high"],
  }),
]

const consoleModels = [
  makeModel({
    id: "claude-opus-5-5",
    name: "Claude Opus 5.5",
    family: "claude-opus",
    provider: consoleProvider,
    cost: [5, 25],
    variants: efforts,
  }),
  makeModel({
    id: "gemini-4-neon",
    name: "Gemini 4 Neon",
    family: "gemini",
    provider: consoleProvider,
    cost: [2.5, 15],
    variants: ["low", "medium", "high"],
  }),
  makeModel({
    id: "gpt-6.2-sol",
    name: "GPT-6.2 Sol",
    family: "gpt",
    provider: consoleProvider,
    cost: [2, 12],
    variants: efforts,
  }),
  makeModel({ id: "big-pickle", name: "Big Pickle", family: "pickle", provider: consoleProvider }),
  makeModel({
    id: "glm-5.3",
    name: "GLM-5.3",
    family: "glm",
    provider: consoleProvider,
    cost: [1, 3],
    variants: ["low", "high", "max"],
  }),
  makeModel({
    id: "glm-5.4",
    name: "GLM-5.4",
    family: "glm",
    provider: zai,
    cost: [1, 3],
    variants: ["low", "high", "max"],
  }),
  makeModel({
    id: "glm-5p3-flex",
    name: "GLM 5.3 Flex",
    family: "glm",
    provider: fireworks,
    cost: [0.5, 1.5],
    variants: ["low", "high"],
  }),
]

const every = [
  makeModel({
    id: "claude-opus-5-5",
    name: "Claude Opus 5.5",
    family: "claude-opus",
    provider: claudeAgent,
    variants: efforts,
  }),
  makeModel({
    id: "claude-fable-5-2",
    name: "Claude Fable 5.2",
    family: "claude-fable",
    provider: claudeAgent,
    variants: efforts,
  }),
  makeModel({
    id: "gpt-6.2-sol",
    name: "GPT-6.2 Sol",
    family: "gpt",
    provider: openai,
    cost: [2, 12],
    variants: efforts,
  }),
  makeModel({
    id: "gpt-6-luna",
    name: "GPT-6 Luna",
    family: "gpt",
    provider: openai,
    cost: [0.2, 1.2],
    variants: ["low", "medium", "high"],
  }),
  ...goModels,
  ...consoleModels,
  makeModel({
    id: "claude-opus-5-5",
    name: "Claude Opus 5.5",
    family: "claude-opus",
    provider: anthropic,
    cost: [5, 25],
    variants: efforts,
  }),
]

// A Console catalog as it is served: the favorites share five levels, other models add None and Minimal.
const favoriteModels = [
  makeModel({
    id: "claude-fable-5-2",
    name: "Claude Fable 5.2",
    family: "claude-fable",
    provider: consoleProvider,
    cost: [8, 40],
    variants: efforts,
  }),
  makeModel({
    id: "claude-opus-5-5",
    name: "Claude Opus 5.5",
    family: "claude-opus",
    provider: consoleProvider,
    cost: [4, 20],
    variants: efforts,
  }),
  makeModel({
    id: "gemini-4-neon",
    name: "Gemini 4 Neon",
    family: "gemini",
    provider: consoleProvider,
    cost: [3, 15],
    variants: ["low", "medium", "high", "xhigh"],
  }),
  makeModel({
    id: "claude-haiku-5-5",
    name: "Claude Haiku 5.5",
    family: "claude-haiku",
    provider: consoleProvider,
    cost: [1, 5],
    variants: ["none", ...efforts],
  }),
  makeModel({
    id: "gpt-5-nano",
    name: "GPT-5 Nano",
    family: "gpt-nano",
    provider: consoleProvider,
    cost: [0.05, 0.4],
    variants: ["minimal", "low", "medium", "high"],
  }),
]

// The speeds each model is served at, as models.dev lists them for OpenCode's models, priced against the standard speed.
const fast = { id: "fast", faster: true, factor: 2 }

const flex = { id: "flex", faster: false, factor: 0.5 }

const ultrafast = { id: "ultrafast", faster: true, factor: 6 }

const speeds = new Map<string, readonly Speed[]>([
  ["claude-agent:opus", [fast]],
  ["claude-agent:fable", [fast]],
  ["claude-agent:claude-opus-5-5", [fast]],
  ["openai:gpt-6.2-sol", [flex, fast]],
  ["opencode:gpt-6.2-sol", [fast, { ...ultrafast, promotion: { factor: 0.5, until: "2027-03-01" } }]],
  ["opencode:gpt-6.1-sol", [flex, fast, ultrafast]],
  ["opencode:gpt-6-luna", [flex, fast]],
  ["opencode:gpt-5-nano", [flex]],
  ["opencode:claude-opus-5-5", [fast]],
  ["opencode:claude-fable-5-2", [fast]],
])

const keyOf = (model: LabModel) => `${model.provider.id}:${model.id}`

// Signed in to OpenAI with a ChatGPT plan, so its models are covered by a subscription.
const chatgpt = [
  {
    id: "openai",
    name: "OpenAI",
    methods: [{ type: "oauth" as const, id: "chatgpt", label: "ChatGPT" }],
    connections: [{ type: "credential" as const, id: "cred_chatgpt", method: "oauth" as const, label: "ChatGPT" }],
  },
]

function PresetLab(props: {
  models: LabModel[]
  current: string
  recent: string[]
  /** Presets as saved, for a scenario that needs speeds on them; else the recent models. */
  presets?: Preset[]
  /** Models starred in the model dialog only, as saved there: "…-fast" for a model starred at fast. */
  favorites?: string[]
}) {
  const [store, setStore] = createStore<{
    current: string
    variant: Record<string, string | undefined>
    speed: Record<string, string | undefined>
    recent: string[]
    favorites: string[]
  }>({
    current: props.current,
    // The efforts last used with each model, as your favorites are stored.
    variant: {
      "claude-agent:claude-opus-5-5": "high",
      "claude-agent:opus": "high",
      "claude-agent:fable": "medium",
      "opencode-go:deepseek-v4.1-flash": "high",
      "openai:gpt-6.2-sol": "medium",
      "opencode-go:kimi-k3": "high",
      "opencode:claude-fable-5-2": "medium",
      "opencode:claude-opus-5-5": "medium",
      "opencode:gemini-4-neon": "high",
      "opencode:gpt-6.1-sol": "medium",
    },
    speed: { "opencode:gpt-6.1-sol": "flex", "claude-agent:opus": "fast" },
    recent: props.recent,
    // The starred models, at their standard speed, as the app keeps them.
    favorites: [
      ...(props.presets?.map((preset) => `${preset.providerID}:${preset.modelID}`) ?? props.recent),
      ...(props.favorites ?? []),
    ],
  })

  // Each visit starts from the scenario's presets, or its recent models at the efforts last used with them.
  const presets = useModelPresets()
  onMount(() =>
    presets.save(
      props.presets ??
        props.recent.map((key) => {
          const [providerID = "", modelID = ""] = key.split(":")

          return { providerID, modelID, variant: store.variant[key], speed: store.speed[key] }
        }),
    ),
  )

  const find = (key: string) => props.models.find((model) => keyOf(model) === key)

  const selection = {
    ready: Object.assign(() => true, { promise: undefined }),
    key: () => {
      const item = find(store.current)

      return item ? { providerID: item.provider.id, modelID: item.id } : undefined
    },
    current: () => find(store.current),
    standard: () => find(store.current),
    recent: () => store.recent.map(find),
    favorite: {
      list: () => store.favorites.flatMap((key) => find(key.replace(/-(fast|flex|ultrafast)$/, "")) ?? []),
      toggle: (key: { providerID: string; modelID: string }) => {
        const name = `${key.providerID}:${key.modelID}`

        setStore("favorites", (list) => (list.includes(name) ? list.filter((item) => item !== name) : [name, ...list]))
      },
    },
    list: () => props.models,
    cycle() {},
    set: (key: { providerID: string; modelID: string } | undefined) => {
      if (key) setStore("current", `${key.providerID}:${key.modelID}`)
    },
    visible: () => true,
    setVisibility() {},
    variant: {
      configured: () => undefined,
      current: (key?: { providerID: string; modelID: string }) =>
        store.variant[key ? `${key.providerID}:${key.modelID}` : store.current],
      list: () => Object.keys(find(store.current)?.variants ?? {}),
      set: (variant: string | undefined) => setStore("variant", store.current, variant),
      cycle() {},
    },
    speed: {
      list: () => [...(speeds.get(store.current) ?? [])],
      available: (key: { providerID: string; modelID: string }) => [
        ...(speeds.get(`${key.providerID}:${key.modelID}`) ?? []),
      ],
      favorite: (key: { providerID: string; modelID: string }) =>
        store.favorites
          .find((item) => item.startsWith(`${key.providerID}:${key.modelID}-`))
          ?.split("-")
          .at(-1),
      // "gpt-6.2-sol-fast", saved before speeds were part of their model, is GPT-6.2 Sol at fast.
      resolve: (key: { providerID: string; modelID: string }) => {
        const speed = speeds
          .get(`${key.providerID}:${key.modelID.replace(/-[a-z]+$/, "")}`)
          ?.find((item) => key.modelID.endsWith(`-${item.id}`))

        return speed
          ? { providerID: key.providerID, modelID: key.modelID.slice(0, -speed.id.length - 1), speed: speed.id }
          : { ...key, speed: undefined }
      },
      current: () => store.speed[store.current],
      set: (value: string | undefined) => setStore("speed", store.current, value),
      cycle() {},
    },
  } satisfies ModelSelection

  return (
    <div class="flex min-h-[520px] w-[720px] flex-col justify-end gap-2 p-4">
      <div class="rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3">
        <textarea
          data-component="composer"
          class="h-12 w-full resize-none bg-transparent text-[13px] leading-5 outline-none"
          placeholder="Ask anything"
        />
        <div class="flex items-center gap-1">
          <ModelPresetControl
            model={selection}
            title="Choose model"
            keybind={["⌘", "'"]}
            onClose={() => document.querySelector<HTMLTextAreaElement>('[data-component="composer"]')?.focus()}
          />
        </div>
      </div>
    </div>
  )
}

const mixed = {
  models: every,
  current: "claude-agent:claude-opus-5-5",
  recent: [
    "claude-agent:claude-opus-5-5",
    "openai:gpt-6.2-sol",
    "opencode-go:kimi-k3",
    "opencode:gemini-4-neon",
    "opencode-go:deepseek-v4.1-flash",
  ],
}

// The main case: a Claude plan through Claude Agent and OpenCode Go side by side, presets saved in no particular order.
const agentModels = [
  makeModel({ id: "opus", name: "Claude Opus 5.5", family: "claude-opus", provider: claudeAgent, variants: efforts }),
  makeModel({
    id: "fable",
    name: "Claude Fable 5.2",
    family: "claude-fable",
    provider: claudeAgent,
    variants: efforts,
  }),
  makeModel({
    id: "sonnet",
    name: "Claude Sonnet 5.5",
    family: "claude-sonnet",
    provider: claudeAgent,
    variants: efforts,
  }),
]

const goAndAgent = {
  models: [...agentModels, ...goModels],
  current: "claude-agent:opus",
  recent: [
    "claude-agent:opus",
    "opencode-go:kimi-k3",
    "claude-agent:fable",
    "opencode-go:deepseek-v4.1-flash",
    "opencode-go:glm-5.3",
  ],
}

const favorites = {
  models: favoriteModels,
  current: "opencode:claude-opus-5-5",
  recent: ["opencode:claude-fable-5-2", "opencode:claude-opus-5-5", "opencode:gemini-4-neon"],
}

// OpenCode's models that come at other speeds, beside Claude Agent's Opus with Fast.
const speedModels = [
  ...agentModels,
  makeModel({
    id: "gpt-6.1-sol",
    name: "GPT-6.1 Sol",
    family: "gpt",
    provider: consoleProvider,
    cost: [2, 12],
    variants: efforts,
  }),
  makeModel({
    id: "gpt-6.2-sol",
    name: "GPT-6.2 Sol",
    family: "gpt",
    provider: consoleProvider,
    cost: [2, 12],
    variants: efforts,
  }),
  makeModel({
    id: "gpt-6-luna",
    name: "GPT-6 Luna",
    family: "gpt",
    provider: consoleProvider,
    cost: [0.4, 2],
    variants: ["none", ...efforts],
  }),
  makeModel({
    id: "gpt-5-nano",
    name: "GPT-5 Nano",
    family: "gpt-nano",
    provider: consoleProvider,
    cost: [0.05, 0.4],
    variants: ["minimal", "low", "medium", "high"],
  }),
  ...consoleModels.filter((model) => model.id === "gemini-4-neon"),
]

const speedTiers = {
  models: speedModels,
  current: "opencode:gpt-6.1-sol",
  recent: [],
  // Starred at fast in the model dialog before speeds were part of their model.
  favorites: ["claude-agent:fable-fast"],
  presets: [
    { providerID: "opencode", modelID: "gpt-6.1-sol", variant: "medium", speed: "flex" },
    // Saved before speeds were part of their model: GPT-6.2 Sol at fast.
    { providerID: "opencode", modelID: "gpt-6.2-sol-fast", variant: "high" },
    { providerID: "opencode", modelID: "gpt-6-luna", variant: "low" },
    { providerID: "opencode", modelID: "gpt-5-nano", variant: "low" },
    { providerID: "opencode", modelID: "gemini-4-neon", variant: "high" },
    { providerID: "claude-agent", modelID: "opus", variant: "high", speed: "fast" },
    { providerID: "claude-agent", modelID: "sonnet", variant: "medium" },
  ],
}

const page = (input: Parameters<typeof PresetLab>[0] = mixed) => ({
  render: () => (
    <DialogLabRuntime integrations={chatgpt}>
      <PresetLab {...input} />
    </DialogLabRuntime>
  ),
})

export default {
  title: "App/Composer/Model Presets",
  id: "app-composer-model-presets",
}

/** Claude Agent and OpenCode Go, grouped: which provider each preset runs on is never in doubt. Opus offers Fast. */
export const GoAndClaudeAgent = page(goAndAgent)

/** Every kind of speed: Flex, Fast and Ultrafast on GPT-6.1 Sol, Fast alone on Opus, none on Gemini. */
export const SpeedTiers = page(speedTiers)

/** Four providers, grouped. GPT-6.2 Sol from OpenAI offers Fast and Flex. */
export const Group = page()

/** Three favorites from one provider: no headings. */
export const Favorites = page(favorites)
