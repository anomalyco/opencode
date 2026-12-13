import { Badge } from "@opencode/ui/badge"
import { useI18n } from "@opencode/ui/context/i18n"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { getFilename } from "@opencode/util/path"
import { Predicate } from "effect"
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js"
import { BasicTool } from "../../components/basic-tool"
import { ConsoleCopy, toolInput, type ToolProps } from "../../tools/tool-renderer"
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

function isShortPrimitive(value: unknown): value is string | number | boolean | null {
  if (value === null || Predicate.isNumber(value) || Predicate.isBoolean(value)) return true

  return Predicate.isString(value) && !value.includes("\n") && value.length <= 32
}

type InlinePreview = { text: string; truncated: boolean }

type ToolArgEntry = { readonly key: string; readonly value: unknown }

function scalarKind(entry: ToolArgEntry): "null" | "boolean" | "number" | "string" {
  if (entry.value === null) return "null"

  if (Predicate.isBoolean(entry.value)) return "boolean"

  if (Predicate.isNumber(entry.value)) return "number"

  return "string"
}

function inlineValuePreview(entry: ToolArgEntry): InlinePreview {
  const value = entry.value

  if (value === null) return { text: "null", truncated: false }

  if (Predicate.isBoolean(value) || Predicate.isNumber(value)) return { text: String(value), truncated: false }

  if (Predicate.isString(value)) {
    const multiline = value.includes("\n")
    const single = value.replace(/\s+/g, " ").trim()
    const clipped = single.length > 32 ? `${single.slice(0, 31)}…` : single

    return { text: JSON.stringify(clipped), truncated: multiline || single.length > 32 }
  }

  if (Array.isArray(value)) {
    if (value.length === 0) return { text: "[]", truncated: false }

    if (value.length <= 3 && value.every((item) => isShortPrimitive(item))) {
      const joined = value.map((item) => (Predicate.isString(item) ? JSON.stringify(item) : String(item))).join(", ")

      if (joined.length <= 30) return { text: `[${joined}]`, truncated: false }
    }

    return { text: `[…${value.length}]`, truncated: true }
  }

  if (Predicate.isObject(value)) {
    const count = Object.keys(value).length

    return count === 0 ? { text: "{}", truncated: false } : { text: "{…}", truncated: true }
  }

  return { text: String(value), truncated: false }
}

const overflowListeners = new WeakMap<Element, (overflows: boolean) => void>()

let sharedOverflowObserver: ResizeObserver | undefined

function overflowObserver() {
  if (sharedOverflowObserver || typeof ResizeObserver === "undefined") return sharedOverflowObserver
  sharedOverflowObserver = new ResizeObserver((entries) => {
    // Batch all layout reads before notifying listeners so one row's update never forces another row to reflow.
    const updates = entries.flatMap((entry) => {
      const listener = overflowListeners.get(entry.target)

      if (!listener) return []

      return [[listener, entry.target.scrollWidth > entry.target.clientWidth + 1] as const]
    })

    updates.forEach(([listener, value]) => listener(value))
  })

  return sharedOverflowObserver
}

function observeInlineOverflow(el: Element, listener: (overflows: boolean) => void) {
  const observer = overflowObserver()

  if (!observer) return () => {}

  overflowListeners.set(el, listener)
  observer.observe(el)

  return () => {
    overflowListeners.delete(el)
    observer.unobserve(el)
  }
}

function isPrimitiveArray(value: unknown): value is (string | number | boolean)[] {
  return (
    Array.isArray(value) &&
    value.length > 0 &&
    value.length <= 8 &&
    value.every((item) => Predicate.isString(item) || Predicate.isNumber(item) || Predicate.isBoolean(item))
  )
}

/**
 * An arbitrary / MCP namespaced tool call (e.g. `figma.get_frame`, `agent-canvas.add_images`).
 * Shows short primitive args inline with zero chrome; expands into a structured parameter card
 * only when args overflow, span multiple lines, or contain nested structures.
 */
export function McpTool(props: ToolProps) {
  const i18n = useI18n()
  const pending = () => props.status === "streaming" || props.status === "running"
  const split = createMemo(() => splitToolNamespace(props.tool))
  const repeat = createMemo(() => repeatCountOf(props.metadata))
  const entries = createMemo(() => Object.entries(props.input ?? {}))

  const inlineEntries = createMemo(() =>
    entries().map(([key, value]) => {
      const preview = inlineValuePreview({ key, value })

      return { key, preview: preview.text, truncated: preview.truncated }
    }),
  )

  const dataHidden = createMemo(() => inlineEntries().length > 3 || inlineEntries().some((entry) => entry.truncated))

  const [argsRef, setArgsRef] = createSignal<HTMLSpanElement | undefined>()
  const [overflows, setOverflows] = createSignal(false)

  createEffect(() => {
    const el = argsRef()

    if (!el || dataHidden() || inlineEntries().length === 0) return
    const stop = observeInlineOverflow(el, setOverflows)
    onCleanup(stop)
  })

  const expandable = createMemo(() => entries().length > 0 && (dataHidden() || overflows()))

  const rawJson = createMemo(() => JSON.stringify(props.input ?? {}, null, 2))

  return (
    <BasicTool
      {...props}
      icon="glasses"
      rail={false}
      compact
      hasContent={expandable()}
      trigger={(open) => (
        <div data-slot="basic-tool-tool-info-structured">
          <div data-slot="basic-tool-tool-info-main">
            <span data-slot="basic-tool-tool-title">
              <TextShimmer text={i18n.t("ui.timeline.codemode.called")} active={pending()} />
            </span>
            <Show when={split()}>
              <NamespaceChip name={props.tool} />
            </Show>
            <Show when={inlineEntries().length > 0 && !(expandable() && open())}>
              <span ref={setArgsRef} data-slot="codemode-inline-args" dir="ltr">
                <span data-slot="codemode-inline-arg-punct">(</span>
                <For each={inlineEntries().slice(0, 3)}>
                  {(entry, index) => (
                    <>
                      <Show when={index() > 0}>
                        <span data-slot="codemode-inline-arg-punct">, </span>
                      </Show>
                      <span data-slot="codemode-inline-arg">
                        <span data-slot="codemode-inline-arg-key">{entry.key}</span>
                        <span data-slot="codemode-inline-arg-punct">: </span>
                        <span data-slot="codemode-inline-arg-val">{entry.preview}</span>
                      </span>
                    </>
                  )}
                </For>
                <Show when={inlineEntries().length > 3}>
                  <span data-slot="codemode-inline-arg-punct">, …</span>
                </Show>
                <span data-slot="codemode-inline-arg-punct">)</span>
              </span>
            </Show>
            <RepeatBadge count={repeat()} />
          </div>
        </div>
      )}
    >
      <Show when={expandable()}>
        <div data-component="codemode-params-card" dir="ltr">
          <div data-slot="codemode-params-copy">
            <ConsoleCopy text={rawJson()} label={i18n.t("ui.message.copy")} />
          </div>
          <dl data-slot="codemode-params-grid">
            <For each={entries()}>
              {([key, value]) => (
                <>
                  <dt data-slot="codemode-params-key">{key}</dt>
                  <dd data-slot="codemode-params-val">
                    <Show
                      when={isPrimitiveArray(value) ? value : undefined}
                      fallback={
                        <Show
                          when={Array.isArray(value) || Predicate.isObject(value)}
                          fallback={
                            <span data-slot="codemode-params-scalar" data-kind={scalarKind({ key, value })}>
                              {value === null ? "null" : String(value)}
                            </span>
                          }
                        >
                          <pre data-slot="codemode-params-json">
                            <code>{JSON.stringify(value, null, 2)}</code>
                          </pre>
                        </Show>
                      }
                    >
                      {(items) => (
                        <span data-slot="codemode-params-pills">
                          <For each={items()}>
                            {(item) => <span data-slot="codemode-params-pill">{String(item)}</span>}
                          </For>
                        </span>
                      )}
                    </Show>
                  </dd>
                </>
              )}
            </For>
          </dl>
        </div>
      </Show>
    </BasicTool>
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
          <Show when={props.action}>{(action) => <span data-slot="basic-tool-action">{action()}</span>}</Show>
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
          <Show when={props.action}>{(action) => <span data-slot="basic-tool-action">{action()}</span>}</Show>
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
            <Show when={subtitle()}>{(value) => <span data-slot="basic-tool-tool-subtitle">{value()}</span>}</Show>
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
            <For each={args()}>{(arg) => <span data-slot="basic-tool-tool-arg">{arg}</span>}</For>
            <RepeatBadge count={repeat()} />
          </div>
        </div>
      }
    />
  )
}
