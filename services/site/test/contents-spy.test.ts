import { afterEach, describe, expect, test } from "bun:test"
import { activeSection } from "~/component/site/contents-spy"

// activeSection reads the headings off the page, so these stub the few browser objects it touches:
// a heading's box and its scroll-margin-top, the window's height and the page's scroll.

type Heading = { readonly id: string; readonly top: number; readonly margin?: number }

const globals = globalThis as unknown as Record<string, unknown>
const names = ["document", "getComputedStyle", "innerHeight", "scrollY", "location"] as const
const saved = Object.fromEntries(names.map((name) => [name, globals[name]]))

function page(headings: readonly Heading[], view: { height: number; scroll: number; content: number; hash?: string }) {
  const elements = new Map(
    headings.map((heading) => [
      heading.id,
      { getBoundingClientRect: () => ({ top: heading.top }), margin: heading.margin ?? 0 },
    ]),
  )
  Object.assign(globalThis, {
    document: {
      getElementById: (id: string) => elements.get(id) ?? null,
      documentElement: { scrollHeight: view.content },
    },
    getComputedStyle: (element: { margin: number }) => ({ scrollMarginTop: `${element.margin}px` }),
    innerHeight: view.height,
    scrollY: view.scroll,
    location: { hash: view.hash ?? "" },
  })
}

afterEach(() => Object.assign(globalThis, saved))

describe("activeSection", () => {
  test("marks the section a Contents link scrolls to, however short it is", () => {
    // Clicking "desktop" leaves its heading on its 96px line; "web" follows 120px later, which an
    // innerHeight / 3 line (300px) would have counted as passed too.
    page(
      [
        { id: "install", top: -400, margin: 96 },
        { id: "desktop", top: 96, margin: 96 },
        { id: "web", top: 216, margin: 96 },
        { id: "docker", top: 336, margin: 96 },
      ],
      { height: 900, scroll: 500, content: 4000 },
    )
    expect(activeSection(["install", "desktop", "web", "docker"])).toBe("desktop")
  })

  test("advances once the next heading reaches its line", () => {
    page(
      [
        { id: "desktop", top: -24, margin: 96 },
        { id: "web", top: 96, margin: 96 },
      ],
      { height: 900, scroll: 620, content: 4000 },
    )
    expect(activeSection(["desktop", "web"])).toBe("web")
  })

  test("keeps the first section before any heading reaches its line", () => {
    page(
      [
        { id: "intro", top: 320, margin: 96 },
        { id: "install", top: 700, margin: 96 },
      ],
      { height: 900, scroll: 0, content: 4000 },
    )
    expect(activeSection(["intro", "install"])).toBe("intro")
  })

  test("names the addressed section at the bottom of the page", () => {
    // The last headings cannot reach their line, so the address decides between those in view.
    page(
      [
        { id: "desktop", top: -200, margin: 96 },
        { id: "web", top: 300, margin: 96 },
        { id: "docker", top: 480, margin: 96 },
      ],
      { height: 900, scroll: 3100, content: 4000, hash: "#web" },
    )
    expect(activeSection(["desktop", "web", "docker"])).toBe("web")
  })

  test("falls back to the last section in view at the bottom without an address", () => {
    page(
      [
        { id: "desktop", top: -200, margin: 96 },
        { id: "web", top: 300, margin: 96 },
        { id: "docker", top: 480, margin: 96 },
      ],
      { height: 900, scroll: 3100, content: 4000 },
    )
    expect(activeSection(["desktop", "web", "docker"])).toBe("docker")
  })

  test("skips ids without a heading on the page", () => {
    page([{ id: "web", top: 40, margin: 96 }], { height: 900, scroll: 500, content: 4000 })
    expect(activeSection(["missing", "web"])).toBe("web")
  })

  test("treats a heading without a scroll margin as reaching the top", () => {
    page(
      [
        { id: "intro", top: 0 },
        { id: "install", top: 120 },
      ],
      { height: 900, scroll: 300, content: 4000 },
    )
    expect(activeSection(["intro", "install"])).toBe("intro")
  })
})
