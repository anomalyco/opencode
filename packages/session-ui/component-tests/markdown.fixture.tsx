import { createSignal, Show } from "solid-js"
import { render } from "solid-js/web"
import { DialogProvider } from "@opencode/ui/context/dialog"
import { I18nProvider, useI18n } from "@opencode/ui/context/i18n"
import type { MarkdownDialect } from "@opencode/ui/context/marked-base"
import { Markdown } from "../src/components/markdown"
import { preloadMarkdown } from "../src/components/markdown-cache"
import { MarkdownProvider, type MarkdownLocalFileExists } from "../src/context/markdown"
import { OpenCode } from "@opencode/client/promise"
import { motionTuning } from "@opencode/ui/motion-tuning"
import { setMediaExperimentEnabled } from "../src/media/experiment"
import { readLocalImage } from "../../app/src/runtime/server/image"
import type { MediaLimit, MediaPlacement } from "../src/media/experiment"
import { TurnMediaGallery } from "../src/media/turn-gallery"

export {
  getCachedMarkdown,
  getReadyMarkdown,
  renderCachedMarkdown,
  sanitizeMarkdown,
  touchCachedMarkdown,
} from "../src/components/markdown-cache"

export { renderMermaidSvg } from "../src/components/markdown-mermaid"

export { MarkdownWorkerDisposedError } from "../src/components/markdown-worker"

export { preloadMarkdown }

// Inline code naming one of these is a file link; any other path stays plain code.
const existingFiles = new Set(["src/file.ts", "new/file.ts"])

export async function mountMarkdown(options: {
  text: string
  streaming?: boolean
  dialect?: MarkdownDialect
  cached?: boolean
  images?: boolean
  synchronousFiles?: boolean
  localFileExists?: MarkdownLocalFileExists
  /** Turns the Media experiment on with this placement. Off, mentions show nothing. */
  media?: MediaPlacement
  /** How many files a gallery shows; all of them when omitted. */
  mediaLimit?: MediaLimit
  /** Files for a turn's gallery, shown under the Markdown. */
  turnMedia?: string[]
}) {
  const knob = (id: string) => motionTuning.list().find((item) => item.id === id)!

  // The placement first, so nothing mounted earlier shows media at the default placement in between.
  if (options.media) motionTuning.set(knob("media.placement"), options.media)

  motionTuning.set(knob("media.limit"), options.mediaLimit ?? "all")

  setMediaExperimentEnabled(!!options.media)

  if (options.cached) await preloadMarkdown(options.text, "markdown-test", undefined, options.dialect)
  const host = document.createElement("div")
  host.dataset.testid = "markdown-fixture"
  document.body.appendChild(host)
  render(() => {
    const api = OpenCode.make({
      baseUrl: location.origin,
      headers: { Authorization: `Basic ${btoa("opencode:fixture")}` },
    })

    const [text, setText] = createSignal(options.text)
    const [streaming, setStreaming] = createSignal(options.streaming ?? false)
    const [visible, setVisible] = createSignal(true)
    const [german, setGerman] = createSignal(false)
    const english = useI18n()

    return (
      <DialogProvider>
        <textarea aria-label="Markdown text" value={text()} onInput={(event) => setText(event.currentTarget.value)} />
        <input
          aria-label="Streaming"
          type="checkbox"
          checked={streaming()}
          onChange={(event) => setStreaming(event.currentTarget.checked)}
        />
        <input
          aria-label="German"
          type="checkbox"
          checked={german()}
          onChange={(event) => setGerman(event.currentTarget.checked)}
        />
        <button onClick={() => setVisible((value) => !value)}>Toggle Markdown</button>
        <I18nProvider
          value={{
            locale: () => (german() ? "de" : "en"),
            t: (key, params) => (german() && key === "ui.message.copy" ? "Kopieren" : english.t(key, params)),
            plural: english.plural,
            pluralForm: english.pluralForm,
          }}
        >
          <MarkdownProvider
            readImage={(path, signal) =>
              options.images
                ? readLocalImage(api, "C:/project", path, signal, { lookup: !!options.media, media: !!options.media })
                : Promise.resolve(undefined)
            }
            localFileExists={(path) =>
              options.localFileExists?.(path) ??
              (options.synchronousFiles ? existingFiles.has(path) : Promise.resolve(existingFiles.has(path)))
            }
          >
            <Show when={visible()}>
              <Markdown
                text={text()}
                streaming={streaming()}
                dialect={options.dialect}
                cacheKey={options.cached ? "markdown-test" : undefined}
                media={!!options.media}
                deferUntilReady
              />
              <Show when={options.turnMedia}>
                {(paths) => <TurnMediaGallery media={{ id: "fixture", paths: paths(), folders: new Map() }} />}
              </Show>
            </Show>
          </MarkdownProvider>
        </I18nProvider>
      </DialogProvider>
    )
  }, host)

  // Capture before Promise callbacks run: eventual assertions cannot catch a flash on insertion.
  return Array.from(host.querySelectorAll<HTMLElement>(":not(pre) > code"), (node) => ({
    text: node.textContent,
    kind: node.dataset.inlineCodeKind ?? null,
  }))
}
