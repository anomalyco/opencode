import { MouseButton, RGBA, TextAttributes, type BoxRenderable } from "@opentui/core"
import { useTerminalDimensions } from "../../util/terminal-dimensions"
import { createMemo, createSignal, Show } from "solid-js"
import { useTheme } from "../../context/theme"
import { Locale } from "../../util/locale"
import { stringWidth } from "../../util/string-width"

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
  /** Opens the model picker. */
  onModelSelect?: () => void
  /** Cycles the recent models, as the model-cycle keybind does. */
  onModelCycle?: (direction: 1 | -1) => void
  /** Opens the variant picker. */
  onVariantSelect?: () => void
  /** Cycles the model's variants. */
  onVariantCycle?: (direction: 1 | -1) => void
}) {
  const theme = useTheme()
  const dimensions = useTerminalDimensions()
  // The row's own width once laid out: beside the session tabs the prompt is narrower than the terminal.
  const [measured, setMeasured] = createSignal<number>()
  const [modelHovered, setModelHovered] = createSignal(false)
  const [variantHovered, setVariantHovered] = createSignal(false)
  const layout = createMemo(() => {
    if (props.mode === "shell") return { agent: props.agent ?? "Shell", model: "" }
    return promptMetadataLayout({
      width: measured() ?? Math.max(0, dimensions().width - (dimensions().width < 44 ? 9 : 13)),
      terminalWidth: dimensions().width,
      agent: props.agent ?? "",
      auto: props.auto,
      model: props.model,
      provider: props.provider,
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
            <text
              flexShrink={1}
              minWidth={0}
              wrapMode="none"
              truncate
              fg={fade(props.muted ? theme.text.muted : theme.text.base, props.modelAlpha)}
              attributes={modelHovered() ? TextAttributes.UNDERLINE : TextAttributes.NONE}
              onMouseOver={() => setModelHovered(true)}
              onMouseOut={() => setModelHovered(false)}
              onMouseUp={(event) => {
                event.stopPropagation()
                if (event.button !== MouseButton.LEFT) return
                props.onModelSelect?.()
              }}
              onMouseScroll={(event) => {
                event.stopPropagation()
                props.onModelCycle?.(event.scroll?.direction === "up" ? -1 : 1)
              }}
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
            <Show when={layout().variant}>
              {(variant) => (
                <>
                  <text flexShrink={0} fg={fade(theme.text.muted, props.variantAlpha)}>
                    ·
                  </text>
                  <text
                    flexShrink={0}
                    fg={fade(
                      variant() === "default" ? theme.text.muted : theme.text.feedback.warning.base,
                      props.variantAlpha,
                    )}
                    attributes={
                      (variant() === "default" ? TextAttributes.NONE : TextAttributes.BOLD) |
                      (variantHovered() ? TextAttributes.UNDERLINE : TextAttributes.NONE)
                    }
                    onMouseOver={() => setVariantHovered(true)}
                    onMouseOut={() => setVariantHovered(false)}
                    onMouseUp={(event) => {
                      event.stopPropagation()
                      if (event.button !== MouseButton.LEFT) return
                      props.onVariantSelect?.()
                    }}
                    onMouseScroll={(event) => {
                      event.stopPropagation()
                      props.onVariantCycle?.(event.scroll?.direction === "up" ? -1 : 1)
                    }}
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
  variant?: string
  limit?: string
}) {
  const agent = input.terminalWidth < 44 ? undefined : input.agent
  const provider = input.terminalWidth < 44 ? "" : input.provider
  const limit = input.limit
  const selection = { variant: input.variant, limit }
  const candidates: Layout[] = [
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
    ...(input.variant ? ["·", input.variant] : []),
    ...(input.limit ? [` ${input.limit}`] : []),
  ].join(" ")
}
