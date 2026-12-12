import { useI18n } from "@opencode/ui/context/i18n"
import { abort } from "@opencode/util/abort"
import { checksum } from "@opencode/util/encode"
import {
  type ComponentProps,
  createComputed,
  createEffect,
  createMemo,
  createResource,
  createSignal,
  createUniqueId,
  For,
  onCleanup,
  type Setter,
  splitProps,
  untrack,
} from "solid-js"
import { isServer, render } from "solid-js/web"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Tooltip } from "@opencode/ui/tooltip"
import { canReusePendingBlock, completedProjection } from "./markdown-projection"
import type { Block, Projection } from "./markdown-stream"
import {
  disposeMarkdownProjection,
  disposeStreamingCode,
  highlightStreamingCode,
  MarkdownWorkerDisposedError,
  MarkdownWorkerSupersededError,
  MarkdownWorkerUnavailableError,
  projectMarkdown,
} from "./markdown-worker"
import { markdownBlockKey, type MarkdownToken } from "./markdown-worker-protocol"
import { shouldResetCodeTokens, type RenderedCodeState } from "./markdown-code-state"
import {
  getCachedMarkdown,
  enableMarkdownAppLinks,
  getReadyMarkdown,
  renderCachedMarkdown,
  touchCachedMarkdown,
  type MarkdownCacheEntry,
} from "./markdown-cache"
import { inlineCodeKind } from "./markdown-inline-code-kind"
import {
  INITIAL_CODE_DECORATION_STATE,
  transitionCodeDecoration,
  viewCodeDecoration,
  type CodeDecorationEffect,
  type CodeDecorationEvent,
} from "./markdown-code-machine"
import {
  createMarkdownPhaseState,
  DISPOSED_MARKDOWN_PHASE_EVENT,
  INLINE_PATH_CHECK_TIMEOUT_MS,
  markdownMode,
  markdownReady,
  transitionMarkdownPhase,
  type MarkdownPhaseEvent,
} from "./markdown-phase-machine"
import { renderMermaidSvg } from "./markdown-mermaid"
import { createMarkdownRenderer } from "./markdown-solid"
import {
  useMarkdown,
  type MarkdownCodeBlock,
  type MarkdownCodeBlockMatch,
  type MarkdownCodeBlocks,
  type OpenMarkdownLocalFile,
  type ReadMarkdownImage,
  type MarkdownLocalFileExists,
} from "../context/markdown"
import { createMarkdownImages, mediaMentionPath } from "./markdown-image"
import { mediaExperiment } from "../media/experiment"
import { useTurnShownMedia } from "../media/turn-shown"
import { mediaLabels } from "../media/labels"
import { createImagePreview } from "./image-preview"
import { createDiagramPreview } from "./diagram-preview"
import { setupFragmentLinks } from "./markdown-fragment-links"
import { markSessionLinks, sessionReferenceClipboardText, setupSessionLinks } from "./markdown-session-links"
import { markdownClipboardHtml } from "./markdown-clipboard"
import { createCopyFeedback } from "./copy"

type RenderedBlock =
  | (MarkdownCacheEntry & { key: string; mode: Exclude<Block["mode"], "code"> })
  | {
      key: string
      mode: "code"
      raw: string
      hash: string
      language: string
      complete: boolean
      generation: number
      stable: MarkdownToken[]
      unstable: MarkdownToken[]
    }

type RenderResult = {
  text: string
  blocks: RenderedBlock[]
  ready: boolean
  /** Rendered from a live projection, so a stream that ends still waits for its settled render. */
  live?: boolean
}

const renderedCodeTokens = new WeakMap<HTMLDivElement, RenderedCodeState>()

const renderedMarkdown = new WeakMap<
  HTMLDivElement,
  { renderer: ReturnType<typeof createMarkdownRenderer>; raw: string }
>()

type InlineCodeCheck = { pending?: Promise<void>; observer?: IntersectionObserver }

const inlineCodeChecks = new WeakMap<HTMLDivElement, InlineCodeCheck>()

function escape(text: string) {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;")
}

function fallback(markdown: string) {
  return escape(markdown).replace(/\r\n?/g, "\n").replace(/\n/g, "<br>")
}

async function code(text: string, language: string | undefined, key: string, complete = false) {
  try {
    const result = await highlightStreamingCode(key, text, language ?? "text", complete)

    return {
      language: result.language,
      generation: result.generation,
      stable: result.stable,
      unstable: result.unstable,
    }
  } catch (error) {
    if (
      !(error instanceof MarkdownWorkerDisposedError) &&
      !(error instanceof MarkdownWorkerSupersededError) &&
      !(error instanceof MarkdownWorkerUnavailableError)
    )
      console.error("Markdown highlighting worker failed", error)

    const fallbackToken: MarkdownToken = [text, ""]

    return { language: language ?? "text", generation: 0, stable: [], unstable: [fallbackToken] }
  }
}

type CodeLabels = {
  copy: string
  copied: string
  maximize: string
  wrap: string
  unwrap: string
}

type CodeButtonState = {
  setLabels: Setter<CodeLabels>
  /** Only a copy button copies. */
  copy?: (text: string) => void
  dispose: () => void
}

const codeButtonState = new WeakMap<HTMLElement, CodeButtonState>()

const urlPattern = /^https?:\/\/[^\s<>()`"']+$/

function codeUrl(text: string) {
  const href = text.trim().replace(/[),.;!?]+$/, "")

  if (!urlPattern.test(href)) return

  try {
    const url = new URL(href)

    return url.toString()
  } catch {
    return
  }
}

function createCopyButton(labels: CodeLabels) {
  const host = document.createElement("div")
  host.setAttribute("data-slot", "markdown-copy-button")

  const state: Partial<CodeButtonState> = {}

  const dispose = render(() => {
    const [labelState, setLabels] = createSignal(labels, { equals: false })
    const copy = createCopyFeedback()
    state.setLabels = setLabels
    state.copy = copy.copy
    createEffect(() => {
      if (copy.copied()) return host.setAttribute("data-copied", "true")
      host.removeAttribute("data-copied")
    })

    return <MarkdownCopyButton labels={labelState()} copied={copy.copied()} />
  }, host)

  state.dispose = dispose
  // SAFETY: `render` runs its function synchronously, so `setLabels` and `copy` are assigned before this line.
  codeButtonState.set(host, state as CodeButtonState)

  return host
}

function MarkdownCopyButton(props: { labels: CodeLabels; copied: boolean }) {
  const label = () => (props.copied ? props.labels.copied : props.labels.copy)

  return (
    <Tooltip placement="top" value={label()} forceOpen={props.copied || undefined}>
      <IconButton
        type="button"
        size="normal"
        variant="ghost-muted"
        aria-label={label()}
        icon={
          <>
            <Icon name="copy" data-copy-icon />
            <Icon name="check" data-check-icon />
          </>
        }
      />
    </Tooltip>
  )
}

// A block's own wrap choice lives in its `data-wrap`; without one it follows the provider's default.
function createWrapButton(wrapper: HTMLElement, labels: CodeLabels, wrapDefault: () => boolean) {
  const host = document.createElement("div")
  host.setAttribute("data-slot", "markdown-wrap-button")

  const state: Partial<CodeButtonState> = {}

  const dispose = render(() => {
    const [labelState, setLabels] = createSignal(labels, { equals: false })
    const [override, setOverride] = createSignal<boolean>()
    const wrapped = () => override() ?? wrapDefault()
    const label = () => (wrapped() ? labelState().unwrap : labelState().wrap)
    state.setLabels = setLabels

    const toggle = () => {
      const next = !wrapped()
      // Choosing the default again follows the setting from then on.
      const value = next === wrapDefault() ? undefined : next
      setOverride(value)

      if (value === undefined) return delete wrapper.dataset.wrap
      wrapper.dataset.wrap = String(value)
    }

    return (
      <Tooltip placement="top" value={label()}>
        <IconButton
          type="button"
          size="normal"
          variant="ghost-muted"
          aria-label={label()}
          icon={<Icon name="text-wrap" />}
          onClick={toggle}
        />
      </Tooltip>
    )
  }, host)

  state.dispose = dispose
  // SAFETY: `render` runs its function synchronously, so the setter is assigned before this line.
  codeButtonState.set(host, state as CodeButtonState)

  return host
}

function appendCodeButtons(wrapper: HTMLElement, labels: CodeLabels, wrapDefault: () => boolean) {
  const toolbar = document.createElement("div")
  toolbar.setAttribute("data-slot", "markdown-code-toolbar")
  toolbar.append(createWrapButton(wrapper, labels, wrapDefault), createCopyButton(labels))
  wrapper.append(toolbar)
  codeOverflow()?.observe(wrapper)
}

// The wrap button shows only on a block whose lines are wider than the block. Each check measures the blocks unwrapped
// in one synchronous layout and restores them before the observer compares sizes again, so it reports no resize.
let overflowObserver: ResizeObserver | undefined

function codeOverflow() {
  if (typeof ResizeObserver === "undefined") return
  overflowObserver ??= new ResizeObserver((entries) =>
    measureCodeOverflow(entries.map((entry) => entry.target).filter((el) => el instanceof HTMLElement)),
  )

  return overflowObserver
}

function isCodeWrapped(wrapper: HTMLElement) {
  if (wrapper.dataset.wrap === "true") return true

  if (wrapper.dataset.wrap === "false") return false

  return !!wrapper.closest('[data-component="markdown"][data-code-wrap]')
}

function measureCodeOverflow(wrappers: HTMLElement[]) {
  // Unwrapped blocks already lay out at their unwrapped width, so reading them directly in the observer
  // avoids forcing a style recalculation and layout.
  const wrapped = wrappers.filter(isCodeWrapped)
  wrapped.forEach((wrapper) => wrapper.toggleAttribute("data-code-measure", true))

  const overflow = wrappers.map((wrapper) => {
    const pre = wrapper.querySelector(":scope > pre")

    return !!pre && pre.scrollWidth > pre.clientWidth
  })

  wrapped.forEach((wrapper) => wrapper.removeAttribute("data-code-measure"))
  wrappers.forEach((wrapper, index) => {
    if (wrapper.hasAttribute("data-code-overflow") !== overflow[index])
      wrapper.toggleAttribute("data-code-overflow", overflow[index])
  })
}

// A line can grow wider without the block resizing, so a hovered block checks again before its buttons show.
function setupCodeOverflow(root: HTMLDivElement) {
  const handleOver = (event: PointerEvent) => {
    if (!(event.target instanceof Element)) return
    const wrapper = event.target.closest('[data-component="markdown-code"]')

    if (!(wrapper instanceof HTMLElement)) return

    if (event.relatedTarget instanceof Node && wrapper.contains(event.relatedTarget)) return
    measureCodeOverflow([wrapper])
  }

  root.addEventListener("pointerover", handleOver)

  return () => root.removeEventListener("pointerover", handleOver)
}

const codeButtons =
  '[data-slot="markdown-copy-button"], [data-slot="markdown-mermaid-maximize"], [data-slot="markdown-wrap-button"]'

const codeHostSelector = `${codeButtons}, [data-component="markdown-code"]`

function disposeCodeHosts(root: Element) {
  const hosts = [
    ...(root instanceof HTMLElement && root.matches(codeHostSelector) ? [root] : []),
    ...Array.from(root.querySelectorAll(codeHostSelector)).filter((el): el is HTMLElement => el instanceof HTMLElement),
  ]

  hosts.forEach((host) => {
    disposeCodeButton(host)
    overflowObserver?.unobserve(host)
    codeDrivers.get(host)?.dispatch({ type: "disposed" })
    codeDrivers.delete(host)
  })
}

function disposeCodeButton(host: HTMLElement) {
  codeButtonState.get(host)?.dispose()
  codeButtonState.delete(host)
}

// Opens the diagram in a maximized view, where it zooms and pans. The click is handled by the Markdown root.
function createDiagramButton(labels: CodeLabels) {
  const host = document.createElement("div")
  host.setAttribute("data-slot", "markdown-mermaid-maximize")

  const state: Partial<CodeButtonState> = {}

  const dispose = render(() => {
    const [labelState, setLabels] = createSignal(labels, { equals: false })
    state.setLabels = setLabels

    return (
      <Tooltip placement="top" value={labelState().maximize}>
        <IconButton
          type="button"
          size="normal"
          variant="ghost-muted"
          aria-label={labelState().maximize}
          aria-haspopup="dialog"
          icon={<Icon name="outline-maximize" />}
        />
      </Tooltip>
    )
  }, host)

  state.dispose = dispose
  // SAFETY: `render` runs its function synchronously, so the setter is assigned before this line.
  codeButtonState.set(host, state as CodeButtonState)

  return host
}

function disposeRenderedMarkdown(root: Element) {
  const blocks = [
    ...(root instanceof HTMLDivElement && root.hasAttribute("data-markdown-block") ? [root] : []),
    ...Array.from(root.querySelectorAll<HTMLDivElement>("[data-markdown-block]")),
  ]

  blocks.forEach((block) => {
    renderedMarkdown.get(block)?.renderer.dispose()
    renderedMarkdown.delete(block)
    inlineCodeChecks.get(block)?.observer?.disconnect()
    inlineCodeChecks.delete(block)
  })
}

const shellLanguages = new Set(["bash", "sh", "shell", "zsh", "fish", "console", "terminal"])

function codeKind(language: string | undefined) {
  const value = language?.toLowerCase()

  if (!value) return

  if (shellLanguages.has(value)) return "shell"
}

function applyCodeMetadata(wrapper: HTMLElement, language: string | undefined) {
  if (language) wrapper.dataset.language = language
  else delete wrapper.dataset.language

  const kind = codeKind(language)

  if (kind) wrapper.dataset.codeKind = kind
  else delete wrapper.dataset.codeKind
}

type CodePlugins = { blocks: MarkdownCodeBlocks; match: MarkdownCodeBlockMatch }

// The plugins and labels are the driver's input for mounting; the block's phase lives only in the machine's state.
type CodeDriver = {
  plugins: CodePlugins | undefined
  labels: CodeLabels
  dispatch: (event: CodeDecorationEvent) => void
}

const codeDrivers = new WeakMap<HTMLElement, CodeDriver>()

// Plugin content mounted into a block; `dispose` arrives once the plugin's render returns.
type CodeContent = { host: HTMLElement; dispose?: () => void }

// Content for a block's language replaces its code only once the closing fence arrived, so it never receives half a
// block; until then, and when the content declines or fails, the block shows its code (or the built-in diagram).
// Blocks of other languages take the plain path and never get a driver.
function decorateCode(
  wrapper: HTMLElement,
  code: HTMLElement,
  complete: boolean,
  plugins: CodePlugins | undefined,
  labels: CodeLabels,
) {
  const language = codeLanguage(wrapper.dataset.language)
  const existing = codeDrivers.get(wrapper)

  if (!existing && !plugins && language !== "mermaid") return
  const driver = existing ?? createCodeDriver(wrapper, labels)

  if (!existing) codeDrivers.set(wrapper, driver)
  driver.plugins = plugins
  driver.labels = labels
  driver.dispatch({ type: "sync", language, source: code.textContent ?? "", complete, match: plugins?.match })
}

// Matches the language the worker's parser puts in a block's class, so streamed and completed blocks agree.
function codeLanguage(language: string | undefined) {
  return (language ?? "").toLowerCase().replace(/[^\w#+.-]/g, "")
}

function createCodeDriver(wrapper: HTMLElement, labels: CodeLabels): CodeDriver {
  let state = INITIAL_CODE_DECORATION_STATE
  let actions: { host: HTMLElement; dispose: () => void } | undefined
  let content: CodeContent | undefined

  const dispatch = (event: CodeDecorationEvent) => {
    const previous = state
    const next = transitionCodeDecoration(state, event)

    if (next.state === previous) return
    state = next.state
    showCodeDecoration(wrapper, viewCodeDecoration(previous), viewCodeDecoration(state), driver.labels)
    next.effects.forEach(run)
  }

  const run = (effect: CodeDecorationEffect) => {
    if (effect.type === "clear-actions") {
      actions?.dispose()
      actions?.host.remove()
      actions = undefined

      return
    }

    if (effect.type === "clear-plugin") {
      content?.dispose?.()
      content?.host.remove()
      content = undefined

      return
    }

    if (effect.type === "render-mermaid") {
      void renderMermaidSvg(effect.input).then(
        (svg) => dispatch({ type: "mermaid.resolved", attempt: effect.attempt, svg }),
        () => dispatch({ type: "mermaid.failed", attempt: effect.attempt }),
      )

      return
    }

    const blocks = driver.plugins?.blocks

    if (effect.type === "mount-actions") {
      if (!blocks) return
      actions = createCodeActions(blocks, effect.block)
      wrapper.querySelector(':scope > [data-slot="markdown-code-toolbar"]')?.prepend(actions.host)

      return
    }

    const host = document.createElement("div")
    host.dataset.slot = "markdown-code-content"
    wrapper.appendChild(host)
    const mounted: CodeContent = { host }
    content = mounted
    const fallback = () => dispatch({ type: "plugin.failed", attempt: effect.attempt })
    const dispose = blocks?.render(host, effect.block, fallback)

    // The content already failed while it rendered.
    if (content !== mounted) return dispose?.()

    if (!dispose) return fallback()
    mounted.dispose = dispose
  }

  const driver: CodeDriver = { plugins: undefined, labels, dispatch }

  return driver
}

function showCodeDecoration(
  wrapper: HTMLElement,
  previous: ReturnType<typeof viewCodeDecoration>,
  view: ReturnType<typeof viewCodeDecoration>,
  labels: CodeLabels,
) {
  if (view.pending) wrapper.dataset.mermaidPending = "true"
  else delete wrapper.dataset.mermaidPending

  if (view.svg !== undefined) wrapper.dataset.mermaidReady = "true"
  else delete wrapper.dataset.mermaidReady
  wrapper.toggleAttribute("data-code-content", view.content)
  const existing = wrapper.querySelector(':scope > [data-component="markdown-mermaid"]')

  if (!view.diagram) {
    existing?.remove()
    const button = wrapper.querySelector<HTMLElement>(':scope > [data-slot="markdown-mermaid-maximize"]')

    if (!button) return
    disposeCodeButton(button)

    return button.remove()
  }

  const diagram = existing ?? document.createElement("div")

  // The maximize button comes and goes with the diagram, and shows once it is drawn.
  if (!existing) {
    diagram.setAttribute("data-component", "markdown-mermaid")
    wrapper.append(diagram, createDiagramButton(labels))
  }

  if (!existing || view.svg !== previous.svg) diagram.innerHTML = view.svg ?? ""
}

function createCodeActions(blocks: MarkdownCodeBlocks, block: MarkdownCodeBlock) {
  const host = document.createElement("div")
  host.setAttribute("data-slot", "markdown-code-actions")

  const dispose = render(
    () => (
      <For each={blocks.actions(block.language)}>
        {(action) => (
          <Tooltip placement="top" value={action.title}>
            <IconButton
              type="button"
              size="normal"
              variant="ghost-muted"
              aria-label={action.title}
              icon={<Icon name={action.icon} />}
              onClick={() => action.run(block)}
            />
          </Tooltip>
        )}
      </For>
    ),
    host,
  )

  return { host, dispose }
}

function markCodeLinks(root: HTMLDivElement) {
  const codeNodes = Array.from(root.querySelectorAll(":not(pre) > code"))

  for (const code of codeNodes) {
    // Code inside a link already goes where the link does.
    if (code.closest("a")) continue
    const href = codeUrl(code.textContent ?? "")

    if (!href) continue

    const link = document.createElement("a")
    link.href = href
    link.className = "external-link"
    link.target = "_blank"
    link.rel = "noopener noreferrer"
    code.parentNode?.replaceChild(link, code)
    link.appendChild(code)
  }
}

// Tables scroll inside a rounded frame.
function wrapTables(root: HTMLDivElement, artifact?: boolean) {
  root.querySelectorAll("table").forEach((table) => {
    const wrapper = document.createElement("div")
    wrapper.dataset.component = "markdown-table"

    // Laying out hundreds of paragraphs in one table blocks the first paint. Keep the complete
    // searchable DOM and reserve an estimated line count for long cells until they approach the view.
    if (artifact && table.rows.length > 100) {
      for (const cell of table.querySelectorAll<HTMLTableCellElement>(":scope > tbody > tr > td")) {
        const length = cell.textContent.length

        if (length < 128) continue
        const body = document.createElement("div")
        body.dataset.markdownCell = ""
        body.style.containIntrinsicBlockSize = `auto ${Math.ceil(length / 64)}lh`

        while (cell.firstChild) body.appendChild(cell.firstChild)

        cell.append(body)
      }
    }

    table.replaceWith(wrapper)
    wrapper.appendChild(table)
  })
}

// Only document previews have nested vertical scrollports. Keep chat gestures on the timeline.
function setupDocumentTables(root: HTMLDivElement) {
  const frames = root.querySelectorAll<HTMLDivElement>('[data-component="markdown-table"]')

  if (!frames.length) return

  const observer = new ResizeObserver((entries) => {
    for (const { target } of entries) {
      const frame = target.closest<HTMLElement>('[data-component="markdown-table"]')

      if (!frame) continue

      if (frame.scrollWidth > frame.clientWidth || frame.scrollHeight > frame.clientHeight) frame.tabIndex = 0
      else frame.removeAttribute("tabindex")

      if (target instanceof HTMLTableSectionElement) {
        const inset = parseFloat(getComputedStyle(frame).paddingBlockStart)
        frame.style.scrollPaddingBlockStart = `${target.offsetHeight + inset}px`
      }
    }
  })

  onCleanup(() => observer.disconnect())

  for (const frame of frames) {
    const table = frame.querySelector("table")

    if (!table) continue
    frame.dataset.scrollable = ""
    observer.observe(frame)
    observer.observe(table)

    if (table.tHead) observer.observe(table.tHead)
  }
}

const publicFaviconHost = /^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/

const privateFaviconSuffix = /\.(?:alt|example|internal|invalid|local|localhost|onion|test|ts\.net)$/

function markExternalLinkFavicons(root: HTMLDivElement) {
  root.querySelectorAll<HTMLAnchorElement>("a.external-link[href]").forEach((link) => {
    if (!link.textContent?.trim() || link.querySelector("img")) return

    if (!URL.canParse(link.href)) return
    const url = new URL(link.href)

    if (url.protocol !== "http:" && url.protocol !== "https:") return

    const favicon = document.createElement("span")
    favicon.className = "markdown-link-favicon"
    favicon.setAttribute("aria-hidden", "true")
    const host = url.hostname.toLowerCase()

    if (host === "github.com") favicon.dataset.github = ""
    else if (
      publicFaviconHost.test(host) &&
      !privateFaviconSuffix.test(host) &&
      host !== "home.arpa" &&
      !host.endsWith(".home.arpa")
    ) {
      const image = document.createElement("img")
      image.src = `https://www.google.com/s2/favicons?domain=${encodeURIComponent(url.host)}&sz=32`
      favicon.style.setProperty("--markdown-link-favicon", `url("${image.src}")`)
      image.alt = ""
      image.setAttribute("data-markdown-favicon", "")
      image.width = 14
      image.height = 14
      image.decoding = "async"
      favicon.appendChild(image)
    }

    link.insertBefore(favicon, link.firstChild)
  })
}

// The globe stands in only until the favicon loads, then the favicon replaces it so a transparent one hides it.
function showFavicon(image: HTMLImageElement) {
  image.dataset.loaded = ""
  image.parentElement?.setAttribute("data-loaded", "")
}

function setupExternalLinkFavicons(root: HTMLDivElement) {
  const loaded = (event: Event) => {
    const image = event.target

    if (!(image instanceof HTMLImageElement) || !image.hasAttribute("data-markdown-favicon")) return

    if (image.naturalWidth > 0) showFavicon(image)
  }

  root.addEventListener("load", loaded, true)

  return () => root.removeEventListener("load", loaded, true)
}

// A path becomes a link once `localFileExists` says the file exists. A streaming block skips the check: its last code
// span may still be half written, and the block renders again once it completes.
function markInlineCode(
  source: HTMLDivElement,
  target: HTMLDivElement,
  live: boolean,
  signal: AbortSignal,
  localFileExists?: MarkdownLocalFileExists,
  artifact?: boolean,
) {
  const check: InlineCodeCheck = {}
  inlineCodeChecks.get(target)?.observer?.disconnect()
  inlineCodeChecks.set(target, check)
  const checked = new Map<string, boolean | Promise<boolean>>()
  const pending: Promise<void>[] = []
  const nodes = source.querySelectorAll<HTMLElement>(":not(pre) > code")

  const checkFile = (code: HTMLElement, text: string) => {
    if (!localFileExists) return
    const previous = checked.get(text)
    const exists = previous ?? localFileExists(text)
    checked.set(text, exists)

    // Decorate the source before it is inserted or copied into a live Markdown renderer.
    if (exists === true || exists === false) {
      if (exists) code.dataset.inlineCodeKind = "path"

      return
    }

    const copied = source !== target

    if (copied && previous) return

    return exists
      .then((found) => {
        if (!found || signal.aborted || inlineCodeChecks.get(target) !== check) return

        // Static blocks insert these exact nodes. Only a live renderer copies them into another tree.
        if (!copied) {
          code.dataset.inlineCodeKind = "path"

          return
        }

        target.querySelectorAll<HTMLElement>(":not(pre) > code").forEach((node) => {
          if (!node.closest("a") && (node.textContent ?? "").trim() === text) node.dataset.inlineCodeKind = "path"
        })
      })
      .catch(() => undefined)
  }

  // Long documents can name hundreds of files. Check them as they enter the scrollport, without
  // holding document readiness open for offscreen rows. Timeline blocks still settle before reveal.
  if (artifact && localFileExists && !live && source === target && nodes.length > 64) {
    check.observer = new IntersectionObserver((entries, observer) => {
      if (signal.aborted || inlineCodeChecks.get(target) !== check) return

      for (const entry of entries) {
        const code = entry.target

        if (!entry.isIntersecting || !(code instanceof HTMLElement)) continue
        observer.unobserve(code)
        void checkFile(code, code.textContent.trim())
      }
    })
  }

  for (const code of nodes) {
    delete code.dataset.inlineCodeKind
    delete code.dataset.localMedia
    const text = (code.textContent ?? "").trim()
    const kind = inlineCodeKind(text)

    if (kind === "url") code.dataset.inlineCodeKind = kind

    // The host looks for the file itself, so media shows whether or not the path as written passes the link check.
    const media = live || code.closest("a") ? undefined : mediaMentionPath(text, kind)

    if (media) code.dataset.localMedia = media

    // Code inside a link already goes where the link does.
    if (kind !== "path" || live || !localFileExists || code.closest("a")) continue

    if (check.observer) {
      check.observer.observe(code)

      continue
    }

    const result = checkFile(code, text)

    if (result) pending.push(result)
  }

  if (pending.length === 0) return

  check.pending = Promise.all(pending).then(() => {
    if (inlineCodeChecks.get(target) === check) inlineCodeChecks.delete(target)
  })

  return check.pending
}

function localLinkTarget(target: EventTarget | null) {
  if (!(target instanceof Element)) return
  const link = target.closest("a[data-local-link]")

  if (link instanceof HTMLElement) return link.dataset.localLink
  // Bare inline paths such as `src/app.ts` open like links when the host can resolve them.
  const code = target.closest(':not(pre) > code[data-inline-code-kind="path"]')

  if (code instanceof HTMLElement && !code.closest("a")) return code.textContent?.trim() || undefined
}

function setupLocalLinks(root: HTMLDivElement, open: () => OpenMarkdownLocalFile | undefined) {
  const handleClick = (event: MouseEvent) => {
    if (event.defaultPrevented || event.button !== 0) return
    const path = localLinkTarget(event.target)

    if (!path) return
    const handler = open()

    if (!handler) return
    event.preventDefault()
    handler(path)
  }

  const handleKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Enter" || event.defaultPrevented) return

    if (!(event.target instanceof HTMLElement) || !event.target.matches("a[data-local-link]")) return
    const path = event.target.dataset.localLink
    const handler = open()

    if (!path || !handler) return
    event.preventDefault()
    handler(path)
  }

  root.addEventListener("click", handleClick)
  root.addEventListener("keydown", handleKeyDown)

  return () => {
    root.removeEventListener("click", handleClick)
    root.removeEventListener("keydown", handleKeyDown)
  }
}

// Each button owns its feedback, so a block replaced mid-feedback drops its reset timer with its host.
function setupCodeCopy(root: HTMLDivElement) {
  const handleClick = (event: MouseEvent) => {
    const target = event.target

    if (!(target instanceof Element)) return

    const button = target.closest('[data-slot="markdown-copy-button"]')

    if (!(button instanceof HTMLElement)) return
    const code = button.closest('[data-component="markdown-code"]')?.querySelector("code")
    codeButtonState.get(button)?.copy?.(code?.textContent ?? "")
  }

  root.addEventListener("click", handleClick)

  return () => {
    root.removeEventListener("click", handleClick)
    disposeCodeHosts(root)
  }
}

// Selections that leave this message keep the browser's copy, since surrounding UI may hold hidden content.
function copySelection(event: ClipboardEvent & { currentTarget: HTMLDivElement }) {
  const selection = window.getSelection()

  if (event.defaultPrevented || !event.clipboardData || !selection || selection.isCollapsed) return
  const ranges = Array.from({ length: selection.rangeCount }, (_, index) => selection.getRangeAt(index))

  if (!ranges.every((range) => event.currentTarget.contains(range.commonAncestorContainer))) return
  event.preventDefault()
  event.clipboardData.setData(
    "text/plain",
    sessionReferenceClipboardText(event.currentTarget, ranges) ?? selection.toString(),
  )
  event.clipboardData.setData(
    "text/html",
    `<meta charset="utf-8">${ranges.map((range) => markdownClipboardHtml(event.currentTarget, range)).join("")}`,
  )
}

function initialResult(
  text: string,
  key: string | undefined,
  projection: Projection,
  owner: string,
  deferUntilReady: boolean | undefined,
): RenderResult {
  if (!text) return { text, blocks: [], ready: true }
  const base = key ?? checksum(text)

  if (base) {
    const blocks = projection.blocks.flatMap((block, index) => {
      if (block.mode === "code") return []
      const cacheKey = `${base}:${index}:${block.mode}`
      const cached = block.mode === "full" ? getReadyMarkdown(block, cacheKey) : getCachedMarkdown(cacheKey)

      if (cached?.raw !== block.raw) return []

      if (block.mode !== "full") touchCachedMarkdown(cacheKey, cached)

      return [{ key: `${owner}:${cacheKey}`, mode: block.mode, ...cached }]
    })

    if (blocks.length === projection.blocks.length) return { text, blocks, ready: true }
  }

  if (deferUntilReady) return { text, blocks: [], ready: false }

  return {
    text,
    ready: false,
    blocks: [
      {
        key: "initial",
        mode: "full",
        raw: text,
        hash: checksum(text) ?? "",
        html: fallback(text),
      },
    ],
  }
}

function pendingProjection(text: string): Projection {
  return { text, blocks: text ? [{ raw: text, src: text, mode: "live" }] : [] }
}

export function Markdown(
  props: ComponentProps<"div"> & {
    text: string
    cacheKey?: string
    streaming?: boolean
    deferUntilReady?: boolean
    /** A file preview: enable scrollable tables and defer offscreen file checks in large documents. */
    artifact?: boolean
    /** Show the media the text names in inline code, as the media experiment places it. Only a reply does. */
    media?: boolean
    class?: string
    classList?: Record<string, boolean>
  },
) {
  const [local, others] = splitProps(props, [
    "text",
    "cacheKey",
    "streaming",
    "deferUntilReady",
    "artifact",
    "media",
    "class",
    "classList",
  ])

  const i18n = useI18n()
  const markdown = useMarkdown()
  const previewImages = createImagePreview()
  const previewDiagrams = createDiagramPreview()
  const wrapDefault = () => !!markdown?.codeWrap
  const [root, setRoot] = createSignal<HTMLDivElement>()
  const owner = createUniqueId()
  const lifetime = new AbortController()
  const activeCodeKeys = new Set<string>()
  const completedCode = new Map<string, Extract<RenderedBlock, { mode: "code" }>>()
  const settledMarkdown = new Map<string, Exclude<RenderedBlock, { mode: "code" }>>()
  let renderedBlocks: RenderedBlock[] = []
  let lastRender: { base: string | undefined; blocks: Block[]; rendered: RenderedBlock[] } | undefined
  let appliedLabels: CodeLabels | undefined
  // The code block languages the blocks were decorated for; false before the first run.
  let decoratedMatch: MarkdownCodeBlockMatch | undefined | false = false
  // Every streamed delta dispatches a rendered event, so the driver reuses its events and the machine returns the same
  // state when nothing changed.
  const [phase, setPhase] = createSignal(createMarkdownPhaseState(!!local.streaming))
  const mode = createMemo(() => markdownMode(phase()))
  const syncEvent = { type: "props.sync" as const, streaming: false }
  const renderedEvent = { type: "dom.rendered" as const, rendered: false, pendingChecks: 0, reused: false }
  let checkTimer: ReturnType<typeof setTimeout> | undefined

  const dispatchPhase = (event: MarkdownPhaseEvent, checks?: Promise<void>[]) => {
    const previous = untrack(phase)
    const next = transitionMarkdownPhase(previous, event)

    if (next === previous) return
    const started = next.status === "checking" && (previous.status !== "checking" || previous.attempt !== next.attempt)

    if (previous.status === "checking" && (next.status !== "checking" || started)) {
      clearTimeout(checkTimer)
      checkTimer = undefined
    }

    if (next.status === "disposed") {
      if (markdownMode(previous) !== "static") disposeMarkdownProjection(owner)

      return
    }

    setPhase(next)
    // The timeline observes this attribute, and toggling it to its current value records no mutation.
    untrack(root)?.toggleAttribute("data-markdown-ready", markdownReady(next))

    if (!started) return
    const attempt = next.attempt
    checkTimer = setTimeout(() => dispatchPhase({ type: "checks.timed-out", attempt }), INLINE_PATH_CHECK_TIMEOUT_MS)
    // Each check catches its own failure, so this always settles.
    void Promise.all(checks ?? []).then(() => dispatchPhase({ type: "checks.settled", attempt }))
  }

  // Runs before the resources below read the mode, so a stream that ends never projects with the old mode.
  createComputed(() => {
    syncEvent.streaming = !!local.streaming
    dispatchPhase(syncEvent)
  })

  const [projection] = createResource(
    () => {
      if (isServer || mode() === "static") return

      return { key: owner, text: local.text, live: mode() === "streaming" }
    },
    // A failed projection renders the text unprojected, so the block still settles and the next delta projects again.
    // The result names the mode it was projected for, so a settled render never uses the last live projection.
    (src) =>
      projectMarkdown(src.key, src.text, src.live)
        .catch((error) => {
          if (
            !(error instanceof MarkdownWorkerDisposedError) &&
            !(error instanceof MarkdownWorkerSupersededError) &&
            !(error instanceof MarkdownWorkerUnavailableError)
          )
            console.error("Markdown projection worker failed", error)

          return src.live ? pendingProjection(src.text) : completedProjection(src.text)
        })
        .then((value) => ({ text: value.text, blocks: value.blocks, live: src.live })),
    { initialValue: { text: "", blocks: [], live: true } },
  )

  const currentProjection = () => {
    if (mode() === "static") return completedProjection(local.text)
    const value = projection.latest

    if (value?.text === local.text) return value

    if (value?.text) return value

    return pendingProjection(local.text)
  }

  const initial = {
    ...initialResult(
      local.text,
      local.cacheKey,
      local.streaming ? pendingProjection(local.text) : completedProjection(local.text),
      owner,
      local.deferUntilReady,
    ),
    live: !!local.streaming,
  }

  const [html] = createResource(
    () => {
      if (isServer)
        return {
          text: local.text,
          key: local.cacheKey,
          mode: "static" as const,
          projection: pendingProjection(local.text),
        }

      if (mode() === "static")
        return { text: local.text, key: local.cacheKey, mode: mode(), projection: completedProjection(local.text) }
      const value = projection.latest

      if (value.text !== local.text || value.live !== (mode() === "streaming")) return

      return {
        text: local.text,
        key: local.cacheKey,
        mode: mode(),
        projection: value,
      }
    },
    (src): RenderResult | Promise<RenderResult> => {
      const live = src.mode === "streaming"

      if (isServer)
        return {
          text: src.text,
          ready: true,
          live,
          blocks: [
            {
              key: "server",
              mode: "full" as const,
              raw: src.text,
              hash: checksum(src.text) ?? "",
              html: fallback(src.text),
            },
          ],
        } satisfies RenderResult

      if (!src.text) return { text: src.text, blocks: [], ready: true, live } satisfies RenderResult

      if (src.mode === "static" && initial.ready && initial.text === src.text) return initial

      const base = src.key ?? (src.mode === "static" ? checksum(src.text) : undefined)

      const render = async (block: Block, index: number): Promise<RenderedBlock> => {
        const key = base ? `${base}:${index}:${block.mode}` : undefined
        const blockKey = markdownBlockKey(owner, src.key, index, block.mode)

        if (block.mode === "code") {
          const cached = completedCode.get(blockKey)

          if (block.complete && cached?.raw === block.raw) return cached
          const result = await code(block.src, block.language, blockKey, block.complete)

          const rendered = {
            key: blockKey,
            mode: block.mode,
            raw: block.raw,
            hash: String(block.raw.length),
            complete: !!block.complete,
            ...result,
          }

          if (block.complete) completedCode.set(blockKey, rendered)

          return rendered
        }

        if (block.mode === "full") {
          const settled = settledMarkdown.get(blockKey)

          if (settled && (settled.src ?? settled.raw) === block.src) {
            if (key) {
              const cached = getCachedMarkdown(key)

              if (cached) touchCachedMarkdown(key, cached)
            }

            return settled
          }
        }

        const ready = block.mode === "full" ? getReadyMarkdown(block, key) : undefined
        const entry = ready ?? (await renderCachedMarkdown(block, key, lifetime.signal))

        if (block.mode === "full") {
          const settled = {
            key: blockKey,
            mode: block.mode,
            ...entry,
          }

          settledMarkdown.set(blockKey, settled)

          return settled
        }

        return {
          key: blockKey,
          mode: block.mode,
          ...entry,
        }
      }

      // The worker keeps an unchanged block as the same object, so the block the last render made from it is reused.
      // Rendering every block of the answer again on each delta cost a promise and two key strings per block.
      const previous = lastRender?.base === base ? lastRender : undefined

      const queued = src.projection.blocks.map((block, index) =>
        previous?.blocks[index] === block ? previous.rendered[index]! : render(block, index),
      )

      return Promise.all(
        queued.flatMap((item, index) =>
          item instanceof Promise ? [item.then((block) => [index, block] as const)] : [],
        ),
      )
        .then((done) => {
          const resolved = new Map(done)
          const blocks = queued.map((item, index) => (item instanceof Promise ? resolved.get(index)! : item))
          lastRender = { base, blocks: src.projection.blocks, rendered: blocks }

          return { text: src.text, blocks, ready: true, live } satisfies RenderResult
        })
        .catch(
          () =>
            (lifetime.signal.aborted
              ? { text: src.text, blocks: [], ready: false, live }
              : {
                  text: src.text,
                  ready: true,
                  live,
                  blocks: [
                    {
                      key: base ?? "fallback",
                      mode: "full" as const,
                      raw: src.text,
                      hash: checksum(src.text) ?? "",
                      html: fallback(src.text),
                    },
                  ],
                }) satisfies RenderResult,
        )
    },
    { initialValue: initial },
  )

  let copyCleanup: (() => void) | undefined
  let overflowCleanup: (() => void) | undefined
  let linkCleanup: (() => void) | undefined
  let diagramCleanup: (() => void) | undefined
  let faviconCleanup: (() => void) | undefined
  let sessionLinkCleanup: (() => void) | undefined
  let fragmentLinkCleanup: (() => void) | undefined
  let readImage: ReadMarkdownImage | undefined
  let images: ReturnType<typeof createMarkdownImages> | undefined
  const shownMedia = useTurnShownMedia()

  createEffect(() => {
    const container = root()
    const result = html.latest ?? html()
    const projected = currentProjection()
    const content = local.text ? pendingBlocks(result, projected, local.cacheKey, owner, local.deferUntilReady) : []

    if (!container) return

    if (isServer) return

    if (readImage !== markdown?.readImage) {
      images?.dispose()
      readImage = markdown?.readImage
      images = readImage ? createMarkdownImages(readImage, previewImages) : undefined
    }

    // The media experiment decides whether, and where, the files a reply names show. A turn's gallery is not here.
    images?.configure({
      placement:
        !local.media || !mediaExperiment.enabled ? "none" : mediaExperiment.placement === "line" ? "line" : "end",
      limit: mediaExperiment.limit,
      gap: mediaExperiment.gap,
      loneHeight: mediaExperiment.loneHeight,
      skip: shownMedia?.tools(),
      scope: local.cacheKey,
      locale: i18n.locale(),
      labels: mediaLabels(i18n),
    })

    const codeBlocks = markdown?.codeBlocks
    const match = codeBlocks?.current()

    const plugins =
      codeBlocks && match && (match.render.size > 0 || match.actions.size > 0)
        ? { blocks: codeBlocks, match }
        : undefined

    const redecorate = decoratedMatch !== false && decoratedMatch !== match
    decoratedMatch = match
    renderedEvent.rendered = !!result?.ready && result.text === local.text && !!result.live === (mode() === "streaming")

    if (content.length === 0) {
      renderedEvent.reused = renderedBlocks.length === 0
      renderedBlocks = []
      disposeCodeHosts(container)
      disposeRenderedMarkdown(container)
      container.innerHTML = ""
      images?.update(container)
      renderedEvent.pendingChecks = 0
      dispatchPhase(renderedEvent)

      return
    }

    const labels = {
      copy: i18n.t("ui.message.copy"),
      copied: i18n.t("ui.message.copied"),
      maximize: i18n.t("ui.diagramPreview.open"),
      wrap: i18n.t("ui.message.wrapLines"),
      unwrap: i18n.t("ui.message.unwrapLines"),
    }

    const nextCodeKeys = new Set(content.filter((block) => block.mode === "code").map((block) => block.key))
    activeCodeKeys.forEach((key) => {
      if (!nextCodeKeys.has(key)) disposeCode(key)
    })
    activeCodeKeys.clear()
    nextCodeKeys.forEach((key) => activeCodeKeys.add(key))
    const sessionLinks = markdown?.sessionTitle
    const localFileExists = markdown?.localFileExists

    renderedEvent.reused = content.length === renderedBlocks.length

    const pending = content.flatMap((block, index) => {
      const current = container.children[index]
      const kept = renderedBlocks[index] === block && current instanceof HTMLDivElement

      if (!kept) renderedEvent.reused = false

      const check = kept
        ? inlineCodeChecks.get(current)?.pending
        : updateBlock(
            container,
            index,
            block,
            labels,
            wrapDefault,
            plugins,
            sessionLinks,
            lifetime.signal,
            markdown?.appLinks,
            localFileExists,
            local.artifact,
          )

      return check ? [check] : []
    })

    renderedBlocks = content

    if (local.artifact) setupDocumentTables(container)

    // Blocks kept from earlier runs follow a plugin that starts or stops handling their language.
    if (redecorate)
      container.querySelectorAll<HTMLElement>('[data-component="markdown-code"]').forEach((wrapper) => {
        const code = wrapper.querySelector<HTMLElement>(":scope > pre > code")

        if (code)
          decorateCode(wrapper, code, wrapper.parentElement?.dataset.markdownComplete !== "false", plugins, labels)
      })

    if (sessionLinks) markSessionLinks(container, sessionLinks)

    while (container.children.length > content.length) {
      const child = container.lastElementChild

      if (!child) break
      disposeCodeHosts(child)
      disposeRenderedMarkdown(child)
      child.remove()
    }

    images?.update(container)
    previewImages(container)
    container.querySelectorAll<HTMLImageElement>("img[data-markdown-favicon]").forEach((image) => {
      if (image.complete && image.naturalWidth > 0) showFavicon(image)
    })

    // A button gets the labels of the run that creates it, so the others only need new ones when the language changes.
    // Relabelling every button on each streamed delta re-rendered each one's tooltip and icon button.
    if (
      appliedLabels?.copy !== labels.copy ||
      appliedLabels?.copied !== labels.copied ||
      appliedLabels?.maximize !== labels.maximize ||
      appliedLabels?.wrap !== labels.wrap ||
      appliedLabels?.unwrap !== labels.unwrap
    )
      container
        .querySelectorAll<HTMLElement>(codeButtons)
        .forEach((button) => codeButtonState.get(button)?.setLabels(labels))

    appliedLabels = labels

    if (!copyCleanup) copyCleanup = setupCodeCopy(container)

    if (!overflowCleanup) overflowCleanup = setupCodeOverflow(container)

    if (!linkCleanup) linkCleanup = setupLocalLinks(container, () => markdown?.openLocalFile)

    if (!diagramCleanup) diagramCleanup = previewDiagrams(container)

    if (!sessionLinkCleanup)
      sessionLinkCleanup = setupSessionLinks(
        container,
        () => markdown?.openSession,
        () => markdown?.sessionMenu,
      )

    if (!fragmentLinkCleanup) fragmentLinkCleanup = setupFragmentLinks(container)

    if (!faviconCleanup) faviconCleanup = setupExternalLinkFavicons(container)
    container.toggleAttribute("data-local-links", !!markdown?.openLocalFile)
    // Cold timelines already wait for Markdown readiness before measuring and revealing their content. Include
    // path classification so the first visible frame uses the final blue-link styling and padding.
    renderedEvent.pendingChecks = pending.length
    dispatchPhase(renderedEvent, pending)
  })

  onCleanup(() => {
    abort(lifetime)
    images?.dispose()

    if (copyCleanup) copyCleanup()

    if (overflowCleanup) overflowCleanup()

    if (linkCleanup) linkCleanup()

    if (diagramCleanup) diagramCleanup()

    if (sessionLinkCleanup) sessionLinkCleanup()

    if (fragmentLinkCleanup) fragmentLinkCleanup()

    if (faviconCleanup) faviconCleanup()
    const container = root()

    if (container) disposeRenderedMarkdown(container)

    dispatchPhase(DISPOSED_MARKDOWN_PHASE_EVENT)
    activeCodeKeys.forEach(disposeCode)
    completedCode.clear()
    settledMarkdown.clear()
    renderedBlocks = []
  })

  return (
    <div
      data-component="markdown"
      data-streaming={local.streaming ? "" : undefined}
      data-code-wrap={wrapDefault() ? "" : undefined}
      dir="auto"
      classList={{
        ...local.classList,
        [local.class ?? ""]: !!local.class,
      }}
      ref={setRoot}
      onCopy={copySelection}
      {...others}
    />
  )
}

function pendingBlocks(
  result: RenderResult | undefined,
  projection: Projection | undefined,
  cacheKey: string | undefined,
  owner: string,
  deferUntilReady: boolean | undefined,
) {
  if (!result) return []

  if (!projection || result.text === projection.text) return result.blocks

  if (deferUntilReady) return result.blocks
  const initial = result.blocks.length === 1 && result.blocks[0]?.key === "initial"

  return projection.blocks.map((block, index) => {
    const current = initial ? undefined : result.blocks[index]

    if (current && canReusePendingBlock(current, block)) return current
    const key = markdownBlockKey(owner, cacheKey, index, block.mode)

    if (block.mode !== "code")
      return { key, mode: block.mode, raw: block.raw, hash: String(block.raw.length), html: fallback(block.src) }

    const fallbackToken: MarkdownToken = [block.src, ""]

    return {
      key,
      mode: block.mode,
      raw: block.raw,
      hash: String(block.raw.length),
      language: block.language ?? "text",
      complete: !!block.complete,
      stable: [],
      generation: 0,
      unstable: [fallbackToken],
    }
  })
}

function disposeCode(key: string) {
  disposeStreamingCode(key)
}

function updateBlock(
  container: HTMLDivElement,
  index: number,
  block: RenderedBlock,
  labels: CodeLabels,
  wrapDefault: () => boolean,
  plugins: CodePlugins | undefined,
  sessionLinks: ((id: string) => string | undefined) | undefined,
  signal: AbortSignal,
  appLinks: boolean | undefined,
  localFileExists?: MarkdownLocalFileExists,
  artifact?: boolean,
) {
  const current = container.children[index]

  if (block.mode === "code") {
    updateCodeBlock(container, current, block, labels, wrapDefault, plugins)

    return
  }

  const existing =
    current instanceof HTMLDivElement && current.dataset.markdownKey === block.key && !renderedCodeTokens.has(current)
      ? current
      : undefined

  if (existing?.dataset.markdownHash === block.hash) {
    // A block that finishes streaming keeps its DOM and the user's selection; only its file paths get checked now.
    if (existing.dataset.markdownMode === "live" && block.mode !== "live") {
      existing.dataset.markdownMode = block.mode

      return markInlineCode(existing, existing, false, signal, localFileExists)
    }

    return inlineCodeChecks.get(existing)?.pending
  }

  const next = existing ?? document.createElement("div")
  next.dataset.markdownBlock = ""
  next.dataset.markdownKey = block.key
  next.dataset.markdownHash = block.hash
  next.dataset.markdownMode = block.mode
  next.style.display = "contents"
  const rendered = renderedMarkdown.get(next)
  // Keep live renderers in control of their DOM, including after completion.
  const source = rendered || block.mode === "live" ? document.createElement("div") : next

  if (source === next) disposeCodeHosts(next)
  source.innerHTML = block.html

  if (appLinks) enableMarkdownAppLinks(source)
  const pending = markInlineCode(source, next, block.mode === "live", signal, localFileExists, artifact)
  markCodeLinks(source)
  wrapTables(source, artifact)

  if (sessionLinks) markSessionLinks(source, sessionLinks)
  markExternalLinkFavicons(source)

  if (rendered) {
    rendered.renderer.update(source, block.mode === "live", rendered.raw !== block.raw)
    rendered.raw = block.raw

    return pending
  }

  if (block.mode === "live") {
    next.replaceChildren()
    renderedMarkdown.set(next, {
      renderer: createMarkdownRenderer(next, source, true),
      raw: block.raw,
    })
  }

  if (block.mode !== "live") {
    next.querySelectorAll<HTMLElement>("pre > code").forEach((code) => {
      const pre = code.parentElement!
      const wrapper = document.createElement("div")
      wrapper.dataset.component = "markdown-code"
      applyCodeMetadata(
        wrapper,
        Array.from(code.classList)
          .find((name) => name.startsWith("language-"))
          ?.slice(9),
      )
      pre.replaceWith(wrapper)
      wrapper.appendChild(pre)
      appendCodeButtons(wrapper, labels, wrapDefault)
      decorateCode(wrapper, code, true, plugins, labels)
    })
  }

  if (existing) return pending

  if (!current) {
    container.appendChild(next)

    return pending
  }

  disposeCodeHosts(current)
  disposeRenderedMarkdown(current)
  current.replaceWith(next)

  return pending
}

function updateCodeBlock(
  container: HTMLDivElement,
  current: Element | undefined,
  block: Extract<RenderedBlock, { mode: "code" }>,
  labels: CodeLabels,
  wrapDefault: () => boolean,
  plugins: CodePlugins | undefined,
) {
  const existing =
    current instanceof HTMLDivElement && current.dataset.markdownKey === block.key && renderedCodeTokens.has(current)
      ? current
      : undefined

  const next = existing ?? document.createElement("div")
  next.dataset.markdownBlock = ""
  next.dataset.markdownKey = block.key
  next.dataset.markdownHash = block.hash
  next.dataset.markdownComplete = block.complete ? "true" : "false"
  next.style.display = "contents"

  const code = existing?.querySelector("code")

  if (code instanceof HTMLElement) {
    const wrapper = code.closest('[data-component="markdown-code"]')

    if (wrapper instanceof HTMLElement) applyCodeMetadata(wrapper, block.language)
    code.className = `language-${block.language}`
    const previous = renderedCodeTokens.get(next)

    const reset = shouldResetCodeTokens(previous, {
      language: block.language,
      generation: block.generation,
      stableCount: block.stable.length,
      raw: block.raw,
    })

    const stableCount = reset ? 0 : previous!.stableCount
    const tail = [...block.stable.slice(stableCount), ...block.unstable]
    const prior = reset ? [] : previous!.unstable
    const prefix = prior.findIndex((token, index) => !sameToken(token, tail[index]))
    const keep = stableCount + (prefix < 0 ? Math.min(prior.length, tail.length) : prefix)

    while (code.children.length > keep) code.lastElementChild?.remove()
    tail
      .slice(keep - stableCount)
      .map(createTokenSpan)
      .forEach((span) => code.appendChild(span))
    renderedCodeTokens.set(next, {
      language: block.language,
      generation: block.generation,
      stableCount: block.stable.length,
      unstable: block.unstable,
      raw: block.raw,
    })

    if (wrapper instanceof HTMLElement) decorateCode(wrapper, code, block.complete, plugins, labels)

    return
  }

  const wrapper = document.createElement("div")
  wrapper.setAttribute("data-component", "markdown-code")
  applyCodeMetadata(wrapper, block.language)
  const pre = document.createElement("pre")
  pre.className = "highlights"
  const codeElement = document.createElement("code")
  codeElement.className = `language-${block.language}`
  ;[...block.stable, ...block.unstable].map(createTokenSpan).forEach((span) => codeElement.appendChild(span))
  pre.appendChild(codeElement)
  wrapper.appendChild(pre)
  appendCodeButtons(wrapper, labels, wrapDefault)
  decorateCode(wrapper, codeElement, block.complete, plugins, labels)
  next.appendChild(wrapper)
  renderedCodeTokens.set(next, {
    language: block.language,
    generation: block.generation,
    stableCount: block.stable.length,
    unstable: block.unstable,
    raw: block.raw,
  })

  if (current) {
    disposeCodeHosts(current)
    disposeRenderedMarkdown(current)
    current.replaceWith(next)

    return
  }

  container.appendChild(next)
}

function sameToken(left: MarkdownToken, right: MarkdownToken | undefined) {
  return !!right && left[0] === right[0] && left[1] === right[1]
}

function createTokenSpan(token: MarkdownToken) {
  const span = document.createElement("span")
  span.setAttribute("style", token[1])
  span.textContent = token[0]

  return span
}
