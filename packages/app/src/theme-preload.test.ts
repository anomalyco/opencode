import { beforeEach, describe, expect, test } from "bun:test"

const src = await Bun.file(new URL("../public/oc-theme-preload.js", import.meta.url)).text()

const run = () => Function(src)()

const setSystemDark = (matches: boolean) =>
  Object.defineProperty(window, "matchMedia", {
    // SAFETY: the preload script only reads `matches` from the media query result.
    value: () => ({ matches }) as MediaQueryList,
    configurable: true,
  })

beforeEach(() => {
  document.head.innerHTML = ""
  document.documentElement.removeAttribute("data-theme")
  document.documentElement.removeAttribute("data-color-scheme")
  document.documentElement.style.removeProperty("background-color")
  localStorage.clear()
  setSystemDark(false)
})

describe("theme preload", () => {
  test.each([
    { stored: undefined, systemDark: false, scheme: "light", background: "#fafafa" },
    { stored: "dark", systemDark: false, scheme: "dark", background: "#080808" },
    { stored: "light", systemDark: true, scheme: "light", background: "#fafafa" },
    { stored: "system", systemDark: true, scheme: "dark", background: "#080808" },
  ])(
    "paints the default theme in $scheme for stored scheme $stored (system dark: $systemDark)",
    ({ stored, systemDark, scheme, background }) => {
      setSystemDark(systemDark)

      if (stored) localStorage.setItem("opencode-color-scheme", stored)
      run()

      expect(document.documentElement.dataset.theme).toBe("oc-2")
      expect(document.documentElement.dataset.colorScheme).toBe(scheme)
      expect(document.documentElement.style.backgroundColor).toBe(background)
    },
  )

  test.each([
    { scheme: undefined, key: "opencode-theme-css-light", css: "--background-base:#fff;", expected: "light" },
    { scheme: "dark", key: "opencode-theme-css-dark", css: "--background-base:#010203;", expected: "dark" },
  ])("restores the cached $expected css of a custom theme", ({ scheme, key, css, expected }) => {
    localStorage.setItem("opencode-theme-id", "nightowl")

    if (scheme) localStorage.setItem("opencode-color-scheme", scheme)
    localStorage.setItem(key, css)
    run()

    expect(document.documentElement.dataset.theme).toBe("nightowl")
    expect(document.documentElement.dataset.colorScheme).toBe(expected)
    expect(document.getElementById("oc-theme-preload")?.textContent).toContain(css)
  })

  test.each([
    { scheme: "light", cached: "#f6f8fa" },
    { scheme: "dark", cached: "#04060b" },
  ])("paints a custom theme's cached $scheme background", ({ scheme, cached }) => {
    localStorage.setItem("opencode-theme-id", "github")
    localStorage.setItem("opencode-color-scheme", scheme)
    localStorage.setItem(`opencode-theme-bg-${scheme}`, cached)
    run()

    expect(document.documentElement.style.backgroundColor).toBe(cached)
  })

  test("falls back to the default background when a custom theme has none cached", () => {
    localStorage.setItem("opencode-theme-id", "github")
    localStorage.setItem("opencode-color-scheme", "dark")
    run()

    expect(document.documentElement.style.backgroundColor).toBe("#080808")
  })

  test("ignores a cached background on the default theme", () => {
    localStorage.setItem("opencode-color-scheme", "dark")
    localStorage.setItem("opencode-theme-bg-dark", "#04060b")
    run()

    expect(document.documentElement.style.backgroundColor).toBe("#080808")
  })
})
