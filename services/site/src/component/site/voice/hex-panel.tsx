import "./voice-mode.css"
import { createEffect, createSignal, onCleanup, onMount, Show } from "solid-js"
import { useI18n } from "~/context/i18n-context"
import { detectPlatform } from "~/lib/platform"
import { ExternalArrow, HexMark, NewTab, PlatformIcon } from "../icons"
import { watchMenus } from "../menu-watch"
import { prefersSheet, Sheet, type SheetControl } from "../sheet"

const hexUrl = "https://anoma.ly/hex"
/** Hex's App Store listing (Anomaly Innovations, bundle anomaly.hex.mobile), for iPhone and iPad. */
const hexAppStoreUrl = "https://apps.apple.com/app/hex-voice-dictation-keyboard/id6836837368"

/**
 * The Hex promo's pop-up (hex-promo.tsx): voice mode's Hex section (the square icon, title, line and
 * actions, as they look in the voice panel), anchored to the orb on desktop and in a bottom sheet on
 * touch phones. Its code and voice-mode.css load once the orb is hovered, focused or pressed. It
 * shows whether it is open on the orb (hex-orb.ts), which the sheet does itself on phones.
 */
export default function HexPanel(props: {
  orb: HTMLButtonElement
  /** Hands the orb what its click does. */
  toggle: (run: () => void) => void
}) {
  const i18n = useI18n()
  const sheetMode = prefersSheet()
  // The pop-up only renders in the browser, once the orb is used, so the platform is known before its
  // first frame. iPhone and iPad (also iPadOS with a Mac user agent) go to the App Store.
  const ios = detectPlatform() === "ios"
  const [open, setOpen] = createSignal(false)
  const title = () =>
    i18n.t(matchMedia("(pointer: coarse)").matches ? "site.hexPromo.titleDevice" : "site.hexPromo.titleComputer")
  let panel: HTMLElement | undefined
  let sheet: SheetControl | undefined

  const show = () => {
    if (sheetMode) return sheet?.open(props.orb)
    setOpen(true)
    queueMicrotask(() => panel?.querySelector<HTMLElement>("a, button")?.focus({ preventScroll: true }))
  }
  const hide = (refocus = true) => {
    if (!open()) return
    setOpen(false)
    if (sheetMode) return sheet?.close()
    if (refocus) props.orb.focus({ preventScroll: true })
  }
  props.toggle(() => (open() ? hide() : show()))

  onMount(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || !open() || sheetMode) return
      event.preventDefault()
      hide()
    }
    const onPointer = (event: PointerEvent) => {
      if (!open() || sheetMode) return
      const target = event.target as Node
      if (panel?.contains(target) || props.orb.contains(target)) return
      // Back to the orb, unless the click lands on something that takes focus itself.
      hide(!(target instanceof Element && target.closest("a, button, input, textarea, select, [tabindex]")))
    }
    // The sheet sets the orb's aria-expanded itself, and closes on a drag, a backdrop tap or Escape.
    const expanded = new MutationObserver(() => setOpen(props.orb.getAttribute("aria-expanded") === "true"))
    if (sheetMode) expanded.observe(props.orb, { attributes: true, attributeFilter: ["aria-expanded"] })
    if (!sheetMode) props.orb.setAttribute("aria-controls", "hex-promo")
    document.addEventListener("keydown", onKey)
    document.addEventListener("pointerdown", onPointer, true)
    onCleanup(() => {
      expanded.disconnect()
      document.removeEventListener("keydown", onKey)
      document.removeEventListener("pointerdown", onPointer, true)
    })
  })

  // Another menu opening closes the pop-up (the orb fades, hex-orb.ts).
  onMount(() => onCleanup(watchMenus("[data-component='voice-mode']", (menu) => menu && hide(false))))
  createEffect(() => {
    props.orb.toggleAttribute("data-open", open())
    if (!sheetMode) props.orb.setAttribute("aria-expanded", String(open()))
  })

  // Voice mode's Hex section, unchanged: the wrapper opens with its height and staggered parts.
  const section = () => (
    <div data-slot="hex-wrap" data-open={open() ? "" : undefined}>
      <div data-slot="hex-clip">
        <aside data-slot="hex-sell" aria-label="Hex">
          {/* The product list's tile: the flat white Hex mark on a black square. */}
          <span data-slot="hex-tile" aria-hidden="true">
            <HexMark />
          </span>
          <div>
            <p data-slot="hex-title">{title()}</p>
            <p data-slot="hex-body">{i18n.t("site.hexPromo.body")}</p>
          </div>
          <div data-slot="hex-actions">
            <Show
              when={ios}
              fallback={
                <a data-slot="hex-get" href={hexUrl} target="_blank" rel="noopener" onClick={() => hide(false)}>
                  {i18n.t("site.hexPromo.get")} <ExternalArrow />
                  <NewTab />
                </a>
              }
            >
              {/* Apple's logo and "App Store", which stays in English as Apple's name for it; the
                  accessible name says what it does. */}
              <a
                data-slot="hex-get"
                data-store="app-store"
                href={hexAppStoreUrl}
                target="_blank"
                rel="noopener"
                aria-label={i18n.t("site.newTab", { label: i18n.t("site.hexPromo.appStoreLabel") })}
                onClick={() => hide(false)}
              >
                <PlatformIcon platform="iOS" />
                App Store <ExternalArrow />
              </a>
            </Show>
            <button type="button" data-slot="hex-later" onClick={() => hide()}>
              {i18n.t("site.hexPromo.later")}
            </button>
          </div>
        </aside>
      </div>
    </div>
  )

  return (
    <Show
      when={sheetMode}
      fallback={
        <section
          ref={panel}
          id="hex-promo"
          role="dialog"
          aria-label={i18n.t("site.hexPromo.label")}
          data-slot="popover"
          data-explainer=""
          data-promo-panel=""
          aria-hidden={open() ? undefined : "true"}
          inert={!open()}
          data-hidden={open() ? undefined : ""}
        >
          {section()}
        </section>
      }
    >
      <Sheet name="hex" label={i18n.t("site.hexPromo.label")} control={(control) => (sheet = control)}>
        {section()}
      </Sheet>
    </Show>
  )
}
