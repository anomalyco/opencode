import { Badge } from "@opencode/ui/badge"
import { useI18n } from "@opencode/ui/context/i18n"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { Predicate } from "effect"
import { createMemo, Show } from "solid-js"
import { getFilename } from "@opencode/util/path"
import { BasicTool } from "../../components/basic-tool"
import { toolInput, type ToolProps } from "../../tools/tool-renderer"
import { repeatCountOf, splitToolNamespace } from "../codemode"

/** Compact ×N count badge for consecutive identical calls collapsed from a Code Mode loop. */
export function RepeatBadge(props: { count?: number }) {
  const i18n = useI18n()

  return (
    <Show when={props.count && props.count > 1 ? props.count : undefined}>
      {(count) => (
        <Badge data-slot="codemode-repeat-badge">
          {i18n.t("ui.timeline.codemode.repeatCount", { count: count() })}
        </Badge>
      )}
    </Show>
  )
}

/** Inline monospace chip showing a raw MCP / arbitrary tool namespace (e.g. `figma`, `agent-canvas`). */
export function NamespaceChip(props: { name: string }) {
  return <code data-slot="codemode-namespace-chip">{props.name}</code>
}

/**
 * An arbitrary / MCP namespaced tool call (e.g. `figma.get_frame`, `agent-canvas.add_images`).
 * Renders the raw namespace inside a subtle mono chip with no English humanization heuristics.
 */
export function McpTool(props: ToolProps) {
  const i18n = useI18n()
  const pending = () => props.status === "streaming" || props.status === "running"
  const split = createMemo(() => splitToolNamespace(props.tool))
  const repeat = createMemo(() => repeatCountOf(props.metadata))

  return (
    <BasicTool
      {...props}
      icon="glasses"
      compact
      hasContent={false}
      trigger={
        <div data-slot="basic-tool-tool-info-structured">
          <div data-slot="basic-tool-tool-info-main">
            <span data-slot="basic-tool-tool-title">
              <TextShimmer text={i18n.t("ui.timeline.activity.used")} active={pending()} />
            </span>
            <Show when={split()}>
              {(value) => (
                <>
                  <NamespaceChip name={value().namespace} />
                  <span data-slot="basic-tool-tool-subtitle">{value().method}</span>
                </>
              )}
            </Show>
            <RepeatBadge count={repeat()} />
          </div>
        </div>
      }
    />
  )
}

/**
 * Code Mode `search()` catalog discovery call, styled like the `Loaded skill` row:
 * `Loaded <namespace> tools` when filtering by namespace, or `Searched tools <query>`.
 */
export function CodeModeSearchTool(props: ToolProps) {
  const i18n = useI18n()
  const pending = () => props.status === "streaming" || props.status === "running"
  const repeat = createMemo(() => repeatCountOf(props.metadata))

  const namespace = createMemo(() => {
    const value = props.input.namespace

    return Predicate.isString(value) && value.trim() ? value.trim() : undefined
  })

  const query = createMemo(() => {
    const value = props.input.query

    return Predicate.isString(value) && value.trim() ? value.trim() : undefined
  })

  const marker = "__OPENCODE_LOADED_TOOLS__"
  const loadedParts = createMemo(() => i18n.t("ui.timeline.codemode.loadedTools", { name: marker }).split(marker))

  return (
    <Show
      when={namespace()}
      fallback={
        <div
          data-component="tool-loaded-item"
          aria-label={
            query()
              ? `${i18n.t("ui.timeline.codemode.searchedTools")} ${query()}`
              : i18n.t("ui.timeline.codemode.searchedTools")
          }
        >
          <span data-slot="tool-loaded-label" aria-hidden="true">
            <TextShimmer as="span" text={i18n.t("ui.timeline.codemode.searchedTools")} active={pending()} />
          </span>
          <Show when={query()}>
            {(value) => (
              <span data-slot="tool-loaded-value" aria-hidden="true">
                {value()}
              </span>
            )}
          </Show>
          <RepeatBadge count={repeat()} />
        </div>
      }
    >
      {(name) => (
        <div
          data-component="tool-loaded-item"
          aria-label={i18n.t("ui.timeline.codemode.loadedTools", { name: name() })}
        >
          <span data-slot="tool-loaded-label" aria-hidden="true">
            {loadedParts()[0]?.trim()}
          </span>
          <span data-slot="tool-loaded-value" aria-hidden="true">
            <TextShimmer as="span" text={name()} active={pending()} />
          </span>
          <Show when={loadedParts()[1]?.trim()}>
            {(suffix) => (
              <span data-slot="tool-loaded-kind" aria-hidden="true">
                {suffix()}
              </span>
            )}
          </Show>
          <RepeatBadge count={repeat()} />
        </div>
      )}
    </Show>
  )
}

/** Code Mode `llm()` call: a simple one-line model call row showing `label` if present. */
export function CodeModeLlmTool(props: ToolProps) {
  const i18n = useI18n()
  const pending = () => props.status === "streaming" || props.status === "running"
  const repeat = createMemo(() => repeatCountOf(props.metadata))

  const subtitle = createMemo(() => {
    const label = props.input.label

    if (Predicate.isString(label) && label.trim()) return label.trim()
    const model = props.input.model

    if (Predicate.isString(model) && model.trim()) return model.trim()
    const prompt = props.input.prompt

    if (Predicate.isString(prompt) && prompt.trim()) {
      const line = prompt.trim().split("\n")[0]?.trim() ?? ""

      return line.length > 100 ? `${line.slice(0, 99)}…` : line
    }

    return undefined
  })

  return (
    <BasicTool
      {...props}
      icon="glasses"
      compact
      hasContent={false}
      trigger={
        <div data-slot="basic-tool-tool-info-structured">
          <div data-slot="basic-tool-tool-info-main">
            <span data-slot="basic-tool-tool-title">
              <TextShimmer text={i18n.t("ui.timeline.codemode.modelCall")} active={pending()} />
            </span>
            <Show when={subtitle()}>
              {(value) => <span data-slot="basic-tool-tool-subtitle">{value()}</span>}
            </Show>
            <RepeatBadge count={repeat()} />
          </div>
        </div>
      }
    />
  )
}

/** A repeated `read` call collapsed from a Code Mode loop (e.g. `Read app.ts limit=2 ×60`). */
export function RepeatedReadTool(props: ToolProps) {
  const i18n = useI18n()
  const pending = () => props.status === "streaming" || props.status === "running"
  const input = createMemo(() => toolInput(props.input))
  const repeat = createMemo(() => repeatCountOf(props.metadata))

  const args = createMemo(() => {
    const result: string[] = []
    if (input().offset !== undefined) result.push(`offset=${input().offset}`)
    if (input().limit !== undefined) result.push(`limit=${input().limit}`)

    return result
  })

  return (
    <BasicTool
      {...props}
      icon="glasses"
      compact
      hasContent={false}
      trigger={
        <div data-slot="basic-tool-tool-info-structured">
          <div data-slot="basic-tool-tool-info-main">
            <span data-slot="basic-tool-tool-title">
              <TextShimmer text={i18n.t("ui.tool.read")} active={pending()} />
            </span>
            <Show when={input().path}>
              {(path) => <span data-slot="basic-tool-tool-subtitle">{getFilename(path())}</span>}
            </Show>
            {args().map((arg) => (
              <span data-slot="basic-tool-tool-arg">{arg}</span>
            ))}
            <RepeatBadge count={repeat()} />
          </div>
        </div>
      }
    />
  )
}
