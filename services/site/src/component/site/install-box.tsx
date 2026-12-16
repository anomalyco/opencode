import "./install-box.css"
import { createSignal, createUniqueId, For, onCleanup, Show } from "solid-js"
import { useI18n } from "~/context/i18n"
import { inlineKey } from "~/lib/direction"
import { CheckIcon, CopyIcon } from "./icons"

type InstallCommand = { id: string; command: string }

/**
 * Compact boxed install command with package-manager tabs and a copy button, placed directly below
 * a product intro when `productDetails[slug].installBox` is true. Static pages wire the same
 * markup from `src/client/islands/install-box.ts`.
 */
export function InstallBox(props: { commands: readonly InstallCommand[]; copies: string }) {
  const i18n = useI18n()
  const id = createUniqueId()
  const [selected, setSelected] = createSignal(0)
  const [state, setState] = createSignal<"idle" | "copied" | "failed">("idle")
  let timer: ReturnType<typeof setTimeout> | undefined
  onCleanup(() => clearTimeout(timer))

  const current = () => props.commands[selected()] ?? props.commands[0]
  const select = (index: number) => {
    clearTimeout(timer)
    setState("idle")
    setSelected(index)
  }

  const copy = () => {
    const cmd = current()?.command
    if (!cmd) return
    const write = navigator.clipboard?.writeText(cmd)
    if (!write) {
      setState("failed")
      return
    }
    void write.then(
      () => {
        clearTimeout(timer)
        setState("copied")
        timer = setTimeout(() => setState("idle"), 1500)
      },
      () => {
        clearTimeout(timer)
        setState("failed")
        timer = setTimeout(() => setState("idle"), 1500)
      },
    )
  }

  const onTabKeyDown = (event: KeyboardEvent & { currentTarget: HTMLButtonElement }, index: number) => {
    const next = {
      ArrowLeft: (index - 1 + props.commands.length) % props.commands.length,
      ArrowRight: (index + 1) % props.commands.length,
      Home: 0,
      End: props.commands.length - 1,
    }[inlineKey(event)]
    if (next === undefined) return
    event.preventDefault()
    select(next)
    document.getElementById(`${id}-tab-${next}`)?.focus()
  }

  return (
    <section
      id="install"
      data-component="install-box"
      data-section="download"
      aria-label={i18n.t("download.action.install")}
    >
      <div data-slot="box">
        <div data-slot="box-head">
          <div data-slot="tabs" role="tablist" aria-label={i18n.t("site.action.installMethod")}>
            <For each={props.commands}>
              {(item, index) => (
                <button
                  type="button"
                  role="tab"
                  id={`${id}-tab-${index()}`}
                  aria-controls={`${id}-panel`}
                  aria-selected={selected() === index() ? "true" : "false"}
                  tabIndex={selected() === index() ? 0 : -1}
                  data-method={item.id}
                  data-command={item.command}
                  data-funnel={`install-tab:${item.id}`}
                  onClick={() => select(index())}
                  onKeyDown={(event) => onTabKeyDown(event, index())}
                >
                  {item.id}
                </button>
              )}
            </For>
          </div>
        </div>
        <div
          id={`${id}-panel`}
          role="tabpanel"
          aria-labelledby={`${id}-tab-${selected()}`}
          data-slot="box-body"
        >
          <span data-slot="cmd" translate="no">
            <span data-slot="prompt" aria-hidden="true">
              $
            </span>{" "}
            <span data-slot="cmd-text">{current()?.command}</span>
          </span>
          <button
            type="button"
            data-slot="copy"
            data-state={state() === "idle" ? undefined : state()}
            data-tip={i18n.t("site.action.copy")}
            data-tip-align="center"
            data-funnel-copy={props.copies}
            data-funnel-method={current()?.id}
            aria-label={
              state() === "copied"
                ? i18n.t("site.action.copied")
                : `${i18n.t("site.action.copy")} ${current()?.command ?? ""}`
            }
            onClick={copy}
          >
            <Show when={state() === "copied"} fallback={<CopyIcon />}>
              <CheckIcon />
            </Show>
          </button>
          <span data-slot="sr-only" role="status" aria-live="polite">
            {state() === "copied"
              ? i18n.t("site.action.copied")
              : state() === "failed"
                ? i18n.t("site.code.failedHint")
                : ""}
          </span>
        </div>
      </div>
    </section>
  )
}
