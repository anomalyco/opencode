import { codeToHtml, isSupportedLanguage } from "@pierre/highlights"
import { OpenCodeTheme } from "@opencode/ui/context/highlight-theme"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { createMemo, createSignal, onCleanup, Show, type JSX } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import "./automations.css"

const decoder = new TextDecoder()

export function HighlightedCode(props: { code: string; lang: string; class?: string }) {
  const html = createMemo(() =>
    decoder.decode(
      codeToHtml(props.code, {
        lang: isSupportedLanguage(props.lang) ? props.lang : "text",
        theme: OpenCodeTheme,
      }),
    ),
  )

  return (
    <div
      data-scrollable
      dir="ltr"
      class={`automations-code max-h-64 overflow-auto px-3.5 py-[10px] pe-10 font-mono text-[12px] leading-5 text-v2-text-text-base select-text ${props.class ?? ""}`}
      // SAFETY: codeToHtml escapes all source characters and emits only highlighted token spans.
      innerHTML={html()}
    />
  )
}

/**
 * 1-line text is 20px tall + 10px vertical padding = 40px.
 * A 24px copy button at top-2 end-2 sits 8px from top, bottom, and right (equally spaced on 1 line, top-anchored on multi-line).
 */
export function CodeSurface(props: { copyText: string; children: JSX.Element }) {
  return (
    <div class="group/block relative overflow-hidden rounded-[6px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-layer-01">
      <CopyButton
        text={props.copyText}
        class="absolute top-2 end-2 z-10 bg-v2-background-bg-layer-01/85 opacity-60 backdrop-blur-[2px] transition-opacity group-hover/block:opacity-100 hover:opacity-100 focus-visible:opacity-100"
      />
      {props.children}
    </div>
  )
}

export function CopyButton(props: { text: string; class?: string }) {
  const language = useLanguage()
  const platform = usePlatform()
  const [copied, setCopied] = createSignal(false)
  let timer: ReturnType<typeof setTimeout> | undefined

  onCleanup(() => clearTimeout(timer))

  const copy = async () => {
    const write = platform.writeClipboardText
      ? platform.writeClipboardText(props.text)
      : navigator.clipboard?.writeText(props.text)

    if (!write) return
    await write.catch(() => undefined)
    setCopied(true)
    clearTimeout(timer)
    timer = setTimeout(() => setCopied(false), 1600)
  }

  return (
    <Tooltip placement="top" value={language.t(copied() ? "automations.copied" : "automations.copy")}>
      <button
        type="button"
        aria-label={language.t(copied() ? "automations.copied" : "automations.copy")}
        onClick={() => void copy()}
        class={`inline-flex size-6 shrink-0 items-center justify-center rounded-[5px] text-v2-icon-icon-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-v2-border-border-focus ${props.class ?? ""}`}
      >
        <Show when={copied()} fallback={<Icon name="copy" size="small" />}>
          <Icon name="check" size="small" class="text-v2-state-fg-success" />
        </Show>
      </button>
    </Tooltip>
  )
}

export function CopyPathButton(props: { path: string }) {
  const language = useLanguage()
  const platform = usePlatform()
  const [copied, setCopied] = createSignal(false)
  let timer: ReturnType<typeof setTimeout> | undefined

  onCleanup(() => clearTimeout(timer))

  const copy = async () => {
    const write = platform.writeClipboardText
      ? platform.writeClipboardText(props.path)
      : navigator.clipboard?.writeText(props.path)

    if (!write) return
    await write.catch(() => undefined)
    setCopied(true)
    clearTimeout(timer)
    timer = setTimeout(() => setCopied(false), 1600)
  }

  return (
    <Tooltip placement="top" value={language.t(copied() ? "automations.copied" : "automations.copy")} class="max-w-full">
      <button
        type="button"
        onClick={() => void copy()}
        class="group/path -ms-1.5 inline-flex max-w-full items-center gap-1.5 rounded-[5px] px-1.5 py-0.5 text-start transition-colors hover:bg-v2-overlay-simple-overlay-hover focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-v2-border-border-focus"
      >
        <bdi dir="ltr" class="min-w-0 break-words font-mono text-[12px] leading-5 text-v2-text-text-muted group-hover/path:text-v2-text-text-base">
          {props.path}
        </bdi>
        <span
          class="inline-flex size-4 shrink-0 items-center justify-center text-v2-icon-icon-muted transition-opacity"
          classList={{
            "opacity-100": copied(),
            "opacity-0 group-hover/path:opacity-100 group-focus-visible/path:opacity-100": !copied(),
          }}
        >
          <Show when={copied()} fallback={<Icon name="copy" size="small" />}>
            <Icon name="check" size="small" class="text-v2-state-fg-success" />
          </Show>
        </span>
      </button>
    </Tooltip>
  )
}
