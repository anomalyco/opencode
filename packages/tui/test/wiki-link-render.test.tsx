import { expect, test } from "bun:test"
import { SyntaxStyle, TextAttributes, type MarkdownRenderable } from "@opentui/core"
import { createTestRenderer } from "@opentui/core/testing"
import { render } from "@opentui/solid"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { createWikiLinks } from "../src/ui/wiki-link"

async function setup(input: {
  content: string
  root?: string | (() => string | undefined) | undefined
  conceal?: boolean
  /** Runs before the wiki hook, like session links and inline math do. */
  previous?: { hook: (spans: any[], context: any) => any[]; filter?: readonly string[] }
}) {
  const output = await createTestRenderer({ width: 80, height: 8, remote: true })
  const opened: string[] = []
  const failures: unknown[] = []
  let markdown: MarkdownRenderable | undefined
  await render(() => {
    const vault = createWikiLinks({
      renderer: output.renderer,
      root: typeof input.root === "function" ? input.root : () => input.root as string | undefined,
      open: (file) => void opened.push(file),
      fail: (error) => void failures.push(error),
    })
    return (
      <markdown
        ref={(renderable) => {
          markdown = renderable
          if (input.previous) {
            renderable.inlineHook = input.previous.hook
            renderable.inlineHookFilter = input.previous.filter
          }
          vault(renderable)
        }}
        syntaxStyle={SyntaxStyle.fromStyles(
          { default: { fg: "#ffffff" }, "markup.link.url": { fg: "#00ff00" } },
          output.renderer.nativeScene,
        )}
        content={input.content}
        conceal={input.conceal ?? true}
        streaming={false}
      />
    )
  }, output.renderer)
  await output.renderOnce()
  return { ...output, opened, failures, markdown: () => markdown! }
}

function vault() {
  const root = mkdtempSync(path.join(tmpdir(), "oc-wikilink-"))
  mkdirSync(path.join(root, ".obsidian"))
  mkdirSync(path.join(root, "2_areas", "Health"), { recursive: true })
  writeFileSync(path.join(root, "Home.md"), "# Home\n")
  writeFileSync(path.join(root, "2_areas", "Health", "Recovery.md"), "# Recovery\n")
  return root
}

/** The underlined text of the frame, which is what a rendered link shows. */
function linked(output: Awaited<ReturnType<typeof setup>>) {
  return output
    .captureSpans()
    .lines.flatMap((line) => line.spans)
    .filter((span) => span.attributes & TextAttributes.UNDERLINE)
    .map((span) => span.text.trim())
    .join(" ")
}

test("shows a wikilink as its label, or as the note's name", async () => {
  const root = vault()
  const output = await setup({
    root,
    content: "Read [[Home]] and [[2_areas/Health/Recovery|my recovery notes]].",
  })
  try {
    expect(output.captureCharFrame()).toContain("Read Home and my recovery notes.")
    expect(linked(output)).toBe("Home my recovery notes")
  } finally {
    output.renderer.destroy()
    rmSync(root, { recursive: true, force: true })
  }
})

test("resolves a bare name anywhere in the vault, as Obsidian does", async () => {
  const root = vault()
  const output = await setup({ root, content: "See [[Recovery]]." })
  try {
    expect(output.captureCharFrame()).toContain("See Recovery.")
    expect(linked(output)).toBe("Recovery")
  } finally {
    output.renderer.destroy()
    rmSync(root, { recursive: true, force: true })
  }
})

test("keeps a link to a missing note as text", async () => {
  const root = vault()
  const output = await setup({ root, content: "See [[Nowhere]] and [[Home]]." })
  try {
    const frame = output.captureCharFrame()
    // The source stays visible, so a typo reads as a typo and not as a dead link.
    expect(frame).toContain("See [[Nowhere]] and Home.")
    expect(linked(output)).toBe("Home")
  } finally {
    output.renderer.destroy()
    rmSync(root, { recursive: true, force: true })
  }
})

test("keeps the source with markers shown, and outside a vault", async () => {
  const root = vault()
  const shown = await setup({ root, content: "See [[Home]].", conceal: false })
  try {
    expect(shown.captureCharFrame()).toContain("See [[Home]].")
  } finally {
    shown.renderer.destroy()
  }
  // No `.obsidian` above the directory: the folder is no vault, so nothing is a link.
  const plain = mkdtempSync(path.join(tmpdir(), "oc-plain-"))
  const outside = await setup({ root: plain, content: "See [[Home]]." })
  try {
    expect(outside.captureCharFrame()).toContain("See [[Home]].")
    expect(linked(outside)).toBe("")
  } finally {
    outside.renderer.destroy()
    rmSync(root, { recursive: true, force: true })
    rmSync(plain, { recursive: true, force: true })
  }
})

test("opens the note on click", async () => {
  const root = vault()
  const output = await setup({ root, content: "See [[Home]]." })
  try {
    const rows = output.captureCharFrame().split("\n")
    const y = rows.findIndex((row) => row.includes("Home"))
    output.renderer.clearSelection()
    await output.mockMouse.click(rows[y]!.indexOf("Home") + 1, y)
    expect(output.opened).toEqual([path.join(root, "Home.md")])
    expect(output.failures).toEqual([])
  } finally {
    output.renderer.destroy()
    rmSync(root, { recursive: true, force: true })
  }
})

test("runs after an earlier hook's filter and widens it to wikilinks", async () => {
  const root = vault()
  const seen: string[] = []
  const output = await setup({
    root,
    content: "Open ses_1.\n\nWiki [[Home]].\n\nPlain text.",
    previous: {
      hook: (spans) => (seen.push(spans.map((span) => span.text).join("")), spans),
      filter: ["ses_"],
    },
  })
  try {
    expect(output.markdown().inlineHookFilter).toEqual(["ses_", "[["])
    expect(output.captureCharFrame()).toContain("Wiki Home.")
    // The earlier filter never saw the plain block, and the wiki hook did not widen what it reads.
    expect(seen.some((source) => source.includes("Plain text"))).toBe(false)
  } finally {
    output.renderer.destroy()
    rmSync(root, { recursive: true, force: true })
  }
})

test("leaves a click on other text to the handler the host set", async () => {
  const root = vault()
  const output = await createTestRenderer({ width: 60, height: 6, remote: true })
  let clicks = 0
  await render(() => {
    const vaultLinks = createWikiLinks({
      renderer: output.renderer,
      root: () => root,
      open: () => {},
      fail: () => {},
    })
    return (
      <markdown
        ref={(renderable) => {
          vaultLinks(renderable)
        }}
        // The host's own click handler, as the session transcript and dialogs set one.
        onMouseUp={() => void (clicks += 1)}
        syntaxStyle={SyntaxStyle.fromStyles({ default: { fg: "#ffffff" } }, output.renderer.nativeScene)}
        content={"Plain words."}
        conceal
      />
    )
  }, output.renderer)
  try {
    await output.renderOnce()
    const rows = output.captureCharFrame().split("\n")
    const y = rows.findIndex((row) => row.includes("Plain"))
    output.renderer.clearSelection()
    await output.mockMouse.click(rows[y]!.indexOf("Plain") + 2, y)
    // Nothing is a link here, so the handler the host had still runs.
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(clicks).toBe(1)
  } finally {
    output.renderer.destroy()
    rmSync(root, { recursive: true, force: true })
  }
})
