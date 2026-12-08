import { brandSvgs } from "./brand"

/**
 * The OpenCode nav logo menu and shared header lockup styles, for every OpenCode site: opencode.ai and its docs,
 * OpenCode Data, the Console's pages and the status page. Framework-free, so pages that never hydrate (the docs) and
 * plain HTML (the status page) can use it.
 *
 * Mark the elements and call `installNavMenus()` once in the browser:
 * - `data-nav-logo` on the OpenCode logo link: right-click (or Shift+F10, the menu key or a long press) opens the
 *   logo menu: the logo and wordmark SVGs to copy, the brand assets ZIP to download and the Brand and Press links, as
 *   on opencode.ai.
 * - `data-nav-name` on the product's name beside the logo: a plain link styled in the shared lockup (nav-menus.css).
 *
 * The `opencode-nav-menu-open` event tells the host to close its own menus. The menu opens 8px under the logo's mark,
 * its inline-start edge on the logo's, and keeps 16px from the window's sides.
 *
 * The menu is cards on the see-through pop-up surface (nav-menus.css), fixed to the window and appended to the page's
 * body, so the host's styles never reach it. A host can recolour it by setting the `--nav-menu-*` properties
 * (nav-menus.css) on any ancestor of its triggers; the menu copies them, and the trigger's color-scheme, when it opens.
 */

/** Every logo and wordmark in one zip, in opencode.ai's files bucket (services/site/src/lib/media.ts). */
export const brandAssetsPath = "/files/site/2026-11/opencode-brand-assets.zip"

/** The logo menu's files: the light ones first, then the dark, each default (transparent) then simple (solid). */
export const logoFiles = (["light", "dark"] as const).flatMap((tone) =>
  (["transparent", "solid"] as const).flatMap((style) =>
    (["logo", "wordmark"] as const).map((kind) => ({
      kind,
      tone,
      style,
      name: style === "solid" ? `Simple ${kind}` : kind === "logo" ? "Logo" : "Wordmark",
      file: `opencode-${kind}-${style}-${tone}.svg`,
      svg: brandSvgs[`${kind}-${style}-${tone}`] ?? "",
    })),
  ),
)

export type NavMenusOptions = {
  /** A path on opencode.ai to the URL this page should link: by default the absolute https://opencode.ai URL. Hosts on
   * opencode.ai pass a same-host path (and opencode.ai its own locale route). */
  link?: (path: string) => string
}

type Open = { trigger: HTMLElement; menu: HTMLElement; frame: number }

const icons = {
  // A ruler: the brand guidelines.
  guide: `<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.25"><rect x="1.625" y="5.625" width="12.75" height="4.75"/><path d="M4.5 5.625V7.75M7 5.625V8.5M9.5 5.625V7.75M12 5.625V8.5"/></svg>`,
  // A zip file: a page with a zipper of alternating pixels and its pull.
  zip: `<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.25"><path d="M3.625 1.625H12.375V14.375H3.625Z"/><path d="M7 2H8V3H7ZM8 3H9V4H8ZM7 4H8V5H7ZM8 5H9V6H8ZM7 6H8V7H7ZM8 7H9V8H8Z" fill="currentColor" stroke="none"/><path d="M6.625 8.625H9.375V11.375H6.625Z"/></svg>`,
  // The press kit: a folder.
  press: `<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.25"><path d="M4.625 4.625V2.625H11.375V5.625"/><path d="M1.625 4.625H6.375L7.375 5.625H14.375V13.375H1.625Z"/></svg>`,
}

// The host properties a menu copies from its trigger (nav-menus.css).
const tokens = [
  "--nav-menu-ink",
  "--nav-menu-weak",
  "--nav-menu-popover",
  "--nav-menu-link",
  "--nav-menu-bar",
  "--nav-menu-icon",
  "--nav-menu-mono",
]

// The logo fan's motion (opencode.ai, fan-motion.ts): each card drops a little further than the one before, starts a
// touch small and turned, and settles on a tight damped spring, one after another.
const start = (index: number) => `translateY(-${Math.min(12 + index * 6, 42)}px) rotate(-1deg) scale(0.97)`
const spring = `linear(${Array.from({ length: 48 }, (_, index) => {
  const t = index / 47
  const damped = 11 * Math.sqrt(1 - 0.65 * 0.65)
  const value = 1 - Math.exp(-0.65 * 11 * t) * (Math.cos(damped * t) + ((0.65 * 11) / damped) * Math.sin(damped * t))
  return index === 47 ? "1" : value.toFixed(4)
}).join(", ")})`

let installed: (() => void) | undefined

/** Closes the nav logo menu if it is open. Hosts call it when they open a menu of their own. */
export let closeNavMenus: (refocus?: boolean) => void = () => {}

/** Starts the logo menu for this page; returns a function that stops it. Installing again replaces the first. */
export function installNavMenus(options: NavMenusOptions = {}) {
  installed?.()
  const link = options.link ?? ((path: string) => `https://opencode.ai${path}`)
  const urls: string[] = []
  // A file the clipboard refused downloads instead, from an object URL, so it needs no request on any host.
  const download = (file: (typeof logoFiles)[number]) => {
    const url = URL.createObjectURL(new Blob([file.svg], { type: "image/svg+xml" }))
    urls.push(url)
    const anchor = document.createElement("a")
    anchor.href = url
    anchor.download = file.file
    anchor.click()
  }
  // Each copied item's "Copied" or "Couldn't copy" state, until it restores.
  const timers = new Map<HTMLElement, number>()

  let current: Open | undefined
  let pressTimer = 0
  let press: { x: number; y: number; trigger: HTMLElement } | undefined
  // A long press opened the menu, so the click that follows must not follow the logo's link.
  let swallowClick: HTMLElement | undefined

  const items = () => [...(current?.menu.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])]
  const triggerOf = (target: EventTarget | null) =>
    target instanceof Element ? target.closest<HTMLElement>("[data-nav-logo]") : null
  const anchorOf = (trigger: HTMLElement) => trigger.querySelector("svg") ?? trigger
  const inside = (target: EventTarget | null) =>
    target instanceof Node && !!current && (current.menu.contains(target) || current.trigger.contains(target))

  const build = (trigger: HTMLElement) => {
    const menu = document.createElement("div")
    menu.dataset.navMenu = "logo"
    menu.setAttribute("role", "menu")
    menu.setAttribute("aria-label", "Brand assets")
    menu.id = "nav-menu-logo"
    // Counts as an open menu for the host's floating things (opencode.ai's menu-open.ts).
    menu.setAttribute("data-menu-open", "")
    const style = getComputedStyle(trigger)
    menu.style.colorScheme = style.colorScheme
    tokens.forEach((token) => {
      const value = style.getPropertyValue(token).trim()
      if (value) menu.style.setProperty(token, value)
    })
    const card = (
      attributes: Record<string, string>,
      lead: HTMLElement,
      label: string,
      meta?: string,
      tag: "a" | "button" = "a",
    ) => {
      const item = document.createElement(tag)
      item.setAttribute("role", "menuitem")
      item.tabIndex = -1
      Object.entries(attributes).forEach(([name, value]) => item.setAttribute(name, value))
      const text = document.createElement("span")
      text.dataset.slot = "label"
      text.textContent = label
      if (meta) {
        const note = document.createElement("span")
        note.dataset.slot = "meta"
        note.textContent = ` · ${meta}`
        text.append(note)
      }
      item.append(lead, text)
      menu.append(item)
      return item
    }
    const slot = (name: string, data: Record<string, string>, markup = "") => {
      const element = document.createElement("span")
      element.dataset.slot = name
      Object.assign(element.dataset, data)
      element.setAttribute("aria-hidden", "true")
      element.innerHTML = markup
      return element
    }
    // The logos and wordmarks copy their SVG markup (the same file the menu used to download), so it pastes into a
    // design tool or code. Buttons, so Enter and Space copy too.
    logoFiles.forEach((file, index) => {
      const tone = file.tone === "light" ? "Light" : "Dark"
      const item = card(
        {
          type: "button",
          "data-copy": String(index),
          "aria-label": `Copy ${file.name.toLowerCase()} SVG, ${tone.toLowerCase()}`,
        },
        slot("thumb", { kind: file.kind, tone: file.tone, style: file.style }, file.svg),
        file.name,
        `${tone} SVG`,
        "button",
      )
      item.title = "Copy SVG"
    })
    card(
      { href: link(brandAssetsPath), download: "opencode-brand-assets.zip" },
      slot("thumb", { kind: "zip" }, icons.zip),
      "Brand assets",
      "ZIP",
    )
    card({ href: link("/brand") }, slot("thumb", { kind: "guide" }, icons.guide), "Brand", "Page")
    card({ href: link("/press") }, slot("thumb", { kind: "press" }, icons.press), "Press", "Page")
    // Says what a copy did, politely, for screen readers.
    const status = document.createElement("span")
    status.dataset.slot = "status"
    status.setAttribute("aria-live", "polite")
    menu.append(status)
    return menu
  }

  // Opens 9px under the mark (the cards' 1px rings make it the 8px seen between cards), its first card's inline-start
  // edge on the mark's. Keeps 16px from the window's sides, opens above only when there is more room there, and scrolls
  // when taller than the room (services/site's placeMenu rules); the menu's 8px padding leaves room for the shadows.
  const place = () => {
    if (!current) return
    const menu = current.menu
    const box = anchorOf(current.trigger).getBoundingClientRect()
    const rtl = getComputedStyle(menu).direction === "rtl"
    const width = document.documentElement.clientWidth
    menu.style.maxHeight = ""
    const cards = menu.scrollHeight - 24
    const below = window.innerHeight - box.bottom - 9 - 8
    const above = box.top - 9 - 8
    const up = cards > below && above > below
    const room = up ? above : below
    menu.style.top = up ? "auto" : `${box.bottom + 9 - 8}px`
    menu.style.bottom = up ? `${window.innerHeight - box.top + 9 - 8}px` : "auto"
    menu.style.maxHeight = cards > room ? `${room + 8}px` : ""
    menu.toggleAttribute("data-scroll", cards > room)
    const start = rtl ? width - box.right : box.left
    const size = menu.getBoundingClientRect().width - 16
    menu.style.insetInlineStart = `${Math.max(16, Math.min(start, width - 16 - size)) - 8}px`
  }
  const follow = () => {
    if (!current) return
    place()
    current.frame = requestAnimationFrame(follow)
  }

  const open = (trigger: HTMLElement, focus: boolean) => {
    if (current?.trigger === trigger && !current.menu.hasAttribute("data-closing")) {
      if (focus) items()[0]?.focus()
      return
    }
    close(false, true)
    document.querySelectorAll("[data-nav-menu][data-closing]").forEach((menu) => menu.remove())
    document.dispatchEvent(new CustomEvent("opencode-nav-menu-open"))
    const menu = build(trigger)
    document.body.append(menu)
    current = { trigger, menu, frame: 0 }
    document.documentElement.dataset.navMenuOpen = "logo"
    if (trigger.hasAttribute("aria-haspopup")) {
      trigger.setAttribute("aria-expanded", "true")
      trigger.setAttribute("aria-controls", menu.id)
    }
    // The top layer, over the host's dialogs and sheets, where the browser has it.
    if (typeof menu.showPopover === "function") {
      menu.popover = "manual"
      menu.showPopover()
    }
    follow()
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches
    items().forEach((item, index) => {
      const fade = [{ opacity: 0 }, { opacity: 1 }]
      if (still) return void item.animate(fade, { duration: 150, easing: "ease-out" })
      const timing = { delay: index * 32, fill: "backwards" as const }
      item.animate([{ transform: start(index) }, { transform: "none" }], { ...timing, duration: 450, easing: spring })
      item.animate(fade, { ...timing, duration: 140, easing: "ease-out" })
    })
    if (focus) items()[0]?.focus()
  }

  // The cards fold back, the last first, as on opencode.ai; `now` removes the menu at once.
  const close = (refocus = false, now = false) => {
    if (!current) return
    const shut = current
    current = undefined
    cancelAnimationFrame(shut.frame)
    delete document.documentElement.dataset.navMenuOpen
    if (shut.trigger.hasAttribute("aria-haspopup")) {
      shut.trigger.setAttribute("aria-expanded", "false")
      shut.trigger.removeAttribute("aria-controls")
    }
    if (refocus || shut.menu.contains(document.activeElement)) shut.trigger.focus()
    if (now || matchMedia("(prefers-reduced-motion: reduce)").matches) return shut.menu.remove()
    shut.menu.setAttribute("data-closing", "")
    const list = [...shut.menu.querySelectorAll<HTMLElement>('[role="menuitem"]')]
    const animations = list.flatMap((item, index) => {
      const delay = (list.length - 1 - index) * 14
      return [
        item.animate([{ transform: start(index) }], {
          delay,
          duration: 220,
          easing: "cubic-bezier(0.5, -0.5, 0.8, 0.3)",
          fill: "forwards",
        }),
        item.animate([{ opacity: 0 }], { delay: delay + 80, duration: 140, easing: "ease-in", fill: "forwards" }),
      ]
    })
    void Promise.all(animations.map((animation) => animation.finished)).then(
      () => shut.menu.remove(),
      () => shut.menu.remove(),
    )
  }
  closeNavMenus = close

  const stop = new AbortController()
  const on = <K extends keyof DocumentEventMap>(
    type: K,
    listener: (event: DocumentEventMap[K]) => void,
    capture = false,
  ) => document.addEventListener(type, listener, { capture, signal: stop.signal })
  on("contextmenu", (event: MouseEvent) => {
    const trigger = triggerOf(event.target)
    if (trigger) {
      event.preventDefault()
      // The menu key and Shift+F10 report no pointer position.
      return open(trigger, event.button === 0 && event.clientX === 0 && event.clientY === 0)
    }
    if (current && !inside(event.target)) close()
  })
  on("keydown", (event: KeyboardEvent) => {
    const trigger = triggerOf(event.target)
    const menuKey = event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")
    if (trigger && menuKey) {
      event.preventDefault()
      return open(trigger, true)
    }
    if (!current) return
    if (event.key === "Escape") {
      event.preventDefault()
      return close(true)
    }
    if (event.key === "Tab") return close()
    const list = items()
    const at = list.findIndex((item) => item === document.activeElement)
    const next = { ArrowDown: at + 1, ArrowUp: at < 0 ? -1 : at - 1, Home: 0, End: -1 }[event.key]
    if (next === undefined) return
    event.preventDefault()
    list.at(next % list.length)?.focus()
  })
  on("pointerover", (event: PointerEvent) => {
    if (event.pointerType !== "mouse") return
    // Keyboard focus follows the pointer between cards, so only one card looks active.
    const item = event.target instanceof Element ? event.target.closest<HTMLElement>('[role="menuitem"]') : null
    if (item && current?.menu.contains(item) && current.menu.contains(document.activeElement))
      item.focus({ preventScroll: true })
  })
  on("pointerdown", (event: PointerEvent) => {
    // A long press whose click never came (some phones send none) mustn't eat the next tap.
    swallowClick = undefined
    const trigger = triggerOf(event.target)
    if (current && !inside(event.target)) close(false, !!trigger)
    if (!trigger || event.pointerType !== "touch") return
    press = { x: event.clientX, y: event.clientY, trigger }
    clearTimeout(pressTimer)
    pressTimer = window.setTimeout(() => {
      swallowClick = trigger
      open(trigger, false)
    }, 500)
  })
  // Focus moving elsewhere (another menu, a dialog such as the host's search) closes the menu.
  on("focusin", (event: FocusEvent) => {
    if (current && !inside(event.target)) close()
  })
  on("pointermove", (event: PointerEvent) => {
    if (press && Math.hypot(event.clientX - press.x, event.clientY - press.y) > 10) clearTimeout(pressTimer)
  })
  on("pointerup", () => clearTimeout(pressTimer))
  on("pointercancel", () => clearTimeout(pressTimer))
  on(
    "click",
    (event: MouseEvent) => {
      const trigger = triggerOf(event.target)
      if (trigger && swallowClick === trigger) {
        swallowClick = undefined
        return event.preventDefault()
      }
      if (trigger) return close()
      if (!(event.target instanceof Element) || !current?.menu.contains(event.target)) return
      const copyItem = event.target.closest<HTMLElement>("[data-copy]")
      // The menu stays open after a copy, so its "Copied" shows; the next outside click or Escape closes it.
      if (copyItem) return copy(copyItem)
      if (event.target.closest('[role="menuitem"]')) close()
    },
    true,
  )
  // Writes the file's SVG markup to the clipboard within the click, as Safari requires: the markup is in the bundle, so
  // nothing waits on a request. As text, and as an SVG image where the browser takes one (design tools paste that);
  // else as text alone, else through a hidden text field. A refused copy offers the download: the item's next press
  // downloads the file.
  const copy = (item: HTMLElement) => {
    const file = logoFiles[Number(item.dataset.copy)]
    if (item.dataset.state === "failed") return download(file)
    const what = `${file.name.toLowerCase()} SVG, ${file.tone}`
    void writeClipboard(file.svg, item.closest<HTMLElement>("[data-nav-menu]") ?? undefined).then(
      () => feedback(item, "copied", "Copied", `Copied ${what}`),
      () => feedback(item, "failed", "Couldn't copy", `Couldn't copy ${what}. Press again to download it.`, "Download"),
    )
  }
  const feedback = (item: HTMLElement, state: string, label: string, said: string, meta?: string) => {
    const text = item.querySelector<HTMLElement>('[data-slot="label"]')
    const note = text?.querySelector<HTMLElement>('[data-slot="meta"]')
    if (!text || !note) return
    const before = item.dataset.restore
      ? JSON.parse(item.dataset.restore)
      : [text.firstChild?.textContent, note.textContent]
    // The row keeps its width while the shorter "Copied" shows; a longer "Couldn't copy" may widen it.
    if (!item.dataset.restore) item.style.minWidth = `${item.getBoundingClientRect().width}px`
    item.dataset.restore = JSON.stringify(before)
    item.dataset.state = state
    text.firstChild!.textContent = label
    note.textContent = meta ? ` · ${meta}` : ""
    const status = item.closest("[data-nav-menu]")?.querySelector('[data-slot="status"]')
    if (status) status.textContent = said
    clearTimeout(timers.get(item))
    // A refused copy keeps its download offer until the menu closes.
    if (state === "failed") return
    timers.set(
      item,
      window.setTimeout(() => {
        text.firstChild!.textContent = before[0]
        note.textContent = before[1]
        delete item.dataset.state
        delete item.dataset.restore
        item.style.removeProperty("min-width")
        timers.delete(item)
      }, 1500),
    )
  }

  // A page restored from the back-forward cache never shows a menu still open; a new window width can move or hide
  // the trigger (a phone layout), so it closes the menu too. Scrolling, and a phone's toolbar growing or shrinking
  // the height, keep it on its trigger (follow).
  let width = window.innerWidth
  window.addEventListener("pageshow", () => close(false, true), { signal: stop.signal })
  window.addEventListener(
    "resize",
    () => {
      if (window.innerWidth !== width) close(false, true)
      width = window.innerWidth
    },
    { signal: stop.signal },
  )

  installed = () => {
    close(false, true)
    stop.abort()
    urls.forEach((url) => URL.revokeObjectURL(url))
    timers.forEach((timer) => clearTimeout(timer))
    installed = undefined
    closeNavMenus = () => {}
  }
  return installed
}

/**
 * Puts SVG markup on the clipboard: as text and an SVG image, as text alone, or through a hidden text field in `host`
 * (inside an open menu, so taking focus doesn't close it).
 */
export function writeClipboard(svg: string, host: HTMLElement = document.body) {
  const clipboard = navigator.clipboard as Clipboard | undefined
  const legacy = () => {
    const field = document.createElement("textarea")
    field.value = svg
    field.setAttribute("readonly", "")
    field.style.cssText = "position:fixed;top:0;left:0;opacity:0;pointer-events:none"
    const focused = document.activeElement
    host.append(field)
    field.select()
    const copied = document.execCommand("copy")
    field.remove()
    if (focused instanceof HTMLElement) focused.focus({ preventScroll: true })
    return copied ? Promise.resolve() : Promise.reject(new Error("copy refused"))
  }
  const text = () => (clipboard?.writeText ? clipboard.writeText(svg).catch(legacy) : legacy())
  if (!clipboard?.write || typeof ClipboardItem === "undefined") return text()
  const image = "supports" in ClipboardItem && ClipboardItem.supports("image/svg+xml")
  const item = new ClipboardItem({
    "text/plain": new Blob([svg], { type: "text/plain" }),
    ...(image ? { "image/svg+xml": new Blob([svg], { type: "image/svg+xml" }) } : {}),
  })
  return clipboard.write([item]).catch(text)
}
