import { RGBA, TextAttributes, type BoxRenderable } from "@opentui/core"
import { useTerminalDimensions } from "../../util/terminal-dimensions"
import { createMemo, createSignal, Show } from "solid-js"
import { useData } from "../../context/data"
import { Keymap } from "../../context/keymap"
import { useLocal } from "../../context/local"
import { useLocation } from "../../context/location"
import { useTheme } from "../../context/theme"
import { Locale } from "../../util/locale"
import { stringWidth } from "../../util/string-width"
import { isFreeModel } from "../model-options"

export function PromptMetadataRow(props: {
  mode: "normal" | "shell"
  agent?: string
  auto: boolean
  model: string
  provider: string
  variant?: string
  /** What the workspace's limits leave for the model, once it is running low. */
  limit?: { readonly text: string; readonly danger: boolean }
  muted: boolean
  highlight: RGBA
  agentAlpha: number
  modelAlpha: number
  variantAlpha: number
}) {
  const theme = useTheme()
  const dimensions = useTerminalDimensions()
  const local = useLocal()
  const data = useData()
  const location = useLocation()
  const keymap = Keymap.use()
  // The row's own width once laid out: beside the session tabs the prompt is narrower than the terminal.
  const [measured, setMeasured] = createSignal<number>()
  const free = createMemo(() => {
    const current = local.model.current()
    if (!current || current.providerID !== "opencode") return false
    const model = data.location.model
      .list(location.ref ?? data.location.default())
      ?.find((item) => item.providerID === current.providerID && item.id === current.modelID)
    if (!model || model.name !== props.model || !isFreeModel(model)) return false
    return !/\bfree$/i.test(props.model.trim())
  })
  const openModel = () => {
    if (!local.model.current() || props.model === "No provider selected") {
      keymap.dispatch("provider.connect")
      return
    }
    keymap.dispatch("model.list")
  }
  const layout = createMemo(() => {
    if (props.mode === "shell") return { agent: props.agent ?? "Shell", model: "" }
    return promptMetadataLayout({
      width: measured() ?? Math.max(0, dimensions().width - (dimensions().width < 44 ? 9 : 13)),
      terminalWidth: dimensions().width,
      agent: props.agent ?? "",
      auto: props.auto,
      model: props.model,
      provider: props.provider,
      free: free(),
      variant: props.variant,
      limit: props.limit?.text,
    })
  })

  return (
    <box
      flexDirection="row"
      gap={1}
      flexGrow={1}
      flexShrink={1}
      minWidth={0}
      onSizeChange={function (this: BoxRenderable) {
        setMeasured(this.width)
      }}
    >
      <Show
        when={(props.mode === "shell" || props.agent) && (layout().agent || layout().model)}
        fallback={<box height={1} />}
      >
        <Show when={layout().agent}>
          {(agent) => <text fg={fade(props.highlight, props.agentAlpha)}>{agent()}</text>}
        </Show>
        <Show when={props.mode === "normal" && layout().auto}>
          <text fg={fade(theme.text.muted, props.agentAlpha)}>auto</text>
        </Show>
        <Show when={props.mode === "normal" && layout().model}>
          <box flexDirection="row" gap={1} flexGrow={1} flexShrink={1} minWidth={0}>
            <Show when={layout().agent}>
              <text fg={fade(theme.text.muted, props.modelAlpha)}>·</text>
            </Show>
            <box
              id="prompt.metadata.model"
              flexDirection="row"
              gap={1}
              flexShrink={1}
              minWidth={0}
              onMouseUp={openModel}
            >
              <text
                flexShrink={1}
                minWidth={0}
                wrapMode="none"
                truncate
                fg={fade(props.muted ? theme.text.muted : theme.text.base, props.modelAlpha)}
              >
                {layout().model}
              </text>
              <Show when={layout().provider}>
                {(provider) => (
                  <text flexShrink={0} fg={fade(theme.text.muted, props.modelAlpha)}>
                    {provider()}
                  </text>
                )}
              </Show>
              <Show when={layout().free}>
                <text flexShrink={0} fg={fade(theme.text.muted, props.modelAlpha)}>
                  ·
                </text>
                <text flexShrink={0} fg={fade(theme.text.muted, props.modelAlpha)}>
                  Free
                </text>
              </Show>
            </box>
            <Show when={layout().variant}>
              {(variant) => (
                <>
                  <text flexShrink={0} fg={fade(theme.text.muted, props.variantAlpha)}>
                    ·
                  </text>
                  <text
                    flexShrink={0}
                    fg={fade(theme.text.feedback.warning.base, props.variantAlpha)}
                    attributes={TextAttributes.BOLD}
                  >
                    {variant()}
                  </text>
                </>
              )}
            </Show>
            <Show when={layout().limit ? props.limit : undefined}>
              {(limit) => (
                <text
                  flexShrink={0}
                  marginLeft={1}
                  wrapMode="none"
                  fg={fade(limit().danger ? theme.text.feedback.error.base : theme.text.muted, props.modelAlpha)}
                >
                  {limit().text}
                </text>
              )}
            </Show>
          </box>
        </Show>
      </Show>
    </box>
  )
}

function fade(color: RGBA, alpha: number) {
  return RGBA.fromValues(color.r, color.g, color.b, color.a * alpha)
}

type Layout = {
  agent?: string
  auto?: boolean
  model: string
  provider?: string
  free?: boolean
  variant?: string
  limit?: string
}

function promptMetadataLayout(input: {
  width: number
  terminalWidth: number
  agent: string
  auto?: boolean
  model: string
  provider: string
  free?: boolean
  variant?: string
  limit?: string
}) {
  const agent = input.terminalWidth < 44 ? undefined : input.agent
  const provider = input.terminalWidth < 44 ? "" : input.provider
  const free = input.terminalWidth < 44 ? false : input.free
  const limit = input.limit
  const selection = { variant: input.variant, limit }
  const candidates: Layout[] = [
    { agent, auto: input.auto, model: input.model, provider, free, ...selection },
    { agent, auto: input.auto, model: input.model, provider, ...selection },
    { agent, model: input.model, provider, ...selection },
    { agent, model: input.model, ...selection },
  ]
  const fit = candidates.find((candidate) => stringWidth(text(candidate)) <= input.width)
  if (fit) return fit

  const prefix = agent ? `${agent} · ` : ""
  const suffix = `${input.variant ? ` · ${input.variant}` : ""}${limit ? `  ${limit}` : ""}`
  return {
    agent,
    model: Locale.truncateWidth(
      input.model,
      Math.max(9, input.width - stringWidth(prefix) - stringWidth(suffix)),
    ).replace(/\s+…$/, "…"),
    ...selection,
  }
}

function text(input: Layout) {
  return [
    ...(input.agent ? [input.agent] : []),
    ...(input.auto ? ["auto"] : []),
    ...(input.model ? [...(input.agent ? ["·"] : []), input.model] : []),
    ...(input.provider ? [input.provider] : []),
    ...(input.free ? ["·", "Free"] : []),
    ...(input.variant ? ["·", input.variant] : []),
    ...(input.limit ? [` ${input.limit}`] : []),
  ].join(" ")
}
