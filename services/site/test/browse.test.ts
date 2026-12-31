import { describe, expect, test } from "bun:test"
import { extensionLeadParts, extensionPages } from "~/component/site/extension-data"

const browse = extensionPages.find((extension) => extension.slug === "browse")!

// The browse page (anomalyco/browse): the Chrome Web Store and Mozilla Add-ons are the main
// actions, and the install leads with both extensions before listing the CLI commands.
describe("browse", () => {
  test("is a product at /product/browse with Chrome and Firefox store actions", () => {
    expect(browse.product).toBe(true)
    expect(browse.store).toBe("https://chromewebstore.google.com/detail/mfnicocicmmlkpjnaffgihfjhdgjkdjg")
    expect(browse.firefoxStore).toBe("https://addons.mozilla.org/en-US/firefox/addon/opencode-browse/")
    expect(browse.source).toBe("https://github.com/anomalyco/browse")
  })

  test("leads the install with the extensions, then lists the standalone scripts first", () => {
    expect(browse.install.lead).toContain("[Chrome extension]")
    expect(browse.install.lead).toContain("[Firefox add-on]")
    expect(browse.install.commands?.slice(0, 2)).toEqual([
      { method: "curl", command: "curl -fsSL https://opencode.ai/browse/install | bash" },
      { method: "pwsh", command: "irm https://opencode.ai/browse/install.ps1 | iex" },
    ])
  })

  test("pairs bracketed install lead spans with store URLs in order", () => {
    const linked = extensionLeadParts(browse.install.lead, [browse.store, browse.firefoxStore]).filter((p) => p.href)
    expect(linked).toEqual([
      { text: "Chrome extension", href: browse.store },
      { text: "Firefox add-on", href: browse.firefoxStore },
    ])
    // Older single-link translations still point at Chrome, and extra brackets stay plain text.
    expect(extensionLeadParts("Install [extension Chrome] or [other] [extra].", [browse.store, undefined])).toEqual([
      { text: "Install " },
      { text: "extension Chrome", href: browse.store },
      { text: " or " },
      { text: "other", href: undefined },
      { text: " " },
      { text: "extra", href: undefined },
      { text: "." },
    ])
    expect(browse.install.note).toContain("`browse firefox --webext`")
    expect(extensionLeadParts(browse.install.note!).filter((p) => p.code)).toEqual([
      { text: "browse firefox --webext", code: true },
    ])
  })

  test("keeps the documented title and description lengths", () => {
    expect(browse.title.length).toBeGreaterThanOrEqual(50)
    expect(browse.title.length).toBeLessThanOrEqual(60)
    expect(browse.description.length).toBeGreaterThanOrEqual(120)
    expect(browse.description.length).toBeLessThanOrEqual(160)
  })

  test("keeps the product name Browse", () => {
    expect(browse.name).toBe("Browse")
    const copy = [browse.body, browse.intro, ...browse.features.flatMap((feature) => [feature.title, feature.body])]
    expect(copy.some((line) => line.includes("—"))).toBe(false)
    expect(copy.some((line) => /deadbolt/i.test(line))).toBe(false)
  })
})
